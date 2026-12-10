// Leaves out what a program can't reach because of which enum values it
// can make: a `case` whose values the program never makes can't run, so
// neither can what only it calls. A library can then pick its parts with a
// switch (gui draws each kind of part that way) and a program gets only the
// parts it makes.
//
// The values a program makes are worked out from what main can reach,
// skipping such cases; what they make may wake other cases up, so it goes
// round until nothing changes. An enum value counts as made wherever it's
// written, except as a case's value or in a comparison.

use std::collections::HashSet;

use crate::ir::*;

/// Removes the cases that can't run (see above) from every function.
pub fn enum_cases(prog: &mut Program) {
    let mut made: HashSet<(u16, i128)> = HashSet::new();
    // enums whose values also come from numbers (any of them can appear)
    let mut any: HashSet<u16> = HashSet::new();
    loop {
        let mut scan = Scan { made: &made, any: &any, calls: vec![], new_made: HashSet::new(), new_any: HashSet::new() };
        let mut seen = vec![false; prog.funcs.len()];
        let mut stack = vec![prog.main];
        while let Some(f) = stack.pop() {
            if std::mem::replace(&mut seen[f], true) {
                continue;
            }
            scan.stmts(&prog.funcs[f].body);
            stack.append(&mut scan.calls);
        }
        let (new_made, new_any) = (scan.new_made, scan.new_any);
        if new_made.is_subset(&made) && new_any.is_subset(&any) {
            break;
        }
        made.extend(new_made);
        any.extend(new_any);
    }
    for f in &mut prog.funcs {
        prune(&mut f.body, &made, &any);
    }
}

/// Can this case run, given what the program makes?
fn live(c: &Case, enum_id: Option<u16>, made: &HashSet<(u16, i128)>, any: &HashSet<u16>) -> bool {
    let Some(id) = enum_id else { return true };
    if any.contains(&id) || c.pats.is_empty() {
        return true;
    }
    c.pats.iter().any(|p| match p {
        Pat::Int(v) => made.contains(&(id, *v)),
        _ => true,
    })
}

fn subject_enum(subject: &Option<Expr>) -> Option<u16> {
    match subject.as_ref().map(|e| e.ty) {
        Some(Ty::Enum(id)) => Some(id),
        _ => None,
    }
}

/// The cases kept: the ones that can run, and the ones a kept case falls
/// into.
fn kept(cases: &[Case], id: Option<u16>, made: &HashSet<(u16, i128)>, any: &HashSet<u16>) -> Vec<bool> {
    let mut keep = vec![false; cases.len()];
    for i in 0..cases.len() {
        keep[i] = live(&cases[i], id, made, any) || (i > 0 && keep[i - 1] && cases[i - 1].falls);
    }
    keep
}

struct Scan<'s> {
    made: &'s HashSet<(u16, i128)>,
    any: &'s HashSet<u16>,
    calls: Vec<usize>,
    new_made: HashSet<(u16, i128)>,
    new_any: HashSet<u16>,
}

impl Scan<'_> {
    fn stmts(&mut self, ss: &[Stmt]) {
        for s in ss {
            self.stmt(s);
        }
    }

    fn stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Decl(_, e) | Stmt::Replace(_, e) | Stmt::Assign(_, e, _) | Stmt::OpAssign(_, _, e, _) | Stmt::Expr(e) | Stmt::Return(Some(e)) => self.expr(e),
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
                let id = subject_enum(subject);
                let keep = kept(cases, id, self.made, self.any);
                for (c, k) in cases.iter().zip(keep) {
                    if !k {
                        continue;
                    }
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
            Stmt::Print(ps) => self.pieces(ps),
            Stmt::Assert(c, ps) => {
                self.expr(c);
                self.pieces(ps);
            }
            Stmt::ListAdd(sl, v) | Stmt::SetField { at: sl, value: v, .. } => {
                self.slot(sl);
                self.expr(v);
            }
            Stmt::ListClear(sl) => self.slot(sl),
            Stmt::ListInsert { list, index, value, .. } => {
                self.slot(list);
                self.expr(index);
                self.expr(value);
            }
            Stmt::IncDec(..) | Stmt::Destroy(..) | Stmt::Break | Stmt::Continue | Stmt::Return(None) => {}
        }
    }

    fn slot(&mut self, sl: &Slot) {
        for i in sl.indexes() {
            self.expr(i);
        }
    }

    fn pieces(&mut self, ps: &[Piece]) {
        for p in ps {
            if let Piece::Val(e) = p {
                self.expr(e);
            }
        }
    }

    fn args(&mut self, args: &[Arg]) {
        for a in args {
            if let Arg::Val(v) = a {
                self.expr(v);
            }
        }
    }

    /// A comparison's enum values aren't made by it.
    fn operand(&mut self, e: &Expr) {
        if !(matches!(e.kind, EK::Int(_)) && e.ty.is_enum()) {
            self.expr(e);
        }
    }

    fn expr(&mut self, e: &Expr) {
        match &e.kind {
            EK::Int(v) => {
                if let Ty::Enum(id) = e.ty {
                    self.new_made.insert((id, *v));
                }
            }
            EK::Float(_) | EK::Bool(_) | EK::Str(_) | EK::Load(_) | EK::Address(_) | EK::Await(_) | EK::AwaitAll(_) | EK::TaskDone(_) | EK::Clock | EK::Args => {}
            EK::Call(f, args) | EK::Spawn(f, args) | EK::Thread(f, args) => {
                self.calls.push(*f);
                self.args(args);
            }
            EK::Cast(a) | EK::Parse(a) => {
                // an enum from a number could be any of its values
                if let Ty::Enum(id) = e.ty {
                    self.new_any.insert(id);
                }
                self.expr(a);
            }
            EK::Binary(op, a, b) if matches!(op, crate::ast::BinOp::Eq | crate::ast::BinOp::Ne) => {
                self.operand(a);
                self.operand(b);
            }
            EK::Unary(_, a) | EK::StrLen(a) | EK::OptValue(a) | EK::Exit(a) | EK::Wait(a, _) | EK::Key(a) | EK::ListLen(a) | EK::Field(a, _) => self.expr(a),
            EK::Binary(_, a, b) | EK::StrEq(a, b) | EK::StrAt(a, b) | EK::StrDecode(a, b) | EK::StrNext(a, b) | EK::OptOr(a, b) | EK::RandRange(a, b) | EK::Index(a, b) => {
                self.expr(a);
                self.expr(b);
            }
            EK::Method(_, args) | EK::ListLit(args) | EK::StructNew(_, args) | EK::File(_, args) => {
                for a in args {
                    self.expr(a);
                }
            }
            EK::Concat(ps) => self.pieces(ps),
            EK::Input { prompt, .. } => self.pieces(prompt),
            EK::ListPop(sl) => self.slot(sl),
            EK::ListRemove(sl, a) => {
                self.slot(sl);
                self.expr(a);
            }
        }
    }
}

fn prune(ss: &mut [Stmt], made: &HashSet<(u16, i128)>, any: &HashSet<u16>) {
    for s in ss {
        match s {
            Stmt::If(arms, els) => {
                for (_, b) in arms.iter_mut() {
                    prune(b, made, any);
                }
                if let Some(b) = els {
                    prune(b, made, any);
                }
            }
            Stmt::While(_, b) | Stmt::For { body: b, .. } => prune(b, made, any),
            Stmt::Switch { subject, cases, default } => {
                let id = subject_enum(subject);
                let keep = kept(cases, id, made, any);
                let mut k = keep.into_iter();
                cases.retain(|_| k.next().unwrap());
                for c in cases.iter_mut() {
                    prune(&mut c.body, made, any);
                }
                if let Some(b) = default {
                    prune(b, made, any);
                }
            }
            _ => {}
        }
    }
}
