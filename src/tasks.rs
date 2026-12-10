// Tasks (`async fn`), `wait` and `clock`: a small scheduler in machine code,
// linked in only when a program uses it.
//
// Every task runs on its own stack (Linux: mmap'd, with a guard page at the
// bottom; Windows: a fiber). The program itself is the first task and keeps
// the normal stack. A task only stops at `wait`, `await` or when it ends, and
// one runs at a time, so nothing here needs locks, and values in registers
// that survive calls (rbx rbp r12-r15) are all a switch has to keep.
//
// A task (TCB) is a heap block:
//   0 the stack it runs on       8 next in the ready queue
//   16 deadline (ns)             24 order it started waiting (breaks ties)
//   32 flags                     40 the task awaiting this one
//   48, 56 what it gave back     64 the function
//   72 stack argument words      80 strings to free at the end (1 bit per word)
//   88 the six register arguments, then the stack arguments
// A stack (SO) is a 24-byte heap block: 0 saved rsp (Windows: the fiber),
// 8 next in the pool of parked stacks, 16 where it was mapped.
//
// Tasks that can run wait in a FIFO queue; tasks waiting for a time sit in a
// binary min-heap by deadline. When nothing can run, the scheduler sleeps
// until the first deadline. A stack whose task ended is parked and reused by
// the next task, so starting tasks rarely costs a system call.

use crate::codegen::{Gen, Os, Rt};
use crate::x86::*;

const T_SO: i32 = 0;
const T_NEXT: i32 = 8;
const T_DL: i32 = 16;
const T_SEQ: i32 = 24;
const T_FLAGS: i32 = 32;
const T_WAITER: i32 = 40;
const T_R0: i32 = 48;
const T_R1: i32 = 56;
const T_FN: i32 = 64;
const T_N: i32 = 72;
/// the routine that frees what the task was given and gave back (or 0)
const T_FREE: i32 = 80;
const T_ARGS: i32 = 88;
const T_STK: i32 = 136;

const F_DONE: i32 = 1;
const F_DETACHED: i32 = 2;

const S_SP: i32 = 0;
const S_NEXT: i32 = 8;
const S_BASE: i32 = 16;
const S_SIZE: i64 = 24;

/// Address space for each task's stack; memory is only used as it's touched.
const STACK: i64 = 1 << 20;
const GUARD: i64 = 4096;
/// Linux: where task stacks go (64 TB), and the unmapped gap under each
const STACKS_FROM: i64 = 0x4000_0000_0000;
const HOLE: i64 = 64 << 10;
/// Parked stacks kept for reuse.
const POOL_MAX: i32 = 64;
/// How late the OS wakes a sleeper is learned as the program runs; it starts
/// at these guesses and never goes above LATE_MAX.
const LATE_LINUX: i32 = 50_000;
const LATE_WINDOWS: i32 = 1_000_000;
const LATE_MAX: i32 = 2_000_000;

impl<'a> Gen<'a> {
    pub(crate) fn emit_task_rt(&mut self, r: Rt) {
        match r {
            Rt::TaskSpawn => self.rt_task_spawn(),
            Rt::TaskWorker => self.rt_task_worker(),
            Rt::TaskFinish => self.rt_task_finish(),
            Rt::TaskAwait => self.rt_task_await(),
            Rt::TaskDetach => self.rt_task_detach(),
            Rt::TaskIsDone => {
                // rdi = task or 0 (already awaited) -> rax = finished?
                let done = self.a.label();
                self.a.movi(Rax, 1);
                self.a.test(Rdi, Rdi);
                self.a.jcc(Cc::E, done);
                self.a.load(Rax, m(Rdi, T_FLAGS));
                self.a.alui32(Alu::And, Rax, F_DONE);
                self.a.bind(done);
                self.a.ret();
            }
            Rt::TaskDrain => {
                // the end of the program: wait until every task has finished
                let live = self.bss("t_live", 8);
                let drain = self.bss("t_drain", 8);
                let done = self.a.label();
                let top = self.a.here();
                self.a.alui_m(Alu::Cmp, live, 0);
                self.a.jcc(Cc::E, done);
                self.a.store_imm(drain, 1);
                self.call_rt(Rt::Schedule);
                self.a.jmp(top);
                self.a.bind(done);
                self.a.ret();
            }
            Rt::Schedule => self.rt_schedule(),
            Rt::Switch => self.rt_switch(),
            Rt::ReadyPush => self.rt_ready_push(),
            Rt::ReadyPushFront => self.rt_ready_push_front(),
            Rt::HeapPush => self.rt_heap_push(),
            Rt::HeapPop => self.rt_heap_pop(),
            Rt::StackNew => self.rt_stack_new(),
            Rt::StackFree => self.rt_stack_free(),
            Rt::ClockNs => self.rt_clock_ns(),
            Rt::VdsoFind => self.rt_vdso_find(),
            Rt::Clock => {
                // -> rax = nanoseconds since the program started
                let c0 = self.bss("clock0", 8);
                self.call_rt(Rt::ClockNs);
                self.a.alu_m(Alu::Sub, Rax, c0);
                self.a.ret();
            }
            Rt::WaitMs => self.rt_wait_ms(),
            Rt::WaitNs => self.rt_wait_ns(),
            Rt::SleepUntil => self.rt_sleep_until(),
            _ => unreachable!("not a task routine"),
        }
    }

    /// Program start, before main runs: the program becomes the first task,
    /// and the clock and timers get ready.
    pub(crate) fn task_start(&mut self) {
        if self.uses_rt(Rt::Schedule) || self.uses_rt(Rt::TaskSpawn) {
            let mt = self.bss("main_tcb", T_STK as u32);
            let cur = self.bss("t_cur", 8);
            self.a.lea(Rax, mt);
            self.a.store(cur, Rax);
            let ms = self.bss("main_so", S_SIZE as u32);
            let scur = self.bss("so_cur", 8);
            self.a.lea(Rax, ms);
            self.a.store(scur, Rax);
            let mt = self.bss("main_tcb", T_STK as u32);
            self.a.store(plus(mt, T_SO), Rax);
            if self.os == Os::Windows && self.uses_rt(Rt::TaskSpawn) {
                self.a.movi(Rcx, 0);
                self.win_call("ConvertThreadToFiber", &[]);
                let ms = self.bss("main_so", S_SIZE as u32);
                self.a.store(ms, Rax);
            }
        }
        if self.uses_rt(Rt::SleepUntil) {
            let late = self.bss("sleep_late", 8);
            self.a.store_imm(late, if self.os == Os::Linux { LATE_LINUX } else { LATE_WINDOWS });
            match self.os {
                Os::Linux => {
                    // wake up on time instead of up to 50 µs late
                    self.a.movi(Rdi, 29);
                    self.a.movi(Rsi, 1);
                    self.sys(157);
                }
                // (with threads, each thread has its own, in its block)
                Os::Windows => {
                    self.new_timer();
                    let timer = if self.threads { plus(self.bss("main_block", crate::threads::SIZE as u32), crate::threads::TIMER) } else { self.bss("w_timer", 8) };
                    self.a.store(timer, Rax);
                }
            }
        }
        if self.os == Os::Windows && self.uses_rt(Rt::ClockNs) {
            let qpf = self.bss("qpf", 8);
            self.a.lea(Rcx, qpf);
            self.win_call("QueryPerformanceFrequency", &[]);
        }
        if self.uses_rt(Rt::Clock) {
            let c0 = self.bss("clock0", 8);
            self.call_rt(Rt::ClockNs);
            self.a.store(c0, Rax);
        }
    }

    // ---------- starting and ending tasks ----------

    fn rt_task_spawn(&mut self) {
        // rax = function, r11 = stack argument words | flags << 32, r10 =
        // strings to free, arguments where a call to the function has them
        // -> rax = the new task. It starts right away; the caller goes on
        // as soon as the task waits or ends.
        let cur = self.bss("t_cur", 8);
        let live = self.bss("t_live", 8);
        let pool = self.bss("so_pool", 8);
        let pool_n = self.bss("so_pool_n", 8);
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
        self.a.mov32(Rdi, R12);
        self.a.shl_i(Rdi, 3);
        self.a.alui(Alu::Add, Rdi, T_STK);
        self.call_rt(Rt::Alloc);
        self.a.store(m(Rax, T_FN), Rbx);
        self.a.mov32(Rcx, R12);
        self.a.store(m(Rax, T_N), Rcx);
        self.a.store(m(Rax, T_FREE), R13);
        self.a.mov(Rdx, R12);
        self.a.shr_i(Rdx, 32);
        self.a.store(m(Rax, T_FLAGS), Rdx);
        self.a.store_imm(m(Rax, T_WAITER), 0);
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
        self.a.inc_m(live);
        // a parked stack, or a new one
        let fresh = self.a.label();
        let have = self.a.label();
        self.a.load(Rax, pool);
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::E, fresh);
        self.a.load(Rcx, m(Rax, S_NEXT));
        self.a.store(pool, Rcx);
        self.a.dec_m(pool_n);
        self.a.jmp(have);
        self.a.bind(fresh);
        self.call_rt(Rt::StackNew);
        self.a.bind(have);
        self.a.store(m(Rbx, T_SO), Rax);
        // the caller runs again first when the new task pauses
        self.a.load(Rdi, cur);
        self.call_rt(Rt::ReadyPushFront);
        self.a.store(cur, Rbx);
        self.a.load(Rdi, m(Rbx, T_SO));
        self.call_rt(Rt::Switch);
        self.a.mov(Rax, Rbx);
        for r in [R13, R12, Rbx] {
            self.a.pop(r);
        }
        self.a.ret();
    }

    fn rt_task_worker(&mut self) {
        // Where every task stack starts (on Windows, the fiber's start; it
        // never returns): runs the current task, then parks, then runs
        // whatever task the stack is given next.
        let cur = self.bss("t_cur", 8);
        let top = self.a.here();
        self.a.load(Rbx, cur);
        self.a.load(R12, m(Rbx, T_N));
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
        self.a.lea(Rsp, mi(Rsp, R12, 8, 0));
        self.a.mov(Rdi, Rax);
        self.a.mov(Rsi, Rdx);
        self.call_rt(Rt::TaskFinish);
        self.a.jmp(top);
    }

    fn rt_task_finish(&mut self) {
        // rdi, rsi = what the task gave back. Runs on the task's own stack
        // and returns when that stack is given a new task.
        let cur = self.bss("t_cur", 8);
        let live = self.bss("t_live", 8);
        let drain = self.bss("t_drain", 8);
        let pool = self.bss("so_pool", 8);
        let pool_n = self.bss("so_pool_n", 8);
        let scur = self.bss("so_cur", 8);
        let main_tcb = self.bss("main_tcb", T_STK as u32);
        self.a.load(Rbx, cur);
        self.a.store(m(Rbx, T_R0), Rdi);
        self.a.store(m(Rbx, T_R1), Rsi);
        // free what it was given (its function's routine: see ThreadFree)
        let freed = self.a.label();
        self.a.load(Rax, m(Rbx, T_FREE));
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::E, freed);
        self.a.lea(Rdi, m(Rbx, T_ARGS));
        self.a.movi(Rsi, 0);
        self.a.call_r(Rax);
        self.a.bind(freed);
        self.a.alui_m(Alu::Or, m(Rbx, T_FLAGS), F_DONE);
        self.a.dec_m(live);
        // wake the task awaiting this one
        let nobody = self.a.label();
        self.a.load(Rdi, m(Rbx, T_WAITER));
        self.a.test(Rdi, Rdi);
        self.a.jcc(Cc::E, nobody);
        self.call_rt(Rt::ReadyPush);
        self.a.bind(nobody);
        // nobody will read the result: free it now
        let kept = self.a.label();
        let tcb = self.a.label();
        self.a.load(Rax, m(Rbx, T_FLAGS));
        self.a.alui32(Alu::And, Rax, F_DETACHED);
        self.a.jcc(Cc::E, kept);
        self.a.load(Rax, m(Rbx, T_FREE));
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::E, tcb);
        self.a.load(Rdi, m(Rbx, T_R0));
        self.a.movi(Rsi, 1);
        self.a.call_r(Rax);
        self.a.bind(tcb);
        self.a.mov(Rdi, Rbx);
        self.call_rt(Rt::Free);
        self.a.bind(kept);
        // the end of the program was waiting for the last task
        let on = self.a.label();
        self.a.alui_m(Alu::Cmp, live, 0);
        self.a.jcc(Cc::Ne, on);
        self.a.alui_m(Alu::Cmp, drain, 0);
        self.a.jcc(Cc::E, on);
        self.a.store_imm(drain, 0);
        self.a.lea(Rdi, main_tcb);
        self.call_rt(Rt::ReadyPush);
        self.a.bind(on);
        // park this stack; with too many parked, free one (never this one,
        // it's still running)
        self.a.load(Rax, scur);
        self.a.load(Rcx, pool);
        self.a.store(m(Rax, S_NEXT), Rcx);
        self.a.store(pool, Rax);
        self.a.inc_m(pool_n);
        let run = self.a.label();
        self.a.alui_m(Alu::Cmp, pool_n, POOL_MAX);
        self.a.jcc(Cc::Le, run);
        self.a.load(Rdi, m(Rax, S_NEXT));
        self.a.load(Rcx, m(Rdi, S_NEXT));
        self.a.store(m(Rax, S_NEXT), Rcx);
        self.a.dec_m(pool_n);
        self.call_rt(Rt::StackFree);
        self.a.bind(run);
        let s = self.rt_label(Rt::Schedule);
        self.a.jmp(s);
    }

    fn rt_task_await(&mut self) {
        // rdi = task -> rax, rdx = what it gave back; the task is freed
        let cur = self.bss("t_cur", 8);
        let ready = self.a.label();
        self.a.push(Rbx);
        self.a.mov(Rbx, Rdi);
        self.a.load(Rax, m(Rbx, T_FLAGS));
        self.a.alui32(Alu::And, Rax, F_DONE);
        self.a.jcc(Cc::Ne, ready);
        self.a.load(Rax, cur);
        self.a.store(m(Rbx, T_WAITER), Rax);
        self.call_rt(Rt::Schedule);
        self.a.bind(ready);
        self.a.load(Rax, m(Rbx, T_R0));
        self.a.push(Rax);
        self.a.load(Rax, m(Rbx, T_R1));
        self.a.push(Rax);
        self.a.mov(Rdi, Rbx);
        self.call_rt(Rt::Free);
        self.a.pop(Rdx);
        self.a.pop(Rax);
        self.a.pop(Rbx);
        self.a.ret();
    }

    fn rt_task_detach(&mut self) {
        // rdi = task or 0: nobody will await it. A finished task is freed
        // now, a running one frees itself when it ends.
        let none = self.a.label();
        let running = self.a.label();
        let tcb = self.a.label();
        self.a.test(Rdi, Rdi);
        self.a.jcc(Cc::E, none);
        self.a.load(Rax, m(Rdi, T_FLAGS));
        self.a.alui32(Alu::And, Rax, F_DONE);
        self.a.jcc(Cc::E, running);
        // what it gave back goes too (its function's routine knows how)
        self.a.load(Rax, m(Rdi, T_FREE));
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::E, tcb);
        self.a.push(Rdi);
        self.a.load(Rdi, m(Rdi, T_R0));
        self.a.movi(Rsi, 1);
        self.a.call_r(Rax);
        self.a.pop(Rdi);
        self.a.bind(tcb);
        let free = self.rt_label(Rt::Free);
        self.a.jmp(free);
        self.a.bind(running);
        self.a.alui_m(Alu::Or, m(Rdi, T_FLAGS), F_DETACHED);
        self.a.bind(none);
        self.a.ret();
    }

    // ---------- switching ----------

    fn rt_schedule(&mut self) {
        // Runs the next task that can run. The caller has put its own task
        // in a queue (or it's blocked, or done); this returns when the
        // caller's stack is switched back to. Tasks whose time has come join
        // the queue first, so tasks that keep yielding can't starve them.
        let head = self.bss("rq_head", 8);
        let tail = self.bss("rq_tail", 8);
        let cur = self.bss("t_cur", 8);
        let scur = self.bss("so_cur", 8);
        let heap = self.bss("t_heap", 8);
        let heap_n = self.bss("t_heap_n", 8);
        let pick = self.a.label();
        let none = self.a.label();
        let rest = self.a.label();
        let same = self.a.label();
        let stuck = self.a.label();
        let top = self.a.here();
        self.a.alui_m(Alu::Cmp, heap_n, 0);
        self.a.jcc(Cc::E, pick);
        self.call_rt(Rt::ClockNs);
        let wake = self.a.here();
        self.a.load(Rdx, heap);
        self.a.load(Rdi, m(Rdx, 0));
        self.a.alu_m(Alu::Cmp, Rax, m(Rdi, T_DL));
        self.a.jcc(Cc::L, pick);
        self.a.push(Rax);
        self.call_rt(Rt::HeapPop);
        self.a.mov(Rdi, Rax);
        self.call_rt(Rt::ReadyPush);
        self.a.pop(Rax);
        self.a.alui_m(Alu::Cmp, heap_n, 0);
        self.a.jcc(Cc::Ne, wake);
        self.a.bind(pick);
        self.a.load(Rdi, head);
        self.a.test(Rdi, Rdi);
        self.a.jcc(Cc::E, none);
        self.a.load(Rax, m(Rdi, T_NEXT));
        self.a.store(head, Rax);
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::Ne, rest);
        self.a.store_imm(tail, 0);
        self.a.bind(rest);
        self.a.store(cur, Rdi);
        self.a.load(Rdi, m(Rdi, T_SO));
        self.a.alu_m(Alu::Cmp, Rdi, scur);
        self.a.jcc(Cc::E, same);
        let sw = self.rt_label(Rt::Switch);
        self.a.jmp(sw);
        self.a.bind(same);
        self.a.ret();
        // nothing can run: sleep until the first deadline
        self.a.bind(none);
        self.a.alui_m(Alu::Cmp, heap_n, 0);
        self.a.jcc(Cc::E, stuck);
        self.a.load(Rdx, heap);
        self.a.load(Rdi, m(Rdx, 0));
        self.a.load(Rdi, m(Rdi, T_DL));
        self.call_rt(Rt::SleepUntil);
        self.a.jmp(top);
        self.a.bind(stuck);
        self.panic_here("every task is waiting for another task, so none can go on");
    }

    fn rt_switch(&mut self) {
        // rdi = the stack to run; returns when this stack runs again
        let scur = self.bss("so_cur", 8);
        match self.os {
            Os::Linux => {
                for r in [Rbp, Rbx, R12, R13, R14, R15] {
                    self.a.push(r);
                }
                self.a.load(Rax, scur);
                self.a.store(m(Rax, S_SP), Rsp);
                self.a.store(scur, Rdi);
                self.a.load(Rsp, m(Rdi, S_SP));
                for r in [R15, R14, R13, R12, Rbx, Rbp] {
                    self.a.pop(r);
                }
                self.a.ret();
            }
            Os::Windows => {
                self.a.store(scur, Rdi);
                self.a.load(Rcx, m(Rdi, S_SP));
                self.win_call("SwitchToFiber", &[]);
                self.a.ret();
            }
        }
    }

    fn rt_ready_push(&mut self) {
        // rdi = task: to the back of the ready queue
        let head = self.bss("rq_head", 8);
        let tail = self.bss("rq_tail", 8);
        let empty = self.a.label();
        self.a.store_imm(m(Rdi, T_NEXT), 0);
        self.a.load(Rax, tail);
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::E, empty);
        self.a.store(m(Rax, T_NEXT), Rdi);
        self.a.store(tail, Rdi);
        self.a.ret();
        self.a.bind(empty);
        self.a.store(head, Rdi);
        self.a.store(tail, Rdi);
        self.a.ret();
    }

    fn rt_ready_push_front(&mut self) {
        // rdi = task: to the front of the ready queue
        let head = self.bss("rq_head", 8);
        let tail = self.bss("rq_tail", 8);
        let more = self.a.label();
        self.a.load(Rax, head);
        self.a.store(m(Rdi, T_NEXT), Rax);
        self.a.store(head, Rdi);
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::Ne, more);
        self.a.store(tail, Rdi);
        self.a.bind(more);
        self.a.ret();
    }

    // ---------- the timer heap ----------

    /// Jumps to `yes` if task `a` is due before task `b` (r10 is scratch).
    fn earlier(&mut self, a: R, b: R, yes: Label) {
        let no = self.a.label();
        self.a.load(R10, m(a, T_DL));
        self.a.alu_m(Alu::Cmp, R10, m(b, T_DL));
        self.a.jcc(Cc::L, yes);
        self.a.jcc(Cc::G, no);
        self.a.load(R10, m(a, T_SEQ));
        self.a.alu_m(Alu::Cmp, R10, m(b, T_SEQ));
        self.a.jcc(Cc::B, yes);
        self.a.bind(no);
    }

    fn rt_heap_push(&mut self) {
        // rdi = task with its deadline set
        let heap = self.bss("t_heap", 8);
        let n = self.bss("t_heap_n", 8);
        let cap = self.bss("t_heap_cap", 8);
        let seq = self.bss("t_seq", 8);
        self.a.load(Rax, seq);
        self.a.inc(Rax);
        self.a.store(seq, Rax);
        self.a.store(m(Rdi, T_SEQ), Rax);
        let room = self.a.label();
        self.a.load(Rax, n);
        self.a.alu_m(Alu::Cmp, Rax, cap);
        self.a.jcc(Cc::B, room);
        // full: twice the room (16 at first)
        self.a.push(Rdi);
        let sized = self.a.label();
        self.a.load(Rdi, cap);
        self.a.alu(Alu::Add, Rdi, Rdi);
        self.a.jcc(Cc::Ne, sized);
        self.a.movi(Rdi, 16);
        self.a.bind(sized);
        self.a.store(cap, Rdi);
        self.a.shl_i(Rdi, 3);
        self.call_rt(Rt::Alloc);
        self.a.load(Rsi, heap);
        self.a.push(Rsi);
        self.a.load(Rcx, n);
        self.a.shl_i(Rcx, 3);
        self.a.mov(Rdi, Rax);
        self.a.rep_movsb();
        self.a.store(heap, Rax);
        self.a.pop(Rdi);
        self.call_rt(Rt::Free);
        self.a.pop(Rdi);
        self.a.bind(room);
        // sift up from the end
        self.a.load(Rcx, n);
        self.a.lea(Rax, m(Rcx, 1));
        self.a.store(n, Rax);
        self.a.load(Rdx, heap);
        let place = self.a.label();
        let down = self.a.label();
        let up = self.a.here();
        self.a.test(Rcx, Rcx);
        self.a.jcc(Cc::E, place);
        self.a.lea(R8, m(Rcx, -1));
        self.a.shr_i(R8, 1);
        self.a.load(R9, mi(Rdx, R8, 8, 0));
        self.earlier(Rdi, R9, down);
        self.a.jmp(place);
        self.a.bind(down);
        self.a.store(mi(Rdx, Rcx, 8, 0), R9);
        self.a.mov(Rcx, R8);
        self.a.jmp(up);
        self.a.bind(place);
        self.a.store(mi(Rdx, Rcx, 8, 0), Rdi);
        self.a.ret();
    }

    fn rt_heap_pop(&mut self) {
        // -> rax = the task due first, taken out of the heap
        let heap = self.bss("t_heap", 8);
        let n = self.bss("t_heap_n", 8);
        self.a.push(Rbx);
        self.a.load(Rdx, heap);
        self.a.load(R11, m(Rdx, 0));
        self.a.load(Rsi, n);
        self.a.dec(Rsi);
        self.a.store(n, Rsi);
        let done = self.a.label();
        self.a.test(Rsi, Rsi);
        self.a.jcc(Cc::E, done);
        // the last one sifts down from the top
        self.a.load(Rdi, mi(Rdx, Rsi, 8, 0));
        self.a.movi(Rcx, 0);
        let place = self.a.label();
        let right = self.a.label();
        let pick = self.a.label();
        let mv = self.a.label();
        let down = self.a.here();
        self.a.lea(R8, mi(Rcx, Rcx, 1, 1));
        self.a.alu(Alu::Cmp, R8, Rsi);
        self.a.jcc(Cc::Ae, place);
        self.a.load(R9, mi(Rdx, R8, 8, 0));
        self.a.lea(Rax, m(R8, 1));
        self.a.alu(Alu::Cmp, Rax, Rsi);
        self.a.jcc(Cc::Ae, pick);
        self.a.load(Rbx, mi(Rdx, Rax, 8, 0));
        self.earlier(Rbx, R9, right);
        self.a.jmp(pick);
        self.a.bind(right);
        self.a.mov(R8, Rax);
        self.a.mov(R9, Rbx);
        self.a.bind(pick);
        self.earlier(R9, Rdi, mv);
        self.a.jmp(place);
        self.a.bind(mv);
        self.a.store(mi(Rdx, Rcx, 8, 0), R9);
        self.a.mov(Rcx, R8);
        self.a.jmp(down);
        self.a.bind(place);
        self.a.store(mi(Rdx, Rcx, 8, 0), Rdi);
        self.a.bind(done);
        self.a.mov(Rax, R11);
        self.a.pop(Rbx);
        self.a.ret();
    }

    // ---------- stacks ----------

    fn rt_stack_new(&mut self) {
        // -> rax = a new stack, set up to start in the task worker
        let worker = self.rt_label(Rt::TaskWorker);
        let oom = self.a.label();
        self.a.movi(Rdi, S_SIZE);
        self.call_rt(Rt::Alloc);
        self.a.push(Rax);
        match self.os {
            Os::Linux => {
                // Running off the end of a stack must stop the program, not
                // overwrite memory: below each stack there's nothing. A stack
                // goes in the next free place of a region of their own (64 TB
                // up, far below where the system puts mappings), with an
                // unmapped gap under it: one mapping a stack, where a page
                // that can't be touched would be a second (Linux allows a
                // process about 65,000), so twice the tasks fit. mmap with
                // MAP_FIXED_NOREPLACE: a place that's taken is skipped; a
                // system that doesn't know the flag puts it elsewhere, and
                // then the stack gets a page that can't be touched instead.
                let at = self.bss("stack_at", 8);
                let (next, placed, guard) = (self.a.label(), self.a.label(), self.a.label());
                self.a.load(Rax, at);
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::Ne, next);
                self.a.movi(Rax, STACKS_FROM);
                self.a.store(at, Rax);
                self.a.bind(next);
                self.a.load(Rdi, at);
                self.a.lea(Rcx, m(Rdi, (STACK + HOLE) as i32));
                self.a.store(at, Rcx);
                self.a.alui(Alu::Add, Rdi, HOLE as i32);
                self.a.push(Rdi);
                // read/write, private, anonymous, no swap reserved, a stack,
                // there and only there
                self.a.movi(Rsi, STACK);
                self.a.movi(Rdx, 3);
                self.a.movi(R10, 0x12_4022);
                self.a.movi(R8, -1);
                self.a.movi(R9, 0);
                self.sys(9);
                self.a.pop(Rdi);
                self.a.alu(Alu::Cmp, Rax, Rdi);
                self.a.jcc(Cc::E, placed);
                // EEXIST: something's there, the next place
                self.a.alui(Alu::Cmp, Rax, -17);
                self.a.jcc(Cc::E, next);
                self.a.alui(Alu::Cmp, Rax, -4096);
                self.a.jcc(Cc::A, oom);
                // somewhere else: a page that can't be touched at its bottom
                self.a.jmp(guard);
                self.a.bind(guard);
                self.a.mov(R8, Rax);
                self.a.mov(Rdi, R8);
                self.a.movi(Rsi, GUARD);
                self.a.movi(Rdx, 0);
                self.sys(10);
                self.a.mov(Rax, R8);
                self.a.bind(placed);
                self.a.mov(R8, Rax);
                self.a.pop(Rax);
                self.a.store(m(Rax, S_BASE), R8);
                // the first switch pops six (zero) registers and returns
                // into the worker
                self.a.lea(Rcx, rip(Target::Label(worker)));
                self.a.store(m(R8, STACK as i32 - 16), Rcx);
                self.a.lea(Rcx, m(R8, STACK as i32 - 64));
                self.a.store(m(Rax, S_SP), Rcx);
                self.a.ret();
            }
            Os::Windows => {
                // a fiber; Windows commits its stack as it grows
                self.a.movi(Rcx, 0);
                self.a.movi(Rdx, STACK);
                self.a.movi(R8, 0);
                self.a.lea(R9, rip(Target::Label(worker)));
                self.a.movi(R10, 0);
                self.win_call("CreateFiberEx", &[R10]);
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::E, oom);
                self.a.pop(Rcx);
                self.a.store(m(Rcx, S_SP), Rax);
                self.a.mov(Rax, Rcx);
                self.a.ret();
            }
        }
        self.a.bind(oom);
        self.panic_here("out of memory (too many tasks at once)");
    }

    fn rt_stack_free(&mut self) {
        // rdi = a parked stack (never the running one)
        self.a.push(Rdi);
        match self.os {
            Os::Linux => {
                self.a.load(Rdi, m(Rdi, S_BASE));
                self.a.movi(Rsi, STACK);
                self.sys(11);
            }
            Os::Windows => {
                self.a.load(Rcx, m(Rdi, S_SP));
                self.win_call("DeleteFiber", &[]);
            }
        }
        self.a.pop(Rdi);
        let free = self.rt_label(Rt::Free);
        self.a.jmp(free);
    }

    // ---------- time ----------

    fn rt_vdso_find(&mut self) {
        // rdi = the stack the program started with -> vdso_clock = the
        // vDSO's __vdso_clock_gettime (0 if there's none: the system call
        // is used). The vDSO is an ELF image: its dynamic symbols' section
        // names it, at the first loaded segment's address plus its value.
        let out = self.bss("vdso_clock", 8);
        let (env, aux, none, ph, sh, sym, next, cmp, found) =
            (self.a.label(), self.a.label(), self.a.label(), self.a.label(), self.a.label(), self.a.label(), self.a.label(), self.a.label(), self.a.label());
        // past argc, argv and its 0, then the environment and its 0
        self.a.load(Rcx, m(Rdi, 0));
        self.a.lea(Rdi, mi(Rdi, Rcx, 8, 16));
        self.a.bind(env);
        self.a.load(Rax, m(Rdi, 0));
        self.a.alui(Alu::Add, Rdi, 8);
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::Ne, env);
        // the auxiliary vector: AT_SYSINFO_EHDR (33) is the vDSO
        self.a.bind(aux);
        self.a.load(Rax, m(Rdi, 0));
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::E, none);
        self.a.alui(Alu::Cmp, Rax, 33);
        self.a.lea(Rdi, m(Rdi, 16));
        self.a.jcc(Cc::Ne, aux);
        self.a.load(R8, m(Rdi, -8));
        // r11 = where it's loaded minus the first PT_LOAD's address
        self.a.load(R10, m(R8, 0x20));
        self.a.alu(Alu::Add, R10, R8);
        self.a.load_u16(R9, m(R8, 0x38));
        self.a.bind(ph);
        self.a.test(R9, R9);
        self.a.jcc(Cc::E, none);
        self.a.load32(Rax, m(R10, 0));
        self.a.alui(Alu::Add, R10, 56);
        self.a.dec(R9);
        self.a.alui32(Alu::Cmp, Rax, 1);
        self.a.jcc(Cc::Ne, ph);
        self.a.mov(R11, R8);
        self.a.alu_m(Alu::Sub, R11, m(R10, 16 - 56));
        // the section of dynamic symbols (SHT_DYNSYM, 11) and its names
        self.a.load(R10, m(R8, 0x28));
        self.a.alu(Alu::Add, R10, R8);
        self.a.load_u16(R9, m(R8, 0x3C));
        self.a.bind(sh);
        self.a.test(R9, R9);
        self.a.jcc(Cc::E, none);
        self.a.load32(Rax, m(R10, 4));
        self.a.alui(Alu::Add, R10, 64);
        self.a.dec(R9);
        self.a.alui32(Alu::Cmp, Rax, 11);
        self.a.jcc(Cc::Ne, sh);
        // rsi = the symbols, rcx = their end, rdx = the names
        self.a.load(Rsi, m(R10, 24 - 64));
        self.a.alu(Alu::Add, Rsi, R8);
        self.a.load(Rcx, m(R10, 32 - 64));
        self.a.alu(Alu::Add, Rcx, Rsi);
        self.a.load32(Rax, m(R10, 40 - 64));
        self.a.shl_i(Rax, 6);
        self.a.alu_m(Alu::Add, Rax, m(R8, 0x28));
        self.a.load(Rdx, mi(R8, Rax, 1, 24));
        self.a.alu(Alu::Add, Rdx, R8);
        let name = "__vdso_clock_gettime";
        self.a.bind(sym);
        self.a.alu(Alu::Cmp, Rsi, Rcx);
        self.a.jcc(Cc::Ae, none);
        self.a.load32(R9, m(Rsi, 0));
        self.a.alu(Alu::Add, R9, Rdx);
        self.lea_lit(Rdi, name);
        self.a.movi(R10, 0);
        self.a.bind(cmp);
        self.a.load_u8(Rax, mi(R9, R10, 1, 0));
        self.a.alui(Alu::Cmp, R10, name.len() as i32);
        self.a.jcc(Cc::E, found);
        self.a.load_u8(R8, mi(Rdi, R10, 1, 0));
        self.a.alu(Alu::Cmp, Rax, R8);
        self.a.jcc(Cc::Ne, next);
        self.a.inc(R10);
        self.a.jmp(cmp);
        self.a.bind(found);
        // the whole name (it ends there), and a function's
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::Ne, next);
        self.a.load(Rax, m(Rsi, 8));
        self.a.alu(Alu::Add, Rax, R11);
        self.a.store(out, Rax);
        self.a.ret();
        self.a.bind(next);
        self.a.alui(Alu::Add, Rsi, 24);
        self.a.jmp(sym);
        self.a.bind(none);
        self.a.movi(Rax, 0);
        self.a.store(out, Rax);
        self.a.ret();
    }

    fn rt_clock_ns(&mut self) {
        // -> rax = a steady clock in nanoseconds
        match self.os {
            Os::Linux => {
                // clock_gettime(CLOCK_MONOTONIC): the vDSO's, called like C
                // (an aligned stack; it may change the caller-saved
                // registers, which every runtime call may), or else the
                // system call
                let vd = self.bss("vdso_clock", 8);
                let sys = self.a.label();
                self.a.load(Rax, vd);
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::E, sys);
                self.a.push(Rbx);
                self.a.mov(Rbx, Rsp);
                self.a.alui(Alu::And, Rsp, -16);
                self.a.alui(Alu::Sub, Rsp, 16);
                self.a.movi(Rdi, 1);
                self.a.mov(Rsi, Rsp);
                self.a.call_r(Rax);
                self.a.load(Rax, m(Rsp, 0));
                self.a.imul_i(Rax, Rax, 1_000_000_000);
                self.a.alu_m(Alu::Add, Rax, m(Rsp, 8));
                self.a.mov(Rsp, Rbx);
                self.a.pop(Rbx);
                self.a.ret();
                self.a.bind(sys);
                self.a.alui(Alu::Sub, Rsp, 24);
                self.a.movi(Rdi, 1);
                self.a.mov(Rsi, Rsp);
                self.sys(228);
                self.a.load(Rax, m(Rsp, 0));
                self.a.imul_i(Rax, Rax, 1_000_000_000);
                self.a.alu_m(Alu::Add, Rax, m(Rsp, 8));
                self.a.alui(Alu::Add, Rsp, 24);
                self.a.ret();
            }
            Os::Windows => {
                // counter * 10^9 / frequency, through 128 bits
                // (the counter on the stack: threads read the clock at once)
                let qpf = self.bss("qpf", 8);
                self.a.push(Rax);
                self.a.mov(Rcx, Rsp);
                self.win_call("QueryPerformanceCounter", &[]);
                self.a.pop(Rax);
                self.a.movi(Rcx, 1_000_000_000);
                self.a.mul(Rcx);
                self.a.load(Rcx, qpf);
                self.a.div(Rcx);
                self.a.ret();
            }
        }
    }

    fn rt_wait_ms(&mut self) {
        // rdi = milliseconds: below 0 counts as 0, huge as forever
        let ns = self.rt_label(Rt::WaitNs);
        let pos = self.a.label();
        let big = self.a.label();
        self.a.test(Rdi, Rdi);
        self.a.jcc(Cc::G, pos);
        self.a.movi(Rdi, 0);
        self.a.jmp(ns);
        self.a.bind(pos);
        self.a.movi(Rax, i64::MAX / 1_000_000);
        self.a.alu(Alu::Cmp, Rdi, Rax);
        self.a.jcc(Cc::G, big);
        self.a.imul_i(Rdi, Rdi, 1_000_000);
        self.a.jmp(ns);
        self.a.bind(big);
        self.a.movi(Rdi, i64::MAX);
        self.a.jmp(ns);
    }

    /// rax = now + rdi, stopping at the largest time instead of wrapping.
    fn deadline(&mut self) {
        self.a.push(Rdi);
        self.call_rt(Rt::ClockNs);
        self.a.pop(Rdi);
        let ok = self.a.label();
        self.a.alu(Alu::Add, Rax, Rdi);
        self.a.jcc(Cc::No, ok);
        self.a.movi(Rax, i64::MAX);
        self.a.bind(ok);
    }

    fn rt_wait_ns(&mut self) {
        // rdi = nanoseconds; other tasks run meanwhile. 0 lets the tasks
        // that can run go first. (A thread just sleeps: tasks are the
        // program's own thread's.)
        let back = self.a.label();
        let alone = self.a.label();
        if self.uses_rt(Rt::TaskSpawn) {
            if self.threads {
                let main = self.bss("main_block", crate::threads::SIZE as u32);
                self.thread_block(Rax);
                self.a.lea(Rcx, main);
                self.a.alu(Alu::Cmp, Rax, Rcx);
                self.a.jcc(Cc::Ne, alone);
            }
            let head = self.bss("rq_head", 8);
            let n = self.bss("t_heap_n", 8);
            let cur = self.bss("t_cur", 8);
            let busy = self.a.label();
            let turn = self.a.label();
            self.a.alui_m(Alu::Cmp, head, 0);
            self.a.jcc(Cc::Ne, busy);
            self.a.alui_m(Alu::Cmp, n, 0);
            self.a.jcc(Cc::E, alone);
            self.a.bind(busy);
            self.a.test(Rdi, Rdi);
            self.a.jcc(Cc::Le, turn);
            self.deadline();
            self.a.load(Rdi, cur);
            self.a.store(m(Rdi, T_DL), Rax);
            self.call_rt(Rt::HeapPush);
            let s = self.rt_label(Rt::Schedule);
            self.a.jmp(s);
            self.a.bind(turn);
            self.a.load(Rdi, cur);
            self.call_rt(Rt::ReadyPush);
            self.a.jmp(s);
        }
        // nothing else can run: just sleep
        self.a.bind(alone);
        self.a.test(Rdi, Rdi);
        self.a.jcc(Cc::Le, back);
        self.deadline();
        self.a.mov(Rdi, Rax);
        let sl = self.rt_label(Rt::SleepUntil);
        self.a.jmp(sl);
        self.a.bind(back);
        self.a.ret();
    }

    fn rt_sleep_until(&mut self) {
        // rdi = deadline on the ClockNs clock. The OS sleeps until a bit
        // before it (by how late the OS has been waking up lately) and the
        // rest is spun, so even wait(0.1) ends within microseconds.
        let late = self.bss("sleep_late", 8);
        let done = self.a.label();
        let spin = self.a.label();
        let lower = self.a.label();
        let upd = self.a.label();
        let pos = self.a.label();
        let ok = self.a.label();
        self.a.push(Rbx);
        self.a.push(R12);
        self.a.mov(Rbx, Rdi);
        let top = self.a.here();
        self.call_rt(Rt::ClockNs);
        self.a.mov(Rcx, Rbx);
        self.a.alu(Alu::Sub, Rcx, Rax);
        self.a.jcc(Cc::Le, done);
        self.a.alu_m(Alu::Cmp, Rcx, late);
        self.a.jcc(Cc::Le, spin);
        self.a.mov(R12, Rbx);
        self.a.alu_m(Alu::Sub, R12, late);
        self.os_sleep();
        // how late the OS woke up; the estimate rises fast and falls slowly
        self.call_rt(Rt::ClockNs);
        self.a.alu(Alu::Sub, Rax, R12);
        self.a.load(Rcx, late);
        self.a.alu(Alu::Sub, Rax, Rcx);
        self.a.jcc(Cc::L, lower);
        self.a.sar_i(Rax, 2);
        self.a.jmp(upd);
        self.a.bind(lower);
        self.a.sar_i(Rax, 4);
        self.a.bind(upd);
        self.a.alu(Alu::Add, Rax, Rcx);
        self.a.jcc(Cc::Ns, pos);
        self.a.movi(Rax, 0);
        self.a.bind(pos);
        self.a.alui(Alu::Cmp, Rax, LATE_MAX);
        self.a.jcc(Cc::Le, ok);
        self.a.movi(Rax, LATE_MAX as i64);
        self.a.bind(ok);
        self.a.store(late, Rax);
        self.a.jmp(top);
        self.a.bind(spin);
        self.a.pause();
        self.a.jmp(top);
        self.a.bind(done);
        self.a.pop(R12);
        self.a.pop(Rbx);
        self.a.ret();
    }

    /// rax = a new waitable timer: a high-resolution one (Windows 10 1803
    /// and later), or a plain one.
    pub(crate) fn new_timer(&mut self) {
        let ok = self.a.label();
        for flags in [2, 0] {
            self.a.movi(Rcx, 0);
            self.a.movi(Rdx, 0);
            self.a.movi(R8, flags);
            self.a.movi(R9, 0x1F_0003);
            self.win_call("CreateWaitableTimerExW", &[]);
            self.a.test(Rax, Rax);
            self.a.jcc(Cc::Ne, ok);
        }
        self.a.bind(ok);
    }

    /// Sleeps until r12 on the ClockNs clock (rax = now). Keeps rbx, r12.
    fn os_sleep(&mut self) {
        match self.os {
            Os::Linux => {
                // clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME)
                self.a.alui(Alu::Sub, Rsp, 24);
                self.a.mov(Rax, R12);
                self.a.movi(Rdx, 0);
                self.a.movi(Rcx, 1_000_000_000);
                self.a.div(Rcx);
                self.a.store(m(Rsp, 0), Rax);
                self.a.store(m(Rsp, 8), Rdx);
                let again = self.a.here();
                self.a.movi(Rdi, 1);
                self.a.movi(Rsi, 1);
                self.a.mov(Rdx, Rsp);
                self.a.movi(R10, 0);
                self.sys(230);
                // a signal cut it short: sleep on
                self.a.alui(Alu::Cmp, Rax, -4);
                self.a.jcc(Cc::E, again);
                self.a.alui(Alu::Add, Rsp, 24);
            }
            Os::Windows => {
                // a waitable timer, relative time in 100 ns units (negative);
                // on the stack: the time, then the timer
                self.a.mov(Rcx, R12);
                self.a.alu(Alu::Sub, Rcx, Rax);
                self.a.mov(Rax, Rcx);
                self.a.movi(Rdx, 0);
                self.a.movi(Rcx, 100);
                self.a.div(Rcx);
                self.a.neg(Rax);
                self.a.push(Rax);
                if self.threads {
                    // the running thread's own (threads sleep at once)
                    let have = self.a.label();
                    self.thread_block(Rcx);
                    self.a.load(Rax, m(Rcx, crate::threads::TIMER));
                    self.a.test(Rax, Rax);
                    self.a.jcc(Cc::Ne, have);
                    self.new_timer();
                    self.thread_block(Rcx);
                    self.a.store(m(Rcx, crate::threads::TIMER), Rax);
                    self.a.bind(have);
                } else {
                    let timer = self.bss("w_timer", 8);
                    self.a.load(Rax, timer);
                }
                self.a.push(Rax);
                self.a.mov(Rcx, Rax);
                self.a.lea(Rdx, m(Rsp, 8));
                self.a.movi(R8, 0);
                self.a.movi(R9, 0);
                self.a.movi(R10, 0);
                self.a.movi(R11, 0);
                self.win_call("SetWaitableTimer", &[R10, R11]);
                self.a.load(Rcx, m(Rsp, 0));
                self.a.movi(Rdx, 0xFFFF_FFFF);
                self.win_call("WaitForSingleObject", &[]);
                self.a.alui(Alu::Add, Rsp, 16);
            }
        }
    }
}

fn plus(mm: Mem, d: i32) -> Mem {
    Mem { disp: mm.disp + d, ..mm }
}
