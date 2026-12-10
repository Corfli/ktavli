// term: running commands, linked in only when used.
//
// term.run(cmd) runs a command where the program prints, and gives back
// its exit code. A term value's run(cmd) keeps everything the command
// prints (stdout and stderr) in that value's output instead; the prelude
// in main.rs does that with TermCapture and TermCode. Linux: fork, then
// /bin/sh -c in the child, with a pipe when the output is kept. Windows:
// CreateProcessW running cmd /d /s /c "...", with a pipe the same way.
// A command that can't start gives 127. While it runs, the program (and
// its other tasks) wait.

use crate::codegen::{Gen, Os, Rt};
use crate::x86::*;

/// Bytes read from the command at a time.
const CHUNK: i64 = 65536;

fn at(mm: Mem, d: i32) -> Mem {
    Mem { disp: mm.disp + d, ..mm }
}

impl<'a> Gen<'a> {
    pub(crate) fn emit_term_rt(&mut self, r: Rt) {
        match r {
            Rt::TermExec => self.rt_term_exec(),
            Rt::TermRun => {
                // rdi, rsi = command -> rax = its exit code
                self.a.movi(Rdx, 0);
                let l = self.rt_label(Rt::TermExec);
                self.a.jmp(l);
            }
            Rt::TermCapture => {
                // rdi, rsi = command -> rax, rdx = what it printed (a heap
                // string); its exit code waits in term_code for TermCode
                let sb = self.bss("term_sb", 24);
                let code = self.bss("term_code", 8);
                self.a.movi(Rdx, 1);
                self.call_rt(Rt::TermExec);
                self.a.store(code, Rax);
                self.a.lea(Rdi, sb);
                self.call_rt(Rt::SbFinish);
                // its bytes are the string now; the next one starts empty
                self.a.movi(Rcx, 0);
                for k in 0..3 {
                    self.a.store(at(sb, 8 * k), Rcx);
                }
                self.a.ret();
            }
            Rt::TermCode => {
                let code = self.bss("term_code", 8);
                self.a.load(Rax, code);
                self.a.ret();
            }
            _ => unreachable!(),
        }
    }

    fn rt_term_exec(&mut self) {
        // rdi, rsi = command, rdx = 1 to keep what it prints in term_sb
        // -> rax = its exit code
        for r in [Rbx, R12, R13, R14, R15] {
            self.a.push(r);
        }
        self.a.mov(R12, Rdx);
        self.a.mov(R13, Rdi);
        self.a.mov(R14, Rsi);
        // the command gets the terminal as it normally is
        if self.uses_rt(Rt::Key) {
            self.call_rt(Rt::KeyRestore);
        }
        match self.os {
            Os::Linux => self.term_exec_linux(),
            Os::Windows => self.term_exec_windows(),
        }
        self.a.mov(Rax, R14);
        for r in [R15, R14, R13, R12, Rbx] {
            self.a.pop(r);
        }
        self.a.ret();
    }

    /// The output read from `fd` (a 32-bit value at `fdm`) into term_sb
    /// until the other end closes.
    fn term_read_linux(&mut self, fdm: Mem) {
        let sb = self.bss("term_sb", 24);
        let buf = self.bss("filebuf", CHUNK as u32);
        let (top, done) = (self.a.label(), self.a.label());
        self.a.bind(top);
        self.a.load32(Rdi, fdm);
        self.a.lea(Rsi, buf);
        self.a.movi(Rdx, CHUNK);
        self.sys(0);
        self.a.alui(Alu::Cmp, Rax, -4);
        self.a.jcc(Cc::E, top);
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::Le, done);
        self.a.lea(Rdi, sb);
        self.a.lea(Rsi, buf);
        self.a.mov(Rdx, Rax);
        self.call_rt(Rt::SbAppend);
        self.a.jmp(top);
        self.a.bind(done);
    }

    fn term_exec_linux(&mut self) {
        // r13, r14 = command, r12 = keep the output -> r14 = exit code.
        // On the stack: the pipe's two fds, the wait status, then argv:
        // "/bin/sh", "-c", the command, 0.
        let start_sp = self.bss("start_sp", 8);
        let (no_pipe, parent, child_done, signaled, got) = (self.a.label(), self.a.label(), self.a.label(), self.a.label(), self.a.label());
        self.a.mov(Rdi, R13);
        self.a.mov(Rsi, R14);
        self.call_rt(Rt::FilePath);
        self.a.mov(Rbx, Rax);
        self.a.alui(Alu::Sub, Rsp, 48);
        self.lea_lit(Rax, "/bin/sh\0");
        self.a.store(m(Rsp, 16), Rax);
        self.lea_lit(Rax, "-c\0");
        self.a.store(m(Rsp, 24), Rax);
        self.a.store(m(Rsp, 32), Rbx);
        self.a.movi(Rax, 0);
        self.a.store(m(Rsp, 40), Rax);
        self.a.store(m(Rsp, 8), Rax);
        // pipe2(fds, O_CLOEXEC): the child's copies close when it runs sh
        self.a.test(R12, R12);
        self.a.jcc(Cc::E, no_pipe);
        self.a.mov(Rdi, Rsp);
        self.a.movi(Rsi, 0x80000);
        self.sys(293);
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::E, no_pipe);
        self.a.movi(R12, 0);
        self.a.bind(no_pipe);
        self.sys(57);
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::Ne, parent);
        // the child: its output into the pipe, then sh in its place
        let exec = self.a.label();
        self.a.test(R12, R12);
        self.a.jcc(Cc::E, exec);
        for fd in [1, 2] {
            self.a.load32(Rdi, m(Rsp, 4));
            self.a.movi(Rsi, fd);
            self.sys(33);
        }
        self.a.bind(exec);
        // envp is after argv on the stack the program started with
        self.a.load(Rax, start_sp);
        self.a.load(Rcx, m(Rax, 0));
        self.a.lea(Rdx, mi(Rax, Rcx, 8, 16));
        self.lea_lit(Rdi, "/bin/sh\0");
        self.a.lea(Rsi, m(Rsp, 16));
        self.sys(59);
        self.a.movi(Rdi, 127);
        self.sys(231);
        // the parent; a fork that failed (rax < 0) counts as 127
        self.a.bind(parent);
        self.a.mov(R13, Rax);
        self.a.movi(R14, 127);
        self.a.test(R13, R13);
        self.a.jcc(Cc::S, child_done);
        let no_read = self.a.label();
        self.a.test(R12, R12);
        self.a.jcc(Cc::E, no_read);
        self.a.load32(Rdi, m(Rsp, 4));
        self.sys(3);
        self.term_read_linux(m(Rsp, 0));
        self.a.load32(Rdi, m(Rsp, 0));
        self.sys(3);
        self.a.bind(no_read);
        // wait4(pid, &status, 0, 0), again if a signal cut it short
        let wait = self.a.here();
        self.a.mov(Rdi, R13);
        self.a.lea(Rsi, m(Rsp, 8));
        self.a.movi(Rdx, 0);
        self.a.movi(R10, 0);
        self.sys(61);
        self.a.alui(Alu::Cmp, Rax, -4);
        self.a.jcc(Cc::E, wait);
        // exited: its code; killed by a signal: 128 + the signal
        self.a.load32(Rax, m(Rsp, 8));
        self.a.mov(Rcx, Rax);
        self.a.alui(Alu::And, Rcx, 0x7f);
        self.a.jcc(Cc::Ne, signaled);
        self.a.shr_i(Rax, 8);
        self.a.alui(Alu::And, Rax, 0xff);
        self.a.mov(R14, Rax);
        self.a.jmp(got);
        self.a.bind(signaled);
        self.a.lea(R14, m(Rcx, 128));
        self.a.bind(got);
        self.a.bind(child_done);
        self.a.mov(Rdi, Rbx);
        self.call_rt(Rt::Free);
        self.a.alui(Alu::Add, Rsp, 48);
    }

    fn term_exec_windows(&mut self) {
        // r13, r14 = command, r12 = keep the output -> r14 = exit code.
        // The command line is cmd.exe /d /s /c "command" in UTF-16 (with
        // /s, cmd takes off just the outer quotes, so the command's own
        // stay as they are).
        let sb = self.bss("term_sb", 24);
        let buf = self.bss("filebuf", CHUNK as u32);
        let handles = self.bss("handles", 24);
        self.a.alui(Alu::Sub, Rsp, 32);
        self.a.movi(Rax, 0);
        for k in 0..3 {
            self.a.store(m(Rsp, 8 * k), Rax);
        }
        let prefix = "cmd.exe /d /s /c \"";
        self.a.lea(Rdi, m(Rsp, 0));
        self.lea_lit(Rsi, prefix);
        self.a.movi(Rdx, prefix.len() as i64);
        self.call_rt(Rt::SbAppend);
        self.a.lea(Rdi, m(Rsp, 0));
        self.a.mov(Rsi, R13);
        self.a.mov(Rdx, R14);
        self.call_rt(Rt::SbAppend);
        self.a.lea(Rdi, m(Rsp, 0));
        self.lea_lit(Rsi, "\"");
        self.a.movi(Rdx, 1);
        self.call_rt(Rt::SbAppend);
        self.a.lea(Rdi, m(Rsp, 0));
        self.call_rt(Rt::SbFinish);
        self.a.mov(R15, Rax);
        self.a.mov(Rdi, Rax);
        self.a.mov(Rsi, Rdx);
        self.call_rt(Rt::FilePath);
        self.a.mov(Rbx, Rax);
        self.a.mov(Rdi, R15);
        self.call_rt(Rt::Free);
        self.a.alui(Alu::Add, Rsp, 32);

        // 0 SECURITY_ATTRIBUTES (24), 24 the pipe's read end, 32 its write
        // end, 40 STARTUPINFOW (104), 144 PROCESS_INFORMATION (24),
        // 168 bytes read, 176 the exit code
        const SA: i32 = 0;
        const RD: i32 = 24;
        const WR: i32 = 32;
        const SI: i32 = 40;
        const PI: i32 = 144;
        const NREAD: i32 = 168;
        const CODE: i32 = 176;
        self.a.alui(Alu::Sub, Rsp, 192);
        self.a.mov(Rdi, Rsp);
        self.a.movi(Rcx, 192);
        self.a.movi(Rax, 0);
        self.a.rep_stosb();
        self.a.store32_imm(m(Rsp, SI), 104);
        let (create, started, failed) = (self.a.label(), self.a.label(), self.a.label());
        self.a.test(R12, R12);
        self.a.jcc(Cc::E, create);
        // an inheritable pipe; the child gets its write end as stdout and
        // stderr, and the read end stays only ours
        self.a.store32_imm(m(Rsp, SA), 24);
        self.a.store32_imm(m(Rsp, SA + 16), 1);
        self.a.lea(Rcx, m(Rsp, RD));
        self.a.lea(Rdx, m(Rsp, WR));
        self.a.lea(R8, m(Rsp, SA));
        self.a.movi(R9, 0);
        self.win_call("CreatePipe", &[]);
        let piped = self.a.label();
        self.a.test32(Rax, Rax);
        self.a.jcc(Cc::Ne, piped);
        self.a.movi(R12, 0);
        self.a.jmp(create);
        self.a.bind(piped);
        self.a.load(Rcx, m(Rsp, RD));
        self.a.movi(Rdx, 1);
        self.a.movi(R8, 0);
        self.win_call("SetHandleInformation", &[]);
        self.a.store32_imm(m(Rsp, SI + 60), 0x100);
        self.a.load(Rax, handles);
        self.a.store(m(Rsp, SI + 80), Rax);
        self.a.load(Rax, m(Rsp, WR));
        self.a.store(m(Rsp, SI + 88), Rax);
        self.a.store(m(Rsp, SI + 96), Rax);
        self.a.bind(create);
        self.a.movi(Rcx, 0);
        self.a.mov(Rdx, Rbx);
        self.a.movi(R8, 0);
        self.a.movi(R9, 0);
        self.a.mov(R10, R12);
        self.a.movi(R11, 0);
        self.a.lea(Rax, m(Rsp, SI));
        self.a.lea(Rsi, m(Rsp, PI));
        self.win_call("CreateProcessW", &[R10, R11, R11, R11, Rax, Rsi]);
        self.a.test32(Rax, Rax);
        self.a.jcc(Cc::Ne, started);
        // it couldn't start: the pipe goes, the code is 127
        self.a.movi(R14, 127);
        let no_pipe = self.a.label();
        self.a.test(R12, R12);
        self.a.jcc(Cc::E, no_pipe);
        for h in [RD, WR] {
            self.a.load(Rcx, m(Rsp, h));
            self.win_call("CloseHandle", &[]);
        }
        self.a.bind(no_pipe);
        self.a.jmp(failed);

        self.a.bind(started);
        let no_read = self.a.label();
        self.a.test(R12, R12);
        self.a.jcc(Cc::E, no_read);
        // our copy of the write end goes, so the read ends when the
        // command does
        self.a.load(Rcx, m(Rsp, WR));
        self.win_call("CloseHandle", &[]);
        let (top, done) = (self.a.label(), self.a.label());
        self.a.bind(top);
        self.a.load(Rcx, m(Rsp, RD));
        self.a.lea(Rdx, buf);
        self.a.movi(R8, CHUNK);
        self.a.lea(R9, m(Rsp, NREAD));
        self.a.movi(R10, 0);
        self.win_call("ReadFile", &[R10]);
        self.a.test32(Rax, Rax);
        self.a.jcc(Cc::E, done);
        self.a.load32(Rdx, m(Rsp, NREAD));
        self.a.test(Rdx, Rdx);
        self.a.jcc(Cc::E, done);
        self.a.lea(Rdi, sb);
        self.a.lea(Rsi, buf);
        self.call_rt(Rt::SbAppend);
        self.a.jmp(top);
        self.a.bind(done);
        self.a.load(Rcx, m(Rsp, RD));
        self.win_call("CloseHandle", &[]);
        self.a.bind(no_read);
        self.a.load(Rcx, m(Rsp, PI));
        self.a.movi(Rdx, 0xFFFF_FFFF);
        self.win_call("WaitForSingleObject", &[]);
        self.a.load(Rcx, m(Rsp, PI));
        self.a.lea(Rdx, m(Rsp, CODE));
        self.win_call("GetExitCodeProcess", &[]);
        // as an int: a crash's 0xC0000005 comes out negative
        self.a.load32(R14, m(Rsp, CODE));
        self.a.movsxd(R14, R14);
        for h in [PI, PI + 8] {
            self.a.load(Rcx, m(Rsp, h));
            self.win_call("CloseHandle", &[]);
        }
        self.a.bind(failed);
        self.a.mov(Rdi, Rbx);
        self.call_rt(Rt::Free);
        self.a.alui(Alu::Add, Rsp, 192);
    }
}
