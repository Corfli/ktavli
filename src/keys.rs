// Keys: key() and key(ms), linked in only when used.
//
// The first key() puts the terminal in key mode: no echo, and no waiting
// for Enter. It goes back to normal when the program ends however it ends
// (exit, an error, Ctrl+C), and while input() reads a line. Bytes come from
// the buffer input() uses. Arrows and the like arrive as escape sequences
// (on Windows too: the console is asked for VT input). When stdin isn't a
// terminal, the same bytes are read from it as they are.

use crate::codegen::{Gen, Os, Rt};
use crate::runtime::INBUF;
use crate::x86::*;

/// How long the rest of an escape sequence may take to come (ms).
const GAP_MS: i64 = 30;

fn at(mm: Mem, d: i32) -> Mem {
    Mem { disp: mm.disp + d, ..mm }
}

impl<'a> Gen<'a> {
    pub(crate) fn emit_key_rt(&mut self, r: Rt) {
        match r {
            Rt::Key => self.rt_key(),
            Rt::KeyByte => self.rt_key_byte(),
            Rt::KeyWait => self.rt_key_wait(),
            Rt::KeyRaw => self.rt_key_raw(),
            Rt::KeyRestore => self.rt_key_restore(),
            _ => unreachable!(),
        }
    }

    fn rt_key_raw(&mut self) {
        // key mode on (once): flag 1 = on, 2 = stdin isn't a terminal
        let flag = self.bss("key_raw", 8);
        let done = self.a.label();
        self.a.alui_m(Alu::Cmp, flag, 0);
        self.a.jcc(Cc::Ne, done);
        match self.os {
            Os::Linux => {
                let saved = self.bss("key_termios", 64);
                let tmp = self.bss("termios_tmp", 64);
                let tty = self.a.label();
                self.a.movi(Rdi, 0);
                self.a.movi(Rsi, 0x5401);
                self.a.lea(Rdx, saved);
                self.sys(16);
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::E, tty);
                self.a.store_imm(flag, 2);
                self.a.jmp(done);
                self.a.bind(tty);
                self.a.lea(Rsi, saved);
                self.a.lea(Rdi, tmp);
                self.a.movi(Rcx, 64);
                self.a.rep_movsb();
                // no ICANON, no ECHO; a read gives back as soon as 1 byte is in
                self.a.load32(Rax, at(saved, 12));
                self.a.alui32(Alu::And, Rax, !0xA);
                self.a.store32(at(tmp, 12), Rax);
                self.a.store8_imm(at(tmp, 17 + 5), 0);
                self.a.store8_imm(at(tmp, 17 + 6), 1);
                self.a.movi(Rdi, 0);
                self.a.movi(Rsi, 0x5402);
                self.a.lea(Rdx, tmp);
                self.sys(16);
            }
            Os::Windows => {
                let handles = self.bss("handles", 24);
                let mode = self.bss("key_cmode", 8);
                let (console, set) = (self.a.label(), self.a.label());
                self.a.load(Rcx, handles);
                self.a.lea(Rdx, mode);
                self.win_call("GetConsoleMode", &[]);
                self.a.test32(Rax, Rax);
                self.a.jcc(Cc::Ne, console);
                self.a.store_imm(flag, 2);
                self.a.jmp(done);
                self.a.bind(console);
                // no line input, no echo, VT sequences for arrows (if the
                // console can't, without them)
                self.a.load(Rcx, handles);
                self.a.load32(Rdx, mode);
                self.a.alui32(Alu::And, Rdx, !6);
                self.a.alui32(Alu::Or, Rdx, 0x200);
                self.win_call("SetConsoleMode", &[]);
                self.a.test32(Rax, Rax);
                self.a.jcc(Cc::Ne, set);
                self.a.load(Rcx, handles);
                self.a.load32(Rdx, mode);
                self.a.alui32(Alu::And, Rdx, !6);
                self.win_call("SetConsoleMode", &[]);
                self.a.bind(set);
            }
        }
        self.a.store_imm(flag, 1);
        self.on_ctrl_c();
        self.a.bind(done);
        self.a.ret();
    }

    fn rt_key_restore(&mut self) {
        // key mode off, if it's on
        let flag = self.bss("key_raw", 8);
        let done = self.a.label();
        self.a.alui_m(Alu::Cmp, flag, 1);
        self.a.jcc(Cc::Ne, done);
        self.a.store_imm(flag, 0);
        match self.os {
            Os::Linux => {
                let saved = self.bss("key_termios", 64);
                self.a.movi(Rdi, 0);
                self.a.movi(Rsi, 0x5402);
                self.a.lea(Rdx, saved);
                self.sys(16);
            }
            Os::Windows => {
                let handles = self.bss("handles", 24);
                let mode = self.bss("key_cmode", 8);
                self.a.load(Rcx, handles);
                self.a.load32(Rdx, mode);
                self.win_call("SetConsoleMode", &[]);
            }
        }
        self.a.bind(done);
        self.a.ret();
    }

    /// rdi = ms to wait (0: just look) -> rax = 1 if there's input to read.
    /// Waits in the system, so other tasks don't run meanwhile.
    fn key_ready(&mut self) {
        match self.os {
            Os::Linux => {
                // struct pollfd: fd 0, events POLLIN, revents 0
                let pfd = self.bss("key_pollfd", 8);
                let (again, yes, out) = (self.a.here(), self.a.label(), self.a.label());
                self.a.movi(Rax, 1 << 32);
                self.a.store(pfd, Rax);
                self.a.mov(Rdx, Rdi);
                self.a.lea(Rdi, pfd);
                self.a.movi(Rsi, 1);
                self.sys(7);
                self.a.mov(Rdi, Rdx);
                self.a.alui(Alu::Cmp, Rax, -4);
                self.a.jcc(Cc::E, again);
                // input, or an error that the read will see
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::Ne, yes);
                self.a.movi(Rax, 0);
                self.a.jmp(out);
                self.a.bind(yes);
                self.a.movi(Rax, 1);
                self.a.bind(out);
            }
            Os::Windows => {
                // only a key going down with a letter counts; other console
                // events (keys going up, the mouse, focus) are taken away
                let handles = self.bss("handles", 24);
                let flag = self.bss("key_raw", 8);
                let rec = self.bss("key_rec", 24);
                let n = self.bss("key_n", 8);
                let (yes, no, out, take) = (self.a.label(), self.a.label(), self.a.label(), self.a.label());
                self.a.alui_m(Alu::Cmp, flag, 1);
                self.a.jcc(Cc::Ne, yes);
                self.a.push(Rbx);
                self.a.mov(Rbx, Rdi);
                let look = self.a.here();
                self.a.load(Rcx, handles);
                self.a.lea(Rdx, rec);
                self.a.movi(R8, 1);
                self.a.lea(R9, n);
                self.win_call("PeekConsoleInputW", &[]);
                self.a.load32(Rax, n);
                self.a.test(Rax, Rax);
                let wait = self.a.label();
                self.a.jcc(Cc::E, wait);
                // KEY_EVENT, bKeyDown, uChar != 0
                self.a.load_u16(Rax, rec);
                self.a.alui(Alu::Cmp, Rax, 1);
                self.a.jcc(Cc::Ne, take);
                self.a.load32(Rax, at(rec, 4));
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::E, take);
                self.a.load_u16(Rax, at(rec, 14));
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::Ne, out);
                // no letter: arrows and the like (when the console doesn't
                // send VT sequences itself) become the sequence they'd be
                let mut vks = vec![];
                self.a.load_u16(Rax, at(rec, 10));
                for (vk, seq) in [(0x26, "\x1b[A"), (0x28, "\x1b[B"), (0x27, "\x1b[C"), (0x25, "\x1b[D"), (0x24, "\x1b[H"), (0x23, "\x1b[F"), (0x21, "\x1b[5~"), (0x22, "\x1b[6~"), (0x2D, "\x1b[2~"), (0x2E, "\x1b[3~")] {
                    let l = self.a.label();
                    self.a.alui(Alu::Cmp, Rax, vk);
                    self.a.jcc(Cc::E, l);
                    vks.push((l, seq));
                }
                self.a.jmp(take);
                let inbuf = self.bss("inbuf", INBUF as u32);
                let pos = self.bss("in_pos", 8);
                let end_ = self.bss("in_end", 8);
                for (l, seq) in vks {
                    self.a.bind(l);
                    // (the buffer is empty: key() only waits once it is)
                    for (k, b) in seq.bytes().enumerate() {
                        self.a.store8_imm(at(inbuf, k as i32), b);
                    }
                    self.a.store_imm(pos, 0);
                    self.a.store_imm(end_, seq.len() as i32);
                    self.a.load(Rcx, handles);
                    self.a.lea(Rdx, rec);
                    self.a.movi(R8, 1);
                    self.a.lea(R9, n);
                    self.win_call("ReadConsoleInputW", &[]);
                    self.a.jmp(out);
                }
                self.a.bind(take);
                self.a.load(Rcx, handles);
                self.a.lea(Rdx, rec);
                self.a.movi(R8, 1);
                self.a.lea(R9, n);
                self.win_call("ReadConsoleInputW", &[]);
                self.a.jmp(look);
                self.a.bind(wait);
                self.a.load(Rcx, handles);
                self.a.mov(Rdx, Rbx);
                self.win_call("WaitForSingleObject", &[]);
                // WAIT_OBJECT_0: something came; a timeout or failure: no key
                self.a.test32(Rax, Rax);
                self.a.jcc(Cc::Ne, no);
                self.a.jmp(look);
                self.a.bind(no);
                self.a.pop(Rbx);
                self.a.movi(Rax, 0);
                let end = self.a.label();
                self.a.jmp(end);
                self.a.bind(out);
                self.a.pop(Rbx);
                self.a.bind(yes);
                self.a.movi(Rax, 1);
                self.a.bind(end);
            }
        }
    }

    fn rt_key_wait(&mut self) {
        // rdi = ms to wait, -1 for as long as it takes -> rax = 1 if there's
        // input to read, 0 if the time ran out
        if !self.uses_rt(Rt::TaskSpawn) {
            if self.os == Os::Windows {
                // INFINITE is 0xFFFFFFFF
                self.a.mov32(Rdi, Rdi);
            }
            self.key_ready();
            self.a.ret();
            return;
        }
        // with tasks: look, and let the others run a millisecond at a time
        let (top, yes, no) = (self.a.label(), self.a.label(), self.a.label());
        self.a.push(Rbx);
        self.a.push(R12);
        self.a.mov(R12, Rdi);
        self.a.movi(Rbx, -1);
        self.a.test(R12, R12);
        self.a.jcc(Cc::S, top);
        self.call_rt(Rt::ClockNs);
        self.a.imul_i(R12, R12, 1_000_000);
        self.a.lea(Rbx, mi(Rax, R12, 1, 0));
        self.a.bind(top);
        self.a.movi(Rdi, 0);
        self.key_ready();
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::Ne, yes);
        self.a.test(Rbx, Rbx);
        let forever = self.a.label();
        self.a.jcc(Cc::S, forever);
        self.call_rt(Rt::ClockNs);
        self.a.alu(Alu::Cmp, Rax, Rbx);
        self.a.jcc(Cc::Ge, no);
        self.a.bind(forever);
        self.a.movi(Rdi, 1_000_000);
        self.call_rt(Rt::WaitNs);
        self.a.jmp(top);
        self.a.bind(no);
        self.a.movi(Rax, 0);
        let out = self.a.label();
        self.a.jmp(out);
        self.a.bind(yes);
        self.a.movi(Rax, 1);
        self.a.bind(out);
        self.a.pop(R12);
        self.a.pop(Rbx);
        self.a.ret();
    }

    fn rt_key_byte(&mut self) {
        // rdi = ms to wait, -1 for as long as it takes -> rax = the next byte
        // of input, or -1 if none came in time (or the input ended)
        let inbuf = self.bss("inbuf", INBUF as u32);
        let pos = self.bss("in_pos", 8);
        let end = self.bss("in_end", 8);
        let eof = self.bss("in_eof", 8);
        let (top, have, none, out, set_eof) = (self.a.label(), self.a.label(), self.a.label(), self.a.label(), self.a.label());
        self.a.push(Rbx);
        self.a.mov(Rbx, Rdi);
        self.a.bind(top);
        self.a.load(Rax, pos);
        self.a.alu_m(Alu::Cmp, Rax, end);
        self.a.jcc(Cc::B, have);
        self.a.alui_m(Alu::Cmp, eof, 0);
        self.a.jcc(Cc::Ne, none);
        self.a.mov(Rdi, Rbx);
        self.call_rt(Rt::KeyWait);
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::E, none);
        // waiting may have put a key's sequence in the buffer (Windows)
        self.a.load(Rax, pos);
        self.a.alu_m(Alu::Cmp, Rax, end);
        self.a.jcc(Cc::B, have);
        self.call_rt(Rt::Refill);
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::Le, set_eof);
        self.a.store_imm(pos, 0);
        self.a.store(end, Rax);
        self.a.jmp(top);
        self.a.bind(set_eof);
        self.a.store_imm(eof, 1);
        self.a.bind(none);
        self.a.movi(Rax, -1);
        self.a.jmp(out);
        self.a.bind(have);
        self.a.lea(Rcx, inbuf);
        self.a.load_u8(Rcx, mi(Rcx, Rax, 1, 0));
        self.a.inc(Rax);
        self.a.store(pos, Rax);
        self.a.mov(Rax, Rcx);
        self.a.bind(out);
        self.a.pop(Rbx);
        self.a.ret();
    }

    /// rax, rdx = the literal `s`, then to `out`.
    fn key_name(&mut self, s: &str, out: Label) {
        self.lea_lit(Rax, s);
        self.a.movi(Rdx, s.len() as i64);
        self.a.jmp(out);
    }

    fn rt_key(&mut self) {
        // rdi = ms to wait, -1 for as long as it takes -> rax, rdx = the key:
        // a letter, "up" "down" "left" "right" "enter" "esc" "backspace"
        // "tab" "delete" "home" "end" "pageup" "pagedown" "insert",
        // "ctrl+a".."ctrl+z", or "" if none came in time
        for r in [Rbx, R12, R13] {
            self.a.push(r);
        }
        self.a.alui(Alu::Sub, Rsp, 16);
        self.a.mov(R12, Rdi);
        self.call_rt(Rt::KeyRaw);
        self.a.mov(Rdi, R12);
        self.call_rt(Rt::KeyByte);
        // r12 = the bytes of the key, for the ones that become a string
        self.a.mov(R12, Rsp);
        let out = self.a.label();
        let (esc, ctrl, ascii, empty, multi) = (self.a.label(), self.a.label(), self.a.label(), self.a.label(), self.a.label());
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::S, empty);
        self.a.mov(Rbx, Rax);
        let names: [(i32, &str); 6] = [(13, "enter"), (10, "enter"), (127, "backspace"), (8, "backspace"), (9, "tab"), (0, "")];
        let mut named = vec![];
        for (b, name) in names {
            let l = self.a.label();
            self.a.alui(Alu::Cmp, Rbx, b);
            self.a.jcc(Cc::E, l);
            named.push((l, name));
        }
        self.a.alui(Alu::Cmp, Rbx, 27);
        self.a.jcc(Cc::E, esc);
        self.a.alui(Alu::Cmp, Rbx, 27);
        self.a.jcc(Cc::B, ctrl);
        self.a.alui(Alu::Cmp, Rbx, 32);
        self.a.jcc(Cc::B, empty);
        self.a.alui(Alu::Cmp, Rbx, 0x80);
        self.a.jcc(Cc::Ae, multi);
        // one ASCII letter
        self.a.bind(ascii);
        self.a.store8(m(R12, 0), Rbx);
        self.a.mov(Rdi, R12);
        self.a.movi(Rsi, 1);
        self.call_rt(Rt::StrDup);
        self.a.jmp(out);
        // ctrl+a .. ctrl+z
        self.a.bind(ctrl);
        for (k, c) in b"ctrl+".iter().enumerate() {
            self.a.store8_imm(m(R12, k as i32), *c);
        }
        self.a.alui(Alu::Add, Rbx, b'a' as i32 - 1);
        self.a.store8(m(R12, 5), Rbx);
        self.a.mov(Rdi, R12);
        self.a.movi(Rsi, 6);
        self.call_rt(Rt::StrDup);
        self.a.jmp(out);
        // a letter in UTF-8: the lead byte says how many bytes follow
        self.a.bind(multi);
        self.a.store8(m(R12, 0), Rbx);
        self.a.movi(R13, 1);
        let (three, four, more, got) = (self.a.label(), self.a.label(), self.a.label(), self.a.label());
        self.a.alui(Alu::Cmp, Rbx, 0xE0);
        self.a.jcc(Cc::Ae, three);
        self.a.movi(Rbx, 2);
        self.a.jmp(more);
        self.a.bind(three);
        self.a.alui(Alu::Cmp, Rbx, 0xF0);
        self.a.jcc(Cc::Ae, four);
        self.a.movi(Rbx, 3);
        self.a.jmp(more);
        self.a.bind(four);
        self.a.movi(Rbx, 4);
        self.a.bind(more);
        self.a.alu(Alu::Cmp, R13, Rbx);
        self.a.jcc(Cc::Ae, got);
        self.a.movi(Rdi, GAP_MS);
        self.call_rt(Rt::KeyByte);
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::S, got);
        self.a.store8(mi(R12, R13, 1, 0), Rax);
        self.a.inc(R13);
        self.a.jmp(more);
        self.a.bind(got);
        self.a.mov(Rdi, R12);
        self.a.mov(Rsi, R13);
        self.call_rt(Rt::StrDup);
        self.a.jmp(out);
        // esc alone, or ESC [ x / ESC O x / ESC [ n ~
        self.a.bind(esc);
        let just_esc = self.a.label();
        self.a.movi(Rdi, GAP_MS);
        self.call_rt(Rt::KeyByte);
        self.a.alui(Alu::Cmp, Rax, b'[' as i32);
        let csi = self.a.label();
        self.a.jcc(Cc::E, csi);
        self.a.alui(Alu::Cmp, Rax, b'O' as i32);
        self.a.jcc(Cc::Ne, just_esc);
        self.a.bind(csi);
        self.a.movi(Rdi, GAP_MS);
        self.call_rt(Rt::KeyByte);
        let mut seq = vec![];
        for (b, name) in [(b'A', "up"), (b'B', "down"), (b'C', "right"), (b'D', "left"), (b'H', "home"), (b'F', "end")] {
            let l = self.a.label();
            self.a.alui(Alu::Cmp, Rax, b as i32);
            self.a.jcc(Cc::E, l);
            seq.push((l, name));
        }
        // a number then ~ (more bytes, like ;5 for ctrl, are skipped)
        self.a.mov(Rbx, Rax);
        self.a.alui(Alu::Sub, Rax, b'0' as i32);
        self.a.alui(Alu::Cmp, Rax, 9);
        self.a.jcc(Cc::A, just_esc);
        let skip = self.a.here();
        self.a.movi(Rdi, GAP_MS);
        self.call_rt(Rt::KeyByte);
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::S, just_esc);
        self.a.alui(Alu::Cmp, Rax, b'~' as i32);
        self.a.jcc(Cc::Ne, skip);
        for (b, name) in [(b'1', "home"), (b'2', "insert"), (b'3', "delete"), (b'4', "end"), (b'5', "pageup"), (b'6', "pagedown"), (b'7', "home"), (b'8', "end")] {
            let l = self.a.label();
            self.a.alui(Alu::Cmp, Rbx, b as i32);
            self.a.jcc(Cc::E, l);
            seq.push((l, name));
        }
        self.a.bind(just_esc);
        self.key_name("esc", out);
        for (l, name) in seq.into_iter().chain(named) {
            self.a.bind(l);
            self.key_name(name, out);
        }
        self.a.bind(empty);
        self.key_name("", out);
        self.a.bind(out);
        self.a.alui(Alu::Add, Rsp, 16);
        for r in [R13, R12, Rbx] {
            self.a.pop(r);
        }
        self.a.ret();
    }
}
