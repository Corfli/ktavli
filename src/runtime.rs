// The built-in routines programs call (written straight in machine code, and
// only included when a program uses them).
//
// Calling convention between generated code and these routines:
//   arguments rdi, rsi, rdx, rcx, r8, r9; results rax (+ rdx, rcx)
//   may change rax rcx rdx rsi rdi r8-r11; keep rbx rbp r12-r15.
//
// Heap blocks start with an 8-byte header holding k (the block is 1<<k bytes);
// the pointer handed out is just after it. Freed blocks go on a list per k.

use crate::codegen::{Gen, Os, Rt};
use crate::x86::*;

const ARENA: i64 = 1 << 20;
/// Arenas after the first (Linux): one huge page each.
const BIG_ARENA: i64 = 2 << 20;
pub(crate) const INBUF: i64 = 4096;

fn plus(mm: Mem, d: i32) -> Mem {
    Mem { disp: mm.disp + d, ..mm }
}

fn key(s: &str) -> i64 {
    s.bytes().rev().fold(0i64, |k, b| (k << 8) | b as i64)
}

impl<'a> Gen<'a> {
    pub(crate) fn emit_rt(&mut self, r: Rt) {
        match r {
            Rt::Write => self.rt_write(),
            Rt::Bidi => self.rt_bidi(),
            Rt::Panic => {
                // rdi = message, rsi = length
                self.a.mov(Rdx, Rsi);
                self.a.mov(Rsi, Rdi);
                self.a.movi(Rdi, 2);
                self.call_rt(Rt::Write);
                self.exit_code(1);
            }
            Rt::Exit => {
                // rax = the exit code; the terminal goes back first if
                // key() changed it
                if self.uses_rt(Rt::Key) || self.prog.screen {
                    self.a.push(Rax);
                    if self.uses_rt(Rt::Key) {
                        self.call_rt(Rt::KeyRestore);
                    }
                    if self.prog.screen {
                        self.call_rt(Rt::ScreenRestore);
                    }
                    self.a.pop(Rax);
                }
                match self.os {
                    Os::Linux => {
                        self.a.mov(Rdi, Rax);
                        self.sys(231);
                    }
                    Os::Windows => {
                        self.a.mov(Rcx, Rax);
                        self.win_call("ExitProcess", &[]);
                    }
                }
            }
            Rt::ScreenRestore => {
                let restore = "\x1b[0m\x1b[?25h";
                let done = self.a.label();
                match self.os {
                    Os::Linux => {
                        let tmp = self.bss("termios_tmp", 64);
                        self.a.movi(Rdi, 1);
                        self.a.movi(Rsi, 0x5401);
                        self.a.lea(Rdx, tmp);
                        self.sys(16);
                        self.a.test(Rax, Rax);
                        self.a.jcc(Cc::Ne, done);
                    }
                    Os::Windows => {
                        let handles = self.bss("handles", 24);
                        let tmp = self.bss("tmp32", 8);
                        self.a.load(Rcx, plus(handles, 8));
                        self.a.lea(Rdx, tmp);
                        self.win_call("GetConsoleMode", &[]);
                        self.a.test32(Rax, Rax);
                        self.a.jcc(Cc::E, done);
                    }
                }
                self.a.movi(Rdi, 1);
                self.lea_lit(Rsi, restore);
                self.a.movi(Rdx, restore.len() as i64);
                self.call_rt(Rt::Write);
                self.a.bind(done);
                self.a.ret();
            }
            Rt::IndexError => {
                // rdi = index, rsi = the list's length, rdx, rcx = the place
                // (text): writes the error and stops
                self.a.alui(Alu::Sub, Rsp, 56);
                self.a.store(m(Rsp, 24), Rsi);
                self.a.store(m(Rsp, 32), Rdx);
                self.a.store(m(Rsp, 40), Rcx);
                self.a.store(m(Rsp, 48), Rdi);
                self.a.movi(Rax, 0);
                for k in 0..3 {
                    self.a.store(m(Rsp, 8 * k), Rax);
                }
                self.sb_lit(Rsp, crate::he_runtime::word("error: index "));
                self.a.mov(Rdi, Rsp);
                self.a.load(Rsi, m(Rsp, 48));
                self.a.movi(Rdx, 1);
                self.call_rt(Rt::SbInt);
                // "(length 5: indexes go 0 to 4)", or "(it's empty)"
                let empty = self.a.label();
                let said = self.a.label();
                self.sb_lit(Rsp, crate::he_runtime::word(" is outside the list ("));
                self.a.load(Rax, m(Rsp, 24));
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::E, empty);
                self.sb_lit(Rsp, crate::he_runtime::word("length "));
                self.a.mov(Rdi, Rsp);
                self.a.load(Rsi, m(Rsp, 24));
                self.a.movi(Rdx, 0);
                self.call_rt(Rt::SbInt);
                self.sb_lit(Rsp, crate::he_runtime::word(": indexes go 0 to "));
                self.a.mov(Rdi, Rsp);
                self.a.load(Rsi, m(Rsp, 24));
                self.a.alui(Alu::Sub, Rsi, 1);
                self.a.movi(Rdx, 0);
                self.call_rt(Rt::SbInt);
                self.a.jmp(said);
                self.a.bind(empty);
                self.sb_lit(Rsp, crate::he_runtime::word("it's empty"));
                self.a.bind(said);
                self.sb_lit(Rsp, ")\n");
                self.a.mov(Rdi, Rsp);
                self.a.load(Rsi, m(Rsp, 32));
                self.a.load(Rdx, m(Rsp, 40));
                self.call_rt(Rt::SbAppend);
                self.a.mov(Rdi, Rsp);
                self.call_rt(Rt::SbFinish);
                self.a.mov(Rsi, Rax);
                self.a.movi(Rdi, 2);
                self.call_rt(Rt::Write);
                self.exit_code(1);
            }
            Rt::OsAlloc => self.rt_os_alloc(),
            Rt::Alloc => self.rt_alloc(),
            Rt::Grow => self.rt_grow(),
            Rt::Free => self.rt_free(),
            Rt::WipeFree => {
                let done = self.a.label();
                self.a.test(Rdi, Rdi);
                self.a.jcc(Cc::E, done);
                self.a.load(Rcx, m(Rdi, -8));
                self.a.test(Rcx, Rcx);
                self.a.jcc(Cc::E, done);
                self.a.push(Rdi);
                self.a.shr_i(Rcx, 8);
                self.a.alui(Alu::Sub, Rcx, 8);
                self.a.movi(Rax, 0);
                self.a.rep_stosb();
                self.a.pop(Rdi);
                let free = self.rt_label(Rt::Free);
                self.a.jmp(free);
                self.a.bind(done);
                self.a.ret();
            }
            Rt::StrCopy => {
                // rdi, rsi = string -> rax, rdx = a copy this caller owns
                let heap = self.a.label();
                let empty = self.a.label();
                self.a.mov(Rax, Rdi);
                self.a.mov(Rdx, Rsi);
                self.a.test(Rsi, Rsi);
                self.a.jcc(Cc::E, empty);
                self.a.alui_m(Alu::Cmp, m(Rdi, -8), 0);
                self.a.jcc(Cc::Ne, heap);
                self.a.ret();
                self.a.bind(heap);
                self.a.push(Rdi);
                self.a.push(Rsi);
                self.a.mov(Rdi, Rsi);
                self.call_rt(Rt::Alloc);
                self.a.pop(Rcx);
                self.a.pop(Rsi);
                self.a.push(Rax);
                self.a.push(Rcx);
                self.a.mov(Rdi, Rax);
                self.a.rep_movsb();
                self.a.pop(Rdx);
                self.a.pop(Rax);
                self.a.ret();
                self.a.bind(empty);
                self.lea_lit(Rax, "");
                self.a.ret();
            }
            Rt::SbAppend => self.rt_sb_append(),
            Rt::SbInt => self.rt_sb_int(),
            Rt::SbHex => self.rt_sb_hex(),
            Rt::SbChar => self.rt_sb_char(),
            Rt::SbAdopt => {
                // rdi = builder, rsi, rdx = a string its owner hands over:
                // the builder goes on from it, with what its block can hold
                // (0 for a literal or "", so the first append copies it)
                let done = self.a.label();
                self.a.store(m(Rdi, 0), Rsi);
                self.a.store(m(Rdi, 8), Rdx);
                self.a.movi(Rax, 0);
                self.a.test(Rsi, Rsi);
                self.a.jcc(Cc::E, done);
                self.a.load(Rax, m(Rsi, -8));
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::E, done);
                self.a.shr_i(Rax, 8);
                self.a.alui(Alu::Sub, Rax, 8);
                self.a.bind(done);
                self.a.store(m(Rdi, 16), Rax);
                self.a.ret();
            }
            Rt::SbFinish => {
                // rdi = builder -> rax, rdx
                let empty = self.a.label();
                self.a.load(Rdx, m(Rdi, 8));
                self.a.test(Rdx, Rdx);
                self.a.jcc(Cc::E, empty);
                self.a.load(Rax, m(Rdi, 0));
                self.a.ret();
                self.a.bind(empty);
                self.lea_lit(Rax, "");
                self.a.ret();
            }
            Rt::StrEq => {
                // (rdi, rsi) == (rdx, rcx) -> eax; the lengths are checked first
                let no = self.a.label();
                self.a.alu(Alu::Cmp, Rsi, Rcx);
                self.a.jcc(Cc::Ne, no);
                self.a.mov(Rcx, Rsi);
                self.a.mov(Rsi, Rdi);
                self.a.mov(Rdi, Rdx);
                self.a.repe_cmpsb();
                self.a.jcc(Cc::Ne, no);
                self.a.movi(Rax, 1);
                self.a.ret();
                self.a.bind(no);
                self.a.movi(Rax, 0);
                self.a.ret();
            }
            Rt::StrChars => {
                // rdi, rsi -> rax = number of letters (UTF-8 lead bytes)
                let done = self.a.label();
                let skip = self.a.label();
                self.a.movi(Rax, 0);
                self.a.test(Rsi, Rsi);
                self.a.jcc(Cc::E, done);
                let top = self.a.here();
                self.a.load_u8(Rcx, m(Rdi, 0));
                self.a.alui32(Alu::And, Rcx, 0xC0);
                self.a.alui32(Alu::Cmp, Rcx, 0x80);
                self.a.jcc(Cc::E, skip);
                self.a.inc(Rax);
                self.a.bind(skip);
                self.a.inc(Rdi);
                self.a.dec(Rsi);
                self.a.jcc(Cc::Ne, top);
                self.a.bind(done);
                self.a.ret();
            }
            Rt::Refill => self.rt_refill(),
            Rt::ReadLine => self.rt_read_line(),
            Rt::ParseInt => self.rt_parse_int(),
            Rt::Input => self.rt_input(),
            Rt::EchoOff => self.rt_echo_off(),
            Rt::EchoOn => self.rt_echo_on(),
            Rt::SigInt => {
                // Ctrl+C during input.secret or after key(): give the
                // terminal back the way it was
                if self.uses_rt(Rt::Key) {
                    self.call_rt(Rt::KeyRestore);
                }
                if self.prog.screen {
                    self.call_rt(Rt::ScreenRestore);
                }
                let flag = self.bss("echo_off", 8);
                let skip = self.a.label();
                self.a.alui_m(Alu::Cmp, flag, 0);
                self.a.jcc(Cc::E, skip);
                self.restore_termios();
                self.a.bind(skip);
                self.a.movi(Rdi, 1);
                self.lea_lit(Rsi, "\n");
                self.a.movi(Rdx, 1);
                self.sys(1);
                self.a.movi(Rdi, 130);
                self.sys(231);
            }
            Rt::SigReturn => self.sys(15),
            Rt::StackOverflow => {
                let text = self.overflow.clone();
                if self.os == Os::Windows {
                    // (rcx = EXCEPTION_POINTERS: only a stack overflow,
                    // 0xC00000FD; anything else goes on to the next handler)
                    let pass = self.a.label();
                    self.a.load(Rax, m(Rcx, 0));
                    self.a.load32(Rax, m(Rax, 0));
                    self.a.movi(Rdx, 0xC00000FD);
                    self.a.alu(Alu::Cmp, Rax, Rdx);
                    self.a.jcc(Cc::Ne, pass);
                    self.lea_lit(Rdi, &text);
                    self.a.movi(Rsi, text.len() as i64);
                    let p = self.rt_label(Rt::Panic);
                    self.a.jmp(p);
                    self.a.bind(pass);
                    self.a.movi(Rax, 0);
                    self.a.ret();
                } else {
                    self.lea_lit(Rdi, &text);
                    self.a.movi(Rsi, text.len() as i64);
                    let p = self.rt_label(Rt::Panic);
                    self.a.jmp(p);
                }
            }
            Rt::CtrlHandler => {
                if self.uses_rt(Rt::Key) {
                    self.call_rt(Rt::KeyRestore);
                }
                if self.prog.screen {
                    self.call_rt(Rt::ScreenRestore);
                }
                let handles = self.bss("handles", 24);
                let mode = self.bss("cmode", 8);
                let flag = self.bss("echo_off", 8);
                let skip = self.a.label();
                self.a.alui_m(Alu::Cmp, flag, 0);
                self.a.jcc(Cc::E, skip);
                self.a.load(Rcx, handles);
                self.a.load32(Rdx, mode);
                self.win_call("SetConsoleMode", &[]);
                self.a.bind(skip);
                self.a.movi(Rcx, 130);
                self.win_call("ExitProcess", &[]);
            }
            Rt::StrUpper
            | Rt::StrLower
            | Rt::StrCase
            | Rt::StrDup
            | Rt::StrTrim
            | Rt::StrFindByte
            | Rt::StrContains
            | Rt::StrFind
            | Rt::StrStarts
            | Rt::StrEnds
            | Rt::StrRepeat
            | Rt::StrReplace
            | Rt::StrSplit
            | Rt::StrWords
            | Rt::StrLines
            | Rt::StrToChars
            | Rt::StrIsInt
            | Rt::StrSkip
            | Rt::StrSlice
            | Rt::StrAt
            | Rt::StrDecode
            | Rt::StrNext
            | Rt::StrPad
            | Rt::ArgsInit => self.emit_str_rt(r),
            Rt::ListNew
            | Rt::ListAdd
            | Rt::ListFree
            | Rt::ListCopy
            | Rt::ListClear
            | Rt::SbList
            | Rt::ListInsert
            | Rt::ListRemove
            | Rt::ListJoin
            | Rt::ListFindInt
            | Rt::ListFindStr
            | Rt::ListSort(..)
            | Rt::ListRadix(..)
            | Rt::ListSortS
            | Rt::ListSortF
            | Rt::StrCmp
            | Rt::ListSlice(_)
            | Rt::ListRepeat(_)
            | Rt::ListReverse(_) => self.emit_list_rt(r),
            Rt::StructFree(_)
            | Rt::StructCopy(_)
            | Rt::SbStruct(_)
            | Rt::SbEnum(_)
            | Rt::SbEnumList(_)
            | Rt::StructListFree(_)
            | Rt::StructListCopy(_)
            | Rt::StructListClear(_)
            | Rt::SbStructList(_)
            | Rt::NestedFree(_)
            | Rt::NestedClear(_)
            | Rt::NestedCopy(_)
            | Rt::SbNested(_)
            | Rt::ListFindNested(_)
            | Rt::SbOpt(..)
            | Rt::ListEq(_)
            | Rt::StructEq(_)
            | Rt::ListFindStruct(_)
            | Rt::ListSortBy(..) => self.emit_struct_rt(r),
            Rt::RandNext | Rt::RandRange | Rt::RandDouble | Rt::RandSeed | Rt::ListShuffle(_) => self.emit_random_rt(r),
            Rt::Key | Rt::KeyByte | Rt::KeyWait | Rt::KeyRaw | Rt::KeyRestore => self.emit_key_rt(r),
            Rt::TermExec | Rt::TermRun | Rt::TermCapture | Rt::TermCode => self.emit_term_rt(r),
            Rt::FilePath | Rt::FileOpen | Rt::FileErr | Rt::FileRead | Rt::FileWrite | Rt::FileExists | Rt::FileDelete => self.emit_file_rt(r),
            Rt::SbDouble
            | Rt::FmtFixed
            | Rt::WaitMsF
            | Rt::U64ToF64
            | Rt::F64ToU64
            | Rt::ParseDouble
            | Rt::StrIsDouble
            | Rt::Scale10
            | Rt::FMod
            | Rt::MSqrt
            | Rt::MFloor
            | Rt::MCeil
            | Rt::MRound
            | Rt::MAbsF
            | Rt::MAbsI
            | Rt::MMinF
            | Rt::MMaxF
            | Rt::MMinI
            | Rt::MMaxI
            | Rt::MMinU
            | Rt::MMaxU
            | Rt::MSin
            | Rt::MCos
            | Rt::MTan
            | Rt::MAtan
            | Rt::MAtan2
            | Rt::MExp
            | Rt::MLog
            | Rt::MLog2
            | Rt::MLog10
            | Rt::MPow => self.emit_double_rt(r),
            Rt::ThreadStart | Rt::ThreadEntry | Rt::ThreadJoin | Rt::ThreadAdopt | Rt::ThreadDone | Rt::ThreadDrop | Rt::ThreadListDrop | Rt::ThreadAwaitAll(_) | Rt::ThreadFree(..) | Rt::Cores => self.emit_thread_rt(r),
            Rt::Sys | Rt::Win(..) | Rt::WinFn(_) | Rt::Memory => self.emit_system_rt(r),
            _ => self.emit_task_rt(r),
        }
    }

    fn exit_code(&mut self, code: i64) {
        if self.uses_rt(Rt::Key) {
            self.call_rt(Rt::KeyRestore);
        }
        if self.prog.screen {
            self.call_rt(Rt::ScreenRestore);
        }
        match self.os {
            Os::Linux => {
                self.a.movi(Rdi, code);
                self.sys(231);
            }
            Os::Windows => {
                self.a.movi(Rcx, code);
                self.win_call("ExitProcess", &[]);
            }
        }
    }

    pub(crate) fn panic_here(&mut self, msg: &str) {
        let text = format!("{}{}\n", crate::he_runtime::error_word(), crate::he_runtime::msg(msg));
        self.lea_lit(Rdi, &text);
        self.a.movi(Rsi, text.len() as i64);
        let p = self.rt_label(Rt::Panic);
        self.a.jmp(p);
    }

    // ---------- output ----------

    fn rt_write(&mut self) {
        // edi = 1 or 2, rsi = bytes, rdx = length
        match self.os {
            Os::Linux => {
                let done = self.a.label();
                let err = self.a.label();
                let top = self.a.here();
                self.a.test(Rdx, Rdx);
                self.a.jcc(Cc::E, done);
                self.sys(1);
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::S, err);
                self.a.alu(Alu::Add, Rsi, Rax);
                self.a.alu(Alu::Sub, Rdx, Rax);
                self.a.jmp(top);
                self.a.bind(err);
                self.a.alui(Alu::Cmp, Rax, -4);
                self.a.jcc(Cc::E, top);
                self.a.bind(done);
                self.a.ret();
            }
            Os::Windows => {
                let handles = self.bss("handles", 24);
                let done = self.a.label();
                for r in [Rbx, R12, R13, R14, R15] {
                    self.a.push(r);
                }
                // how much got written: on the stack (threads write at once)
                self.a.push(Rax);
                let written = m(Rsp, 0);
                self.a.mov(R12, Rsi);
                self.a.mov(R13, Rdx);
                self.a.mov32(Rax, Rdi);
                self.a.lea(Rcx, handles);
                self.a.load(R14, mi(Rcx, Rax, 8, 0));
                if self.unicode {
                    let console = self.bss("console", 24);
                    let wide = self.a.label();
                    self.a.lea(Rcx, console);
                    self.a.alui_m(Alu::Cmp, mi(Rcx, Rax, 8, 0), 0);
                    self.a.jcc(Cc::Ne, wide);
                    self.write_file_loop(done, written);
                    // console + non-ASCII: convert to UTF-16 and use WriteConsoleW
                    self.a.bind(wide);
                    self.a.movi(Rcx, 65001);
                    self.a.movi(Rdx, 0);
                    self.a.mov(R8, R12);
                    self.a.mov32(R9, R13);
                    self.a.movi(R10, 0);
                    self.a.movi(R11, 0);
                    self.win_call("MultiByteToWideChar", &[R10, R11]);
                    self.a.test32(Rax, Rax);
                    self.a.jcc(Cc::E, done);
                    self.a.mov32(R15, Rax);
                    // 2 bytes a unit for the text, 2 more for Bidi to work in
                    self.a.lea(Rdi, mi(R15, R15, 1, 0));
                    self.a.alu(Alu::Add, Rdi, Rdi);
                    self.call_rt(Rt::Alloc);
                    self.a.mov(Rbx, Rax);
                    self.a.movi(Rcx, 65001);
                    self.a.movi(Rdx, 0);
                    self.a.mov(R8, R12);
                    self.a.mov32(R9, R13);
                    self.a.mov(R10, Rbx);
                    self.a.mov(R11, R15);
                    self.win_call("MultiByteToWideChar", &[R10, R11]);
                    // cmd can't show right-to-left text: Hebrew lines go in
                    // display order (only here, for a real console)
                    self.a.mov(Rdi, Rbx);
                    self.a.mov32(Rsi, R15);
                    self.a.lea(Rdx, mi(Rbx, R15, 2, 0));
                    self.call_rt(Rt::Bidi);
                    self.a.mov(Rcx, R14);
                    self.a.mov(Rdx, Rbx);
                    self.a.mov32(R8, R15);
                    self.a.lea(R9, written);
                    self.a.movi(R10, 0);
                    self.win_call("WriteConsoleW", &[R10]);
                    self.a.mov(Rdi, Rbx);
                    self.call_rt(Rt::Free);
                    self.a.jmp(done);
                } else {
                    self.write_file_loop(done, written);
                }
                self.a.bind(done);
                self.a.pop(Rcx);
                for r in [R15, R14, R13, R12, Rbx] {
                    self.a.pop(r);
                }
                self.a.ret();
            }
        }
    }

    /// WriteFile(r14, r12, r13) until everything is written, then jump to done.
    fn write_file_loop(&mut self, done: Label, written: Mem) {
        let top = self.a.here();
        self.a.test(R13, R13);
        self.a.jcc(Cc::E, done);
        self.a.mov(Rcx, R14);
        self.a.mov(Rdx, R12);
        self.a.mov32(R8, R13);
        self.a.lea(R9, written);
        self.a.movi(R10, 0);
        self.win_call("WriteFile", &[R10]);
        self.a.test32(Rax, Rax);
        self.a.jcc(Cc::E, done);
        self.a.load32(Rax, written);
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::E, done);
        self.a.alu(Alu::Add, R12, Rax);
        self.a.alu(Alu::Sub, R13, Rax);
        self.a.jmp(top);
    }

    // ---------- memory ----------

    fn rt_os_alloc(&mut self) {
        // rdi = bytes -> rax = fresh zeroed memory
        let oom = self.a.label();
        match self.os {
            Os::Linux => {
                self.a.mov(Rsi, Rdi);
                self.a.movi(Rdi, 0);
                self.a.movi(Rdx, 3);
                self.a.movi(R10, 0x22);
                self.a.movi(R8, -1);
                self.a.movi(R9, 0);
                self.sys(9);
                self.a.alui(Alu::Cmp, Rax, -4096);
                self.a.jcc(Cc::A, oom);
            }
            Os::Windows => {
                self.a.mov(Rdx, Rdi);
                self.a.movi(Rcx, 0);
                self.a.movi(R8, 0x3000);
                self.a.movi(R9, 4);
                self.win_call("VirtualAlloc", &[]);
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::E, oom);
            }
        }
        self.a.ret();
        self.a.bind(oom);
        self.panic_here("out of memory");
    }

    /// Heap blocks: an 8-byte header, then what the caller asked for. The
    /// header holds the block's size in bytes (above the low byte) and its
    /// size class (the low byte): class 2k is 2^k bytes, class 2k-1 is
    /// 3 * 2^(k-2) bytes (24, 48, 96...: a 32-byte struct and its header
    /// take 48, not 64). From 1 MB up a block is pages of its own from the
    /// OS, always 2^k bytes, so it can grow in place (see Grow). Literals
    /// have a header of 0 and are never freed.
    fn rt_alloc(&mut self) {
        // rdi = bytes wanted -> rax
        // (with threads: in the running thread's block, r11 = that block)
        let threads = self.threads;
        let (cur, end) = if threads { (m(R11, crate::threads::CUR), m(R11, crate::threads::END)) } else { (self.bss("arena_cur", 8), self.bss("arena_end", 8)) };
        let limit = if self.os != Os::Windows {
            None
        } else if threads {
            Some(m(R11, crate::threads::LIMIT))
        } else {
            Some(self.bss("arena_limit", 8))
        };
        let small = self.a.label();
        let have = self.a.label();
        let carve = self.a.label();
        let fresh = self.a.label();
        let big = self.a.label();
        let done = self.a.label();
        let huge = self.a.label();
        // one block is under 2 GB, so a string's or list's length fits an int
        self.a.mov(Rax, Rdi);
        self.a.shr_i(Rax, 31);
        self.a.jcc(Cc::Ne, huge);
        // rax = n - 1, n = the bytes with the header; r8 = size, r9 = class
        self.a.lea(Rax, m(Rdi, 7));
        self.a.alui(Alu::Cmp, Rax, 15);
        self.a.jcc(Cc::Be, small);
        self.a.bsr(Rcx, Rax);
        self.a.inc(Rcx);
        self.a.movi(R8, 1);
        self.a.shl_cl(R8);
        self.a.lea(R9, mi(Rcx, Rcx, 1, 0));
        self.a.alui(Alu::Cmp, Rcx, 20);
        self.a.jcc(Cc::Ae, have);
        // three quarters of 2^k is enough: class 2k-1
        self.a.mov(R10, R8);
        self.a.shr_i(R10, 2);
        self.a.lea(R10, mi(R10, R10, 2, 0));
        self.a.alu(Alu::Cmp, Rax, R10);
        self.a.jcc(Cc::Ae, have);
        self.a.mov(R8, R10);
        self.a.dec(R9);
        self.a.jmp(have);
        self.a.bind(small);
        self.a.movi(R8, 16);
        self.a.movi(R9, 8);
        self.a.bind(have);
        self.heads(Rdx);
        self.a.load(Rax, mi(Rdx, R9, 8, 0));
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::E, carve);
        self.a.load(R10, m(Rax, 0));
        self.a.store(mi(Rdx, R9, 8, 0), R10);
        if threads {
            // this thread uses this list (it keeps it when it starts one)
            self.a.store_imm(mi(Rdx, R9, 8, crate::threads::USED - crate::threads::HEADS), 1);
        }
        self.a.jmp(done);
        self.a.bind(carve);
        self.a.alui(Alu::Cmp, R9, 40);
        self.a.jcc(Cc::Ae, big);
        if threads {
            self.thread_block(R11);
        }
        self.a.load(Rax, cur);
        self.a.lea(R10, mi(Rax, R8, 1, 0));
        self.a.alu_m(Alu::Cmp, R10, end);
        self.a.jcc(Cc::A, fresh);
        self.a.store(cur, R10);
        self.a.jmp(done);
        self.a.bind(fresh);
        self.a.push(R8);
        self.a.push(R9);
        if threads {
            // memory of threads this one awaited comes first
            self.call_rt(Rt::ThreadAdopt);
            self.a.pop(R9);
            self.a.pop(R8);
            self.a.test(Rax, Rax);
            self.a.jcc(Cc::Ne, have);
            self.a.push(R8);
            self.a.push(R9);
        }
        if let Some(limit) = limit {
            // Windows: an arena's pages are reserved, then committed 64 KB
            // at a time as it fills, so memory that's never used isn't
            // committed either (r8 and r9 are on the stack)
            let new = self.a.label();
            if threads {
                self.thread_block(R11);
            }
            self.a.load(Rcx, cur);
            self.a.alu_m(Alu::Add, Rcx, m(Rsp, 8));
            self.a.alu_m(Alu::Cmp, Rcx, limit);
            self.a.jcc(Cc::A, new);
            self.a.alui(Alu::Add, Rcx, 0xFFFF);
            self.a.alui(Alu::And, Rcx, -0x10000);
            self.a.push(Rcx);
            self.a.mov(Rdx, Rcx);
            self.a.load(Rcx, end);
            self.a.alu(Alu::Sub, Rdx, Rcx);
            self.a.movi(R8, 0x1000);
            self.a.movi(R9, 4);
            self.win_call("VirtualAlloc", &[]);
            self.a.test(Rax, Rax);
            self.a.jcc(Cc::E, huge);
            self.a.pop(R10);
            self.a.pop(R9);
            self.a.pop(R8);
            if threads {
                self.thread_block(R11);
            }
            self.a.store(end, R10);
            self.a.load(Rax, cur);
            self.a.lea(R10, mi(Rax, R8, 1, 0));
            self.a.store(cur, R10);
            self.a.jmp(done);
            // a new arena: reserved whole, committed as far as needed
            self.a.bind(new);
            self.a.movi(Rcx, 0);
            self.a.movi(Rdx, ARENA);
            self.a.movi(R8, 0x2000);
            self.a.movi(R9, 4);
            self.win_call("VirtualAlloc", &[]);
            self.a.test(Rax, Rax);
            self.a.jcc(Cc::E, huge);
            self.a.load(Rdx, m(Rsp, 8));
            self.a.alui(Alu::Add, Rdx, 0xFFFF);
            self.a.alui(Alu::And, Rdx, -0x10000);
            self.a.push(Rax);
            self.a.push(Rdx);
            self.a.mov(Rcx, Rax);
            self.a.movi(R8, 0x1000);
            self.a.movi(R9, 4);
            self.win_call("VirtualAlloc", &[]);
            self.a.test(Rax, Rax);
            self.a.jcc(Cc::E, huge);
            self.a.pop(R10);
            self.a.pop(Rax);
            self.a.pop(R9);
            self.a.pop(R8);
            if threads {
                self.thread_block(R11);
            }
            self.a.lea(Rcx, mi(Rax, R10, 1, 0));
            self.a.store(end, Rcx);
            self.a.lea(Rcx, m(Rax, ARENA as i32));
            self.a.store(limit, Rcx);
        } else {
            // the first arena is 1 MB of plain pages; a program that fills
            // it gets 2 MB ones on a 2 MB boundary, which the kernel can
            // give as one huge page: one page fault where 512 would be
            let first = self.a.label();
            let got = self.a.label();
            if threads {
                self.thread_block(R11);
            }
            self.a.alui_m(Alu::Cmp, end, 0);
            self.a.jcc(Cc::E, first);
            self.a.movi(Rdi, 2 * BIG_ARENA);
            self.call_rt(Rt::OsAlloc);
            self.a.alui(Alu::Add, Rax, (BIG_ARENA - 1) as i32);
            self.a.alui(Alu::And, Rax, -BIG_ARENA as i32);
            self.a.push(Rax);
            self.a.mov(Rdi, Rax);
            self.a.movi(Rsi, BIG_ARENA);
            self.a.movi(Rdx, 14); // MADV_HUGEPAGE
            self.a.movi(Rax, 28); // madvise
            self.a.syscall();
            self.a.pop(Rax);
            self.a.movi(R10, BIG_ARENA);
            self.a.jmp(got);
            self.a.bind(first);
            self.a.movi(Rdi, ARENA);
            self.call_rt(Rt::OsAlloc);
            self.a.movi(R10, ARENA);
            self.a.bind(got);
            self.a.alu(Alu::Add, R10, Rax);
            self.a.pop(R9);
            self.a.pop(R8);
            if threads {
                self.thread_block(R11);
            }
            self.a.store(end, R10);
        }
        self.a.lea(R10, mi(Rax, R8, 1, 0));
        self.a.store(cur, R10);
        self.a.jmp(done);
        self.a.bind(big);
        self.a.push(R8);
        self.a.push(R9);
        self.a.mov(Rdi, R8);
        self.call_rt(Rt::OsAlloc);
        self.a.pop(R9);
        self.a.pop(R8);
        self.a.bind(done);
        self.a.shl_i(R8, 8);
        self.a.alu(Alu::Or, R8, R9);
        self.a.store(m(Rax, 0), R8);
        self.a.alui(Alu::Add, Rax, 8);
        self.a.ret();
        // over 2 GB: ask the OS for an impossible size, which reports
        // "out of memory" (cheaper than a message of its own)
        self.a.bind(huge);
        self.a.movi(Rdi, -1);
        let os = self.rt_label(Rt::OsAlloc);
        self.a.jmp(os);
    }

    /// The header of a 2^k-byte block of class r8 (= 2k), into `at`.
    /// Uses rcx and r10.
    fn big_header(&mut self, at: Mem) {
        self.a.mov(Rcx, R8);
        self.a.shr_i(Rcx, 1);
        self.a.movi(R10, 1);
        self.a.shl_cl(R10);
        self.a.shl_i(R10, 8);
        self.a.alu(Alu::Or, R10, R8);
        self.a.store(at, R10);
    }

    fn rt_grow(&mut self) {
        // rdi = block from alloc, rsi = bytes in use, rdx = bytes wanted ->
        // rax = a block that big starting with those bytes; the old one is
        // freed or grown where it is. A big block (1 MB and up) is pages of
        // its own from the OS: Linux moves them (mremap), Windows tries to
        // add the pages right after it; no copying either way.
        let copy = self.a.label();
        let undo = self.a.label();
        let have = self.a.label();
        // no block yet (a new string builder): a fresh one
        self.a.test(Rdi, Rdi);
        self.a.jcc(Cc::E, copy);
        self.a.load(Rcx, m(Rdi, -8));
        self.a.movzx8(Rcx, Rcx);
        self.a.alui(Alu::Cmp, Rcx, 40);
        self.a.jcc(Cc::B, copy);
        self.a.mov(Rax, Rdx);
        self.a.shr_i(Rax, 31);
        self.a.jcc(Cc::Ne, copy);
        // the class wanted: 2^k bytes, class 2k
        self.a.lea(Rax, m(Rdx, 7));
        self.a.bsr(R8, Rax);
        self.a.inc(R8);
        self.a.alu(Alu::Add, R8, R8);
        self.a.mov(Rax, Rdi);
        self.a.alu(Alu::Cmp, R8, Rcx);
        self.a.jcc(Cc::Be, have);
        for r in [Rsi, Rdx, Rdi, R8] {
            self.a.push(r);
        }
        // r10 = the size now, r11 = the size wanted
        self.a.load(R10, m(Rdi, -8));
        self.a.shr_i(R10, 8);
        self.a.mov(Rcx, R8);
        self.a.shr_i(Rcx, 1);
        self.a.movi(R11, 1);
        self.a.shl_cl(R11);
        match self.os {
            Os::Linux => {
                self.a.lea(Rdi, m(Rdi, -8));
                self.a.mov(Rsi, R10);
                self.a.mov(Rdx, R11);
                self.a.movi(R10, 1); // MREMAP_MAYMOVE
                self.sys(25);
                self.a.alui(Alu::Cmp, Rax, -4096);
                self.a.jcc(Cc::A, undo);
                self.a.pop(R8);
                self.big_header(m(Rax, 0));
                self.a.alui(Alu::Add, Rax, 8);
                self.a.alui(Alu::Add, Rsp, 24);
            }
            Os::Windows => {
                // reserve and commit the range right after; taken = no
                self.a.lea(Rcx, mi(Rdi, R10, 1, -8));
                self.a.mov(Rdx, R11);
                self.a.alu(Alu::Sub, Rdx, R10);
                self.a.movi(R8, 0x3000);
                self.a.movi(R9, 4);
                self.win_call("VirtualAlloc", &[]);
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::E, undo);
                self.a.pop(R8);
                self.a.pop(Rax);
                self.big_header(m(Rax, -8));
                self.a.alui(Alu::Add, Rsp, 16);
            }
        }
        self.a.bind(have);
        self.a.ret();
        self.a.bind(undo);
        for r in [R8, Rdi, Rdx, Rsi] {
            self.a.pop(r);
        }
        // anything else: a new block, the bytes copied over, the old freed
        self.a.bind(copy);
        self.a.push(Rdi);
        self.a.push(Rsi);
        self.a.mov(Rdi, Rdx);
        self.call_rt(Rt::Alloc);
        self.a.pop(Rcx);
        self.a.pop(Rsi);
        self.a.push(Rax);
        self.a.push(Rsi);
        self.a.mov(Rdi, Rax);
        // (rep movsb takes a while to start, even for nothing)
        let empty = self.a.label();
        self.a.test(Rcx, Rcx);
        self.a.jcc(Cc::E, empty);
        self.a.rep_movsb();
        self.a.bind(empty);
        self.a.pop(Rdi);
        self.call_rt(Rt::Free);
        self.a.pop(Rax);
        self.a.ret();
    }

    /// r = the free lists (the running thread's, with threads).
    fn heads(&mut self, r: R) {
        if self.threads {
            self.thread_block(r);
            self.a.lea(r, m(r, crate::threads::HEADS));
        } else {
            let heads = self.bss("heads", 64 * 8);
            self.a.lea(r, heads);
        }
    }

    fn rt_free(&mut self) {
        // rdi = pointer from alloc (or a literal / null: nothing to do)
        let done = self.a.label();
        self.a.test(Rdi, Rdi);
        self.a.jcc(Cc::E, done);
        self.a.load(Rcx, m(Rdi, -8));
        self.a.test(Rcx, Rcx);
        self.a.jcc(Cc::E, done);
        self.a.movzx8(Rcx, Rcx);
        self.a.lea(Rax, m(Rdi, -8));
        self.heads(Rdx);
        self.a.load(R8, mi(Rdx, Rcx, 8, 0));
        // a big block (1 MB and up) is kept when it's the only one of its
        // size, for the next one; another goes back to the system
        let keep = self.a.label();
        self.a.alui(Alu::Cmp, Rcx, 40);
        self.a.jcc(Cc::B, keep);
        self.a.test(R8, R8);
        self.a.jcc(Cc::E, keep);
        self.release_big();
        self.a.jmp(done);
        self.a.bind(keep);
        self.a.store(m(Rax, 0), R8);
        self.a.store(mi(Rdx, Rcx, 8, 0), Rax);
        if self.threads {
            // the first block of an empty list is its last too (threads
            // hand whole lists over, see threads.rs)
            self.a.test(R8, R8);
            self.a.jcc(Cc::Ne, done);
            self.a.store(mi(Rdx, Rcx, 8, crate::threads::TAILS - crate::threads::HEADS), Rax);
        }
        self.a.bind(done);
        self.a.ret();
    }

    /// Gives big block rax (its header, the size above the low byte) back
    /// to the system. Changes rax, rcx, rdx and r8 only, like the rest of
    /// Free.
    fn release_big(&mut self) {
        let saved = [Rsi, Rdi, R9, R10, R11];
        for r in saved {
            self.a.push(r);
        }
        self.a.load(Rsi, m(Rax, 0));
        self.a.shr_i(Rsi, 8);
        match self.os {
            Os::Linux => {
                // munmap
                self.a.mov(Rdi, Rax);
                self.sys(11);
            }
            Os::Windows => {
                // a block grown in place is several reservations: each one
                // released (VirtualQuery says where each ends)
                let top = self.a.label();
                let out = self.a.label();
                self.a.push(Rbx);
                self.a.push(R12);
                self.a.mov(Rbx, Rax);
                self.a.lea(R12, mi(Rax, Rsi, 1, 0));
                self.a.alui(Alu::Sub, Rsp, 48);
                self.a.bind(top);
                self.a.alu(Alu::Cmp, Rbx, R12);
                self.a.jcc(Cc::Ae, out);
                self.a.mov(Rcx, Rbx);
                self.a.mov(Rdx, Rsp);
                self.a.movi(R8, 48);
                self.win_call("VirtualQuery", &[]);
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::E, out);
                // the next region starts where this one ends
                self.a.load(Rbx, m(Rsp, 0));
                self.a.alu_m(Alu::Add, Rbx, m(Rsp, 24));
                self.a.load(Rcx, m(Rsp, 8));
                self.a.movi(Rdx, 0);
                self.a.movi(R8, 0x8000);
                self.win_call("VirtualFree", &[]);
                self.a.jmp(top);
                self.a.bind(out);
                self.a.alui(Alu::Add, Rsp, 48);
                self.a.pop(R12);
                self.a.pop(Rbx);
            }
        }
        for r in saved.iter().rev() {
            self.a.pop(*r);
        }
    }

    // ---------- string builders: [ptr, len, capacity] ----------

    fn rt_sb_append(&mut self) {
        // rdi = builder, rsi = bytes, rdx = length
        let done = self.a.label();
        let fits = self.a.label();
        self.a.test(Rdx, Rdx);
        self.a.jcc(Cc::E, done);
        self.a.load(Rax, m(Rdi, 8));
        self.a.alu(Alu::Add, Rax, Rdx);
        self.a.alu_m(Alu::Cmp, Rax, m(Rdi, 16));
        self.a.jcc(Cc::Be, fits);
        self.a.push(Rdi);
        self.a.push(Rsi);
        self.a.push(Rdx);
        self.a.load(Rcx, m(Rdi, 16));
        self.a.alu(Alu::Add, Rcx, Rcx);
        self.a.alu(Alu::Cmp, Rcx, Rax);
        self.a.cmov(Cc::B, Rcx, Rax);
        self.a.movi(R8, 32);
        self.a.alu(Alu::Cmp, Rcx, R8);
        self.a.cmov(Cc::B, Rcx, R8);
        // a bigger block with the text so far (a big one grows in place)
        self.a.mov(Rdx, Rcx);
        self.a.load(Rsi, m(Rdi, 8));
        self.a.load(Rdi, m(Rdi, 0));
        self.call_rt(Rt::Grow);
        self.a.load(R8, m(Rsp, 16));
        self.a.store(m(R8, 0), Rax);
        self.a.load(R10, m(Rax, -8));
        self.a.shr_i(R10, 8);
        self.a.alui(Alu::Sub, R10, 8);
        self.a.store(m(R8, 16), R10);
        self.a.pop(Rdx);
        self.a.pop(Rsi);
        self.a.pop(Rdi);
        self.a.bind(fits);
        self.a.mov(R8, Rdi);
        self.a.load(Rdi, m(R8, 0));
        self.a.alu_m(Alu::Add, Rdi, m(R8, 8));
        self.a.alu_mr(Alu::Add, m(R8, 8), Rdx);
        // a few bytes (a comma, a number) go one by one: rep movsb takes a
        // while to get going
        let long = self.a.label();
        self.a.alui(Alu::Cmp, Rdx, 32);
        self.a.jcc(Cc::A, long);
        self.a.movi(Rcx, 0);
        let byte = self.a.here();
        self.a.load_u8(Rax, mi(Rsi, Rcx, 1, 0));
        self.a.store8(mi(Rdi, Rcx, 1, 0), Rax);
        self.a.inc(Rcx);
        self.a.alu(Alu::Cmp, Rcx, Rdx);
        self.a.jcc(Cc::B, byte);
        self.a.ret();
        self.a.bind(long);
        self.a.mov(Rcx, Rdx);
        self.a.rep_movsb();
        self.a.bind(done);
        self.a.ret();
    }

    fn rt_sb_int(&mut self) {
        // rdi = builder, rsi = value, rdx = 1 if signed
        let pos = self.a.label();
        let no_sign = self.a.label();
        self.a.alui(Alu::Sub, Rsp, 40);
        self.a.store(m(Rsp, 32), Rdi);
        self.a.mov(Rax, Rsi);
        self.a.lea(R9, m(Rsp, 32));
        self.a.movi(R10, 0);
        self.a.test32(Rdx, Rdx);
        self.a.jcc(Cc::E, pos);
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::Ns, pos);
        self.a.neg(Rax);
        self.a.movi(R10, 1);
        self.a.bind(pos);
        // x / 10 as a multiply: the high half of x * 0xCCCC...CD, >> 3 (exact
        // for every 64-bit x); div would be many times slower
        self.a.movi(R11, 0xCCCC_CCCC_CCCC_CCCDu64 as i64);
        let top = self.a.here();
        self.a.mov(R8, Rax);
        self.a.mul(R11);
        self.a.shr_i(Rdx, 3);
        self.a.lea(Rax, mi(Rdx, Rdx, 4, 0));
        self.a.alu(Alu::Add, Rax, Rax);
        self.a.alu(Alu::Sub, R8, Rax);
        self.a.alui32(Alu::Add, R8, b'0' as i32);
        self.a.dec(R9);
        self.a.store8(m(R9, 0), R8);
        self.a.mov(Rax, Rdx);
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::Ne, top);
        self.a.test32(R10, R10);
        self.a.jcc(Cc::E, no_sign);
        self.a.dec(R9);
        self.a.store8_imm(m(R9, 0), b'-');
        self.a.bind(no_sign);
        self.sb_append_tail();
    }

    /// Appends [r9 .. rsp+32) to the builder saved at [rsp+32], pops 40 bytes.
    fn sb_append_tail(&mut self) {
        self.a.load(Rdi, m(Rsp, 32));
        self.a.mov(Rsi, R9);
        self.a.lea(Rdx, m(Rsp, 32));
        self.a.alu(Alu::Sub, Rdx, R9);
        self.call_rt(Rt::SbAppend);
        self.a.alui(Alu::Add, Rsp, 40);
        self.a.ret();
    }

    fn rt_sb_hex(&mut self) {
        // rdi = builder, rsi = value -> "0x..."
        self.a.alui(Alu::Sub, Rsp, 40);
        self.a.store(m(Rsp, 32), Rdi);
        self.a.mov(Rax, Rsi);
        self.a.lea(R9, m(Rsp, 32));
        let top = self.a.here();
        let digit = self.a.label();
        self.a.mov32(Rdx, Rax);
        self.a.alui32(Alu::And, Rdx, 15);
        self.a.alui32(Alu::Add, Rdx, b'0' as i32);
        self.a.alui32(Alu::Cmp, Rdx, b'9' as i32 + 1);
        self.a.jcc(Cc::B, digit);
        self.a.alui32(Alu::Add, Rdx, (b'a' - b'9' - 1) as i32);
        self.a.bind(digit);
        self.a.dec(R9);
        self.a.store8(m(R9, 0), Rdx);
        self.a.shr_i(Rax, 4);
        self.a.jcc(Cc::Ne, top);
        self.a.dec(R9);
        self.a.store8_imm(m(R9, 0), b'x');
        self.a.dec(R9);
        self.a.store8_imm(m(R9, 0), b'0');
        self.sb_append_tail();
    }

    fn rt_sb_char(&mut self) {
        // rdi = builder, esi = char -> its UTF-8 bytes
        let two = self.a.label();
        let three = self.a.label();
        let four = self.a.label();
        let go = self.a.label();
        self.a.alui(Alu::Sub, Rsp, 8);
        self.a.mov32(Rax, Rsi);
        self.a.alui32(Alu::Cmp, Rax, 0x80);
        self.a.jcc(Cc::Ae, two);
        self.a.store8(m(Rsp, 0), Rax);
        self.a.movi(Rdx, 1);
        self.a.jmp(go);
        self.a.bind(two);
        self.a.alui32(Alu::Cmp, Rax, 0x800);
        self.a.jcc(Cc::Ae, three);
        self.utf8_lead(6, 0xC0);
        self.utf8_cont(0, 1);
        self.a.movi(Rdx, 2);
        self.a.jmp(go);
        self.a.bind(three);
        self.a.alui32(Alu::Cmp, Rax, 0x10000);
        self.a.jcc(Cc::Ae, four);
        self.utf8_lead(12, 0xE0);
        self.utf8_cont(6, 1);
        self.utf8_cont(0, 2);
        self.a.movi(Rdx, 3);
        self.a.jmp(go);
        self.a.bind(four);
        self.utf8_lead(18, 0xF0);
        self.utf8_cont(12, 1);
        self.utf8_cont(6, 2);
        self.utf8_cont(0, 3);
        self.a.movi(Rdx, 4);
        self.a.bind(go);
        self.a.mov(Rsi, Rsp);
        self.call_rt(Rt::SbAppend);
        self.a.alui(Alu::Add, Rsp, 8);
        self.a.ret();
    }

    fn utf8_lead(&mut self, shift: u8, mark: i32) {
        self.a.mov32(Rcx, Rax);
        self.a.shr32_i(Rcx, shift);
        self.a.alui32(Alu::Or, Rcx, mark);
        self.a.store8(m(Rsp, 0), Rcx);
    }

    fn utf8_cont(&mut self, shift: u8, at: i32) {
        self.a.mov32(Rcx, Rax);
        if shift > 0 {
            self.a.shr32_i(Rcx, shift);
        }
        self.a.alui32(Alu::And, Rcx, 0x3F);
        self.a.alui32(Alu::Or, Rcx, 0x80);
        self.a.store8(m(Rsp, at), Rcx);
    }

    // ---------- input ----------

    fn rt_refill(&mut self) {
        // fills the input buffer -> rax = bytes read (0 or less = end of input)
        let inbuf = self.bss("inbuf", INBUF as u32);
        match self.os {
            Os::Linux => {
                let top = self.a.here();
                self.a.movi(Rdi, 0);
                self.a.lea(Rsi, inbuf);
                self.a.movi(Rdx, INBUF);
                self.sys(0);
                self.a.alui(Alu::Cmp, Rax, -4);
                self.a.jcc(Cc::E, top);
                self.a.ret();
            }
            Os::Windows => {
                let handles = self.bss("handles", 24);
                let nread = self.bss("nread", 8);
                let fail = self.a.label();
                if self.unicode {
                    let console = self.bss("console", 24);
                    let wbuf = self.bss("wbuf", 2048);
                    let plain = self.a.label();
                    self.a.alui_m(Alu::Cmp, console, 0);
                    self.a.jcc(Cc::E, plain);
                    // console: read UTF-16 and turn it into UTF-8
                    self.a.load(Rcx, handles);
                    self.a.lea(Rdx, wbuf);
                    self.a.movi(R8, 1024);
                    self.a.lea(R9, nread);
                    self.a.movi(R10, 0);
                    self.win_call("ReadConsoleW", &[R10]);
                    self.a.test32(Rax, Rax);
                    self.a.jcc(Cc::E, fail);
                    self.a.load32(R9, nread);
                    self.a.test(R9, R9);
                    self.a.jcc(Cc::E, fail);
                    self.a.movi(Rcx, 65001);
                    self.a.movi(Rdx, 0);
                    self.a.lea(R8, wbuf);
                    self.a.lea(R10, inbuf);
                    self.a.movi(R11, INBUF);
                    self.a.movi(Rax, 0);
                    self.win_call("WideCharToMultiByte", &[R10, R11, Rax, Rax]);
                    self.a.mov32(Rax, Rax);
                    self.a.ret();
                    self.a.bind(plain);
                }
                self.a.load(Rcx, handles);
                self.a.lea(Rdx, inbuf);
                self.a.movi(R8, INBUF);
                self.a.lea(R9, nread);
                self.a.movi(R10, 0);
                self.win_call("ReadFile", &[R10]);
                self.a.test32(Rax, Rax);
                self.a.jcc(Cc::E, fail);
                self.a.load32(Rax, nread);
                self.a.ret();
                self.a.bind(fail);
                self.a.movi(Rax, 0);
                self.a.ret();
            }
        }
    }

    fn rt_read_line(&mut self) {
        // edi = 1 to hide typing -> rax, rdx = the line without its newline
        // (a heap string), or rax = 0 at the end of input. After key(), the
        // terminal shows typing again for the line (the next key() undoes it).
        if self.uses_rt(Rt::Key) {
            self.a.push(Rdi);
            self.call_rt(Rt::KeyRestore);
            self.a.pop(Rdi);
        }
        let inbuf = self.bss("inbuf", INBUF as u32);
        let pos = self.bss("in_pos", 8);
        let end = self.bss("in_end", 8);
        let eof = self.bss("in_eof", 8);
        let top = self.a.label();
        let have = self.a.label();
        let set_eof = self.a.label();
        let at_eof = self.a.label();
        let got = self.a.label();
        let not_found = self.a.label();
        let fin = self.a.label();
        let out = self.a.label();
        for r in [Rbx, R12, R13] {
            self.a.push(r);
        }
        self.a.alui(Alu::Sub, Rsp, 32);
        self.a.mov32(R12, Rdi);
        self.a.movi(Rax, 0);
        for k in 0..3 {
            self.a.store(m(Rsp, 8 * k), Rax);
        }
        let no_secret = self.a.label();
        self.a.test32(R12, R12);
        self.a.jcc(Cc::E, no_secret);
        self.call_rt(Rt::EchoOff);
        self.a.bind(no_secret);
        self.a.bind(top);
        self.a.load(Rax, pos);
        self.a.alu_m(Alu::Cmp, Rax, end);
        self.a.jcc(Cc::B, have);
        self.a.alui_m(Alu::Cmp, eof, 0);
        self.a.jcc(Cc::Ne, at_eof);
        self.call_rt(Rt::Refill);
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::Le, set_eof);
        self.a.store_imm(pos, 0);
        self.a.store(end, Rax);
        self.a.jmp(top);
        self.a.bind(set_eof);
        self.a.store_imm(eof, 1);
        self.a.bind(at_eof);
        // a last line without a newline still counts
        self.a.alui_m(Alu::Cmp, m(Rsp, 8), 0);
        self.a.jcc(Cc::Ne, got);
        let no_echo = self.a.label();
        self.a.test32(R12, R12);
        self.a.jcc(Cc::E, no_echo);
        self.call_rt(Rt::EchoOn);
        self.a.bind(no_echo);
        self.a.movi(Rax, 0);
        self.a.movi(Rdx, 0);
        self.a.jmp(out);
        self.a.bind(have);
        self.a.lea(Rsi, inbuf);
        self.a.alu(Alu::Add, Rsi, Rax);
        self.a.load(Rcx, end);
        self.a.alu(Alu::Sub, Rcx, Rax);
        self.a.mov(Rbx, Rsi);
        self.a.mov(Rdi, Rsi);
        self.a.movi(Rax, b'\n' as i64);
        self.a.repne_scasb();
        self.a.jcc(Cc::Ne, not_found);
        self.a.mov(Rdx, Rdi);
        self.a.alu(Alu::Sub, Rdx, Rbx);
        self.a.mov(R13, Rdx);
        self.a.dec(Rdx);
        self.a.lea(Rdi, m(Rsp, 0));
        self.a.mov(Rsi, Rbx);
        self.call_rt(Rt::SbAppend);
        self.a.alu_mr(Alu::Add, pos, R13);
        self.a.jmp(got);
        self.a.bind(not_found);
        self.a.load(Rdx, end);
        self.a.alu_m(Alu::Sub, Rdx, pos);
        self.a.mov(R13, Rdx);
        self.a.lea(Rdi, m(Rsp, 0));
        self.a.mov(Rsi, Rbx);
        self.call_rt(Rt::SbAppend);
        self.a.alu_mr(Alu::Add, pos, R13);
        self.a.jmp(top);
        self.a.bind(got);
        self.a.test32(R12, R12);
        self.a.jcc(Cc::E, fin);
        self.call_rt(Rt::EchoOn);
        self.a.bind(fin);
        self.a.lea(Rdi, m(Rsp, 0));
        self.call_rt(Rt::SbFinish);
        let no_cr = self.a.label();
        self.a.test(Rdx, Rdx);
        self.a.jcc(Cc::E, no_cr);
        self.a.cmp8_mi(mi(Rax, Rdx, 1, -1), b'\r');
        self.a.jcc(Cc::Ne, no_cr);
        self.a.dec(Rdx);
        self.a.bind(no_cr);
        if self.os == Os::Windows {
            // Ctrl+Z at the start of a line means end of input on Windows
            self.a.test(Rdx, Rdx);
            self.a.jcc(Cc::E, out);
            self.a.cmp8_mi(m(Rax, 0), 0x1A);
            self.a.jcc(Cc::Ne, out);
            self.a.mov(Rdi, Rax);
            self.call_rt(Rt::Free);
            self.a.store_imm(eof, 1);
            self.a.movi(Rax, 0);
            self.a.movi(Rdx, 0);
        }
        self.a.bind(out);
        self.a.alui(Alu::Add, Rsp, 32);
        for r in [R13, R12, Rbx] {
            self.a.pop(r);
        }
        self.a.ret();
    }

    /// Skips spaces and tabs at both ends of (rsi, rdi); jumps to `empty` if
    /// nothing is left.
    fn trim(&mut self, empty: Label) {
        let lead = self.a.here();
        let skip = self.a.label();
        let trail = self.a.label();
        let done = self.a.label();
        self.a.test(Rdi, Rdi);
        self.a.jcc(Cc::E, empty);
        self.a.load_u8(Rcx, m(Rsi, 0));
        self.a.alui32(Alu::Cmp, Rcx, b' ' as i32);
        self.a.jcc(Cc::E, skip);
        self.a.alui32(Alu::Cmp, Rcx, b'\t' as i32);
        self.a.jcc(Cc::Ne, trail);
        self.a.bind(skip);
        self.a.inc(Rsi);
        self.a.dec(Rdi);
        self.a.jmp(lead);
        self.a.bind(trail);
        let cut = self.a.label();
        self.a.load_u8(Rcx, mi(Rsi, Rdi, 1, -1));
        self.a.alui32(Alu::Cmp, Rcx, b' ' as i32);
        self.a.jcc(Cc::E, cut);
        self.a.alui32(Alu::Cmp, Rcx, b'\t' as i32);
        self.a.jcc(Cc::Ne, done);
        self.a.bind(cut);
        self.a.dec(Rdi);
        self.a.jmp(trail);
        self.a.bind(done);
    }

    fn rt_parse_int(&mut self) {
        // rdi, rsi = text, edx = 1 if signed -> rax = value, rdx = 1 if ok
        let fail = self.a.label();
        let digits = self.a.label();
        let plus_sign = self.a.label();
        let ok = self.a.label();
        self.a.mov32(R8, Rdx);
        self.a.mov(Rax, Rsi);
        self.a.mov(Rsi, Rdi);
        self.a.mov(Rdi, Rax);
        self.trim(fail);
        self.a.movi(R9, 0);
        self.a.load_u8(Rcx, m(Rsi, 0));
        self.a.alui32(Alu::Cmp, Rcx, b'+' as i32);
        self.a.jcc(Cc::E, plus_sign);
        self.a.alui32(Alu::Cmp, Rcx, b'-' as i32);
        self.a.jcc(Cc::Ne, digits);
        self.a.test32(R8, R8);
        self.a.jcc(Cc::E, fail);
        self.a.movi(R9, 1);
        self.a.bind(plus_sign);
        self.a.inc(Rsi);
        self.a.dec(Rdi);
        self.a.jcc(Cc::E, fail);
        self.a.bind(digits);
        self.a.movi(Rax, 0);
        self.a.movi(R10, 10);
        let top = self.a.here();
        self.a.load_u8(Rcx, m(Rsi, 0));
        self.a.alui32(Alu::Sub, Rcx, b'0' as i32);
        self.a.alui32(Alu::Cmp, Rcx, 9);
        self.a.jcc(Cc::A, fail);
        self.a.mul(R10);
        self.a.jcc(Cc::O, fail);
        self.a.alu(Alu::Add, Rax, Rcx);
        self.a.jcc(Cc::B, fail);
        self.a.inc(Rsi);
        self.a.dec(Rdi);
        self.a.jcc(Cc::Ne, top);
        self.a.test32(R8, R8);
        self.a.jcc(Cc::E, ok);
        let positive = self.a.label();
        self.a.test32(R9, R9);
        self.a.jcc(Cc::E, positive);
        self.a.movi(Rcx, i64::MIN);
        self.a.alu(Alu::Cmp, Rax, Rcx);
        self.a.jcc(Cc::A, fail);
        self.a.neg(Rax);
        self.a.jmp(ok);
        self.a.bind(positive);
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::S, fail);
        self.a.bind(ok);
        self.a.movi(Rdx, 1);
        self.a.ret();
        self.a.bind(fail);
        self.a.movi(Rax, 0);
        self.a.movi(Rdx, 0);
        self.a.ret();
    }

    fn rt_input(&mut self) {
        // rdi, rsi = prompt, edx = secret, ecx = kind (0 string, 1 signed,
        // 2 unsigned, 3 char, 4 bool), r8, r9 = smallest and largest number
        // -> rax = 1 if a value was read, rdx = value (or text), rcx = length
        let again = self.a.label();
        let eof = self.a.label();
        let out = self.a.label();
        let k_str = self.a.label();
        let k_char = self.a.label();
        let k_bool = self.a.label();
        let bad_int = self.a.label();
        let bad_char = self.a.label();
        let bad_bool = self.a.label();
        let ok_val = self.a.label();
        for r in [Rbx, R12, R13, R14, R15] {
            self.a.push(r);
        }
        // [rsp] kind, [rsp+8] line, [rsp+16] length/ok, [rsp+24] value, [rsp+32..56) builder
        self.a.alui(Alu::Sub, Rsp, 64);
        self.a.mov(Rbx, Rdi);
        self.a.mov(R12, Rsi);
        self.a.mov32(R13, Rdx);
        self.a.store(m(Rsp, 0), Rcx);
        self.a.mov(R14, R8);
        self.a.mov(R15, R9);
        self.a.bind(again);
        self.a.movi(Rdi, 1);
        self.a.mov(Rsi, Rbx);
        self.a.mov(Rdx, R12);
        self.call_rt(Rt::Write);
        self.a.mov32(Rdi, R13);
        self.call_rt(Rt::ReadLine);
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::E, eof);
        self.a.store(m(Rsp, 8), Rax);
        self.a.store(m(Rsp, 16), Rdx);
        self.a.load(Rcx, m(Rsp, 0));
        self.a.alui32(Alu::Cmp, Rcx, 0);
        self.a.jcc(Cc::E, k_str);
        let k_double = self.a.label();
        let bad_double = self.a.label();
        let doubles = self.uses_rt(Rt::ParseDouble);
        if doubles {
            self.a.alui32(Alu::Cmp, Rcx, 5);
            self.a.jcc(Cc::E, k_double);
        }
        self.a.alui32(Alu::Cmp, Rcx, 3);
        self.a.jcc(Cc::E, k_char);
        self.a.alui32(Alu::Cmp, Rcx, 4);
        self.a.jcc(Cc::E, k_bool);

        // whole numbers
        self.a.mov(Rdi, Rax);
        self.a.mov(Rsi, Rdx);
        self.a.alui32(Alu::Cmp, Rcx, 1);
        self.a.setcc(Cc::E, Rdx);
        self.a.movzx8(Rdx, Rdx);
        self.call_rt(Rt::ParseInt);
        self.a.store(m(Rsp, 24), Rax);
        self.a.store(m(Rsp, 16), Rdx);
        self.a.load(Rdi, m(Rsp, 8));
        self.call_rt(Rt::Free);
        self.a.alui_m(Alu::Cmp, m(Rsp, 16), 0);
        self.a.jcc(Cc::E, bad_int);
        self.a.load(Rax, m(Rsp, 24));
        let unsigned = self.a.label();
        self.a.alui_m(Alu::Cmp, m(Rsp, 0), 1);
        self.a.jcc(Cc::Ne, unsigned);
        self.a.alu(Alu::Cmp, Rax, R14);
        self.a.jcc(Cc::L, bad_int);
        self.a.alu(Alu::Cmp, Rax, R15);
        self.a.jcc(Cc::G, bad_int);
        self.a.jmp(ok_val);
        self.a.bind(unsigned);
        self.a.alu(Alu::Cmp, Rax, R14);
        self.a.jcc(Cc::B, bad_int);
        self.a.alu(Alu::Cmp, Rax, R15);
        self.a.jcc(Cc::A, bad_int);
        self.a.bind(ok_val);
        self.a.mov(Rdx, Rax);
        self.a.movi(Rax, 1);
        self.a.jmp(out);

        self.a.bind(k_str);
        self.a.mov(Rcx, Rdx);
        self.a.mov(Rdx, Rax);
        self.a.movi(Rax, 1);
        self.a.jmp(out);

        // a double
        if doubles {
            self.a.bind(k_double);
            self.a.mov(Rdi, Rax);
            self.a.mov(Rsi, Rdx);
            self.call_rt(Rt::ParseDouble);
            self.a.store(m(Rsp, 24), Rax);
            self.a.store(m(Rsp, 16), Rdx);
            self.a.load(Rdi, m(Rsp, 8));
            self.call_rt(Rt::Free);
            self.a.alui_m(Alu::Cmp, m(Rsp, 16), 0);
            self.a.jcc(Cc::E, bad_double);
            self.a.load(Rdx, m(Rsp, 24));
            self.a.movi(Rax, 1);
            self.a.jmp(out);
        }

        // exactly one letter
        self.a.bind(k_char);
        {
            let c2 = self.a.label();
            let c3 = self.a.label();
            let c4 = self.a.label();
            let have_need = self.a.label();
            let bad = self.a.label();
            let done = self.a.label();
            self.a.mov(Rsi, Rax);
            self.a.mov(Rdi, Rdx);
            self.a.test(Rdi, Rdi);
            self.a.jcc(Cc::E, bad);
            self.a.load_u8(Rax, m(Rsi, 0));
            self.a.alui32(Alu::Cmp, Rax, 0x80);
            self.a.jcc(Cc::Ae, c2);
            self.a.movi(R8, 1);
            self.a.jmp(have_need);
            self.a.bind(c2);
            self.a.alui32(Alu::Cmp, Rax, 0xC0);
            self.a.jcc(Cc::B, bad);
            self.a.alui32(Alu::Cmp, Rax, 0xE0);
            self.a.jcc(Cc::Ae, c3);
            self.a.alui32(Alu::And, Rax, 0x1F);
            self.a.movi(R8, 2);
            self.a.jmp(have_need);
            self.a.bind(c3);
            self.a.alui32(Alu::Cmp, Rax, 0xF0);
            self.a.jcc(Cc::Ae, c4);
            self.a.alui32(Alu::And, Rax, 0x0F);
            self.a.movi(R8, 3);
            self.a.jmp(have_need);
            self.a.bind(c4);
            self.a.alui32(Alu::Cmp, Rax, 0xF8);
            self.a.jcc(Cc::Ae, bad);
            self.a.alui32(Alu::And, Rax, 0x07);
            self.a.movi(R8, 4);
            self.a.bind(have_need);
            self.a.alu(Alu::Cmp, Rdi, R8);
            self.a.jcc(Cc::Ne, bad);
            self.a.movi(R9, 1);
            let lp = self.a.here();
            self.a.alu(Alu::Cmp, R9, R8);
            self.a.jcc(Cc::Ae, done);
            self.a.load_u8(Rcx, mi(Rsi, R9, 1, 0));
            self.a.mov32(Rdx, Rcx);
            self.a.alui32(Alu::And, Rdx, 0xC0);
            self.a.alui32(Alu::Cmp, Rdx, 0x80);
            self.a.jcc(Cc::Ne, bad);
            self.a.shl_i(Rax, 6);
            self.a.alui32(Alu::And, Rcx, 0x3F);
            self.a.alu(Alu::Or, Rax, Rcx);
            self.a.inc(R9);
            self.a.jmp(lp);
            self.a.bind(done);
            self.a.store(m(Rsp, 24), Rax);
            self.a.load(Rdi, m(Rsp, 8));
            self.call_rt(Rt::Free);
            self.a.load(Rdx, m(Rsp, 24));
            self.a.movi(Rax, 1);
            self.a.jmp(out);
            self.a.bind(bad);
            self.a.load(Rdi, m(Rsp, 8));
            self.call_rt(Rt::Free);
            self.a.jmp(bad_char);
        }

        // yes / no
        self.a.bind(k_bool);
        {
            let bad = self.a.label();
            let yes = self.a.label();
            let no = self.a.label();
            self.a.mov(Rsi, Rax);
            self.a.mov(Rdi, Rdx);
            self.trim(bad);
            self.a.alui(Alu::Cmp, Rdi, if crate::he_runtime::on() { 6 } else { 5 });
            self.a.jcc(Cc::A, bad);
            self.a.movi(Rax, 0);
            self.a.mov(Rcx, Rdi);
            let pk = self.a.here();
            let lower_done = self.a.label();
            self.a.dec(Rcx);
            self.a.load_u8(Rdx, mi(Rsi, Rcx, 1, 0));
            self.a.alui32(Alu::Cmp, Rdx, b'A' as i32);
            self.a.jcc(Cc::B, lower_done);
            self.a.alui32(Alu::Cmp, Rdx, b'Z' as i32);
            self.a.jcc(Cc::A, lower_done);
            self.a.alui32(Alu::Or, Rdx, 0x20);
            self.a.bind(lower_done);
            self.a.shl_i(Rax, 8);
            self.a.alu(Alu::Or, Rax, Rdx);
            self.a.test(Rcx, Rcx);
            self.a.jcc(Cc::Ne, pk);
            let (yes_words, no_words): (&[&str], &[&str]) = if crate::he_runtime::on() {
                (&["y", "yes", "true", "1", "כן", "אמת"], &["n", "no", "false", "0", "לא", "שקר"])
            } else {
                (&["y", "yes", "true", "1"], &["n", "no", "false", "0"])
            };
            for &w in yes_words {
                self.cmp_key(w);
                self.a.jcc(Cc::E, yes);
            }
            for &w in no_words {
                self.cmp_key(w);
                self.a.jcc(Cc::E, no);
            }
            self.a.bind(bad);
            self.a.load(Rdi, m(Rsp, 8));
            self.call_rt(Rt::Free);
            self.a.jmp(bad_bool);
            for (l, v) in [(yes, 1), (no, 0)] {
                self.a.bind(l);
                self.a.load(Rdi, m(Rsp, 8));
                self.call_rt(Rt::Free);
                self.a.movi(Rdx, v);
                self.a.movi(Rax, 1);
                self.a.jmp(out);
            }
        }

        // asking again
        self.a.bind(bad_int);
        {
            let b = m(Rsp, 32);
            self.a.movi(Rax, 0);
            for k in 0..3 {
                self.a.store(plus(b, 8 * k), Rax);
            }
            self.sb_text(b, crate::he_runtime::word("please enter a whole number from "));
            self.a.lea(Rdi, b);
            self.a.mov(Rsi, R14);
            self.a.load(Rdx, m(Rsp, 0));
            self.a.alui32(Alu::Cmp, Rdx, 1);
            self.a.setcc(Cc::E, Rdx);
            self.a.movzx8(Rdx, Rdx);
            self.call_rt(Rt::SbInt);
            self.sb_text(b, crate::he_runtime::word(" to "));
            self.a.lea(Rdi, b);
            self.a.mov(Rsi, R15);
            self.a.load(Rdx, m(Rsp, 0));
            self.a.alui32(Alu::Cmp, Rdx, 1);
            self.a.setcc(Cc::E, Rdx);
            self.a.movzx8(Rdx, Rdx);
            self.call_rt(Rt::SbInt);
            self.sb_text(b, "\n");
            self.a.lea(Rdi, b);
            self.call_rt(Rt::SbFinish);
            self.a.store(m(Rsp, 8), Rax);
            self.a.mov(Rsi, Rax);
            self.a.movi(Rdi, 1);
            self.call_rt(Rt::Write);
            self.a.load(Rdi, m(Rsp, 8));
            self.call_rt(Rt::Free);
            self.a.jmp(again);
        }
        let mut asks = vec![(bad_char, crate::he_runtime::word("please enter exactly one letter\n")), (bad_bool, crate::he_runtime::word("please answer yes or no\n"))];
        if doubles {
            asks.push((bad_double, crate::he_runtime::word("please enter a number\n")));
        }
        for (l, msg) in asks {
            self.a.bind(l);
            self.a.movi(Rdi, 1);
            self.lea_lit(Rsi, msg);
            self.a.movi(Rdx, msg.len() as i64);
            self.call_rt(Rt::Write);
            self.a.jmp(again);
        }

        // the end of input: nothing read (as text: "")
        self.a.bind(eof);
        self.lea_lit(Rdx, "");
        self.a.movi(Rcx, 0);
        self.a.movi(Rax, 0);
        self.a.bind(out);
        self.a.alui(Alu::Add, Rsp, 64);
        for r in [R15, R14, R13, R12, Rbx] {
            self.a.pop(r);
        }
        self.a.ret();
    }

    fn cmp_key(&mut self, w: &str) {
        self.a.movi(Rcx, key(w));
        self.a.alu(Alu::Cmp, Rax, Rcx);
    }

    fn sb_text(&mut self, b: Mem, s: &str) {
        self.a.lea(Rdi, b);
        self.lea_lit(Rsi, s);
        self.a.movi(Rdx, s.len() as i64);
        self.call_rt(Rt::SbAppend);
    }

    // ---------- hidden typing for input.secret ----------

    fn restore_termios(&mut self) {
        let saved = self.bss("termios", 64);
        self.a.movi(Rdi, 0);
        self.a.movi(Rsi, 0x5402);
        self.a.lea(Rdx, saved);
        self.sys(16);
    }

    /// Makes Ctrl+C put the terminal back before the program stops.
    /// Running out of stack says so, instead of a bare crash. Linux: a
    /// SIGSEGV handler on a stack of its own (sigaltstack: the program's own
    /// one is used up by then; each thread sets one up too); Windows: a
    /// vectored exception handler, with stack set aside for it
    /// (SetThreadStackGuarantee, per thread).
    pub(crate) fn catch_overflow(&mut self) {
        match self.os {
            Os::Linux => {
                let alt = self.bss("sig_stack", 32768);
                let ss = self.bss("sig_ss", 24);
                self.a.lea(Rax, alt);
                self.a.store(ss, Rax);
                self.a.store_imm(plus(ss, 8), 0);
                self.a.movi(Rax, 32768);
                self.a.store(plus(ss, 16), Rax);
                self.a.lea(Rdi, ss);
                self.a.movi(Rsi, 0);
                self.sys(131);
                let act = self.bss("segv_act", 32);
                let h = self.rt_label(Rt::StackOverflow);
                let ret = self.rt_label(Rt::SigReturn);
                self.a.lea(Rax, rip(Target::Label(h)));
                self.a.store(act, Rax);
                // SA_ONSTACK | SA_RESTORER | SA_SIGINFO
                self.a.movi(Rax, 0x0800_0000 | 0x0400_0000 | 4);
                self.a.store(plus(act, 8), Rax);
                self.a.lea(Rax, rip(Target::Label(ret)));
                self.a.store(plus(act, 16), Rax);
                self.a.store_imm(plus(act, 24), 0);
                self.a.movi(Rdi, 11);
                self.a.lea(Rsi, act);
                self.a.movi(Rdx, 0);
                self.a.movi(R10, 8);
                self.sys(13);
            }
            Os::Windows => {
                let h = self.rt_label(Rt::StackOverflow);
                self.a.movi(Rcx, 1);
                self.a.lea(Rdx, rip(Target::Label(h)));
                self.win_call("AddVectoredExceptionHandler", &[]);
                self.stack_guarantee();
            }
        }
    }

    /// Windows: room kept on this thread's stack for the overflow handler.
    pub(crate) fn stack_guarantee(&mut self) {
        self.a.push(Rax);
        self.a.push(Rax);
        self.a.movi(Rax, 65536);
        self.a.store(m(Rsp, 0), Rax);
        self.a.mov(Rcx, Rsp);
        self.win_call("SetThreadStackGuarantee", &[]);
        self.a.pop(Rax);
        self.a.pop(Rax);
    }

    pub(crate) fn on_ctrl_c(&mut self) {
        match self.os {
            Os::Linux => {
                let act = self.bss("sigaction", 32);
                let h = self.rt_label(Rt::SigInt);
                let ret = self.rt_label(Rt::SigReturn);
                self.a.lea(Rax, rip(Target::Label(h)));
                self.a.store(act, Rax);
                self.a.movi(Rax, 0x0400_0000);
                self.a.store(plus(act, 8), Rax);
                self.a.lea(Rax, rip(Target::Label(ret)));
                self.a.store(plus(act, 16), Rax);
                self.a.store_imm(plus(act, 24), 0);
                self.a.movi(Rdi, 2);
                self.a.lea(Rsi, act);
                self.a.movi(Rdx, 0);
                self.a.movi(R10, 8);
                self.sys(13);
            }
            Os::Windows => {
                let h = self.rt_label(Rt::CtrlHandler);
                self.a.lea(Rcx, rip(Target::Label(h)));
                self.a.movi(Rdx, 1);
                self.win_call("SetConsoleCtrlHandler", &[]);
            }
        }
    }

    fn rt_echo_off(&mut self) {
        let flag = self.bss("echo_off", 8);
        let done = self.a.label();
        match self.os {
            Os::Linux => {
                let saved = self.bss("termios", 64);
                let tmp = self.bss("termios_tmp", 64);
                self.a.movi(Rdi, 0);
                self.a.movi(Rsi, 0x5401);
                self.a.lea(Rdx, saved);
                self.sys(16);
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::Ne, done);
                self.a.store_imm(flag, 1);
                self.a.lea(Rsi, saved);
                self.a.lea(Rdi, tmp);
                self.a.movi(Rcx, 64);
                self.a.rep_movsb();
                self.a.load32(Rax, plus(saved, 12));
                self.a.alui32(Alu::And, Rax, !8);
                self.a.store32(plus(tmp, 12), Rax);
                self.a.movi(Rdi, 0);
                self.a.movi(Rsi, 0x5402);
                self.a.lea(Rdx, tmp);
                self.sys(16);
                self.on_ctrl_c();
            }
            Os::Windows => {
                let handles = self.bss("handles", 24);
                let mode = self.bss("cmode", 8);
                self.a.load(Rcx, handles);
                self.a.lea(Rdx, mode);
                self.win_call("GetConsoleMode", &[]);
                self.a.test32(Rax, Rax);
                self.a.jcc(Cc::E, done);
                self.a.store_imm(flag, 1);
                self.a.load(Rcx, handles);
                self.a.load32(Rdx, mode);
                self.a.alui32(Alu::And, Rdx, !4);
                self.win_call("SetConsoleMode", &[]);
                self.on_ctrl_c();
            }
        }
        self.a.bind(done);
        self.a.ret();
    }

    fn rt_echo_on(&mut self) {
        // only if echo really was turned off; the Enter key wasn't shown,
        // so move to the next line too
        let flag = self.bss("echo_off", 8);
        let done = self.a.label();
        self.a.alui_m(Alu::Cmp, flag, 0);
        self.a.jcc(Cc::E, done);
        self.a.store_imm(flag, 0);
        self.a.movi(Rdi, 1);
        self.lea_lit(Rsi, "\n");
        self.a.movi(Rdx, 1);
        self.call_rt(Rt::Write);
        match self.os {
            Os::Linux => {
                let act = self.bss("sigaction", 32);
                self.restore_termios();
                if !self.uses_rt(Rt::Key) {
                    self.a.store_imm(act, 0);
                    self.a.movi(Rdi, 2);
                    self.a.lea(Rsi, act);
                    self.a.movi(Rdx, 0);
                    self.a.movi(R10, 8);
                    self.sys(13);
                }
            }
            Os::Windows => {
                let handles = self.bss("handles", 24);
                let mode = self.bss("cmode", 8);
                self.a.load(Rcx, handles);
                self.a.load32(Rdx, mode);
                self.win_call("SetConsoleMode", &[]);
                if !self.uses_rt(Rt::Key) {
                    let h = self.rt_label(Rt::CtrlHandler);
                    self.a.lea(Rcx, rip(Target::Label(h)));
                    self.a.movi(Rdx, 0);
                    self.win_call("SetConsoleCtrlHandler", &[]);
                }
            }
        }
        self.a.bind(done);
        self.a.ret();
    }
}
