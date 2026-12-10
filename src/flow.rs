// After `x.destroy()` the name stops existing, and after `await t` the task
// is used up: this pass reports any use that can happen after either (also
// across ifs, loops and switches).

use std::collections::HashMap;

use crate::diag::{Diag, SourceFile, Span};
use crate::ir::{Arg, Expr, Func, Pat, Piece, Place, Slot, Stmt, Var, VarKey, EK};

#[derive(Clone, Copy, PartialEq, Debug)]
enum D {
    Dead(Span, Gone),
    Maybe(Span, Gone),
}

/// How a variable stopped existing.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Gone {
    Destroyed,
    Awaited,
}

type St = HashMap<VarKey, D>;

fn merge(a: &St, b: &St) -> St {
    let mut out = St::new();
    for (k, &da) in a {
        let v = match (da, b.get(k)) {
            (D::Dead(s, g), Some(D::Dead(..))) => D::Dead(s, g),
            (D::Dead(s, g), _) | (D::Maybe(s, g), _) => D::Maybe(s, g),
        };
        out.insert(*k, v);
    }
    for (k, &db) in b {
        if !a.contains_key(k) {
            let (s, g) = match db {
                D::Dead(s, g) | D::Maybe(s, g) => (s, g),
            };
            out.insert(*k, D::Maybe(s, g));
        }
    }
    out
}

fn merge_opt(states: impl IntoIterator<Item = Option<St>>) -> Option<St> {
    let mut acc: Option<St> = None;
    for s in states.into_iter().flatten() {
        acc = Some(match acc {
            None => s,
            Some(a) => merge(&a, &s),
        });
    }
    acc
}

struct Flow<'a> {
    func: &'a Func,
    globals: &'a [Var],
    srcs: &'a [SourceFile],
    quiet: u32,
    diags: Vec<Diag>,
    loops: Vec<(Vec<St>, Vec<St>)>,
}

pub fn check(func: &Func, globals: &[Var], srcs: &[SourceFile]) -> Vec<Diag> {
    let mut f = Flow { func, globals, srcs, quiet: 0, diags: vec![], loops: vec![] };
    f.block(&func.body, St::new());
    // the same use can be reported from several passes; keep the first of each
    let mut seen = std::collections::HashSet::new();
    f.diags.retain(|d| seen.insert((d.span, d.msg.clone())));
    f.diags
}

impl<'a> Flow<'a> {
    fn name(&self, k: VarKey) -> &str {
        match k {
            VarKey::Local(i) => &self.func.locals[i as usize].name,
            VarKey::Global(g) => &self.globals[g as usize].name,
        }
    }

    fn line(&self, sp: Span) -> usize {
        self.srcs[sp.file as usize].line_col(sp.lo as usize).0
    }

    fn use_var(&mut self, k: VarKey, sp: Span, st: &St) {
        if self.quiet > 0 {
            return;
        }
        if let Some(d) = st.get(&k) {
            let name = self.name(k).to_string();
            let diag = match *d {
                D::Dead(at, Gone::Destroyed) => Diag::new(sp, format!("`{}` was destroyed on line {}", name, self.line(at)))
                    .label("it doesn't exist anymore")
                    .note(format!("make a new one with {} := ...", name)),
                D::Maybe(at, Gone::Destroyed) => Diag::new(sp, format!("`{}` might be destroyed here (line {})", name, self.line(at)))
                    .label("destroyed on some paths")
                    .note(format!("make a new one with {} := ... before using it", name)),
                D::Dead(at, Gone::Awaited) => Diag::new(sp, format!("`{}` was already awaited on line {}", name, self.line(at)))
                    .label("a task gives its result once")
                    .note("keep the result in a variable: x := await t"),
                D::Maybe(at, Gone::Awaited) => Diag::new(sp, format!("`{}` might be awaited already here (line {})", name, self.line(at)))
                    .label("awaited on some paths")
                    .note("keep the result in a variable: x := await t"),
            };
            self.diags.push(diag);
        }
    }

    fn place(&mut self, p: &Place, sp: Span, st: &St) {
        self.use_var(p.var().key, sp, st);
    }

    fn slot(&mut self, s: &Slot, st: &mut St) {
        for i in s.indexes() {
            self.expr(i, st);
        }
        self.place(&s.root, s.span, st);
    }

    fn expr(&mut self, e: &Expr, st: &mut St) {
        match &e.kind {
            EK::Int(_) | EK::Float(_) | EK::Bool(_) | EK::Str(_) | EK::Clock | EK::Args => {}
            EK::Load(p) | EK::Address(p) | EK::TaskDone(p) | EK::AwaitAll(p) => self.place(p, e.span, st),
            EK::Await(p) => {
                self.place(p, e.span, st);
                st.insert(p.var().key, D::Dead(e.span, Gone::Awaited));
            }
            EK::Wait(a, _) | EK::Key(a) => self.expr(a, st),
            EK::Unary(_, a) | EK::Cast(a) | EK::StrLen(a) | EK::OptValue(a) | EK::Exit(a) => self.expr(a, st),
            EK::Binary(_, a, b) | EK::StrEq(a, b) | EK::StrAt(a, b) | EK::StrDecode(a, b) | EK::StrNext(a, b) | EK::OptOr(a, b) | EK::RandRange(a, b) => {
                self.expr(a, st);
                self.expr(b, st);
            }
            EK::Call(_, args) | EK::Spawn(_, args) | EK::Thread(_, args) => {
                for a in args {
                    match a {
                        Arg::Val(v) => self.expr(v, st),
                        Arg::Ref(p, sp) => self.place(p, *sp, st),
                    }
                }
            }
            EK::Concat(pieces) => self.pieces(pieces, st),
            EK::Method(_, args) | EK::ListLit(args) | EK::StructNew(_, args) | EK::File(_, args) => {
                for a in args {
                    self.expr(a, st);
                }
            }
            EK::Index(a, b) => {
                self.expr(a, st);
                self.expr(b, st);
            }
            EK::ListLen(a) | EK::Parse(a) | EK::Field(a, _) => self.expr(a, st),
            EK::ListPop(s) => self.slot(s, st),
            EK::ListRemove(s, i) => {
                self.slot(s, st);
                self.expr(i, st);
            }
            EK::Input { prompt, place, .. } => {
                self.pieces(prompt, st);
                if let Some(p) = place {
                    self.place(p, e.span, st);
                }
            }
        }
    }

    fn pieces(&mut self, ps: &[Piece], st: &mut St) {
        for p in ps {
            if let Piece::Val(v) = p {
                self.expr(v, st);
            }
        }
    }

    fn block(&mut self, ss: &[Stmt], st: St) -> Option<St> {
        let mut cur = st;
        for s in ss {
            cur = self.stmt(s, cur)?;
        }
        Some(cur)
    }

    fn run_loop(&mut self, entry: St, pre: impl Fn(&mut Self, &mut St), body: &[Stmt]) -> Option<St> {
        // find the loop-entry state (fixpoint), quietly
        let mut head = entry.clone();
        self.quiet += 1;
        for _ in 0..8 {
            let mut s = head.clone();
            pre(self, &mut s);
            self.loops.push((vec![], vec![]));
            let end = self.block(body, s);
            let (_, conts) = self.loops.pop().unwrap();
            let back = merge_opt(std::iter::once(end).chain(conts.into_iter().map(Some)));
            let next = match back {
                Some(b) => merge(&entry, &b),
                None => entry.clone(),
            };
            if next == head {
                break;
            }
            head = next;
        }
        self.quiet -= 1;
        // reporting pass
        let mut s = head.clone();
        pre(self, &mut s);
        self.loops.push((vec![], vec![]));
        let _ = self.block(body, s.clone());
        let (breaks, _) = self.loops.pop().unwrap();
        merge_opt(std::iter::once(Some(s)).chain(breaks.into_iter().map(Some)))
    }

    fn stmt(&mut self, s: &Stmt, mut st: St) -> Option<St> {
        match s {
            Stmt::Decl(r, e) | Stmt::Replace(r, e) => {
                self.expr(e, &mut st);
                st.remove(&r.key);
            }
            Stmt::Assign(p, e, sp) => {
                self.expr(e, &mut st);
                self.place(p, *sp, &st);
            }
            Stmt::OpAssign(p, _, e, sp) => {
                self.expr(e, &mut st);
                self.place(p, *sp, &st);
            }
            Stmt::IncDec(p, _, sp) => self.place(p, *sp, &st),
            Stmt::Expr(e) => {
                self.expr(e, &mut st);
                if matches!(e.kind, EK::Exit(_)) {
                    return None;
                }
            }
            Stmt::Print(ps) => self.pieces(ps, &mut st),
            Stmt::Assert(c, ps) => {
                self.expr(c, &mut st);
                self.pieces(ps, &mut st);
            }
            Stmt::ListAdd(s, v) | Stmt::SetField { at: s, value: v, .. } => {
                self.expr(v, &mut st);
                self.slot(s, &mut st);
            }
            Stmt::ListClear(s) => self.slot(s, &mut st),
            Stmt::ListInsert { list, index, value, .. } => {
                self.expr(value, &mut st);
                self.slot(list, &mut st);
                self.expr(index, &mut st);
            }
            Stmt::Destroy(r, _, sp) => {
                if let Some(d) = st.get(&r.key).copied() {
                    if self.quiet == 0 {
                        let name = self.name(r.key).to_string();
                        let (word, at, g) = match d {
                            D::Dead(a, g) => ("is already", a, g),
                            D::Maybe(a, g) => ("might already be", a, g),
                        };
                        let line = self.line(at);
                        let how = if g == Gone::Awaited { "awaited" } else { "destroyed" };
                        self.diags.push(Diag::new(*sp, format!("`{}` {} {} (line {})", name, word, how, line)));
                    }
                }
                st.insert(r.key, D::Dead(*sp, Gone::Destroyed));
            }
            Stmt::If(arms, els) => {
                let mut outs = vec![];
                for (c, b) in arms {
                    self.expr(c, &mut st);
                    outs.push(self.block(b, st.clone()));
                }
                match els {
                    Some(b) => outs.push(self.block(b, st.clone())),
                    None => outs.push(Some(st.clone())),
                }
                return merge_opt(outs);
            }
            Stmt::While(c, body) => {
                let c = c.clone();
                return self.run_loop(st, move |f, s| f.expr(&c, s), body);
            }
            Stmt::For { start, end, body, .. } => {
                self.expr(start, &mut st);
                self.expr(end, &mut st);
                return self.run_loop(st, |_, _| {}, body);
            }
            Stmt::Switch { subject, cases, default } => {
                if let Some(e) = subject {
                    self.expr(e, &mut st);
                }
                for c in cases {
                    for p in &c.pats {
                        if let Pat::Cond(e) = p {
                            self.expr(e, &mut st);
                        }
                    }
                }
                let mut outs = vec![];
                let mut carry: Option<St> = None;
                for c in cases {
                    let start = match carry.take() {
                        Some(prev) => merge(&prev, &st),
                        None => st.clone(),
                    };
                    let end = self.block(&c.body, start);
                    if c.falls {
                        carry = end;
                    } else {
                        outs.push(end);
                    }
                }
                match default {
                    Some(b) => {
                        let start = match carry.take() {
                            Some(prev) => merge(&prev, &st),
                            None => st.clone(),
                        };
                        outs.push(self.block(b, start));
                    }
                    None => outs.push(Some(st.clone())),
                }
                return merge_opt(outs);
            }
            Stmt::Break => {
                if let Some(l) = self.loops.last_mut() {
                    l.0.push(st);
                }
                return None;
            }
            Stmt::Continue => {
                if let Some(l) = self.loops.last_mut() {
                    l.1.push(st);
                }
                return None;
            }
            Stmt::Return(e) => {
                if let Some(e) = e {
                    self.expr(e, &mut st);
                }
                return None;
            }
        }
        Some(st)
    }
}
