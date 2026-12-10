// Which globals each function may change, itself or through the functions
// it calls. A call that passes a global's string, list or struct along
// borrowed copies it first when the callee might replace that global,
// which would free what the parameter points at.

use crate::ir::*;

/// The globals a function may change.
#[derive(Clone)]
pub struct Writes {
    /// any of them: it waits or starts tasks, and other tasks may change
    /// globals meanwhile
    pub all: bool,
    pub globals: Vec<bool>,
}

impl Writes {
    pub fn changes(&self, g: u32) -> bool {
        self.all || self.globals.get(g as usize).copied().unwrap_or(false)
    }
}

pub fn global_writes(prog: &Program) -> Vec<Writes> {
    let n = prog.globals.len();
    let mut scans: Vec<Scan> = prog
        .funcs
        .iter()
        .map(|f| {
            let mut s = Scan { w: Writes { all: false, globals: vec![false; n] }, calls: vec![], spawns: false };
            s.stmts(&f.body);
            s
        })
        .collect();
    // waiting only lets other code run if there are tasks
    if !scans.iter().any(|s| s.spawns) {
        for s in &mut scans {
            s.w.all = false;
        }
    }
    let calls: Vec<Vec<usize>> = scans.iter().map(|s| s.calls.clone()).collect();
    let mut w: Vec<Writes> = scans.into_iter().map(|s| s.w).collect();
    // through the calls, until nothing changes
    loop {
        let mut changed = false;
        for f in 0..w.len() {
            for &c in &calls[f] {
                if c == f {
                    continue;
                }
                let callee = w[c].clone();
                if callee.all && !w[f].all {
                    w[f].all = true;
                    changed = true;
                }
                for (g, &b) in callee.globals.iter().enumerate() {
                    if b && !w[f].globals[g] {
                        w[f].globals[g] = true;
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            return w;
        }
    }
}

/// The global a borrowed string, list or struct comes from, if it does:
/// `g`, `g[i]`, `g.f[i].h`.
pub fn borrowed_global(e: &Expr) -> Option<u32> {
    match &e.kind {
        EK::Load(Place::Var(r)) => match r.key {
            VarKey::Global(g) => Some(g),
            VarKey::Local(_) => None,
        },
        EK::Index(l, _) | EK::Field(l, _) => borrowed_global(l),
        _ => None,
    }
}

struct Scan {
    w: Writes,
    calls: Vec<usize>,
    spawns: bool,
}

impl Scan {
    fn key(&mut self, k: VarKey) {
        if let VarKey::Global(g) = k {
            self.w.globals[g as usize] = true;
        }
    }

    fn place(&mut self, p: &Place) {
        self.key(p.var().key);
    }

    fn slot(&mut self, s: &Slot) {
        self.place(&s.root);
        for i in s.indexes() {
            self.expr(i);
        }
    }

    fn pieces(&mut self, ps: &[Piece]) {
        for p in ps {
            if let Piece::Val(v) = p {
                self.expr(v);
            }
        }
    }

    fn args(&mut self, args: &[Arg]) {
        for a in args {
            match a {
                Arg::Val(v) => self.expr(v),
                Arg::Ref(p, _) => self.place(p),
            }
        }
    }

    fn stmts(&mut self, ss: &[Stmt]) {
        for s in ss {
            self.stmt(s);
        }
    }

    fn stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Decl(r, e) | Stmt::Replace(r, e) => {
                self.key(r.key);
                self.expr(e);
            }
            Stmt::Assign(p, e, _) | Stmt::OpAssign(p, _, e, _) => {
                self.place(p);
                self.expr(e);
            }
            Stmt::IncDec(p, ..) => self.place(p),
            Stmt::Expr(e) => self.expr(e),
            Stmt::If(arms, els) => {
                for (c, b) in arms {
                    self.expr(c);
                    self.stmts(b);
                }
                if let Some(b) = els {
                    self.stmts(b);
                }
            }
            Stmt::While(c, b) => {
                self.expr(c);
                self.stmts(b);
            }
            Stmt::For { var, start, end, body, .. } => {
                self.key(var.key);
                self.expr(start);
                self.expr(end);
                self.stmts(body);
            }
            Stmt::Switch { subject, cases, default } => {
                if let Some(e) = subject {
                    self.expr(e);
                }
                for c in cases {
                    for p in &c.pats {
                        if let Pat::Cond(e) = p {
                            self.expr(e);
                        }
                    }
                    self.stmts(&c.body);
                }
                if let Some(b) = default {
                    self.stmts(b);
                }
            }
            Stmt::Break | Stmt::Continue | Stmt::Return(None) => {}
            Stmt::Return(Some(e)) => self.expr(e),
            Stmt::Destroy(r, ..) => self.key(r.key),
            Stmt::Print(ps) => self.pieces(ps),
            Stmt::Assert(c, ps) => {
                self.expr(c);
                self.pieces(ps);
            }
            Stmt::SetField { at, value, .. } | Stmt::ListAdd(at, value) => {
                self.expr(value);
                self.slot(at);
            }
            Stmt::ListClear(s) => self.slot(s),
            Stmt::ListInsert { list, index, value, .. } => {
                self.expr(index);
                self.expr(value);
                self.slot(list);
            }
        }
    }

    fn expr(&mut self, e: &Expr) {
        match &e.kind {
            EK::Int(_) | EK::Float(_) | EK::Bool(_) | EK::Str(_) | EK::Load(_) | EK::Address(_) | EK::TaskDone(_) | EK::AwaitAll(_) | EK::Clock | EK::Args => {}
            // a thread's fn can't touch globals (threads.rs checks that)
            EK::Call(f, args) | EK::Thread(f, args) => {
                self.calls.push(*f);
                self.args(args);
            }
            EK::Spawn(f, args) => {
                self.calls.push(*f);
                self.spawns = true;
                self.w.all = true;
                self.args(args);
            }
            EK::Await(_) => self.w.all = true,
            EK::Wait(a, _) | EK::Key(a) => {
                self.w.all = true;
                self.expr(a);
            }
            EK::Input { prompt, place, .. } => {
                self.pieces(prompt);
                if let Some(p) = place {
                    self.place(p);
                }
            }
            EK::ListPop(s) => self.slot(s),
            EK::ListRemove(s, i) => {
                self.slot(s);
                self.expr(i);
            }
            EK::Unary(_, a) | EK::Cast(a) | EK::StrLen(a) | EK::OptValue(a) | EK::Exit(a) | EK::ListLen(a) | EK::Field(a, _) | EK::Parse(a) => self.expr(a),
            EK::Binary(_, a, b) | EK::StrEq(a, b) | EK::StrAt(a, b) | EK::StrDecode(a, b) | EK::StrNext(a, b) | EK::OptOr(a, b) | EK::RandRange(a, b) | EK::Index(a, b) => {
                self.expr(a);
                self.expr(b);
            }
            EK::Method(_, xs) | EK::File(_, xs) | EK::ListLit(xs) | EK::StructNew(_, xs) => {
                for x in xs {
                    self.expr(x);
                }
            }
            EK::Concat(ps) => self.pieces(ps),
        }
    }
}

/// Can the length of list variable `key` change while `body` runs? Writing
/// its items or their fields doesn't; replacing or destroying it, adding to
/// it or taking out of it, or handing it to a mut parameter does. A list
/// others can reach (`shared`: a global, a mut parameter) also can in any
/// call or wait.
pub fn resizes(body: &[Stmt], key: VarKey, shared: bool) -> bool {
    let mut r = Resize { key, shared, found: false, moves: false };
    r.stmts(body);
    r.found
}

/// Like `resizes`, and also true if an item can be replaced or moved:
/// `xs[i] = ...`, or sorting, reversing or shuffling xs. Otherwise each
/// item stays where it is (it may change inside), so a loop can keep a
/// struct item's pointer for a round.
pub fn moves_items(body: &[Stmt], key: VarKey, shared: bool) -> bool {
    let mut r = Resize { key, shared, found: false, moves: true };
    r.stmts(body);
    r.found
}

struct Resize {
    key: VarKey,
    shared: bool,
    found: bool,
    /// items replaced or moved count too
    moves: bool,
}

impl Resize {
    fn whole(&mut self, p: &Place) {
        if p.var().key == self.key {
            self.found = true;
        }
    }

    fn slot(&mut self, s: &Slot, resizing: bool) {
        if resizing && s.path.is_empty() && s.root.var().key == self.key {
            self.found = true;
        }
        for i in s.indexes() {
            self.expr(i);
        }
    }

    fn pieces(&mut self, ps: &[Piece]) {
        for p in ps {
            if let Piece::Val(v) = p {
                self.expr(v);
            }
        }
    }

    fn stmts(&mut self, ss: &[Stmt]) {
        for s in ss {
            self.stmt(s);
        }
    }

    fn stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Decl(r, e) | Stmt::Replace(r, e) => {
                if r.key == self.key {
                    self.found = true;
                }
                self.expr(e);
            }
            Stmt::Assign(p, e, _) | Stmt::OpAssign(p, _, e, _) => {
                self.whole(p);
                self.expr(e);
            }
            Stmt::IncDec(p, ..) => self.whole(p),
            Stmt::Expr(e) | Stmt::Return(Some(e)) => self.expr(e),
            Stmt::If(arms, els) => {
                for (c, b) in arms {
                    self.expr(c);
                    self.stmts(b);
                }
                if let Some(b) = els {
                    self.stmts(b);
                }
            }
            Stmt::While(c, b) => {
                self.expr(c);
                self.stmts(b);
            }
            Stmt::For { start, end, body, .. } => {
                self.expr(start);
                self.expr(end);
                self.stmts(body);
            }
            Stmt::Switch { subject, cases, default } => {
                if let Some(e) = subject {
                    self.expr(e);
                }
                for c in cases {
                    for p in &c.pats {
                        if let Pat::Cond(e) = p {
                            self.expr(e);
                        }
                    }
                    self.stmts(&c.body);
                }
                if let Some(b) = default {
                    self.stmts(b);
                }
            }
            Stmt::Break | Stmt::Continue | Stmt::Return(None) => {}
            Stmt::Destroy(r, ..) => {
                if r.key == self.key {
                    self.found = true;
                }
            }
            Stmt::Print(ps) => self.pieces(ps),
            Stmt::Assert(c, ps) => {
                self.expr(c);
                self.pieces(ps);
            }
            Stmt::SetField { at, value, .. } => {
                self.expr(value);
                if self.moves && at.path.len() == 1 && at.root.var().key == self.key {
                    self.found = true;
                }
                self.slot(at, false);
            }
            Stmt::ListAdd(at, value) => {
                self.expr(value);
                self.slot(at, true);
            }
            Stmt::ListClear(s) => self.slot(s, true),
            Stmt::ListInsert { list, index, value, .. } => {
                self.expr(index);
                self.expr(value);
                self.slot(list, true);
            }
        }
    }

    fn expr(&mut self, e: &Expr) {
        match &e.kind {
            EK::Int(_) | EK::Float(_) | EK::Bool(_) | EK::Str(_) | EK::Load(_) | EK::Address(_) | EK::TaskDone(_) | EK::AwaitAll(_) | EK::Clock | EK::Args => {}
            EK::Call(_, args) | EK::Spawn(_, args) | EK::Thread(_, args) => {
                if self.shared {
                    self.found = true;
                }
                for a in args {
                    match a {
                        Arg::Val(v) => self.expr(v),
                        Arg::Ref(p, _) => self.whole(p),
                    }
                }
            }
            EK::Await(_) => {
                if self.shared {
                    self.found = true;
                }
            }
            EK::Wait(a, _) | EK::Key(a) => {
                if self.shared {
                    self.found = true;
                }
                self.expr(a);
            }
            EK::Input { prompt, place, .. } => {
                self.pieces(prompt);
                if let Some(p) = place {
                    self.whole(p);
                }
            }
            EK::ListPop(s) => self.slot(s, true),
            EK::ListRemove(s, i) => {
                self.slot(s, true);
                self.expr(i);
            }
            EK::Unary(_, a) | EK::Cast(a) | EK::StrLen(a) | EK::OptValue(a) | EK::Exit(a) | EK::ListLen(a) | EK::Field(a, _) | EK::Parse(a) => self.expr(a),
            EK::Binary(_, a, b) | EK::StrEq(a, b) | EK::StrAt(a, b) | EK::StrDecode(a, b) | EK::StrNext(a, b) | EK::OptOr(a, b) | EK::RandRange(a, b) | EK::Index(a, b) => {
                self.expr(a);
                self.expr(b);
            }
            EK::Method(m, xs) => {
                let reorders = matches!(m, Meth::Sort(..) | Meth::SortS | Meth::SortF | Meth::SortBy(..) | Meth::Reverse(_) | Meth::Shuffle(_));
                if self.moves && reorders && xs.first().is_some_and(|l| mentions(l, self.key)) {
                    self.found = true;
                }
                for x in xs {
                    self.expr(x);
                }
            }
            EK::File(_, xs) | EK::ListLit(xs) | EK::StructNew(_, xs) => {
                for x in xs {
                    self.expr(x);
                }
            }
            EK::Concat(ps) => self.pieces(ps),
        }
    }
}

/// Does `e` read or write variable `key` anywhere inside?
pub fn mentions(e: &Expr, key: VarKey) -> bool {
    let place = |p: &Place| p.var().key == key;
    let slot = |s: &Slot| place(&s.root) || s.indexes().any(|i| mentions(i, key));
    let pieces = |ps: &[Piece]| ps.iter().any(|p| matches!(p, Piece::Val(v) if mentions(v, key)));
    match &e.kind {
        EK::Int(_) | EK::Float(_) | EK::Bool(_) | EK::Str(_) | EK::Clock | EK::Args => false,
        EK::Load(p) | EK::Address(p) | EK::TaskDone(p) => place(p),
        EK::Call(_, args) | EK::Spawn(_, args) | EK::Thread(_, args) => args.iter().any(|a| match a {
            Arg::Val(v) => mentions(v, key),
            Arg::Ref(p, _) => place(p),
        }),
        EK::Await(p) | EK::AwaitAll(p) => place(p),
        EK::Wait(a, _) | EK::Key(a) => mentions(a, key),
        EK::Input { prompt, place: p, .. } => pieces(prompt) || p.as_ref().is_some_and(place),
        EK::ListPop(s) => slot(s),
        EK::ListRemove(s, i) => slot(s) || mentions(i, key),
        EK::Unary(_, a) | EK::Cast(a) | EK::StrLen(a) | EK::OptValue(a) | EK::Exit(a) | EK::ListLen(a) | EK::Field(a, _) | EK::Parse(a) => mentions(a, key),
        EK::Binary(_, a, b) | EK::StrEq(a, b) | EK::StrAt(a, b) | EK::StrDecode(a, b) | EK::StrNext(a, b) | EK::OptOr(a, b) | EK::RandRange(a, b) | EK::Index(a, b) => mentions(a, key) || mentions(b, key),
        EK::Method(_, xs) | EK::File(_, xs) | EK::ListLit(xs) | EK::StructNew(_, xs) => xs.iter().any(|x| mentions(x, key)),
        EK::Concat(ps) => pieces(ps),
    }
}
