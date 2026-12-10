// Typed IR -> LIR in SSA form (Braun et al., "Simple and Efficient
// Construction of Static Single Assignment Form").
//
// A variable lives in SSA values unless something needs its address
// (`.address`, passing it to a `mut` parameter) or other functions share it
// (top-level variables used inside functions). Those live in memory exactly
// like in the simple backend, so `:=` still moves them to a new address.

use std::collections::{HashMap, HashSet};

use crate::ast::{BinOp, UnOp};
use crate::codegen::{Gen, Loc, Rt, Store};
use crate::diag::Span;
use crate::ir::*;
use crate::lir::*;
use crate::x86::{Cc, Target};

#[derive(Clone, Copy)]
enum MemSt {
    Direct(Addr),
    Dyn { p: Addr, a: Addr, b: Addr },
}

#[derive(Clone, Copy)]
enum Cleanup {
    Var(VarKey),
    Temp(V),
}

struct LoopCx {
    brk: B,
    cont: B,
    depth: usize,
}

fn needs_copy(e: &Expr) -> bool {
    match &e.kind {
        EK::Index(l, _) | EK::Field(l, _) => !is_temp(l),
        k => matches!(k, EK::Load(_) | EK::Args),
    }
}

fn is_temp(e: &Expr) -> bool {
    match (&e.kind, e.ty) {
        // taken out of a list or struct that's thrown away right after
        (EK::Index(l, _) | EK::Field(l, _) | EK::OptValue(l), t) if owns_heap(t) => is_temp(l),
        // .or() gives a value of its own
        (EK::OptOr(..), t) if owns_heap(t) => true,
        (k, Ty::Str) => matches!(k, EK::Concat(_) | EK::Call(..) | EK::Await(_) | EK::Method(..) | EK::ListPop(_) | EK::ListRemove(..) | EK::File(..) | EK::Key(_) | EK::Input { .. }),
        (k, Ty::List(_)) => matches!(k, EK::ListLit(_) | EK::Call(..) | EK::Method(..) | EK::AwaitAll(_) | EK::Await(_) | EK::ListPop(_) | EK::ListRemove(..)),
        (k, Ty::Struct(_)) => matches!(k, EK::StructNew(..) | EK::Call(..) | EK::ListPop(_) | EK::ListRemove(..) | EK::Await(_)),
        _ => false,
    }
}

/// Does a value of this type own heap memory that has to be freed?
fn owns_heap(t: Ty) -> bool {
    t == Ty::Str || t.is_list() || t.is_struct()
}

fn words(t: Ty) -> usize {
    match t {
        Ty::Str => 2,
        Ty::Void | Ty::Never => 0,
        _ => 1,
    }
}


fn cc_for(op: BinOp, signed: bool) -> Cc {
    match (op, signed) {
        (BinOp::Eq, _) => Cc::E,
        (BinOp::Ne, _) => Cc::Ne,
        (BinOp::Lt, true) => Cc::L,
        (BinOp::Le, true) => Cc::Le,
        (BinOp::Gt, true) => Cc::G,
        (BinOp::Ge, true) => Cc::Ge,
        (BinOp::Lt, false) => Cc::B,
        (BinOp::Le, false) => Cc::Be,
        (BinOp::Gt, false) => Cc::A,
        (BinOp::Ge, false) => Cc::Ae,
        _ => unreachable!("not a comparison"),
    }
}

fn range_text(t: Ty) -> String {
    format!("{} to {}", t.min(), t.max())
}

// ---------- which variables need memory ----------

#[derive(Clone, Copy, PartialEq)]
enum Use {
    Plain,
    Addr,
}

/// Where a slot's value is, once the indexes on the way are worked out.
#[derive(Clone, Copy)]
enum At {
    Var(Place),
    Mem(Addr),
}

fn walk_place(p: &Place, how: Use, f: &mut impl FnMut(VarKey, Use)) {
    match p {
        Place::Var(r) => f(r.key, how),
        Place::Deref(r) => f(r.key, Use::Plain),
    }
}

fn walk_slot(s: &Slot, f: &mut impl FnMut(VarKey, Use)) {
    walk_place(&s.root, Use::Plain, f);
    for i in s.indexes() {
        walk_expr(i, f);
    }
}

fn walk_expr(e: &Expr, f: &mut impl FnMut(VarKey, Use)) {
    match &e.kind {
        EK::Load(p) | EK::Await(p) | EK::AwaitAll(p) | EK::TaskDone(p) => walk_place(p, Use::Plain, f),
        EK::Address(p) => walk_place(p, Use::Addr, f),
        EK::Unary(_, a) | EK::Cast(a) | EK::StrLen(a) | EK::OptValue(a) | EK::Exit(a) | EK::Wait(a, _) | EK::Key(a) => walk_expr(a, f),
        EK::Binary(_, a, b) | EK::StrEq(a, b) | EK::StrAt(a, b) | EK::StrDecode(a, b) | EK::StrNext(a, b) | EK::OptOr(a, b) | EK::RandRange(a, b) => {
            walk_expr(a, f);
            walk_expr(b, f);
        }
        EK::Call(_, args) | EK::Spawn(_, args) | EK::Thread(_, args) => {
            for a in args {
                match a {
                    Arg::Val(v) => walk_expr(v, f),
                    Arg::Ref(p, _) => walk_place(p, Use::Addr, f),
                }
            }
        }
        EK::Concat(ps) => walk_pieces(ps, f),
        EK::Method(_, args) | EK::ListLit(args) | EK::StructNew(_, args) | EK::File(_, args) => {
            for a in args {
                walk_expr(a, f);
            }
        }
        EK::Index(a, b) => {
            walk_expr(a, f);
            walk_expr(b, f);
        }
        EK::ListLen(a) | EK::Parse(a) | EK::Field(a, _) => walk_expr(a, f),
        EK::ListPop(s) => walk_slot(s, f),
        EK::ListRemove(s, i) => {
            walk_slot(s, f);
            walk_expr(i, f);
        }
        EK::Input { prompt, place, .. } => {
            walk_pieces(prompt, f);
            if let Some(p) = place {
                walk_place(p, Use::Plain, f);
            }
        }
        _ => {}
    }
}

fn walk_pieces(ps: &[Piece], f: &mut impl FnMut(VarKey, Use)) {
    for p in ps {
        if let Piece::Val(e) = p {
            walk_expr(e, f);
        }
    }
}

fn walk_stmts(ss: &[Stmt], f: &mut impl FnMut(VarKey, Use)) {
    for s in ss {
        match s {
            Stmt::Decl(r, e) | Stmt::Replace(r, e) => {
                f(r.key, Use::Plain);
                walk_expr(e, f);
            }
            Stmt::Assign(p, e, _) | Stmt::OpAssign(p, _, e, _) => {
                walk_place(p, Use::Plain, f);
                walk_expr(e, f);
            }
            Stmt::IncDec(p, _, _) => walk_place(p, Use::Plain, f),
            Stmt::Expr(e) => walk_expr(e, f),
            Stmt::Return(Some(e)) => walk_expr(e, f),
            Stmt::If(arms, els) => {
                for (c, b) in arms {
                    walk_expr(c, f);
                    walk_stmts(b, f);
                }
                if let Some(b) = els {
                    walk_stmts(b, f);
                }
            }
            Stmt::While(c, b) => {
                walk_expr(c, f);
                walk_stmts(b, f);
            }
            Stmt::For { var, start, end, body, .. } => {
                f(var.key, Use::Plain);
                walk_expr(start, f);
                walk_expr(end, f);
                walk_stmts(body, f);
            }
            Stmt::Switch { subject, cases, default } => {
                if let Some(e) = subject {
                    walk_expr(e, f);
                }
                for c in cases {
                    for p in &c.pats {
                        if let Pat::Cond(e) = p {
                            walk_expr(e, f);
                        }
                    }
                    walk_stmts(&c.body, f);
                }
                if let Some(b) = default {
                    walk_stmts(b, f);
                }
            }
            Stmt::Destroy(r, _, _) => f(r.key, Use::Plain),
            Stmt::Print(ps) => walk_pieces(ps, f),
            Stmt::Assert(c, ps) => {
                walk_expr(c, f);
                walk_pieces(ps, f);
            }
            Stmt::ListAdd(s, v) | Stmt::SetField { at: s, value: v, .. } => {
                walk_slot(s, f);
                walk_expr(v, f);
            }
            Stmt::ListClear(s) => walk_slot(s, f),
            Stmt::ListInsert { list, index, value, .. } => {
                walk_slot(list, f);
                walk_expr(index, f);
                walk_expr(value, f);
            }
            Stmt::Break | Stmt::Continue | Stmt::Return(None) => {}
        }
    }
}

/// Globals that have to stay in memory: used by functions, or address taken.
pub fn shared_globals(prog: &Program) -> Vec<bool> {
    let mut shared = vec![false; prog.globals.len()];
    for (fi, func) in prog.funcs.iter().enumerate() {
        let main = fi == prog.main;
        walk_stmts(&func.body, &mut |k, how| {
            if let VarKey::Global(g) = k {
                if !main || how == Use::Addr {
                    shared[g as usize] = true;
                }
            }
        });
    }
    shared
}

// ---------- lowering ----------

/// What a function's code needs from the whole program, asked for while
/// it's lowered (on any thread) and given out afterwards in function
/// order, as lowering one at a time did: string literals, named words of
/// writable memory, runtime routines. The code refers to them by number
/// until then (Data / Bss targets with LOCAL set).
#[derive(Default)]
pub struct Wants {
    pub lits: Vec<String>,
    pub bss: Vec<(&'static str, u32)>,
    pub rts: Vec<Rt>,
}

pub const LOCAL: u32 = 1 << 31;

/// Puts the real places of what `w` asked for into the code.
pub fn resolve(f: &mut LFunc, lits: &[Target], bss: &[Target]) {
    for b in &mut f.blocks {
        for i in &mut b.insts {
            if let Some(a) = addr_mut(i) {
                if let Base::Rip(t) = &mut a.base {
                    match *t {
                        Target::Data(k) if k & LOCAL != 0 => *t = lits[(k & !LOCAL) as usize],
                        Target::Bss(k) if k & LOCAL != 0 => *t = bss[(k & !LOCAL) as usize],
                        _ => {}
                    }
                }
            }
        }
    }
}

pub struct Lower<'g, 'a> {
    g: &'g Gen<'a>,
    pub wants: Wants,
    prog: &'a Program,
    func: &'a Func,
    shared: &'g [bool],
    pub f: LFunc,
    cur: B,
    // SSA construction
    defs: HashMap<(u32, B), V>,
    sealed: Vec<bool>,
    incomplete: HashMap<B, Vec<(u32, V)>>,
    alias: Vec<V>,
    undef: Option<V>,
    svars: HashMap<(VarKey, u32), u32>,
    nsvar: u32,
    // variables
    in_mem: HashSet<VarKey>,
    mem: HashMap<(VarKey, u32), MemSt>,
    cur_ver: HashMap<VarKey, u32>,
    scopes: Vec<Vec<Cleanup>>,
    loops: Vec<LoopCx>,
    /// (list, counter) pairs of the for loops we're in where list[counter]
    /// is always inside the list
    fits: Vec<(VarKey, VarKey)>,
    /// (list, counter, item): a struct list's item pointer, loaded once a
    /// round in a loop where items stay where they are
    item_cache: Vec<(VarKey, VarKey, V)>,
    /// lists the next for loop should cache items of
    cache_next: Vec<VarKey>,
    stub_map: HashMap<String, u32>,
    builders: Vec<u32>,
    consts: HashMap<V, i64>,
}

pub fn lower(g: &Gen, fid: usize, shared: &[bool]) -> (LFunc, Wants) {
    let prog = g.prog;
    let func = &prog.funcs[fid];
    let mut l = Lower {
        g,
        wants: Wants::default(),
        prog,
        func,
        shared,
        f: LFunc::default(),
        cur: 0,
        defs: HashMap::new(),
        sealed: vec![],
        incomplete: HashMap::new(),
        alias: vec![],
        undef: None,
        svars: HashMap::new(),
        nsvar: 0,
        in_mem: HashSet::new(),
        mem: HashMap::new(),
        cur_ver: HashMap::new(),
        scopes: vec![],
        loops: vec![],
        fits: vec![],
        item_cache: vec![],
        cache_next: vec![],
        stub_map: HashMap::new(),
        builders: vec![],
        consts: HashMap::new(),
    };
    l.run();
    (l.f, l.wants)
}

impl<'g, 'a> Lower<'g, 'a> {
    // ---------- blocks and SSA ----------

    fn block(&mut self) -> B {
        self.sealed.push(false);
        self.f.new_block()
    }

    fn v(&mut self) -> V {
        let v = self.f.new_v();
        self.alias.push(v);
        v
    }

    fn find(&mut self, mut v: V) -> V {
        while self.alias[v as usize] != v {
            let next = self.alias[v as usize];
            self.alias[v as usize] = self.alias[next as usize];
            v = next;
        }
        v
    }

    fn emit(&mut self, i: Inst) {
        let b = self.cur;
        self.f.blocks[b].insts.push(i);
    }

    fn terminate(&mut self, t: Term) {
        let b = self.cur;
        if !matches!(self.f.blocks[b].term, Term::Open) {
            return;
        }
        let mut seen = vec![];
        for s in succs(&t) {
            if !seen.contains(&s) {
                seen.push(s);
                self.f.blocks[s].preds.push(b);
            }
        }
        self.f.blocks[b].term = t;
    }

    fn jmp(&mut self, to: B) {
        self.terminate(Term::Jmp(to));
    }

    fn br(&mut self, cc: Cc, a: V, b: Opd, t: B, f: B) {
        if t == f {
            self.jmp(t);
        } else {
            self.terminate(Term::Br { cc, a, b, t, f, w32: false });
        }
    }

    /// Code after a return/break/exit goes into a block nothing jumps to.
    fn dead(&mut self) {
        let b = self.block();
        self.sealed[b] = true;
        self.cur = b;
    }

    fn seal(&mut self, b: B) {
        if self.sealed[b] {
            return;
        }
        if let Some(list) = self.incomplete.remove(&b) {
            for (s, phi) in list {
                self.phi_operands(s, phi, b);
            }
        }
        self.sealed[b] = true;
    }

    fn write(&mut self, s: u32, b: B, v: V) {
        self.defs.insert((s, b), v);
    }

    fn read(&mut self, s: u32, b: B) -> V {
        if let Some(&v) = self.defs.get(&(s, b)) {
            return self.find(v);
        }
        let v = if !self.sealed[b] {
            let phi = self.new_phi(b);
            self.incomplete.entry(b).or_default().push((s, phi));
            phi
        } else if self.f.blocks[b].preds.len() == 1 {
            let p = self.f.blocks[b].preds[0];
            self.read(s, p)
        } else if self.f.blocks[b].preds.is_empty() {
            self.undef()
        } else {
            let phi = self.new_phi(b);
            self.write(s, b, phi);
            self.phi_operands(s, phi, b)
        };
        self.write(s, b, v);
        v
    }

    fn new_phi(&mut self, b: B) -> V {
        let d = self.v();
        self.f.blocks[b].phis.push(Phi { d, args: vec![] });
        d
    }

    fn phi_operands(&mut self, s: u32, phi: V, b: B) -> V {
        let preds = self.f.blocks[b].preds.clone();
        let mut args = vec![];
        for p in preds {
            let v = self.read(s, p);
            args.push((p, v));
        }
        if let Some(ph) = self.f.blocks[b].phis.iter_mut().find(|ph| ph.d == phi) {
            ph.args = args;
        }
        self.remove_trivial(phi, b)
    }

    fn remove_trivial(&mut self, phi: V, b: B) -> V {
        let Some(pos) = self.f.blocks[b].phis.iter().position(|ph| ph.d == phi) else { return self.find(phi) };
        let args: Vec<V> = self.f.blocks[b].phis[pos].args.iter().map(|(_, v)| *v).collect();
        let mut same: Option<V> = None;
        for a in args {
            let a = self.find(a);
            if Some(a) == same || a == phi {
                continue;
            }
            if same.is_some() {
                return phi;
            }
            same = Some(a);
        }
        let same = match same {
            Some(s) => s,
            None => self.undef(),
        };
        self.f.blocks[b].phis.remove(pos);
        self.alias[phi as usize] = same;
        same
    }

    fn undef(&mut self) -> V {
        if let Some(u) = self.undef {
            return u;
        }
        let d = self.v();
        self.f.blocks[0].insts.insert(0, Inst::Const { d, v: 0 });
        self.undef = Some(d);
        d
    }

    fn svar(&mut self, key: VarKey, k: u32) -> u32 {
        if let Some(&s) = self.svars.get(&(key, k)) {
            return s;
        }
        let s = self.nsvar;
        self.nsvar += 1;
        self.svars.insert((key, k), s);
        s
    }

    fn temp_svar(&mut self) -> u32 {
        let s = self.nsvar;
        self.nsvar += 1;
        s
    }

    // ---------- small builders ----------

    fn konst(&mut self, v: i64) -> V {
        let d = self.v();
        self.emit(Inst::Const { d, v });
        self.consts.insert(d, v);
        d
    }

    fn bin(&mut self, op: Op2, a: V, b: Opd) -> V {
        let d = self.v();
        self.emit(Inst::Bin { d, op, a, b });
        d
    }

    fn un(&mut self, op: Op1, a: V) -> V {
        let d = self.v();
        self.emit(Inst::Un { d, op, a });
        d
    }

    fn load(&mut self, addr: Addr) -> V {
        let d = self.v();
        self.emit(Inst::Load { d, addr });
        d
    }

    fn store(&mut self, addr: Addr, v: Opd) {
        self.emit(Inst::Store { addr, v });
    }

    fn lea(&mut self, addr: Addr) -> V {
        let d = self.v();
        self.emit(Inst::Lea { d, addr });
        d
    }

    fn call(&mut self, f: Callee, args: Vec<V>, nrets: usize) -> Vec<V> {
        let rets: Vec<V> = (0..nrets).map(|_| self.v()).collect();
        self.emit(Inst::Call { rets: rets.clone(), f, args });
        rets
    }

    fn rt(&mut self, r: Rt, args: Vec<V>, nrets: usize) -> Vec<V> {
        self.call(Callee::Rt(r), args, nrets)
    }

    /// Stops the program if `code` is a file error kind (negative).
    fn file_errors(&mut self, code: V, op: FileOp, sp: Span) {
        for k in 1..=3 {
            let m = self.stub(sp, &crate::files::file_error(op, k));
            self.trap(Cc::E, code, Opd::I(-k), m);
        }
        let m = self.stub(sp, &crate::files::file_error(op, 0));
        self.trap(Cc::L, code, Opd::I(0), m);
    }

    fn free(&mut self, p: V) {
        self.rt(Rt::Free, vec![p], 0);
    }

    fn lit(&mut self, s: &str) -> Vec<V> {
        // the text sits after 8 zero bytes ("not on the heap")
        self.wants.lits.push(s.to_string());
        let t = Target::Data(LOCAL | (self.wants.lits.len() as u32 - 1));
        let p = self.lea(Addr { base: Base::Rip(t), disp: 8 });
        let n = self.konst(s.len() as i64);
        vec![p, n]
    }

    fn stub(&mut self, sp: Span, msg: &str) -> u32 {
        let f = &self.g.srcs[sp.file as usize];
        let (line, col) = f.line_col(sp.lo as usize);
        let text = format!("{}{}\n  --> {}:{}:{}\n", crate::he_runtime::error_word(), crate::he_runtime::msg(msg), f.display, line, col);
        if let Some(&i) = self.stub_map.get(&text) {
            return i;
        }
        let i = self.f.stubs.len() as u32;
        self.f.stubs.push(Stub::Text(text.clone()));
        self.stub_map.insert(text, i);
        i
    }

    /// For `trap(cc, index, len, ..)`: the error names both numbers.
    fn index_stub(&mut self, sp: Span) -> u32 {
        let f = &self.g.srcs[sp.file as usize];
        let (line, col) = f.line_col(sp.lo as usize);
        let place = format!("  --> {}:{}:{}\n", f.display, line, col);
        let key = format!("#index{}", place);
        if let Some(&i) = self.stub_map.get(&key) {
            return i;
        }
        let i = self.f.stubs.len() as u32;
        self.f.stubs.push(Stub::Index(place));
        self.stub_map.insert(key, i);
        i
    }

    fn trap(&mut self, cc: Cc, a: V, b: Opd, msg: u32) {
        self.emit(Inst::Trap { cc, a, b, msg, w32: false });
    }

    fn wrap(&mut self, v: V, ty: Ty) -> V {
        match ty {
            Ty::I16 => self.un(Op1::Sx16, v),
            Ty::I32 => self.un(Op1::Sx32, v),
            Ty::U8 => self.un(Op1::Zx8, v),
            Ty::U16 => self.un(Op1::Zx16, v),
            Ty::U32 | Ty::Char => self.un(Op1::Zx32, v),
            _ => v,
        }
    }

    fn need(&mut self, mut vals: Vec<V>, n: usize) -> Vec<V> {
        while vals.len() < n {
            let u = self.undef();
            vals.push(u);
        }
        vals
    }

    // ---------- variables ----------

    fn var(&self, key: VarKey) -> &'a Var {
        match key {
            VarKey::Local(i) => &self.func.locals[i as usize],
            VarKey::Global(g) => &self.prog.globals[g as usize],
        }
    }

    fn var_ty(&self, key: VarKey, ver: u32) -> Ty {
        let v = self.var(key);
        v.vers[(ver as usize).min(v.vers.len() - 1)]
    }

    fn owned(&self, key: VarKey, ver: u32) -> bool {
        let v = self.var(key);
        match v.kind {
            LocalKind::MutParam(_) | LocalKind::Borrowed => false,
            LocalKind::Param(_) => ver > 0 || v.dynamic,
            _ => true,
        }
    }

    fn is_reg(&self, key: VarKey) -> bool {
        !self.in_mem.contains(&key)
    }

    fn mem_st(&self, r: VarRef) -> MemSt {
        match r.key {
            VarKey::Global(g) => match self.g.gstore[g as usize] {
                Store::Direct(l) => MemSt::Direct(loc_addr(l)),
                Store::Dyn { p, a, b } => MemSt::Dyn { p: loc_addr(p), a: loc_addr(a), b: loc_addr(b) },
            },
            VarKey::Local(_) => {
                let ver = if self.var(r.key).dynamic { 0 } else { r.ver };
                self.mem[&(r.key, ver)]
            }
        }
    }

    fn mem_addr(&mut self, r: VarRef) -> Addr {
        match self.mem_st(r) {
            MemSt::Direct(a) => a,
            MemSt::Dyn { p, .. } => {
                let v = self.load(p);
                Addr { base: Base::Val(v), disp: 0 }
            }
        }
    }

    fn read_var(&mut self, r: VarRef) -> Vec<V> {
        let ty = self.var_ty(r.key, r.ver);
        let n = words(ty);
        if self.is_reg(r.key) {
            let b = self.cur;
            (0..n as u32)
                .map(|k| {
                    let s = self.svar(r.key, k);
                    self.read(s, b)
                })
                .collect()
        } else {
            let a = self.mem_addr(r);
            (0..n as i32).map(|k| self.load(a.plus(8 * k))).collect()
        }
    }

    fn write_reg(&mut self, key: VarKey, vals: &[V]) {
        let b = self.cur;
        for (k, &v) in vals.iter().enumerate() {
            let s = self.svar(key, k as u32);
            self.write(s, b, v);
        }
    }

    fn store_words(&mut self, a: Addr, vals: &[V]) {
        for (k, &v) in vals.iter().enumerate() {
            self.store(a.plus(8 * k as i32), Opd::V(v));
        }
    }

    fn place_addr(&mut self, p: &Place) -> Addr {
        match p {
            Place::Var(r) => self.mem_addr(*r),
            Place::Deref(r) => {
                let ptr = self.read_var(*r)[0];
                Addr { base: Base::Val(ptr), disp: 0 }
            }
        }
    }

    fn slot_ty(&self, s: &Slot) -> Ty {
        s.ty(self.place_ty(&s.root))
    }

    /// Works out where a slot's value is: the indexes on the way first (in
    /// order), then the pointers from the variable inward.
    fn slot_at(&mut self, s: &Slot) -> At {
        if s.path.is_empty() {
            return At::Var(s.root);
        }
        let mut idx = vec![];
        for i in s.indexes() {
            let v = self.val(i);
            idx.push(self.need(v, 1)[0]);
        }
        let mut ty = self.place_ty(&s.root);
        let mut p = self.read_place(&s.root)[0];
        let mut at: Option<Addr> = None;
        let mut idx = idx.into_iter();
        // the first step's index in a loop that keeps it inside the list
        let first_inside = match s.path.first() {
            Some(Step::Item(i)) => self.fits.iter().any(|&(l, c)| l == s.root.var().key && is_counter(i, c)),
            _ => false,
        };
        // ... whose item pointer may be loaded already
        let cached = match s.path.first() {
            Some(Step::Item(i)) if s.path.len() > 1 => {
                self.item_cache.iter().find(|&&(l, c, _)| l == s.root.var().key && is_counter(i, c)).map(|&(_, _, v)| v)
            }
            _ => None,
        };
        let mut have = false;
        for (k, st) in s.path.iter().enumerate() {
            if let Some(a) = at {
                if !have {
                    p = self.load(a);
                }
            }
            have = false;
            if k == 0 {
                if let (Some(c), Step::Item(_)) = (cached, st) {
                    ty = ty.elem();
                    idx.next();
                    p = c;
                    have = true;
                    at = Some(Addr { base: Base::Val(c), disp: 0 });
                    continue;
                }
            }
            at = Some(match st {
                Step::Field(i) => {
                    let Ty::Struct(id) = ty else { unreachable!() };
                    let f = struct_def(id).fields[*i as usize].clone();
                    ty = f.ty;
                    Addr { base: Base::Val(p), disp: f.off }
                }
                Step::Item(_) => {
                    ty = ty.elem();
                    let i = idx.next().unwrap();
                    if k == 0 && first_inside {
                        self.item_at(p, i, ty)
                    } else {
                        self.item_addr(p, i, ty, s.span)
                    }
                }
            });
        }
        At::Mem(at.unwrap())
    }

    /// A list pointer (or other one-word value) where `slot_at` found it.
    fn at_read(&mut self, at: At) -> V {
        match at {
            At::Var(p) => self.read_place(&p)[0],
            At::Mem(a) => self.load(a),
        }
    }

    fn at_write(&mut self, at: At, v: V) {
        match at {
            At::Var(p) => self.write_place(&p, &[v]),
            At::Mem(a) => self.store(a, Opd::V(v)),
        }
    }

    fn place_ty(&self, p: &Place) -> Ty {
        let r = p.var();
        self.var_ty(r.key, r.ver)
    }

    fn read_place(&mut self, p: &Place) -> Vec<V> {
        let ty = self.place_ty(p);
        match p {
            Place::Var(r) if self.is_reg(r.key) => self.read_var(*r),
            _ => {
                let a = self.place_addr(p);
                (0..words(ty) as i32).map(|k| self.load(a.plus(8 * k))).collect()
            }
        }
    }

    fn write_place(&mut self, p: &Place, vals: &[V]) {
        match p {
            Place::Var(r) if self.is_reg(r.key) => self.write_reg(r.key, vals),
            _ => {
                let a = self.place_addr(p);
                self.store_words(a, vals);
            }
        }
    }

    // ---------- function ----------

    fn run(&mut self) {
        let func = self.func;
        let entry = self.block();
        self.sealed[entry] = true;
        self.cur = entry;

        // which locals need memory
        let mut addr_taken = HashSet::new();
        walk_stmts(&func.body, &mut |k, how| {
            if how == Use::Addr {
                addr_taken.insert(k);
            }
        });
        for (gi, &sh) in self.shared.iter().enumerate() {
            if sh {
                self.in_mem.insert(VarKey::Global(gi as u32));
            }
        }
        for (i, v) in func.locals.iter().enumerate() {
            let key = VarKey::Local(i as u32);
            if !addr_taken.contains(&key) {
                continue;
            }
            self.in_mem.insert(key);
            let maxw = v.vers.iter().map(|t| words(*t)).max().unwrap_or(1).max(1) as u32;
            if v.dynamic {
                let p = self.f.slot(1);
                let a = self.f.slot(maxw);
                let b = self.f.slot(maxw);
                self.mem.insert((key, 0), MemSt::Dyn { p: slot(p), a: slot(a), b: slot(b) });
            } else {
                for (ver, t) in v.vers.iter().enumerate() {
                    let s = self.f.slot(words(*t).max(1) as u32);
                    self.mem.insert((key, ver as u32), MemSt::Direct(slot(s)));
                }
            }
        }

        // parameters arrive as words
        let mut pw: Vec<Vec<V>> = vec![];
        let mut idx = 0;
        for (t, is_mut) in &func.params {
            let n = if *is_mut { 1 } else { words(*t) };
            let mut ws = vec![];
            let small = !*is_mut && t.is_int() && t.min() >= i32::MIN as i128 && t.max() <= i32::MAX as i128;
            for _ in 0..n {
                let d = self.v();
                self.emit(Inst::Param { d, idx });
                self.f.param_small.push(small);
                idx += 1;
                ws.push(d);
            }
            pw.push(ws);
        }
        self.f.param_words = idx;
        self.scopes.push(vec![]);
        for (i, v) in func.locals.iter().enumerate() {
            let (LocalKind::Param(pi) | LocalKind::MutParam(pi)) = v.kind else { continue };
            let key = VarKey::Local(i as u32);
            self.cur_ver.insert(key, 0);
            self.scopes[0].push(Cleanup::Var(key));
            let mut vals = pw[pi as usize].clone();
            if v.dynamic && v.vers[0] == Ty::Str && matches!(v.kind, LocalKind::Param(_)) {
                // replaced from inner blocks: own a copy, so replacing never
                // frees the caller's string
                vals = self.rt(Rt::StrCopy, vals, 2);
            }
            if self.is_reg(key) {
                self.write_reg(key, &vals);
            } else {
                match self.mem[&(key, 0)] {
                    MemSt::Direct(a) => self.store_words(a, &vals),
                    MemSt::Dyn { p, a, .. } => {
                        self.store_words(a, &vals);
                        let pa = self.lea(a);
                        self.store(p, Opd::V(pa));
                    }
                }
            }
        }
        for s in &func.body {
            self.stmt(s);
        }
        self.emit_drops(0);
        self.terminate(Term::Ret(vec![]));

        // resolve values replaced while building SSA
        let n = self.f.nv as usize;
        let mut map: Vec<V> = (0..n as V).collect();
        for v in 0..n as V {
            map[v as usize] = self.find(v);
        }
        for b in &mut self.f.blocks {
            for ph in &mut b.phis {
                for (_, a) in &mut ph.args {
                    *a = map[*a as usize];
                }
            }
            for i in &mut b.insts {
                map_uses(i, &mut |v| map[v as usize]);
            }
            map_term_uses(&mut b.term, &mut |v| map[v as usize]);
        }
    }

    // ---------- scopes ----------

    fn emit_drop(&mut self, c: Cleanup) {
        match c {
            Cleanup::Temp(v) => self.free(v),
            Cleanup::Var(key) => {
                let Some(&ver) = self.cur_ver.get(&key) else { return };
                let ty = self.var_ty(key, ver);
                if !self.owned(key, ver) || !(owns_heap(ty) || ty.is_task()) {
                    return;
                }
                let p = self.read_var(VarRef { key, ver })[0];
                self.drop_word(ty, p);
            }
        }
    }

    /// Frees an owned string, or lets go of a task (it keeps running) or a
    /// thread (that waits for it).
    fn drop_word(&mut self, ty: Ty, p: V) {
        if ty.is_task() {
            self.rt(crate::threads::drop_rt(ty), vec![p], 0);
        } else if let Ty::Struct(id) = ty {
            self.rt(Rt::StructFree(id), vec![p], 0);
        } else if let Some(id) = ty.struct_items() {
            self.rt(Rt::StructListFree(id), vec![p], 0);
        } else if let (Some(_), Ty::List(li)) = (ty.list_items(), ty) {
            self.rt(Rt::NestedFree(li), vec![p], 0);
        } else if ty.is_list() {
            let s = self.konst((ty.elem() == Ty::Str) as i64);
            let z = self.konst(0);
            self.rt(Rt::ListFree, vec![p, s, z], 0);
        } else {
            self.free(p);
        }
    }

    /// A copy of its own of a value of type t that owns heap.
    fn own_copy(&mut self, t: Ty, vals: Vec<V>) -> Vec<V> {
        if t == Ty::Str {
            return self.rt(Rt::StrCopy, vals, 2);
        }
        if let Ty::Struct(id) = t {
            return self.rt(Rt::StructCopy(id), vals, 1);
        }
        if let Some(id) = t.struct_items() {
            return self.rt(Rt::StructListCopy(id), vals, 1);
        }
        if let (Some(_), Ty::List(li)) = (t.list_items(), t) {
            return self.rt(Rt::NestedCopy(li), vals, 1);
        }
        let size = self.konst(t.elem_size() as i64);
        let s = self.konst((t.elem() == Ty::Str) as i64);
        self.rt(Rt::ListCopy, vec![vals[0], size, s], 1)
    }

    fn empty_list(&mut self) -> V {
        let t = self.want_bss("empty_list", 24);
        self.lea(Addr { base: Base::Rip(t), disp: 8 })
    }

    fn want_bss(&mut self, name: &'static str, size: u32) -> Target {
        self.wants.bss.push((name, size));
        Target::Bss(LOCAL | (self.wants.bss.len() as u32 - 1))
    }

    /// The address of item `i` of list `l`, after checking `i` is inside it.
    fn item_addr(&mut self, l: V, i: V, item: Ty, sp: Span) -> Addr {
        let len = self.load(Addr { base: Base::Val(l), disp: crate::lists::LEN });
        let m = self.index_stub(sp);
        self.trap(Cc::Ae, i, Opd::V(len), m);
        self.item_at(l, i, item)
    }

    /// The place of list variable `key` as it is now.
    fn list_place(&self, key: VarKey) -> Place {
        let r = VarRef { key, ver: self.cur_ver.get(&key).copied().unwrap_or(0) };
        if let LocalKind::MutParam(_) = self.var(key).kind {
            Place::Deref(r)
        } else {
            Place::Var(r)
        }
    }

    /// The struct pointer of list[counter] loaded this round, if any.
    fn cached_item(&self, l: &Expr, i: &Expr) -> Option<V> {
        let EK::Load(p) = &l.kind else { return None };
        self.item_cache.iter().find(|&&(lk, ck, _)| lk == p.var().key && is_counter(i, ck)).map(|&(_, _, v)| v)
    }

    /// list[index] in a loop that keeps index inside list (see fits_lists).
    fn fits_index(&self, l: &Expr, i: &Expr) -> bool {
        match &l.kind {
            EK::Load(p) => self.fits.iter().any(|&(lk, ck)| lk == p.var().key && is_counter(i, ck)),
            _ => false,
        }
    }

    /// The address of item `i` of list `l`, unchecked.
    fn item_at(&mut self, l: V, i: V, item: Ty) -> Addr {
        let size = item_size(item);
        if size <= 8 {
            return Addr { base: Base::Idx(l, i, size as u8), disp: crate::lists::ITEMS };
        }
        let off = self.bin(Op2::Shl, i, Opd::I(size.trailing_zeros() as i64));
        let a = self.bin(Op2::Add, l, Opd::V(off));
        Addr { base: Base::Val(a), disp: crate::lists::ITEMS }
    }

    /// A list item of type `item` (lists are packed by item size).
    fn load_item(&mut self, a: Addr, item: Ty) -> Vec<V> {
        match item_size(item) {
            16 => vec![self.load(a), self.load(a.plus(8))],
            8 => vec![self.load(a)],
            w => {
                let d = self.v();
                self.emit(Inst::LoadN { d, addr: a, w: w as u8, signed: item.is_signed() });
                vec![d]
            }
        }
    }

    fn store_item(&mut self, a: Addr, vals: &[V], item: Ty) {
        match item_size(item) {
            16 | 8 => self.store_words(a, vals),
            w => self.emit(Inst::StoreN { addr: a, v: vals[0], w: w as u8 }),
        }
    }

    fn emit_drops(&mut self, from: usize) {
        for si in (from..self.scopes.len()).rev() {
            let items: Vec<Cleanup> = self.scopes[si].iter().rev().copied().collect();
            for c in items {
                self.emit_drop(c);
            }
        }
    }

    fn body(&mut self, ss: &[Stmt]) {
        self.scopes.push(vec![]);
        for s in ss {
            self.stmt(s);
        }
        let top = self.scopes.len() - 1;
        self.emit_drops(top);
        self.scopes.pop();
    }

    // ---------- statements ----------

    fn value_owned(&mut self, e: &Expr) -> Vec<V> {
        let vals = self.val(e);
        if e.ty == Ty::Str && needs_copy(e) {
            let vals = self.need(vals, 2);
            return self.rt(Rt::StrCopy, vals, 2);
        }
        if let (Some(id), true) = (e.ty.struct_items(), needs_copy(e)) {
            let vals = self.need(vals, 1);
            return self.rt(Rt::StructListCopy(id), vals, 1);
        }
        if let (Some(_), Ty::List(li), true) = (e.ty.list_items(), e.ty, needs_copy(e)) {
            let vals = self.need(vals, 1);
            return self.rt(Rt::NestedCopy(li), vals, 1);
        }
        if e.ty.is_list() && needs_copy(e) {
            let vals = self.need(vals, 1);
            let size = self.konst(e.ty.elem_size() as i64);
            let s = self.konst((e.ty.elem() == Ty::Str) as i64);
            return self.rt(Rt::ListCopy, vec![vals[0], size, s], 1);
        }
        if let Ty::Struct(id) = e.ty {
            if needs_copy(e) {
                let vals = self.need(vals, 1);
                return self.rt(Rt::StructCopy(id), vals, 1);
            }
        }
        vals
    }

    fn stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Decl(r, e) => {
                let vals = if matches!(self.var(r.key).kind, LocalKind::Borrowed) { self.val(e) } else { self.value_owned(e) };
                let vals = self.need(vals, words(e.ty));
                if self.is_reg(r.key) {
                    self.write_reg(r.key, &vals);
                } else {
                    match self.mem_st(*r) {
                        MemSt::Direct(a) => self.store_words(a, &vals),
                        MemSt::Dyn { p, a, .. } => {
                            self.store_words(a, &vals);
                            let pa = self.lea(a);
                            self.store(p, Opd::V(pa));
                        }
                    }
                }
                self.cur_ver.insert(r.key, r.ver);
                if let VarKey::Local(_) = r.key {
                    self.scopes.last_mut().unwrap().push(Cleanup::Var(r.key));
                }
            }
            Stmt::Replace(r, e) => {
                let vals = self.value_owned(e);
                let vals = self.need(vals, words(e.ty));
                self.replace(*r, &vals);
            }
            Stmt::Assign(p, e, _) if crate::ir::self_append(p, e).is_some() => {
                // s += ...: added where the string is, not copied (its old
                // block is the builder's now, so it isn't freed here)
                let rest = crate::ir::self_append(p, e).unwrap();
                let old = self.read_place(p);
                let r = self.build_from(Some([old[0], old[1]]), rest);
                self.write_place(p, &r);
            }
            Stmt::Assign(p, e, _) => {
                let ty = self.place_ty(p);
                if ty.is_task() {
                    let vals = self.val(e);
                    let vals = self.need(vals, 1);
                    let old = self.read_place(p)[0];
                    self.drop_word(ty, old);
                    self.write_place(p, &vals);
                } else if owns_heap(ty) {
                    let vals = self.value_owned(e);
                    let vals = self.need(vals, words(ty));
                    let old = self.read_place(p)[0];
                    self.drop_word(ty, old);
                    self.write_place(p, &vals);
                } else {
                    let vals = self.val(e);
                    let vals = self.need(vals, words(ty));
                    self.write_place(p, &vals);
                }
            }
            Stmt::OpAssign(p, op, e, sp) => {
                let ty = self.place_ty(p);
                let v = self.val(e);
                let v = self.need(v, 1)[0];
                let cur = self.read_place(p)[0];
                let r = self.arith(*op, ty, cur, v, *sp);
                self.write_place(p, &[r]);
            }
            Stmt::IncDec(p, inc, sp) => {
                let ty = self.place_ty(p);
                let cur = self.read_place(p)[0];
                let one = self.konst(if ty == Ty::F64 { 1f64.to_bits() as i64 } else { 1 });
                let r = self.arith(if *inc { BinOp::Add } else { BinOp::Sub }, ty, cur, one, *sp);
                self.write_place(p, &[r]);
            }
            Stmt::Expr(e) => {
                let vals = self.val(e);
                if (is_temp(e) || e.ty.is_task()) && !vals.is_empty() {
                    self.drop_word(e.ty, vals[0]);
                }
            }
            Stmt::If(arms, els) => {
                let end = self.block();
                for (c, body) in arms {
                    let then = self.block();
                    let next = self.block();
                    self.cond(c, then, next);
                    self.seal(then);
                    self.seal(next);
                    self.cur = then;
                    self.body(body);
                    self.jmp(end);
                    self.cur = next;
                }
                if let Some(b) = els {
                    self.body(b);
                }
                self.jmp(end);
                self.seal(end);
                self.cur = end;
            }
            Stmt::While(c, body) => {
                // tested once on the way in and then at the bottom, so each
                // round costs one branch instead of a branch and a jump
                let inside = self.block();
                let exit = self.block();
                let check = self.block();
                self.cond(c, inside, exit);
                let depth = self.scopes.len();
                self.loops.push(LoopCx { brk: exit, cont: check, depth });
                self.cur = inside;
                self.body(body);
                self.jmp(check);
                self.loops.pop();
                self.seal(check);
                self.cur = check;
                self.cond(c, inside, exit);
                self.seal(inside);
                self.seal(exit);
                self.cur = exit;
            }
            Stmt::For { var, ty, start, end, inclusive, body, fits } => {
                // xs[var] needs no check in there (see fits_lists)
                let n = self.fits.len();
                self.fits.extend(fits.iter().map(|&l| (l, var.key)));
                // and a struct item's pointer can be loaded once a round
                // if no item is replaced or moved
                self.cache_next = fits
                    .iter()
                    .copied()
                    .filter(|&l| self.var_ty(l, self.cur_ver.get(&l).copied().unwrap_or(0)).struct_items().is_some() && !crate::effects::moves_items(body, l, false))
                    .collect();
                let c = self.item_cache.len();
                self.for_loop(*var, *ty, start, end, *inclusive, body);
                self.item_cache.truncate(c);
                self.fits.truncate(n);
            }
            Stmt::Switch { subject, cases, default } => self.switch(subject.as_ref(), cases, default.as_ref()),
            Stmt::Break | Stmt::Continue => {
                let l = self.loops.last().expect("break outside a loop");
                let (target, depth) = (if matches!(s, Stmt::Break) { l.brk } else { l.cont }, l.depth);
                self.emit_drops(depth);
                self.jmp(target);
                self.dead();
            }
            Stmt::Return(e) => {
                let vals = match e {
                    Some(e) => {
                        let v = self.value_owned(e);
                        self.need(v, words(e.ty))
                    }
                    None => vec![],
                };
                self.emit_drops(0);
                self.terminate(Term::Ret(vals));
                self.dead();
            }
            Stmt::Destroy(r, ty, _) if ty.is_list() => {
                let p = self.read_var(*r)[0];
                let s = self.konst((ty.elem() == Ty::Str) as i64);
                let one = self.konst(1);
                self.rt(Rt::ListFree, vec![p, s, one], 0);
                let e = self.empty_list();
                if self.is_reg(r.key) {
                    self.write_reg(r.key, &[e]);
                } else {
                    let a = self.mem_addr(*r);
                    self.store(a, Opd::V(e));
                }
            }
            Stmt::Destroy(r, ty, _) if ty.is_task() => {
                let h = self.read_var(*r)[0];
                self.drop_word(*ty, h);
                let z = self.konst(0);
                if self.is_reg(r.key) {
                    self.write_reg(r.key, &[z]);
                } else {
                    let a = self.mem_addr(*r);
                    self.store(a, Opd::V(z));
                }
            }
            Stmt::Destroy(r, ty, _) => {
                if self.is_reg(r.key) {
                    if *ty == Ty::Str {
                        let p = self.read_var(*r)[0];
                        self.rt(Rt::WipeFree, vec![p], 0);
                        let e = self.lit("");
                        self.write_reg(r.key, &e);
                    } else {
                        let z = self.konst(0);
                        self.write_reg(r.key, &[z]);
                    }
                } else {
                    let a = self.mem_addr(*r);
                    if *ty == Ty::Str {
                        let p = self.load(a);
                        self.rt(Rt::WipeFree, vec![p], 0);
                        let e = self.lit("");
                        let a = self.mem_addr(*r);
                        self.store(a, Opd::V(e[0]));
                        self.store(a.plus(8), Opd::I(0));
                    } else {
                        self.store(a, Opd::I(0));
                    }
                }
            }
            Stmt::Print(ps) => self.print(ps, 1),
            Stmt::Assert(c, ps) => {
                let ok = self.block();
                let fail = self.block();
                self.cond(c, ok, fail);
                self.seal(ok);
                self.seal(fail);
                self.cur = fail;
                self.print(ps, 2);
                let code = self.konst(1);
                self.terminate(Term::Exit(code));
                self.cur = ok;
            }
            Stmt::SetField { at: s, op, value, span } => {
                let ty = self.slot_ty(s);
                let vals = match op {
                    None => self.value_owned(value),
                    Some(_) => self.val(value),
                };
                let vals = self.need(vals, words(ty));
                let At::Mem(a) = self.slot_at(s) else { unreachable!() };
                match op {
                    None => {
                        if owns_heap(ty) {
                            let old = self.load(a);
                            self.drop_word(ty, old);
                        }
                        self.store_item(a, &vals, ty);
                    }
                    Some(op) => {
                        let old = self.load_item(a, ty)[0];
                        let r = self.arith(*op, ty, old, vals[0], *span);
                        self.store_item(a, &[r], ty);
                    }
                }
            }
            Stmt::ListAdd(s, e) => {
                let lty = self.slot_ty(s);
                let vals = self.value_owned(e);
                let vals = self.need(vals, words(e.ty));
                let at = self.slot_at(s);
                let lv = self.at_read(at);
                if lty.elem_size() > 8 {
                    let size = self.konst(lty.elem_size() as i64);
                    let r = self.rt(Rt::ListAdd, vec![lv, size], 2);
                    self.at_write(at, r[0]);
                    self.store_item(Addr { base: Base::Val(r[1]), disp: 0 }, &vals, e.ty);
                } else {
                    // with room left (nearly always) the item goes straight in;
                    // a full list goes to ListAdd, which moves it somewhere bigger
                    let len = self.load(Addr { base: Base::Val(lv), disp: crate::lists::LEN });
                    let cap = self.load(Addr { base: Base::Val(lv), disp: crate::lists::CAP });
                    let room = self.block();
                    let full = self.block();
                    let join = self.block();
                    let sv = self.temp_svar();
                    self.br(Cc::B, len, Opd::V(cap), room, full);
                    self.seal(room);
                    self.seal(full);
                    self.cur = room;
                    let n1 = self.bin(Op2::Add, len, Opd::I(1));
                    self.store(Addr { base: Base::Val(lv), disp: crate::lists::LEN }, Opd::V(n1));
                    let a = self.item_at(lv, len, e.ty);
                    self.store_item(a, &vals, e.ty);
                    self.write(sv, room, lv);
                    self.jmp(join);
                    self.cur = full;
                    let size = self.konst(lty.elem_size() as i64);
                    let r = self.rt(Rt::ListAdd, vec![lv, size], 2);
                    self.store_item(Addr { base: Base::Val(r[1]), disp: 0 }, &vals, e.ty);
                    self.write(sv, full, r[0]);
                    self.jmp(join);
                    self.seal(join);
                    self.cur = join;
                    let nl = self.read(sv, join);
                    self.at_write(at, nl);
                }
            }
            Stmt::ListInsert { list, index, value, span } => {
                let lty = self.slot_ty(list);
                let vals = self.value_owned(value);
                let vals = self.need(vals, words(value.ty));
                let at = self.slot_at(list);
                let iv = self.val(index);
                let iv = self.need(iv, 1)[0];
                let lv = self.at_read(at);
                let len = self.load(Addr { base: Base::Val(lv), disp: crate::lists::LEN });
                let m = self.index_stub(*span);
                self.trap(Cc::A, iv, Opd::V(len), m);
                let size = self.konst(lty.elem_size() as i64);
                let r = self.rt(Rt::ListInsert, vec![lv, size, iv], 2);
                self.at_write(at, r[0]);
                self.store_item(Addr { base: Base::Val(r[1]), disp: 0 }, &vals, value.ty);
            }
            Stmt::ListClear(s) => {
                let lty = self.slot_ty(s);
                let at = self.slot_at(s);
                let lv = self.at_read(at);
                if let Some(id) = lty.struct_items() {
                    self.rt(Rt::StructListClear(id), vec![lv], 0);
                } else if let (Some(_), Ty::List(li)) = (lty.list_items(), lty) {
                    self.rt(Rt::NestedClear(li), vec![lv], 0);
                } else {
                    let s = self.konst((lty.elem() == Ty::Str) as i64);
                    self.rt(Rt::ListClear, vec![lv, s], 0);
                }
            }
        }
    }

    fn replace(&mut self, r: VarRef, vals: &[V]) {
        let prev = self.cur_ver.get(&r.key).copied().unwrap_or(r.ver);
        let old_ty = self.var_ty(r.key, prev);
        let free_old = (owns_heap(old_ty) || old_ty.is_task()) && self.owned(r.key, prev);
        if self.is_reg(r.key) {
            if free_old {
                let old = self.read_var(VarRef { key: r.key, ver: prev })[0];
                self.drop_word(old_ty, old);
            }
            self.write_reg(r.key, vals);
        } else {
            match self.mem_st(r) {
                MemSt::Direct(a) => {
                    self.store_words(a, vals);
                    if free_old && prev != r.ver {
                        if let MemSt::Direct(oa) = self.mem_st(VarRef { key: r.key, ver: prev }) {
                            let p = self.load(oa);
                            self.drop_word(old_ty, p);
                        }
                    }
                }
                MemSt::Dyn { p, a, b } => {
                    // the new home is the one that isn't current: a + b - current
                    let cur = self.load(p);
                    let pa = self.lea(a);
                    let pb = self.lea(b);
                    let sum = self.bin(Op2::Add, pa, Opd::V(pb));
                    let new = self.bin(Op2::Sub, sum, Opd::V(cur));
                    self.store_words(Addr { base: Base::Val(new), disp: 0 }, vals);
                    self.store(p, Opd::V(new));
                    if owns_heap(old_ty) || old_ty.is_task() {
                        let old = self.load(Addr { base: Base::Val(cur), disp: 0 });
                        self.drop_word(old_ty, old);
                    }
                }
            }
        }
        self.cur_ver.insert(r.key, r.ver);
    }

    fn for_loop(&mut self, var: VarRef, ty: Ty, start: &Expr, end: &Expr, inclusive: bool, body: &[Stmt]) {
        self.scopes.push(vec![]);
        let depth = self.scopes.len() - 1;
        self.cur_ver.insert(var.key, 0);
        let s = self.val(start);
        let s = self.need(s, 1);
        let place = Place::Var(var);
        self.write_place(&place, &s);
        let e = self.val(end);
        let e = self.need(e, 1)[0];
        let signed = ty.is_signed();
        let (lt, ge, gt) = if signed { (Cc::L, Cc::Ge, Cc::G) } else { (Cc::B, Cc::Ae, Cc::A) };
        let inside = self.block();
        let cont = self.block();
        let exit = self.block();
        let v = self.read_place(&place)[0];
        self.br(if inclusive { gt } else { ge }, v, Opd::V(e), exit, inside);
        self.cur = inside;
        for l in std::mem::take(&mut self.cache_next) {
            let lp = self.list_place(l);
            let lv = self.read_place(&lp)[0];
            let kv = self.read_place(&place)[0];
            let ety = self.place_ty(&lp).elem();
            let a = self.item_at(lv, kv, ety);
            let p = self.load(a);
            self.item_cache.push((l, var.key, p));
        }
        self.loops.push(LoopCx { brk: exit, cont, depth });
        for st in body {
            self.stmt(st);
        }
        self.emit_drops(depth);
        self.jmp(cont);
        self.loops.pop();
        self.seal(cont);
        self.cur = cont;
        let v = self.read_place(&place)[0];
        if inclusive {
            let inc = self.block();
            self.br(ge, v, Opd::V(e), exit, inc);
            self.seal(inc);
            self.cur = inc;
            let v1 = self.bin(Op2::Add, v, Opd::I(1));
            self.write_place(&place, &[v1]);
            self.jmp(inside);
        } else {
            let v1 = self.bin(Op2::Add, v, Opd::I(1));
            self.write_place(&place, &[v1]);
            self.br(lt, v1, Opd::V(e), inside, exit);
        }
        self.seal(inside);
        self.seal(exit);
        self.cur = exit;
        self.scopes.pop();
    }

    fn switch(&mut self, subject: Option<&Expr>, cases: &[Case], default: Option<&Vec<Stmt>>) {
        let end = self.block();
        let bodies: Vec<B> = cases.iter().map(|_| self.block()).collect();
        let def = default.map(|_| self.block());
        let miss = def.unwrap_or(end);
        self.scopes.push(vec![]);
        let outer = self.scopes.len() - 1;
        match subject {
            None => {
                for (i, c) in cases.iter().enumerate() {
                    for p in &c.pats {
                        if let Pat::Cond(e) = p {
                            let next = self.block();
                            self.cond(e, bodies[i], next);
                            self.seal(next);
                            self.cur = next;
                        }
                    }
                }
                self.jmp(miss);
            }
            Some(e) => {
                let vals = self.val(e);
                let vals = self.need(vals, words(e.ty).max(1));
                if is_temp(e) {
                    self.scopes[outer].push(Cleanup::Temp(vals[0]));
                }
                if e.ty == Ty::Str {
                    for (i, c) in cases.iter().enumerate() {
                        for p in &c.pats {
                            if let Pat::Str(s) = p {
                                let l = self.lit(s);
                                let eq = self.rt(Rt::StrEq, vec![vals[0], vals[1], l[0], l[1]], 1)[0];
                                let next = self.block();
                                self.br(Cc::Ne, eq, Opd::I(0), bodies[i], next);
                                self.seal(next);
                                self.cur = next;
                            }
                        }
                    }
                    self.jmp(miss);
                } else if !self.jump_table(vals[0], cases, &bodies, miss) {
                    let v = vals[0];
                    for (i, c) in cases.iter().enumerate() {
                        for p in &c.pats {
                            let next = self.block();
                            match p {
                                Pat::Int(x) => self.br(Cc::E, v, Opd::I(*x as i64), bodies[i], next),
                                Pat::Range(lo, hi) => {
                                    let t = self.bin(Op2::Sub, v, Opd::I(*lo as i64));
                                    self.br(Cc::Be, t, Opd::I((*hi - *lo) as i64), bodies[i], next);
                                }
                                _ => self.jmp(next),
                            }
                            self.seal(next);
                            self.cur = next;
                        }
                    }
                    self.jmp(miss);
                }
            }
        }
        for (i, c) in cases.iter().enumerate() {
            self.seal(bodies[i]);
            self.cur = bodies[i];
            self.body(&c.body);
            if c.falls {
                let next = if i + 1 < cases.len() { bodies[i + 1] } else { def.unwrap_or(end) };
                self.jmp(next);
            } else {
                self.jmp(end);
            }
        }
        if let (Some(b), Some(l)) = (default, def) {
            self.seal(l);
            self.cur = l;
            self.body(b);
            self.jmp(end);
        }
        self.seal(end);
        self.cur = end;
        self.emit_drops(outer);
        self.scopes.pop();
    }

    fn jump_table(&mut self, v: V, cases: &[Case], bodies: &[B], miss: B) -> bool {
        let mut vals: Vec<(i128, usize)> = vec![];
        for (i, c) in cases.iter().enumerate() {
            for p in &c.pats {
                match p {
                    Pat::Int(x) => vals.push((*x, i)),
                    Pat::Range(lo, hi) if hi - lo <= 256 => {
                        for x in *lo..=*hi {
                            vals.push((x, i));
                        }
                    }
                    _ => return false,
                }
            }
        }
        if vals.len() < 4 {
            return false;
        }
        let lo = vals.iter().map(|v| v.0).min().unwrap();
        let hi = vals.iter().map(|v| v.0).max().unwrap();
        let span = hi - lo;
        if span > 1024 || span > 3 * vals.len() as i128 + 8 {
            return false;
        }
        let mut map: HashMap<i128, usize> = HashMap::new();
        for (x, i) in vals {
            map.entry(x).or_insert(i);
        }
        let targets: Vec<B> = (lo..=hi).map(|x| map.get(&x).map(|&i| bodies[i]).unwrap_or(miss)).collect();
        self.terminate(Term::Table { v, lo: lo as i64, targets, other: miss });
        true
    }

    /// Writes the pieces to fd 1 (stdout) or 2 (stderr).
    fn print(&mut self, ps: &[Piece], fd: i64) {
        let one = self.konst(fd);
        if ps.iter().all(|p| matches!(p, Piece::Text(_))) {
            let text: String = ps.iter().map(|p| if let Piece::Text(t) = p { t.as_str() } else { "" }).collect();
            let l = self.lit(&text);
            self.rt(Rt::Write, vec![one, l[0], l[1]], 0);
            return;
        }
        let s = self.build(ps);
        self.rt(Rt::Write, vec![one, s[0], s[1]], 0);
        self.free(s[0]);
    }

    /// Builds a new string from the pieces (a heap string, or "" ).
    fn build(&mut self, ps: &[Piece]) -> Vec<V> {
        self.build_from(None, ps)
    }

    /// A string of the pieces, after `start` (a string handed over) if any.
    fn build_from(&mut self, start: Option<[V; 2]>, ps: &[Piece]) -> Vec<V> {
        // builders are free again once finished, so nested ones get their own
        let sl = match self.builders.pop() {
            Some(s) => s,
            None => self.f.slot(3),
        };
        let b = slot(sl);
        match start {
            Some([p, n]) => {
                let bp = self.lea(b);
                self.rt(Rt::SbAdopt, vec![bp, p, n], 0);
            }
            None => {
                for k in 0..3 {
                    self.store(b.plus(8 * k), Opd::I(0));
                }
            }
        }
        self.append_pieces(b, ps);
        let bp = self.lea(b);
        let r = self.rt(Rt::SbFinish, vec![bp], 2);
        self.builders.push(sl);
        r
    }

    /// Appends each piece's text to the builder at b.
    fn append_pieces(&mut self, b: Addr, ps: &[Piece]) {
        for p in ps {
            match p {
                Piece::Text(t) => {
                    if t.is_empty() {
                        continue;
                    }
                    let l = self.lit(t);
                    let bp = self.lea(b);
                    self.rt(Rt::SbAppend, vec![bp, l[0], l[1]], 0);
                }
                Piece::Val(v) => {
                    // a string made of pieces itself ("{i}," in s += "{i},")
                    // goes straight in, not built on its own first
                    if let (Ty::Str, EK::Concat(inner)) = (v.ty, &v.kind) {
                        self.append_pieces(b, inner);
                        continue;
                    }
                    let vals = self.val(v);
                    match v.ty {
                        Ty::Str => {
                            let vals = self.need(vals, 2);
                            let bp = self.lea(b);
                            self.rt(Rt::SbAppend, vec![bp, vals[0], vals[1]], 0);
                            if is_temp(v) {
                                self.free(vals[0]);
                            }
                        }
                        Ty::Char => {
                            let vals = self.need(vals, 1);
                            let bp = self.lea(b);
                            self.rt(Rt::SbChar, vec![bp, vals[0]], 0);
                        }
                        Ty::Bool => {
                            let vals = self.need(vals, 1);
                            let t = self.lit(crate::he_runtime::word("true"));
                            let f = self.lit(crate::he_runtime::word("false"));
                            // pointer and length picked without a branch
                            let mask = self.un(Op1::Neg, vals[0]);
                            let dp = self.bin(Op2::Xor, t[0], Opd::V(f[0]));
                            let dp = self.bin(Op2::And, dp, Opd::V(mask));
                            let ptr = self.bin(Op2::Xor, f[0], Opd::V(dp));
                            // "false" is one byte longer than "true"; אמת and שקר are as long
                            let same = crate::he_runtime::word("true").len() == crate::he_runtime::word("false").len();
                            let len = if same { f[1] } else { self.bin(Op2::Sub, f[1], Opd::V(vals[0])) };
                            let bp = self.lea(b);
                            self.rt(Rt::SbAppend, vec![bp, ptr, len], 0);
                        }
                        Ty::Addr => {
                            let vals = self.need(vals, 1);
                            let bp = self.lea(b);
                            self.rt(Rt::SbHex, vec![bp, vals[0]], 0);
                        }
                        Ty::F64 => {
                            let vals = self.need(vals, 1);
                            let bp = self.lea(b);
                            self.rt(Rt::SbDouble, vec![bp, vals[0]], 0);
                        }
                        Ty::Enum(id) => {
                            let vals = self.need(vals, 1);
                            let bp = self.lea(b);
                            self.rt(Rt::SbEnum(id), vec![bp, vals[0]], 0);
                        }
                        Ty::Struct(id) => {
                            let vals = self.need(vals, 1);
                            let bp = self.lea(b);
                            self.rt(Rt::SbStruct(id), vec![bp, vals[0]], 0);
                            if is_temp(v) {
                                self.drop_word(v.ty, vals[0]);
                            }
                        }
                        Ty::List(_) => {
                            let vals = self.need(vals, 1);
                            let bp = self.lea(b);
                            if let (true, Ty::List(li)) = (v.ty.is_opt(), v.ty) {
                                // shown alone: a string as it is
                                self.rt(Rt::SbOpt(li, true), vec![bp, vals[0]], 0);
                            } else if let Some(id) = v.ty.struct_items() {
                                self.rt(Rt::SbStructList(id), vec![bp, vals[0]], 0);
                            } else if let (Some(_), Ty::List(li)) = (v.ty.list_items(), v.ty) {
                                self.rt(Rt::SbNested(li), vec![bp, vals[0]], 0);
                            } else if let Some(id) = v.ty.enum_items() {
                                self.rt(Rt::SbEnumList(id), vec![bp, vals[0]], 0);
                            } else {
                                let k = self.konst(crate::codegen::list_kind(v.ty));
                                let sz = self.konst(v.ty.elem_size() as i64);
                                self.rt(Rt::SbList, vec![bp, vals[0], k, sz], 0);
                            }
                            if is_temp(v) {
                                self.drop_word(v.ty, vals[0]);
                            }
                        }
                        Ty::Void | Ty::Never => {}
                        t => {
                            let vals = self.need(vals, 1);
                            let bp = self.lea(b);
                            let sg = self.konst(t.is_signed() as i64);
                            self.rt(Rt::SbInt, vec![bp, vals[0], sg], 0);
                        }
                    }
                }
            }
        }
    }

    // ---------- expressions ----------

    fn cond(&mut self, e: &Expr, t: B, f: B) {
        match &e.kind {
            EK::Bool(b) => self.jmp(if *b { t } else { f }),
            EK::Unary(UnOp::Not, a) => self.cond(a, f, t),
            EK::Binary(BinOp::And, a, b) => {
                let mid = self.block();
                self.cond(a, mid, f);
                self.seal(mid);
                self.cur = mid;
                self.cond(b, t, f);
            }
            EK::Binary(BinOp::Or, a, b) => {
                let mid = self.block();
                self.cond(a, t, mid);
                self.seal(mid);
                self.cur = mid;
                self.cond(b, t, f);
            }
            EK::Binary(op, a, b) if op.is_compare() && a.ty == Ty::F64 => {
                let v = self.fcmp(*op, a, b);
                self.br(Cc::Ne, v, Opd::I(0), t, f);
            }
            EK::Binary(op, a, b) if op.is_compare() => {
                let cc = cc_for(*op, a.ty.is_signed());
                let av = self.val(a);
                let av = self.need(av, 1)[0];
                let bo = self.operand(b);
                self.br(cc, av, bo, t, f);
            }
            _ => {
                let v = self.val(e);
                let v = self.need(v, 1)[0];
                self.br(Cc::Ne, v, Opd::I(0), t, f);
            }
        }
    }

    fn operand(&mut self, e: &Expr) -> Opd {
        if let EK::Int(x) = e.kind {
            return Opd::I(x as i64);
        }
        if let EK::Bool(b) = e.kind {
            return Opd::I(b as i64);
        }
        let v = self.val(e);
        Opd::V(self.need(v, 1)[0])
    }

    /// A value made with branches: 1 if the condition holds, else 0.
    fn bool_value(&mut self, e: &Expr) -> V {
        let t = self.block();
        let f = self.block();
        let join = self.block();
        let s = self.temp_svar();
        self.cond(e, t, f);
        self.seal(t);
        self.seal(f);
        self.cur = t;
        let one = self.konst(1);
        self.write(s, t, one);
        self.jmp(join);
        self.cur = f;
        let zero = self.konst(0);
        self.write(s, f, zero);
        self.jmp(join);
        self.seal(join);
        self.cur = join;
        self.read(s, join)
    }

    /// (a op b) for two doubles: 1 or 0.
    fn fcmp(&mut self, op: BinOp, a: &Expr, b: &Expr) -> V {
        let av = self.val(a);
        let av = self.need(av, 1)[0];
        let bv = self.val(b);
        let bv = self.need(bv, 1)[0];
        let cc = match op {
            BinOp::Lt => Cc::L,
            BinOp::Le => Cc::Le,
            BinOp::Gt => Cc::G,
            BinOp::Ge => Cc::Ge,
            BinOp::Eq => Cc::E,
            _ => Cc::Ne,
        };
        let d = self.v();
        self.emit(Inst::FCmp { d, cc, a: av, b: bv });
        d
    }

    fn arith(&mut self, op: BinOp, ty: Ty, a: V, b: V, sp: Span) -> V {
        if ty == Ty::F64 && op == BinOp::Rem {
            return self.rt(Rt::FMod, vec![a, b], 1)[0];
        }
        if ty == Ty::F64 {
            let o = match op {
                BinOp::Add => Op2::FAdd,
                BinOp::Sub => Op2::FSub,
                BinOp::Mul => Op2::FMul,
                _ => Op2::FDiv,
            };
            return self.bin(o, a, Opd::V(b));
        }
        if ty == Ty::Char {
            let o = if op == BinOp::Sub { Op2::Sub } else { Op2::Add };
            let r = self.bin(o, a, Opd::V(b));
            let m = self.stub(sp, "this isn't a valid char (chars go from 0 to 1114111)");
            self.trap(Cc::A, r, Opd::I(0x10FFFF), m);
            return r;
        }
        let signed = ty.is_signed();
        let wide = ty.bits() == 64;
        match op {
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl => {
                let o = match op {
                    BinOp::Add => Op2::Add,
                    BinOp::Sub => Op2::Sub,
                    BinOp::Mul => Op2::Mul,
                    BinOp::BitAnd => Op2::And,
                    BinOp::BitOr => Op2::Or,
                    BinOp::BitXor => Op2::Xor,
                    _ => Op2::Shl,
                };
                let r = self.bin(o, a, Opd::V(b));
                self.wrap(r, ty)
            }
            BinOp::Shr => self.bin(if signed { Op2::Sar } else { Op2::Shr }, a, Opd::V(b)),
            BinOp::Div | BinOp::Rem => {
                let z = self.stub(sp, "dividing by zero");
                self.trap(Cc::E, b, Opd::I(0), z);
                let div = op == BinOp::Div;
                if !signed {
                    let o = match (wide, div) {
                        (true, true) => Op2::UDiv,
                        (true, false) => Op2::URem,
                        (false, true) => Op2::UDiv32,
                        (false, false) => Op2::URem32,
                    };
                    return self.bin(o, a, Opd::V(b));
                }
                if !wide {
                    let o = if div { Op2::SDiv32 } else { Op2::SRem32 };
                    let bc = self.consts.get(&b).copied();
                    if ty == Ty::I32 && bc.is_none() {
                        // the 32-bit divide crashes on int min / -1, so -1
                        // takes its own (rare) path
                        let normal = self.block();
                        let minus1 = self.block();
                        let join = self.block();
                        let s = self.temp_svar();
                        self.br(Cc::Ne, b, Opd::I(-1), normal, minus1);
                        self.seal(normal);
                        self.seal(minus1);
                        self.cur = minus1;
                        let r1 = if div {
                            let n = self.un(Op1::Neg, a);
                            self.wrap(n, ty)
                        } else {
                            self.konst(0)
                        };
                        self.write(s, minus1, r1);
                        self.jmp(join);
                        self.cur = normal;
                        let r2 = self.bin(o, a, Opd::V(b));
                        self.write(s, normal, r2);
                        self.jmp(join);
                        self.seal(join);
                        self.cur = join;
                        return self.read(s, join);
                    }
                    if ty == Ty::I32 && bc == Some(-1) {
                        if !div {
                            return self.konst(0);
                        }
                        let n = self.un(Op1::Neg, a);
                        return self.wrap(n, ty);
                    }
                    let r = self.bin(o, a, Opd::V(b));
                    // int.short min / -1 is 32768, which the 32-bit divide
                    // handles; it still has to wrap back into int.short
                    return if div && ty == Ty::I16 { self.wrap(r, ty) } else { r };
                }
                // int.long min / -1 doesn't fit (and would crash the CPU's divide)
                match self.consts.get(&b) {
                    Some(&-1) => return if div { self.un(Op1::Neg, a) } else { self.konst(0) },
                    Some(_) => return self.bin(if div { Op2::SDiv } else { Op2::SRem }, a, Opd::V(b)),
                    None => {}
                }
                let normal = self.block();
                let minus1 = self.block();
                let join = self.block();
                let s = self.temp_svar();
                self.br(Cc::Ne, b, Opd::I(-1), normal, minus1);
                self.seal(normal);
                self.seal(minus1);
                self.cur = minus1;
                let r1 = if div { self.un(Op1::Neg, a) } else { self.konst(0) };
                self.write(s, minus1, r1);
                self.jmp(join);
                self.cur = normal;
                let r2 = self.bin(if div { Op2::SDiv } else { Op2::SRem }, a, Opd::V(b));
                self.write(s, normal, r2);
                self.jmp(join);
                self.seal(join);
                self.cur = join;
                self.read(s, join)
            }
            _ => unreachable!("not arithmetic"),
        }
    }

    fn val(&mut self, e: &Expr) -> Vec<V> {
        match &e.kind {
            EK::Int(x) => vec![self.konst(*x as i64)],
            EK::Float(bits) => vec![self.konst(*bits as i64)],
            EK::Bool(b) => vec![self.konst(*b as i64)],
            EK::Str(s) => self.lit(s),
            EK::Load(p) => self.read_place(p),
            EK::Unary(op, a) => {
                let v = self.val(a);
                let v = self.need(v, 1)[0];
                vec![match op {
                    UnOp::Not => self.bin(Op2::Xor, v, Opd::I(1)),
                    UnOp::BitNot => {
                        let r = self.un(Op1::Not, v);
                        self.wrap(r, e.ty)
                    }
                    UnOp::Neg if e.ty == Ty::F64 => self.bin(Op2::Xor, v, Opd::I(i64::MIN)),
                    UnOp::Neg => {
                        let r = self.un(Op1::Neg, v);
                        self.wrap(r, e.ty)
                    }
                }]
            }
            EK::Binary(op, a, b) => match op {
                BinOp::And | BinOp::Or => vec![self.bool_value(e)],
                op if op.is_compare() && a.ty == Ty::F64 => vec![self.fcmp(*op, a, b)],
                op if op.is_compare() => {
                    let cc = cc_for(*op, a.ty.is_signed());
                    let av = self.val(a);
                    let av = self.need(av, 1)[0];
                    let bo = self.operand(b);
                    let d = self.v();
                    self.emit(Inst::Cmp { d, cc, a: av, b: bo, w32: false });
                    vec![d]
                }
                _ => {
                    let av = self.val(a);
                    let av = self.need(av, 1)[0];
                    let bv = self.val(b);
                    let bv = self.need(bv, 1)[0];
                    vec![self.arith(*op, e.ty, av, bv, e.span)]
                }
            },
            EK::Cast(a) => vec![self.cast(a, e.ty, e.span)],
            EK::Call(fid, args) => self.user_call(*fid, args),
            EK::StrLen(a) => {
                let v = self.val(a);
                let v = self.need(v, 2);
                let n = self.rt(Rt::StrChars, v.clone(), 1);
                if is_temp(a) {
                    self.free(v[0]);
                }
                n
            }
            EK::RandRange(a, b) => {
                let av = self.val(a);
                let av = self.need(av, 1)[0];
                let bv = self.val(b);
                let bv = self.need(bv, 1)[0];
                let m = self.stub(e.span, "random(a, b) needs a to be at most b");
                self.trap(Cc::G, av, Opd::V(bv), m);
                self.rt(Rt::RandRange, vec![av, bv], 1)
            }
            EK::StrAt(s, i) => {
                let sv = self.val(s);
                let sv = self.need(sv, 2);
                let iv = self.val(i);
                let iv = self.need(iv, 1)[0];
                let r = self.rt(Rt::StrAt, vec![sv[0], sv[1], iv], 1)[0];
                if is_temp(s) {
                    self.free(sv[0]);
                }
                let m = self.stub(e.span, "this index is outside the string");
                self.trap(Cc::L, r, Opd::I(0), m);
                vec![r]
            }
            EK::StrDecode(s, i) | EK::StrNext(s, i) => {
                let sv = self.val(s);
                let sv = self.need(sv, 2);
                let iv = self.val(i);
                let iv = self.need(iv, 1)[0];
                let rt = if matches!(e.kind, EK::StrDecode(..)) { Rt::StrDecode } else { Rt::StrNext };
                let r = self.rt(rt, vec![sv[0], sv[1], iv], 1)[0];
                if is_temp(s) {
                    self.free(sv[0]);
                }
                vec![r]
            }
            EK::StrEq(a, b) => {
                let av = self.val(a);
                let av = self.need(av, 2);
                let bv = self.val(b);
                let bv = self.need(bv, 2);
                let r = self.rt(Rt::StrEq, vec![av[0], av[1], bv[0], bv[1]], 1);
                if is_temp(a) {
                    self.free(av[0]);
                }
                if is_temp(b) {
                    self.free(bv[0]);
                }
                r
            }
            EK::Concat(ps) => {
                if ps.iter().all(|p| matches!(p, Piece::Text(_))) {
                    let text: String = ps.iter().map(|p| if let Piece::Text(t) = p { t.as_str() } else { "" }).collect();
                    return self.lit(&text);
                }
                self.build(ps)
            }
            EK::Address(p) => {
                let a = self.place_addr(p);
                vec![self.lea(a)]
            }
            EK::Input { prompt, place, secret } => self.input(prompt, place.as_ref(), *secret),
            EK::Exit(a) => {
                let v = self.val(a);
                let v = self.need(v, 1)[0];
                self.terminate(Term::Exit(v));
                self.dead();
                vec![]
            }
            EK::Spawn(fid, args) => self.spawn(*fid, args, false),
            EK::Thread(fid, args) => self.spawn(*fid, args, true),
            EK::Await(p) => {
                let thread = self.place_ty(p).is_thread();
                let h = self.read_place(p)[0];
                let z = self.konst(0);
                self.write_place(p, &[z]);
                let m = self.stub(e.span, if thread { "there's no thread here to await (it was awaited already)" } else { "there's no task here to await (it was awaited already)" });
                self.trap(Cc::E, h, Opd::I(0), m);
                self.rt(if thread { Rt::ThreadJoin } else { Rt::TaskAwait }, vec![h], words(e.ty))
            }
            EK::AwaitAll(p) => {
                // the variable is left an empty list
                let res = self.place_ty(p).task_result();
                let h = self.read_place(p)[0];
                let z = self.empty_list();
                self.write_place(p, &[z]);
                if res == Ty::Void {
                    self.rt(Rt::ThreadListDrop, vec![h], 0);
                    return vec![];
                }
                self.rt(Rt::ThreadAwaitAll(crate::ir::item_size(res) as u8), vec![h], 1)
            }
            EK::TaskDone(p) => {
                let thread = self.place_ty(p).is_thread();
                let h = self.read_place(p)[0];
                self.rt(if thread { Rt::ThreadDone } else { Rt::TaskIsDone }, vec![h], 1)
            }
            EK::Key(a) => {
                let v = self.val(a);
                let v = self.need(v, 1);
                self.rt(Rt::Key, v, 2)
            }
            EK::Wait(a, ns) => {
                let v = self.val(a);
                let v = self.need(v, 1)[0];
                let r = match ns {
                    WaitIn::Ns => Rt::WaitNs,
                    WaitIn::Ms => Rt::WaitMs,
                    WaitIn::MsDouble => Rt::WaitMsF,
                };
                self.rt(r, vec![v], 0)
            }
            EK::Clock => self.rt(Rt::Clock, vec![], 1),
            EK::ListLit(items) => {
                if items.is_empty() {
                    return vec![self.empty_list()];
                }
                let size = e.ty.elem_size();
                let n = self.konst(items.len() as i64);
                let sz = self.konst(size as i64);
                let l = self.rt(Rt::ListNew, vec![n, sz], 1)[0];
                for (k, it) in items.iter().enumerate() {
                    let vals = self.value_owned(it);
                    let vals = self.need(vals, words(it.ty));
                    self.store_item(Addr { base: Base::Val(l), disp: crate::lists::ITEMS + size * k as i32 }, &vals, it.ty);
                }
                vec![l]
            }
            EK::Index(l, i) if self.cached_item(l, i).is_some() => vec![self.cached_item(l, i).unwrap()],
            EK::Index(l, i) => {
                let inside = self.fits_index(l, i);
                let lv = self.val(l);
                let lv = self.need(lv, 1)[0];
                let iv = self.val(i);
                let iv = self.need(iv, 1)[0];
                let a = if inside { self.item_at(lv, iv, e.ty) } else { self.item_addr(lv, iv, e.ty, e.span) };
                let r = self.load_item(a, e.ty);
                if is_temp(l) {
                    if owns_heap(e.ty) {
                        // moved out: the list mustn't free it
                        self.store(a, Opd::I(0));
                    }
                    self.drop_word(l.ty, lv);
                }
                r
            }
            EK::OptValue(x) => {
                // item 0, or the program stops: there's none
                let lv = self.val(x);
                let lv = self.need(lv, 1)[0];
                let len = self.load(Addr { base: Base::Val(lv), disp: crate::lists::LEN });
                let m = self.stub(e.span, "this has no value: it's none");
                self.trap(Cc::E, len, Opd::I(0), m);
                let zero = self.konst(0);
                let a = self.item_at(lv, zero, e.ty);
                let r = self.load_item(a, e.ty);
                if is_temp(x) {
                    if owns_heap(e.ty) {
                        // moved out: the optional mustn't free it
                        self.store(a, Opd::I(0));
                    }
                    self.drop_word(x.ty, lv);
                }
                r
            }
            EK::OptOr(x, d) => {
                // item 0 (its own), or d: one hidden variable a word
                let n = words(e.ty);
                let lv = self.val(x);
                let lv = self.need(lv, 1)[0];
                let len = self.load(Addr { base: Base::Val(lv), disp: crate::lists::LEN });
                let (has, none, join) = (self.block(), self.block(), self.block());
                let vars: Vec<_> = (0..n).map(|_| self.temp_svar()).collect();
                self.br(Cc::Ne, len, Opd::I(0), has, none);
                self.seal(has);
                self.seal(none);
                self.cur = has;
                let zero = self.konst(0);
                let a = self.item_at(lv, zero, e.ty);
                let mut r = self.load_item(a, e.ty);
                if owns_heap(e.ty) {
                    if is_temp(x) {
                        self.store(a, Opd::I(0));
                    } else {
                        r = self.own_copy(e.ty, r);
                    }
                }
                for k in 0..n {
                    let here = self.cur;
                    self.write(vars[k], here, r[k]);
                }
                self.jmp(join);
                self.cur = none;
                let dv = self.value_owned(d);
                let dv = self.need(dv, n);
                for k in 0..n {
                    let here = self.cur;
                    self.write(vars[k], here, dv[k]);
                }
                self.jmp(join);
                self.seal(join);
                self.cur = join;
                let out: Vec<V> = (0..n).map(|k| self.read(vars[k], join)).collect();
                if is_temp(x) {
                    self.drop_word(x.ty, lv);
                }
                out
            }
            EK::StructNew(id, fields) => {
                let def = crate::ir::struct_def(*id);
                let size = self.konst(def.size as i64);
                let p = self.rt(Rt::Alloc, vec![size], 1)[0];
                for (f, e) in def.fields.iter().zip(fields) {
                    let vals = self.value_owned(e);
                    let vals = self.need(vals, words(f.ty));
                    self.store_item(Addr { base: Base::Val(p), disp: f.off }, &vals, f.ty);
                }
                vec![p]
            }
            EK::Field(b, i) => {
                let Ty::Struct(id) = b.ty else { unreachable!() };
                let f = crate::ir::struct_def(id).fields[*i as usize].clone();
                let bv = self.val(b);
                let bv = self.need(bv, 1)[0];
                let a = Addr { base: Base::Val(bv), disp: f.off };
                let r = self.load_item(a, f.ty);
                if is_temp(b) {
                    if owns_heap(f.ty) {
                        // moved out: the struct mustn't free it
                        self.store(a, Opd::I(0));
                    }
                    self.drop_word(b.ty, bv);
                }
                r
            }
            EK::ListLen(l) => {
                let lv = self.val(l);
                let lv = self.need(lv, 1)[0];
                let n = self.load(Addr { base: Base::Val(lv), disp: crate::lists::LEN });
                if is_temp(l) {
                    self.drop_word(l.ty, lv);
                }
                vec![n]
            }
            EK::File(op, args) => {
                let p = self.val(&args[0]);
                let p = self.need(p, 2);
                let d = match args.get(1) {
                    Some(d) => {
                        let d = self.val(d);
                        self.need(d, 2)
                    }
                    None => vec![],
                };
                let r = match op {
                    FileOp::Read => self.rt(Rt::FileRead, vec![p[0], p[1]], 2),
                    FileOp::Exists => self.rt(Rt::FileExists, vec![p[0], p[1]], 1),
                    FileOp::Delete => self.rt(Rt::FileDelete, vec![p[0], p[1]], 1),
                    _ => {
                        let mode = self.konst(if *op == FileOp::Append { 2 } else { 1 });
                        self.rt(Rt::FileWrite, vec![p[0], p[1], d[0], d[1], mode], 1)
                    }
                };
                if is_temp(&args[0]) {
                    self.free(p[0]);
                }
                if args.len() > 1 && is_temp(&args[1]) {
                    self.free(d[0]);
                }
                match op {
                    FileOp::Read => {
                        self.file_errors(r[1], *op, e.span);
                        r
                    }
                    FileOp::Exists => r,
                    _ => {
                        self.file_errors(r[0], *op, e.span);
                        vec![]
                    }
                }
            }
            EK::Parse(a) => {
                let v = self.val(a);
                let v = self.need(v, 2);
                let to = e.ty;
                let sg = self.konst(to.is_signed() as i64);
                let r = self.rt(if to == Ty::F64 { Rt::ParseDouble } else { Rt::ParseInt }, vec![v[0], v[1], sg], 2);
                if is_temp(a) {
                    self.free(v[0]);
                }
                let m = self.stub(e.span, &crate::codegen::parse_msg(to));
                self.trap(Cc::E, r[1], Opd::I(0), m);
                if to.is_int() && to.bits() < 64 {
                    if to.is_signed() {
                        self.trap(Cc::L, r[0], Opd::I(to.min() as i64), m);
                        self.trap(Cc::G, r[0], Opd::I(to.max() as i64), m);
                    } else {
                        self.trap(Cc::A, r[0], Opd::I(to.max() as i64), m);
                    }
                }
                vec![r[0]]
            }
            EK::ListRemove(s, i) => {
                let lty = self.slot_ty(s);
                let at = self.slot_at(s);
                let iv = self.val(i);
                let iv = self.need(iv, 1)[0];
                let lv = self.at_read(at);
                let a = self.item_addr(lv, iv, lty.elem(), e.span);
                let item = self.load_item(a, lty.elem());
                let size = self.konst(lty.elem_size() as i64);
                self.rt(Rt::ListRemove, vec![lv, size, iv], 0);
                item
            }
            EK::Args => {
                self.wants.rts.push(Rt::ArgsInit);
                let t = self.want_bss("args", 8);
                vec![self.load(Addr { base: Base::Rip(t), disp: 0 })]
            }
            EK::ListPop(s) => {
                let lty = self.slot_ty(s);
                let at = self.slot_at(s);
                let lv = self.at_read(at);
                let len = self.load(Addr { base: Base::Val(lv), disp: crate::lists::LEN });
                let m = self.stub(e.span, "pop() on an empty list");
                self.trap(Cc::E, len, Opd::I(0), m);
                let last = self.bin(Op2::Sub, len, Opd::I(1));
                self.store(Addr { base: Base::Val(lv), disp: crate::lists::LEN }, Opd::V(last));
                let a = self.item_at(lv, last, lty.elem());
                self.load_item(a, lty.elem())
            }
            EK::Method(m, args) => {
                let mut ws = vec![];
                let mut temps = vec![];
                for a in args {
                    let vals = self.val(a);
                    let vals = self.need(vals, words(a.ty));
                    if is_temp(a) {
                        temps.push((vals[0], a.ty));
                    }
                    ws.extend(vals);
                }
                let r = self.rt(m.rt(), ws, words(e.ty));
                for (t, ty) in temps {
                    self.drop_word(ty, t);
                }
                r
            }
        }
    }

    /// Starts a task or a thread; it gets its own copy of every string
    /// argument.
    fn spawn(&mut self, fid: usize, args: &[Arg], thread: bool) -> Vec<V> {
        let mut ws = vec![];
        for a in args {
            let Arg::Val(v) = a else { unreachable!("tasks and threads have no mut parameters") };
            if owns_heap(v.ty) {
                // a task or thread owns copies of its strings, lists and
                // structs (it runs on while the caller changes its own)
                let vals = self.value_owned(v);
                ws.extend(self.need(vals, words(v.ty)));
                continue;
            }
            let vals = self.val(v);
            ws.extend(self.need(vals, words(v.ty)));
        }
        self.call(if thread { Callee::Thread(fid) } else { Callee::Spawn(fid) }, ws, 1)
    }

    fn cast(&mut self, a: &Expr, to: Ty, sp: Span) -> V {
        let v = self.val(a);
        let v = self.need(v, 1)[0];
        let from = a.ty;
        if from == to || from == Ty::Never {
            return v;
        }
        if to == Ty::F64 {
            if from == Ty::U64 {
                return self.rt(Rt::U64ToF64, vec![v], 1)[0];
            }
            return self.un(Op1::I2F, v);
        }
        if from == Ty::F64 {
            // must fit once cut toward zero: x > lo (x >= lo for int.long) and x < hi
            let m = self.stub(sp, &format!("this value doesn't fit in {} ({})", to.name(), range_text(to)));
            let (lo, hi) = crate::codegen::double_range(to);
            let lo = self.konst(lo.to_bits() as i64);
            let hi = self.konst(hi.to_bits() as i64);
            let d = self.v();
            self.emit(Inst::FCmp { d, cc: if to == Ty::I64 { Cc::Ge } else { Cc::G }, a: v, b: lo });
            self.trap(Cc::E, d, Opd::I(0), m);
            let d = self.v();
            self.emit(Inst::FCmp { d, cc: Cc::L, a: v, b: hi });
            self.trap(Cc::E, d, Opd::I(0), m);
            if to == Ty::U64 {
                return self.rt(Rt::F64ToU64, vec![v], 1)[0];
            }
            return self.un(Op1::F2I, v);
        }
        if to.is_int() {
            if from == Ty::Bool || (from.min() >= to.min() && from.max() <= to.max()) {
                return v;
            }
            let m = self.stub(sp, &format!("this value doesn't fit in {} ({})", to.name(), range_text(to)));
            if (from == Ty::U64 && to.is_signed()) || (from.is_signed() && to == Ty::U64) {
                self.trap(Cc::L, v, Opd::I(0), m);
            }
            if to.bits() < 64 {
                let w = self.wrap(v, to);
                self.trap(Cc::Ne, v, Opd::V(w), m);
            }
            return v;
        }
        if to == Ty::Char {
            let m = self.stub(sp, &format!("this value isn't a char (chars go from 0 to {})", 0x10FFFF));
            self.trap(Cc::A, v, Opd::I(0x10FFFF), m);
        }
        v
    }

    fn user_call(&mut self, fid: usize, args: &[Arg]) -> Vec<V> {
        let mut ws = vec![];
        let mut temps = vec![];
        for a in args {
            match a {
                Arg::Val(v) => {
                    // a global the callee may replace goes as a copy
                    let copy = owns_heap(v.ty) && crate::effects::borrowed_global(v).is_some_and(|g| self.g.writes[fid].changes(g));
                    let vals = if copy { self.value_owned(v) } else { self.val(v) };
                    let vals = self.need(vals, words(v.ty));
                    if copy || is_temp(v) {
                        temps.push((vals[0], v.ty));
                    }
                    ws.extend(vals);
                }
                Arg::Ref(p, _) => {
                    let addr = self.place_addr(p);
                    let v = self.lea(addr);
                    ws.push(v);
                }
            }
        }
        let n = words(self.prog.funcs[fid].ret);
        let rets = self.call(Callee::Fn(fid), ws, n);
        for (t, ty) in temps {
            self.drop_word(ty, t);
        }
        rets
    }

    /// Reads into `place` (gives back whether it did), or with no place
    /// gives back the line ("" at the end of input).
    fn input(&mut self, prompt: &[Piece], place: Option<&Place>, secret: bool) -> Vec<V> {
        let ty = place.map(|p| self.place_ty(p)).unwrap_or(Ty::Str);
        let temp = !prompt.iter().all(|p| matches!(p, Piece::Text(_)));
        let pr = if temp {
            self.build(prompt)
        } else {
            let text: String = prompt.iter().map(|p| if let Piece::Text(t) = p { t.as_str() } else { "" }).collect();
            self.lit(&text)
        };
        let kind = match ty {
            Ty::Str => 0,
            Ty::Char => 3,
            Ty::Bool => 4,
            Ty::F64 => 5,
            t if t.is_signed() => 1,
            _ => 2,
        };
        if ty == Ty::F64 {
            // the input routine reads doubles only in programs that need it
            self.wants.rts.push(Rt::ParseDouble);
        }
        let sec = self.konst(secret as i64);
        let k = self.konst(kind);
        let (lo, hi) = if ty.is_int() { (ty.min() as i64, ty.max() as i64) } else { (0, 0) };
        let lo = self.konst(lo);
        let hi = self.konst(hi);
        let r = self.rt(Rt::Input, vec![pr[0], pr[1], sec, k, lo, hi], 3);
        if temp {
            self.free(pr[0]);
        }
        let Some(place) = place else { return vec![r[1], r[2]] };
        let set = self.block();
        let join = self.block();
        self.br(Cc::Ne, r[0], Opd::I(0), set, join);
        self.seal(set);
        self.cur = set;
        if ty == Ty::Str {
            let old = self.read_place(place)[0];
            self.free(old);
            self.write_place(place, &[r[1], r[2]]);
        } else {
            self.write_place(place, &[r[1]]);
        }
        self.jmp(join);
        self.seal(join);
        self.cur = join;
        vec![r[0]]
    }
}

/// The loop counter `c` itself (widened to a bigger whole number is the
/// same number).
fn is_counter(e: &Expr, c: VarKey) -> bool {
    match &e.kind {
        EK::Load(Place::Var(r)) => r.key == c,
        EK::Cast(x) => x.ty.is_int() && e.ty.is_int() && x.ty.bits() <= e.ty.bits() && (x.ty.is_signed() == e.ty.is_signed() || !x.ty.is_signed()) && is_counter(x, c),
        _ => false,
    }
}

fn slot(s: u32) -> Addr {
    Addr { base: Base::Slot(s), disp: 0 }
}

fn loc_addr(l: Loc) -> Addr {
    match l {
        Loc::Bss(o) => Addr { base: Base::Rip(Target::Bss(o)), disp: 0 },
        Loc::Frame(_) => unreachable!("globals live in writable memory"),
    }
}
