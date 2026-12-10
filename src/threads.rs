// Threads: `t := thread work(a, b)` runs work on another core at once;
// `await t` waits for it to end and gives back what it returned.
//
// A thread gets copies of its arguments and its function can't touch the
// program's globals (the checker sees to that), so threads share nothing
// that changes: no locks needed, no data races. Each thread has a block of
// its own for the allocator's free lists and arena and for random()'s
// state, so threads don't wait on each other to allocate:
//
//   0 a pointer to the block itself   8 arena: next free byte
//   16 arena: its end                 24 random(): state, 32 seeded
//   40 spare memory: threads it awaited, with what they had left
//   48 the free lists, 64 of them (one per size class)
//   560 each free list's last block (valid while the list isn't empty), so
//   a whole list moves to another thread in a few instructions
//   1072 per free list: 1 if this thread took a block from it since it last
//   started a thread
//   1584 Windows: its timer for wait (0 until it first waits)
//
// A thread's memory outlives it: whoever awaits it keeps what it freed and
// its arena as spare memory, hands that to the next thread it starts, and
// uses it itself before asking the OS for more. A thread that starts
// another also hands over the free lists it hasn't taken from since it last
// started one: blocks it only frees (results of earlier threads it threw
// away) go back into circulation, and the ones it reuses (say, for copies
// of the next threads' arguments) stay. So a loop that starts and awaits
// threads runs in the same memory over and over.
//
// Linux points fs at the block (arch_prctl for the main thread, clone's
// CLONE_SETTLS for the others), so fs:[0] finds it; Windows keeps it in a
// TLS slot, read straight from the thread's own system block.
//
// Programs without threads keep all this in plain memory, as before.

use crate::codegen::{Gen, Os, Rt};
use crate::diag::{Diag, Span};
use crate::ir::*;
use crate::x86::*;

pub const SELF: i32 = 0;
pub const CUR: i32 = 8;
pub const END: i32 = 16;
pub const RAND: i32 = 24;
const SPARE: i32 = 40;
pub const HEADS: i32 = 48;
pub const TAILS: i32 = HEADS + 64 * 8;
pub const USED: i32 = TAILS + 64 * 8;
/// Windows: the thread's waitable timer for wait (made when first needed,
/// kept with the block)
pub const TIMER: i32 = USED + 64 * 8;
/// Windows: where the arena's reserved pages end (END is where the ones
/// committed so far do)
pub const LIMIT: i32 = TIMER + 8;
pub const SIZE: i32 = LIMIT + 8;

// A thread (its handle) is a heap block:
//   0 the function (once it has ended: the next spare)
//   8 stack argument words
//   16 what frees its arguments and an unread result (Rt::ThreadFree of
//      its function, or 0)
//   24 (unused)        32 Linux: the thread id (0 once it has ended);
//                         Windows: the thread's handle
//   40 its stack (Linux; kept for the next thread)   48, 56 what it gave back
//   64 its own block (above), then the six register arguments, then the
//   stack arguments
const T_FN: i32 = 0;
const T_N: i32 = 8;
const T_FREE: i32 = 16;
const T_ID: i32 = 32;
const T_STACK: i32 = 40;
const T_R0: i32 = 48;
const T_R1: i32 = 56;
const T_BLOCK: i32 = 64;
const T_ARGS: i32 = T_BLOCK + SIZE;
const T_STK: i32 = T_ARGS + 48;

/// Each thread's stack: address space, used only as far as it's touched
/// (like the program's own 8 MB), with a no-access gap below it.
const STACK: i32 = 8 << 20;
const GUARD: i32 = 64 << 10;

/// Whether the program starts any thread.
pub fn used(prog: &Program) -> bool {
    prog.funcs.iter().any(|f| {
        let mut s = Scan::new();
        s.stmts(&f.body, f.span);
        !s.threads.is_empty()
    })
}

/// The routine that lets go of a handle of type `ty`: a task keeps running
/// on its own, a thread is waited for.
pub fn drop_rt(ty: Ty) -> Rt {
    if ty.is_threads() {
        Rt::ThreadListDrop
    } else if ty.is_thread() {
        Rt::ThreadDrop
    } else {
        Rt::TaskDetach
    }
}

/// Something a thread's function can't do (yet).
#[derive(Clone, Copy)]
enum Bad {
    Global(u32),
    Input,
    Key,
    Task,
    Args,
    Command,
}

impl Bad {
    fn what(self, prog: &Program) -> String {
        match self {
            Bad::Global(g) => format!("uses `{}`, a variable of the whole program", prog.globals[g as usize].name),
            Bad::Input => "reads input".into(),
            Bad::Key => "reads keys".into(),
            Bad::Task => "starts a task".into(),
            Bad::Args => "uses args".into(),
            Bad::Command => "runs a command".into(),
        }
    }
    fn hint(self) -> &'static str {
        match self {
            Bad::Global(_) => "a thread only gets what it's given: pass the value in, and give results back with return",
            Bad::Input | Bad::Key => "read it before starting the thread, and pass it in",
            Bad::Args => "pass in what it needs from args",
            Bad::Task | Bad::Command => "not in threads yet",
        }
    }
}

/// What one function does: the first thing a thread can't do, the
/// functions it calls and the threads it starts.
struct Scan {
    bad: Option<(Bad, Span)>,
    calls: Vec<(usize, Span)>,
    threads: Vec<(usize, Span)>,
}

impl Scan {
    fn new() -> Scan {
        Scan { bad: None, calls: vec![], threads: vec![] }
    }

    fn found(&mut self, b: Bad, sp: Span) {
        if self.bad.is_none() {
            self.bad = Some((b, sp));
        }
    }

    fn place(&mut self, p: &Place, sp: Span) {
        if let VarKey::Global(g) = p.var().key {
            self.found(Bad::Global(g), sp);
        }
    }

    fn slot(&mut self, s: &Slot) {
        self.place(&s.root, s.span);
        for i in s.indexes() {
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
            match a {
                Arg::Val(v) => self.expr(v),
                Arg::Ref(p, sp) => self.place(p, *sp),
            }
        }
    }

    fn expr(&mut self, e: &Expr) {
        let sp = e.span;
        match &e.kind {
            EK::Int(_) | EK::Float(_) | EK::Bool(_) | EK::Str(_) | EK::Clock => {}
            EK::Load(p) | EK::Address(p) | EK::Await(p) | EK::AwaitAll(p) | EK::TaskDone(p) => self.place(p, sp),
            EK::Unary(_, a) | EK::Cast(a) | EK::StrLen(a) | EK::OptValue(a) | EK::Exit(a) | EK::ListLen(a) | EK::Parse(a) | EK::Field(a, _) => self.expr(a),
            EK::Binary(_, a, b) | EK::StrEq(a, b) | EK::StrAt(a, b) | EK::StrDecode(a, b) | EK::StrNext(a, b) | EK::OptOr(a, b) | EK::RandRange(a, b) | EK::Index(a, b) => {
                self.expr(a);
                self.expr(b);
            }
            EK::Call(f, args) => {
                self.calls.push((*f, sp));
                self.args(args);
            }
            EK::Thread(f, args) => {
                self.threads.push((*f, sp));
                self.calls.push((*f, sp));
                self.args(args);
            }
            EK::Spawn(_, args) => {
                self.found(Bad::Task, sp);
                self.args(args);
            }
            EK::Method(m, args) => {
                if matches!(m, Meth::TermRun | Meth::TermCapture | Meth::TermCode) {
                    self.found(Bad::Command, sp);
                }
                for a in args {
                    self.expr(a);
                }
            }
            EK::ListLit(args) | EK::StructNew(_, args) => {
                for a in args {
                    self.expr(a);
                }
            }
            EK::File(_, args) => {
                for a in args {
                    self.expr(a);
                }
            }
            EK::Concat(ps) => self.pieces(ps),
            EK::Input { prompt, place, .. } => {
                self.found(Bad::Input, sp);
                self.pieces(prompt);
                if let Some(p) = place {
                    self.place(p, sp);
                }
            }
            EK::Key(a) => {
                self.found(Bad::Key, sp);
                self.expr(a);
            }
            EK::Wait(a, _) => self.expr(a),
            EK::Args => self.found(Bad::Args, sp),
            EK::ListPop(s) => self.slot(s),
            EK::ListRemove(s, i) => {
                self.slot(s);
                self.expr(i);
            }
        }
    }

    /// `sp`: where a statement without a span of its own is (its function).
    fn stmts(&mut self, ss: &[Stmt], sp: Span) {
        for s in ss {
            match s {
                Stmt::Decl(r, e) | Stmt::Replace(r, e) => {
                    self.place(&Place::Var(*r), e.span);
                    self.expr(e);
                }
                Stmt::Assign(p, e, at) | Stmt::OpAssign(p, _, e, at) => {
                    self.place(p, *at);
                    self.expr(e);
                }
                Stmt::IncDec(p, _, at) => self.place(p, *at),
                Stmt::Expr(e) | Stmt::Return(Some(e)) => self.expr(e),
                Stmt::If(arms, els) => {
                    for (c, b) in arms {
                        self.expr(c);
                        self.stmts(b, sp);
                    }
                    if let Some(b) = els {
                        self.stmts(b, sp);
                    }
                }
                Stmt::While(c, b) => {
                    self.expr(c);
                    self.stmts(b, sp);
                }
                Stmt::For { var, start, end, body, .. } => {
                    self.place(&Place::Var(*var), start.span);
                    self.expr(start);
                    self.expr(end);
                    self.stmts(body, sp);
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
                        self.stmts(&c.body, sp);
                    }
                    if let Some(b) = default {
                        self.stmts(b, sp);
                    }
                }
                Stmt::Destroy(r, _, at) => self.place(&Place::Var(*r), *at),
                Stmt::Print(ps) => self.pieces(ps),
                Stmt::Assert(c, ps) => {
                    self.expr(c);
                    self.pieces(ps);
                }
                Stmt::ListAdd(s, v) | Stmt::SetField { at: s, value: v, .. } => {
                    self.slot(s);
                    self.expr(v);
                }
                Stmt::ListClear(s) => self.slot(s),
                Stmt::ListInsert { list, index, value, .. } => {
                    self.slot(list);
                    self.expr(index);
                    self.expr(value);
                }
                Stmt::Break | Stmt::Continue | Stmt::Return(None) => {}
            }
        }
    }
}

/// Every function a thread runs has to keep to itself: no variables of the
/// whole program, no input, files or tasks, in it or in anything it calls.
/// `at` turns a span into "file:line:col".
pub fn check(prog: &Program, at: impl Fn(Span) -> String) -> Vec<Diag> {
    let scans: Vec<Scan> = prog
        .funcs
        .iter()
        .map(|f| {
            let mut s = Scan::new();
            s.stmts(&f.body, f.span);
            s
        })
        .collect();
    let mut diags = vec![];
    let mut seen = vec![false; prog.funcs.len()];
    for s in &scans {
        for &(start, sp) in &s.threads {
            if std::mem::replace(&mut seen[start], true) {
                continue;
            }
            // the nearest function on the way that does something it can't
            let mut from: Vec<Option<usize>> = vec![None; prog.funcs.len()];
            let mut queue = std::collections::VecDeque::from([start]);
            let mut reached = vec![false; prog.funcs.len()];
            reached[start] = true;
            let mut culprit = None;
            while let Some(f) = queue.pop_front() {
                if scans[f].bad.is_some() {
                    culprit = Some(f);
                    break;
                }
                for &(c, _) in &scans[f].calls {
                    if !reached[c] {
                        reached[c] = true;
                        from[c] = Some(f);
                        queue.push_back(c);
                    }
                }
            }
            let Some(mut f) = culprit else { continue };
            let (bad, bsp) = scans[f].bad.unwrap();
            let mut path = vec![f];
            while let Some(p) = from[f] {
                path.push(p);
                f = p;
            }
            path.reverse();
            let name = |f: usize| format!("`{}`", prog.funcs[f].name);
            let what = if path.len() == 1 {
                format!("it {}", bad.what(prog))
            } else {
                let chain: Vec<String> = path[1..].iter().map(|&f| name(f)).collect();
                format!("it calls {}, which {}", chain.join(", which calls "), bad.what(prog))
            };
            diags.push(
                Diag::new(sp, format!("{} can't run on a thread: {}", name(start), what))
                    .note(format!("there: {}", at(bsp)))
                    .note(bad.hint()),
            );
        }
    }
    diags
}

impl<'a> Gen<'a> {
    /// r = the running thread's block (only for programs with threads).
    pub(crate) fn thread_block(&mut self, r: R) {
        match self.os {
            Os::Linux => self.a.load_fs0(r),
            Os::Windows => {
                let idx = self.bss("tls_index", 8);
                self.a.load32(r, idx);
                self.a.load_gs_slot(r, r);
            }
        }
    }

    /// Program start: the program's own thread gets its block.
    pub(crate) fn thread_main(&mut self) {
        let main = self.bss("main_block", SIZE as u32);
        self.a.lea(Rax, main);
        self.a.store(main, Rax);
        match self.os {
            Os::Linux => {
                // arch_prctl(ARCH_SET_FS, block)
                self.a.mov(Rsi, Rax);
                self.a.movi(Rdi, 0x1002);
                self.sys(158);
            }
            Os::Windows => {
                // a TLS slot; one of the first 64, which the thread's own
                // system block holds (a fresh program gets one of those)
                let idx = self.bss("tls_index", 8);
                self.win_call("TlsAlloc", &[]);
                self.a.store(idx, Rax);
                self.a.alui32(Alu::Cmp, Rax, 64);
                let ok = self.a.label();
                self.a.jcc(Cc::B, ok);
                self.panic_here("can't set up threads (no TLS slot)");
                self.a.bind(ok);
                self.a.mov(Rcx, Rax);
                let main = self.bss("main_block", SIZE as u32);
                self.a.lea(Rdx, main);
                self.win_call("TlsSetValue", &[]);
            }
        }
    }

    pub(crate) fn emit_thread_rt(&mut self, r: Rt) {
        match r {
            Rt::ThreadStart => self.rt_thread_start(),
            Rt::ThreadEntry => {
                // Windows: where a new system thread starts, rcx = its first
                // thread. It stays: after each one it parks (see pool_park)
                // and runs the next one it's given, on the same stack.
                // r15 = its place on the pool: [0] the next parked one, [8]
                // its wake-up event, [16] the thread it's given
                let (job, exit) = (self.a.label(), self.a.label());
                self.a.mov(Rbx, Rcx);
                if !self.overflow.is_empty() {
                    self.stack_guarantee();
                }
                self.a.alui(Alu::Sub, Rsp, 40);
                self.a.mov(R15, Rsp);
                self.a.movi(Rcx, 0);
                self.a.movi(Rdx, 0);
                self.a.movi(R8, 0);
                self.a.movi(R9, 0);
                self.win_call("CreateEventW", &[]);
                self.a.store(m(R15, 8), Rax);
                self.a.bind(job);
                self.a.mov(Rsp, R15);
                let idx = self.bss("tls_index", 8);
                self.a.load32(Rcx, idx);
                self.a.lea(Rdx, m(Rbx, T_BLOCK));
                self.win_call("TlsSetValue", &[]);
                // a program that waits: the timer for wait now (its first
                // use can take milliseconds), unless the block has one
                if self.rt_labels.keys().any(|r| matches!(r, Rt::WaitMs | Rt::WaitMsF | Rt::WaitNs)) {
                    let have = self.a.label();
                    self.a.alui_m(Alu::Cmp, m(Rbx, T_BLOCK + TIMER), 0);
                    self.a.jcc(Cc::Ne, have);
                    self.new_timer();
                    self.a.store(m(Rbx, T_BLOCK + TIMER), Rax);
                    self.a.bind(have);
                }
                self.thread_run();
                // finished: whoever awaits it goes on (it's not this one's
                // to touch after this)
                self.a.load(Rcx, m(Rbx, T_ID));
                self.win_call("SetEvent", &[]);
                // parked on the pool until it's given the next one
                self.a.load(Rax, m(R15, 8));
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::E, exit);
                let top = self.bss("pool_top", 8);
                self.pool_lock();
                self.a.load(Rax, top);
                self.a.store(m(R15, 0), Rax);
                self.a.store(top, R15);
                self.pool_unlock();
                self.a.load(Rcx, m(R15, 8));
                self.a.movi(Rdx, -1);
                self.win_call("WaitForSingleObject", &[]);
                self.a.load(Rbx, m(R15, 16));
                self.a.jmp(job);
                self.a.bind(exit);
                self.a.movi(Rcx, 0);
                self.win_call("ExitThread", &[]);
            }
            Rt::ThreadJoin => self.rt_thread_join(),
            Rt::ThreadAdopt => self.rt_thread_adopt(),
            Rt::ThreadDone => {
                // rdi = thread or 0 (already awaited) -> rax = finished?
                let done = self.a.label();
                self.a.movi(Rax, 1);
                self.a.test(Rdi, Rdi);
                self.a.jcc(Cc::E, done);
                match self.os {
                    Os::Linux => self.a.load32(Rcx, m(Rdi, T_ID)),
                    Os::Windows => {
                        self.a.load(Rcx, m(Rdi, T_ID));
                        self.a.movi(Rdx, 0);
                        self.win_call("WaitForSingleObject", &[]);
                        self.a.mov(Rcx, Rax);
                    }
                }
                self.a.movi(Rax, 0);
                self.a.test32(Rcx, Rcx);
                self.a.setcc(Cc::E, Rax);
                self.a.bind(done);
                self.a.ret();
            }
            Rt::ThreadDrop => {
                // rdi = thread or 0: waits for it to end, and frees what it
                // gave back
                let none = self.a.label();
                let kept = self.a.label();
                self.a.test(Rdi, Rdi);
                self.a.jcc(Cc::E, none);
                self.a.push(Rbx);
                self.a.load(Rbx, m(Rdi, T_FREE));
                self.call_rt(Rt::ThreadJoin);
                self.a.test(Rbx, Rbx);
                self.a.jcc(Cc::E, kept);
                self.a.mov(Rdi, Rax);
                self.a.movi(Rsi, 1);
                self.a.call_r(Rbx);
                self.a.bind(kept);
                self.a.pop(Rbx);
                self.a.bind(none);
                self.a.ret();
            }
            Rt::ThreadListDrop => {
                // rdi = a list of threads: waits for each, drops what it
                // gave back, frees the list
                self.a.push(Rbx);
                self.a.push(R12);
                self.a.push(R13);
                self.a.mov(Rbx, Rdi);
                self.a.load(R12, m(Rbx, crate::lists::LEN));
                self.a.movi(R13, 0);
                let top = self.a.here();
                let done = self.a.label();
                self.a.alu(Alu::Cmp, R13, R12);
                self.a.jcc(Cc::Ae, done);
                self.a.load(Rdi, mi(Rbx, R13, 8, crate::lists::ITEMS));
                self.call_rt(Rt::ThreadDrop);
                self.a.inc(R13);
                self.a.jmp(top);
                self.a.bind(done);
                self.a.mov(Rdi, Rbx);
                self.call_rt(Rt::Free);
                for r in [R13, R12, Rbx] {
                    self.a.pop(r);
                }
                self.a.ret();
            }
            Rt::ThreadAwaitAll(size) => {
                // rdi = a list of threads -> rax = a list of what each gave
                // back, in order (items `size` bytes); frees the threads' list
                for r in [Rbx, R12, R13, R14] {
                    self.a.push(r);
                }
                self.a.mov(Rbx, Rdi);
                self.a.load(R12, m(Rbx, crate::lists::LEN));
                self.a.mov(Rdi, R12);
                self.a.movi(Rsi, size as i64);
                self.call_rt(Rt::ListNew);
                self.a.mov(R14, Rax);
                self.a.movi(R13, 0);
                let top = self.a.here();
                let done = self.a.label();
                self.a.alu(Alu::Cmp, R13, R12);
                self.a.jcc(Cc::Ae, done);
                self.a.load(Rdi, mi(Rbx, R13, 8, crate::lists::ITEMS));
                self.call_rt(Rt::ThreadJoin);
                match size {
                    16 => {
                        self.a.mov(Rcx, R13);
                        self.a.shl_i(Rcx, 4);
                        self.a.store(mi(R14, Rcx, 1, crate::lists::ITEMS), Rax);
                        self.a.store(mi(R14, Rcx, 1, crate::lists::ITEMS + 8), Rdx);
                    }
                    8 => self.a.store(mi(R14, R13, 8, crate::lists::ITEMS), Rax),
                    4 => self.a.store32(mi(R14, R13, 4, crate::lists::ITEMS), Rax),
                    2 => self.a.store16(mi(R14, R13, 2, crate::lists::ITEMS), Rax),
                    _ => self.a.store8(mi(R14, R13, 1, crate::lists::ITEMS), Rax),
                }
                self.a.inc(R13);
                self.a.jmp(top);
                self.a.bind(done);
                self.a.mov(Rdi, Rbx);
                self.call_rt(Rt::Free);
                self.a.mov(Rax, R14);
                for r in [R14, R13, R12, Rbx] {
                    self.a.pop(r);
                }
                self.a.ret();
            }
            Rt::ThreadFree(fid, stacked) => {
                // rsi = 1: rdi = what a thread that ran this function gave
                // back, which nobody will read: frees it.
                // rsi = 0: rdi = the thread's argument words: frees its
                // strings, lists and structs. Its words are in order (a
                // string: pointer, length), or if `stacked`, were pushed in
                // order (length, pointer) and so lie after the 6 register
                // words backwards.
                let ret = self.prog.funcs[fid as usize].ret;
                let args = self.a.label();
                self.a.test(Rsi, Rsi);
                self.a.jcc(Cc::E, args);
                if ret == Ty::Str || ret.is_list() || ret.is_struct() {
                    self.drop_rdi(ret);
                }
                self.a.ret();
                self.a.bind(args);
                self.a.push(Rbx);
                self.a.mov(Rbx, Rdi);
                let params: Vec<Ty> = self.prog.funcs[fid as usize].params.iter().map(|p| p.0).collect();
                let total: i32 = params.iter().map(|t| t.slots() as i32).sum();
                let mut w = 0;
                for t in params {
                    if t == Ty::Str || t.is_list() || t.is_struct() {
                        let at = if stacked { 6 + total - 1 - (w + t.slots() as i32 - 1) } else { w };
                        self.a.load(Rdi, m(Rbx, 8 * at));
                        self.drop_rdi(t);
                    }
                    w += t.slots() as i32;
                }
                self.a.pop(Rbx);
                self.a.ret();
            }
            Rt::Cores => {
                // -> rax = how many cores this program may run on (1 or more)
                match self.os {
                    Os::Linux => {
                        // sched_getaffinity(0, 128, mask on the stack): count
                        // its bits
                        self.a.alui(Alu::Sub, Rsp, 128);
                        self.a.movi(Rdi, 0);
                        self.a.movi(Rsi, 128);
                        self.a.mov(Rdx, Rsp);
                        self.sys(204);
                        self.a.mov(R8, Rax);
                        self.a.shr_i(R8, 3);
                        self.a.movi(Rax, 0);
                        let none = self.a.label();
                        self.a.test(R8, R8);
                        self.a.jcc(Cc::Le, none);
                        let word = self.a.here();
                        self.a.dec(R8);
                        self.a.load(Rcx, mi(Rsp, R8, 8, 0));
                        let bits = self.a.here();
                        let next = self.a.label();
                        self.a.test(Rcx, Rcx);
                        self.a.jcc(Cc::E, next);
                        self.a.lea(Rdx, m(Rcx, -1));
                        self.a.alu(Alu::And, Rcx, Rdx);
                        self.a.inc(Rax);
                        self.a.jmp(bits);
                        self.a.bind(next);
                        self.a.test(R8, R8);
                        self.a.jcc(Cc::Ne, word);
                        self.a.bind(none);
                        self.a.alui(Alu::Add, Rsp, 128);
                    }
                    Os::Windows => {
                        // GetActiveProcessorCount(ALL_PROCESSOR_GROUPS)
                        self.a.movi(Rcx, 0xFFFF);
                        self.win_call("GetActiveProcessorCount", &[]);
                        self.a.mov32(Rax, Rax);
                    }
                }
                let some = self.a.label();
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::Ne, some);
                self.a.inc(Rax);
                self.a.bind(some);
                self.a.ret();
            }
            _ => unreachable!("not a thread routine"),
        }
    }

    fn rt_thread_start(&mut self) {
        // rax = function, r11 = stack argument words (| flags << 32, for
        // tasks; unused here), r10 =
        // the routine that frees its arguments (or 0), arguments where a
        // call to the function has them -> rax = the new thread, running
        for r in [Rbx, R12, R13] {
            self.a.push(r);
        }
        let regs = [Rdi, Rsi, Rdx, Rcx, R8, R9];
        for r in regs {
            self.a.push(r);
        }
        self.a.mov(Rbx, Rax);
        self.a.mov(R12, R11);
        self.a.mov(R13, R10);
        // the thread: this thread's first spare memory if it's big enough
        // (block and all), else a new heap block
        let alloc = self.a.label();
        let have = self.a.label();
        let ready = self.a.label();
        self.a.mov32(Rdi, R12);
        self.a.shl_i(Rdi, 3);
        self.a.alui(Alu::Add, Rdi, T_STK);
        self.thread_block(R11);
        self.a.load(Rsi, m(R11, SPARE));
        self.a.test(Rsi, Rsi);
        self.a.jcc(Cc::E, alloc);
        self.a.load(Rcx, m(Rsi, -8));
        self.a.shr_i(Rcx, 8);
        self.a.alui(Alu::Sub, Rcx, 8);
        self.a.alu(Alu::Cmp, Rcx, Rdi);
        self.a.jcc(Cc::B, alloc);
        self.a.load(Rax, m(Rsi, T_FN));
        self.a.store(m(R11, SPARE), Rax);
        self.a.mov(Rax, Rsi);
        self.a.movi(R10, 1);
        self.a.jmp(have);
        self.a.bind(alloc);
        self.call_rt(Rt::Alloc);
        if self.os == Os::Windows {
            self.a.store_imm(m(Rax, T_ID), 0);
        }
        self.a.movi(R10, 0);
        self.a.bind(have);
        self.a.store(m(Rax, T_FN), Rbx);
        self.a.mov32(Rcx, R12);
        self.a.store(m(Rax, T_N), Rcx);
        self.a.store(m(Rax, T_FREE), R13);
        for (k, r) in regs.iter().enumerate().rev() {
            self.a.pop(*r);
            self.a.store(m(Rax, T_ARGS + 8 * k as i32), *r);
        }
        // stack arguments: past the 3 saved registers and the return address
        self.a.mov32(Rcx, R12);
        self.a.shl_i(Rcx, 3);
        self.a.lea(Rsi, m(Rsp, 32));
        self.a.lea(Rdi, m(Rax, T_STK));
        self.a.rep_movsb();
        self.a.mov(Rbx, Rax);
        self.a.test(R10, R10);
        self.a.jcc(Cc::Ne, ready);
        // a new block: a copy of the first spare (too small to be the
        // thread itself), or nothing
        let empty = self.a.label();
        self.thread_block(R11);
        self.a.load(Rsi, m(R11, SPARE));
        self.a.test(Rsi, Rsi);
        self.a.jcc(Cc::E, empty);
        self.a.load(Rax, m(Rsi, T_FN));
        self.a.store(m(R11, SPARE), Rax);
        // (and on Linux its stack, on Windows its "finished" event)
        self.a.load(Rax, m(Rsi, T_STACK));
        self.a.store(m(Rbx, T_STACK), Rax);
        if self.os == Os::Windows {
            self.a.load(Rax, m(Rsi, T_ID));
            self.a.store(m(Rbx, T_ID), Rax);
        }
        self.a.push(Rsi);
        self.a.alui(Alu::Add, Rsi, T_BLOCK);
        self.a.lea(Rdi, m(Rbx, T_BLOCK));
        self.a.movi(Rcx, SIZE as i64);
        self.a.rep_movsb();
        self.a.pop(Rdi);
        self.call_rt(Rt::Free);
        self.a.jmp(ready);
        self.a.bind(empty);
        self.a.lea(Rdi, m(Rbx, T_BLOCK));
        self.a.movi(Rax, 0);
        self.a.movi(Rcx, SIZE as i64);
        self.a.rep_stosb();
        self.a.store_imm(m(Rbx, T_STACK), 0);
        self.a.bind(ready);
        self.a.lea(Rax, m(Rbx, T_BLOCK));
        self.a.store(m(Rbx, T_BLOCK + SELF), Rax);
        self.a.store_imm(m(Rbx, T_BLOCK + RAND + 8), 0);
        self.a.store_imm(m(Rbx, T_BLOCK + SPARE), 0);
        // it also gets the free lists this thread didn't take from since it
        // last started one (and those marks start over)
        self.thread_block(R11);
        self.a.lea(Rdi, m(Rbx, T_BLOCK));
        self.splice_lists(Rdi, R11, true);
        // random numbers of its own, that follow from this thread's (so a
        // seed() before starting threads gives the same numbers each run)
        if self.rt_labels.keys().any(|r| matches!(r, Rt::RandNext | Rt::RandRange | Rt::RandDouble | Rt::RandSeed | Rt::ListShuffle(_))) {
            self.call_rt(Rt::RandNext);
            self.a.store(m(Rbx, T_BLOCK + RAND), Rax);
            self.a.store_imm(m(Rbx, T_BLOCK + RAND + 8), 1);
        }
        let fail = self.a.label();
        match self.os {
            Os::Linux => {
                // a stack: the spare's, or mmap(0, size, read+write, private
                // anonymous noreserve stack) with no access at the bottom
                let stack = self.a.label();
                self.a.alui_m(Alu::Cmp, m(Rbx, T_STACK), 0);
                self.a.jcc(Cc::Ne, stack);
                self.a.movi(Rdi, 0);
                self.a.movi(Rsi, (STACK + GUARD) as i64);
                self.a.movi(Rdx, 3);
                self.a.movi(R10, 0x2_4022);
                self.a.movi(R8, -1);
                self.a.movi(R9, 0);
                self.sys(9);
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::S, fail);
                self.a.store(m(Rbx, T_STACK), Rax);
                self.a.mov(Rdi, Rax);
                self.a.movi(Rsi, GUARD as i64);
                self.a.movi(Rdx, 0);
                self.sys(10);
                self.a.bind(stack);
                // clone(VM FS FILES SIGHAND THREAD SYSVSEM SETTLS
                // PARENT_SETTID CHILD_CLEARTID): the kernel writes the
                // thread's id at T_ID now, and zeroes it (and wakes a
                // futex there) when the thread has ended
                self.a.load(Rsi, m(Rbx, T_STACK));
                self.a.alui(Alu::Add, Rsi, STACK + GUARD);
                self.a.movi(Rdi, 0x3D_0F00);
                self.a.lea(Rdx, m(Rbx, T_ID));
                self.a.mov(R10, Rdx);
                self.a.lea(R8, m(Rbx, T_BLOCK));
                self.sys(56);
                let child = self.a.label();
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::E, child);
                self.a.jcc(Cc::S, fail);
                self.a.mov(Rax, Rbx);
                for r in [R13, R12, Rbx] {
                    self.a.pop(r);
                }
                self.a.ret();
                // the new thread: rsp is the top of its stack, rbx the same
                self.a.bind(child);
                if !self.overflow.is_empty() {
                    // this thread's own signal stack: the bottom of its
                    // stack, just over the guard (if it runs out, those
                    // last frames aren't needed any more)
                    self.a.alui(Alu::Sub, Rsp, 24);
                    self.a.load(Rax, m(Rbx, T_STACK));
                    self.a.alui(Alu::Add, Rax, GUARD);
                    self.a.store(m(Rsp, 0), Rax);
                    self.a.store_imm(m(Rsp, 8), 0);
                    self.a.movi(Rax, 32768);
                    self.a.store(m(Rsp, 16), Rax);
                    self.a.mov(Rdi, Rsp);
                    self.a.movi(Rsi, 0);
                    self.sys(131);
                    self.a.alui(Alu::Add, Rsp, 24);
                }
                self.thread_run();
                self.a.movi(Rdi, 0);
                self.sys(60);
            }
            Os::Windows => {
                // its "finished" event (manual reset; kept with its memory,
                // so made once): await and .done wait on it
                let (made, had, fresh, out) = (self.a.label(), self.a.label(), self.a.label(), self.a.label());
                self.a.load(Rcx, m(Rbx, T_ID));
                self.a.test(Rcx, Rcx);
                self.a.jcc(Cc::Ne, had);
                self.a.movi(Rcx, 0);
                self.a.movi(Rdx, 1);
                self.a.movi(R8, 0);
                self.a.movi(R9, 0);
                self.win_call("CreateEventW", &[]);
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::E, fail);
                self.a.store(m(Rbx, T_ID), Rax);
                self.a.jmp(made);
                self.a.bind(had);
                self.win_call("ResetEvent", &[]);
                self.a.bind(made);
                // a system thread parked on the pool takes it, else a new one
                let top = self.bss("pool_top", 8);
                self.pool_lock();
                self.a.load(R12, top);
                self.a.test(R12, R12);
                self.a.jcc(Cc::E, fresh);
                self.a.load(Rax, m(R12, 0));
                self.a.store(top, Rax);
                self.pool_unlock();
                self.a.store(m(R12, 16), Rbx);
                self.a.load(Rcx, m(R12, 8));
                self.win_call("SetEvent", &[]);
                self.a.jmp(out);
                self.a.bind(fresh);
                self.pool_unlock();
                // CreateThread(0, STACK reserved, entry, thread, 0x10000, 0)
                let entry = self.rt_label(Rt::ThreadEntry);
                self.a.movi(Rcx, 0);
                self.a.movi(Rdx, STACK as i64);
                self.a.lea(R8, rip(Target::Label(entry)));
                self.a.mov(R9, Rbx);
                self.a.movi(R10, 0x10000);
                self.a.movi(R11, 0);
                self.win_call("CreateThread", &[R10, R11]);
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::E, fail);
                // (its handle isn't needed: the event says when it's done)
                self.a.mov(Rcx, Rax);
                self.win_call("CloseHandle", &[]);
                self.a.bind(out);
                self.a.mov(Rax, Rbx);
                for r in [R13, R12, Rbx] {
                    self.a.pop(r);
                }
                self.a.ret();
            }
        }
        self.a.bind(fail);
        self.panic_here("can't start a thread (out of memory, or too many threads)");
    }

    /// Windows: the pool of parked system threads is this thread's alone
    /// until pool_unlock (a spin lock: it's held for a few instructions).
    fn pool_lock(&mut self) {
        let lock = self.bss("pool_lock", 8);
        let (spin, got) = (self.a.label(), self.a.label());
        self.a.bind(spin);
        self.a.movi(Rax, 1);
        self.a.xchg_m(Rax, lock);
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::E, got);
        self.a.pause();
        self.a.jmp(spin);
        self.a.bind(got);
    }

    fn pool_unlock(&mut self) {
        let lock = self.bss("pool_lock", 8);
        self.a.store_imm(lock, 0);
    }

    /// A new thread's work (rbx = the thread): call the function with its
    /// arguments, keep what it gives back, free what it was given.
    fn thread_run(&mut self) {
        self.a.alui(Alu::And, Rsp, -16);
        self.a.load(R12, m(Rbx, T_N));
        let even = self.a.label();
        self.a.test_i(R12, 1);
        self.a.jcc(Cc::E, even);
        self.a.alui(Alu::Sub, Rsp, 8);
        self.a.bind(even);
        self.a.mov(Rcx, R12);
        let pushed = self.a.label();
        self.a.test(Rcx, Rcx);
        self.a.jcc(Cc::E, pushed);
        let more = self.a.here();
        self.a.load(Rax, mi(Rbx, Rcx, 8, T_STK - 8));
        self.a.push(Rax);
        self.a.dec(Rcx);
        self.a.jcc(Cc::Ne, more);
        self.a.bind(pushed);
        for (k, r) in [Rdi, Rsi, Rdx, Rcx, R8, R9].iter().enumerate() {
            self.a.load(*r, m(Rbx, T_ARGS + 8 * k as i32));
        }
        self.a.load(Rax, m(Rbx, T_FN));
        self.a.call_r(Rax);
        self.a.store(m(Rbx, T_R0), Rax);
        self.a.store(m(Rbx, T_R1), Rdx);
        let none = self.a.label();
        self.a.load(Rax, m(Rbx, T_FREE));
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::E, none);
        self.a.lea(Rdi, m(Rbx, T_ARGS));
        self.a.movi(Rsi, 0);
        self.a.call_r(Rax);
        self.a.bind(none);
    }

    fn rt_thread_join(&mut self) {
        // rdi = thread -> rax, rdx = what it gave back. Waits for it to end;
        // then it's spare memory of this thread.
        self.a.push(Rbx);
        self.a.mov(Rbx, Rdi);
        match self.os {
            Os::Linux => {
                // futex(T_ID, FUTEX_WAIT, id) until the kernel zeroes it
                let top = self.a.here();
                let ended = self.a.label();
                self.a.load32(Rdx, m(Rbx, T_ID));
                self.a.test32(Rdx, Rdx);
                self.a.jcc(Cc::E, ended);
                self.a.lea(Rdi, m(Rbx, T_ID));
                self.a.movi(Rsi, 0);
                self.a.movi(R10, 0);
                self.sys(202);
                self.a.jmp(top);
                // (its stack stays, for the next thread)
                self.a.bind(ended);
            }
            Os::Windows => {
                // (its event stays with its memory, for the next thread)
                self.a.load(Rcx, m(Rbx, T_ID));
                self.a.movi(Rdx, -1);
                self.win_call("WaitForSingleObject", &[]);
            }
        }
        // it becomes spare memory of this thread, and so do its own spares
        self.thread_block(R11);
        self.a.load(Rax, m(Rbx, T_BLOCK + SPARE));
        self.a.store(m(Rbx, T_FN), Rax);
        self.a.mov(Rdx, Rbx);
        let tail = self.a.here();
        let last = self.a.label();
        self.a.load(Rax, m(Rdx, T_FN));
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::E, last);
        self.a.mov(Rdx, Rax);
        self.a.jmp(tail);
        self.a.bind(last);
        self.a.load(Rax, m(R11, SPARE));
        self.a.store(m(Rdx, T_FN), Rax);
        self.a.store(m(R11, SPARE), Rbx);
        self.a.load(Rax, m(Rbx, T_R0));
        self.a.load(Rdx, m(Rbx, T_R1));
        self.a.pop(Rbx);
        self.a.ret();
    }

    /// Puts each free list of the block at `src` in front of the one of
    /// the block at `dst`, leaving `src`'s empty; with `unused`, only the
    /// lists `src` didn't take from lately (and it clears those marks).
    /// Uses rax rcx rdx rsi.
    fn splice_lists(&mut self, dst: R, src: R, unused: bool) {
        self.a.movi(Rcx, 0);
        let top = self.a.here();
        let next = self.a.label();
        let had = self.a.label();
        self.a.load(Rax, mi(src, Rcx, 1, HEADS));
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::E, next);
        if unused {
            self.a.alui_m(Alu::Cmp, mi(src, Rcx, 1, USED), 0);
            self.a.jcc(Cc::Ne, next);
        }
        self.a.load(Rdx, mi(src, Rcx, 1, TAILS));
        self.a.load(Rsi, mi(dst, Rcx, 1, HEADS));
        self.a.store(m(Rdx, 0), Rsi);
        self.a.test(Rsi, Rsi);
        self.a.jcc(Cc::Ne, had);
        self.a.store(mi(dst, Rcx, 1, TAILS), Rdx);
        self.a.bind(had);
        self.a.store(mi(dst, Rcx, 1, HEADS), Rax);
        self.a.store_imm(mi(src, Rcx, 1, HEADS), 0);
        self.a.bind(next);
        if unused {
            self.a.store_imm(mi(src, Rcx, 1, USED), 0);
        }
        self.a.alui(Alu::Add, Rcx, 8);
        self.a.alui(Alu::Cmp, Rcx, 64 * 8);
        self.a.jcc(Cc::B, top);
    }

    fn rt_thread_adopt(&mut self) {
        // r11 = this thread's block -> rax = 0 if it has no spare memory;
        // else the first spare's free lists and arena are now its own (it
        // keeps the bigger of the two arenas' rests). Keeps r11.
        let none = self.a.label();
        self.a.load(Rax, m(R11, SPARE));
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::E, none);
        self.a.push(Rbx);
        self.a.mov(Rbx, Rax);
        self.a.load(Rax, m(Rbx, T_FN));
        self.a.store(m(R11, SPARE), Rax);
        // its free lists go in front of this thread's
        self.a.lea(Rdi, m(Rbx, T_BLOCK));
        self.splice_lists(R11, Rdi, false);
        let keep = self.a.label();
        let rest = if self.os == Os::Windows { LIMIT } else { END };
        self.a.load(Rax, m(Rbx, T_BLOCK + rest));
        self.a.alu_m(Alu::Sub, Rax, m(Rbx, T_BLOCK + CUR));
        self.a.load(Rdx, m(R11, rest));
        self.a.alu_m(Alu::Sub, Rdx, m(R11, CUR));
        self.a.alu(Alu::Cmp, Rax, Rdx);
        self.a.jcc(Cc::Be, keep);
        let fields: &[i32] = if self.os == Os::Windows { &[CUR, END, LIMIT] } else { &[CUR, END] };
        for &f in fields {
            self.a.load(Rax, m(Rbx, T_BLOCK + f));
            self.a.store(m(R11, f), Rax);
        }
        self.a.bind(keep);
        // its stack (Linux) or wait timer (Windows) goes
        match self.os {
            Os::Linux => {
                self.a.load(Rdi, m(Rbx, T_STACK));
                self.a.movi(Rsi, (STACK + GUARD) as i64);
                self.sys(11);
            }
            Os::Windows => {
                let no = self.a.label();
                self.a.load(Rcx, m(Rbx, T_BLOCK + TIMER));
                self.a.test(Rcx, Rcx);
                self.a.jcc(Cc::E, no);
                self.a.push(R11);
                self.win_call("CloseHandle", &[]);
                self.a.pop(R11);
                self.a.bind(no);
                let no_event = self.a.label();
                self.a.load(Rcx, m(Rbx, T_ID));
                self.a.test(Rcx, Rcx);
                self.a.jcc(Cc::E, no_event);
                self.a.push(R11);
                self.win_call("CloseHandle", &[]);
                self.a.pop(R11);
                self.a.bind(no_event);
            }
        }
        self.a.mov(Rdi, Rbx);
        self.call_rt(Rt::Free);
        self.a.movi(Rax, 1);
        self.a.pop(Rbx);
        self.a.bind(none);
        self.a.ret();
    }
}
