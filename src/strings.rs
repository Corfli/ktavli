// String methods (`s.upper()`, `s.find(t)`, ...): runtime routines in
// machine code, linked in only when a program uses them. Every method that
// gives back a string makes a fresh heap string (or the empty literal), so
// the caller owns it like any other new string.
//
// Arguments come in rdi, rsi (the string), then rdx, rcx (a second string
// or a number), then r8, r9; results in rax (+ rdx).

use crate::codegen::{Gen, Rt};
use crate::x86::*;

impl<'a> Gen<'a> {
    pub(crate) fn emit_str_rt(&mut self, r: Rt) {
        match r {
            Rt::StrUpper => {
                self.a.movi(R8, b'a' as i64);
                let c = self.rt_label(Rt::StrCase);
                self.a.jmp(c);
            }
            Rt::StrLower => {
                self.a.movi(R8, b'A' as i64);
                let c = self.rt_label(Rt::StrCase);
                self.a.jmp(c);
            }
            Rt::StrCase => self.rt_str_case(),
            Rt::StrDup => self.rt_str_dup(),
            Rt::StrSkip => self.rt_str_skip(),
            Rt::StrSlice => self.rt_str_slice(),
            Rt::StrAt => self.rt_str_at(),
            Rt::StrDecode => self.rt_str_decode(),
            Rt::StrNext => self.rt_str_next(),
            Rt::StrPad => self.rt_str_pad(),
            Rt::StrTrim => self.rt_str_trim(),
            Rt::StrFindByte => self.rt_str_find_byte(),
            Rt::StrContains => {
                // (s, t) -> rax = 1 if t is in s
                self.call_rt(Rt::StrFindByte);
                self.a.test(Rax, Rax);
                self.a.setcc(Cc::Ns, Rax);
                self.a.movzx8(Rax, Rax);
                self.a.ret();
            }
            Rt::StrFind => {
                // (s, t) -> rax = where t starts in s, counted in letters, or -1
                let none = self.a.label();
                self.a.push(Rdi);
                self.call_rt(Rt::StrFindByte);
                self.a.pop(Rdi);
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::S, none);
                self.a.mov(Rsi, Rax);
                let chars = self.rt_label(Rt::StrChars);
                self.a.jmp(chars);
                self.a.bind(none);
                self.a.ret();
            }
            Rt::StrStarts => {
                // (s, t) -> rax = 1 if s starts with t
                let no = self.a.label();
                self.a.alu(Alu::Cmp, Rcx, Rsi);
                self.a.jcc(Cc::A, no);
                self.a.mov(Rsi, Rcx);
                let eq = self.rt_label(Rt::StrEq);
                self.a.jmp(eq);
                self.a.bind(no);
                self.a.movi(Rax, 0);
                self.a.ret();
            }
            Rt::StrEnds => {
                // (s, t) -> rax = 1 if s ends with t
                let no = self.a.label();
                self.a.alu(Alu::Cmp, Rcx, Rsi);
                self.a.jcc(Cc::A, no);
                self.a.alu(Alu::Add, Rdi, Rsi);
                self.a.alu(Alu::Sub, Rdi, Rcx);
                self.a.mov(Rsi, Rcx);
                let eq = self.rt_label(Rt::StrEq);
                self.a.jmp(eq);
                self.a.bind(no);
                self.a.movi(Rax, 0);
                self.a.ret();
            }
            Rt::StrRepeat => self.rt_str_repeat(),
            Rt::StrReplace => self.rt_str_replace(),
            Rt::StrSplit => self.rt_str_split(),
            Rt::StrWords => self.rt_str_words(),
            Rt::StrLines => self.rt_str_lines(),
            Rt::ArgsInit => self.rt_args_init(),
            Rt::StrIsInt => {
                // (rdi, rsi) -> rax = 1 if int(s) would work (a whole number that fits int)
                let no = self.a.label();
                self.a.movi(Rdx, 1);
                self.call_rt(Rt::ParseInt);
                self.a.test(Rdx, Rdx);
                self.a.jcc(Cc::E, no);
                self.a.movi(Rcx, i32::MIN as i64);
                self.a.alu(Alu::Cmp, Rax, Rcx);
                self.a.jcc(Cc::L, no);
                self.a.movi(Rcx, i32::MAX as i64);
                self.a.alu(Alu::Cmp, Rax, Rcx);
                self.a.jcc(Cc::G, no);
                self.a.movi(Rax, 1);
                self.a.ret();
                self.a.bind(no);
                self.a.movi(Rax, 0);
                self.a.ret();
            }
            Rt::StrToChars => self.rt_str_to_chars(),
            _ => unreachable!("not a string method routine"),
        }
    }

    fn empty_str(&mut self) {
        self.lea_lit(Rax, "");
        self.a.movi(Rdx, 0);
        self.a.ret();
    }

    fn rt_str_dup(&mut self) {
        // (rdi, rsi) -> rax, rdx = a fresh copy, even of a literal
        let empty = self.a.label();
        self.a.test(Rsi, Rsi);
        self.a.jcc(Cc::E, empty);
        self.a.push(Rdi);
        self.a.push(Rsi);
        self.a.mov(Rdi, Rsi);
        self.call_rt(Rt::Alloc);
        self.a.pop(Rcx);
        self.a.pop(Rsi);
        self.a.mov(Rdx, Rcx);
        self.a.mov(Rdi, Rax);
        self.a.rep_movsb();
        self.a.ret();
        self.a.bind(empty);
        self.empty_str();
    }

    fn rt_str_case(&mut self) {
        // (rdi, rsi), r8 = 'a' (to upper) or 'A' (to lower) -> a new string
        // with those 26 letters flipped; every other byte stays
        let empty = self.a.label();
        let keep = self.a.label();
        self.a.test(Rsi, Rsi);
        self.a.jcc(Cc::E, empty);
        self.a.push(Rdi);
        self.a.push(Rsi);
        self.a.push(R8);
        self.a.mov(Rdi, Rsi);
        self.call_rt(Rt::Alloc);
        self.a.pop(R8);
        self.a.pop(Rcx);
        self.a.pop(Rsi);
        self.a.mov(Rdx, Rcx);
        self.a.movi(R9, 0);
        let top = self.a.here();
        self.a.load_u8(R10, mi(Rsi, R9, 1, 0));
        self.a.mov(R11, R10);
        self.a.alu(Alu::Sub, R11, R8);
        self.a.alui(Alu::Cmp, R11, 25);
        self.a.jcc(Cc::A, keep);
        self.a.alui(Alu::Xor, R10, 0x20);
        self.a.bind(keep);
        self.a.store8(mi(Rax, R9, 1, 0), R10);
        self.a.inc(R9);
        self.a.alu(Alu::Cmp, R9, Rcx);
        self.a.jcc(Cc::B, top);
        self.a.ret();
        self.a.bind(empty);
        self.empty_str();
    }

    /// Jumps to `yes` if the byte in eax is a space, tab, newline, \v, \f or \r.
    fn if_space(&mut self, yes: Label) {
        self.a.alui32(Alu::Cmp, Rax, 32);
        self.a.jcc(Cc::E, yes);
        self.a.alui32(Alu::Sub, Rax, 9);
        self.a.alui32(Alu::Cmp, Rax, 4);
        self.a.jcc(Cc::Be, yes);
    }

    fn rt_str_trim(&mut self) {
        // (rdi, rsi) -> a new string without spaces at either end
        let front = self.a.label();
        let back = self.a.label();
        let none = self.a.label();
        let done = self.a.label();
        self.a.lea(Rcx, mi(Rdi, Rsi, 1, 0));
        let f = self.a.here();
        self.a.alu(Alu::Cmp, Rdi, Rcx);
        self.a.jcc(Cc::Ae, none);
        self.a.load_u8(Rax, m(Rdi, 0));
        self.if_space(front);
        let b = self.a.here();
        self.a.load_u8(Rax, m(Rcx, -1));
        self.if_space(back);
        self.a.jmp(done);
        self.a.bind(front);
        self.a.inc(Rdi);
        self.a.jmp(f);
        self.a.bind(back);
        self.a.dec(Rcx);
        self.a.jmp(b);
        self.a.bind(done);
        self.a.mov(Rsi, Rcx);
        self.a.alu(Alu::Sub, Rsi, Rdi);
        let dup = self.rt_label(Rt::StrDup);
        self.a.jmp(dup);
        self.a.bind(none);
        self.empty_str();
    }

    fn rt_str_find_byte(&mut self) {
        // (rdi, rsi) = s, (rdx, rcx) = t -> rax = byte where t first starts
        // in s, or -1. An empty t is found at 0.
        let none = self.a.label();
        let zero = self.a.label();
        let next = self.a.label();
        let found = self.a.label();
        self.a.test(Rcx, Rcx);
        self.a.jcc(Cc::E, zero);
        self.a.alu(Alu::Cmp, Rcx, Rsi);
        self.a.jcc(Cc::A, none);
        self.a.mov(R8, Rsi);
        self.a.alu(Alu::Sub, R8, Rcx);
        self.a.movi(R9, 0);
        self.a.load_u8(R10, m(Rdx, 0));
        let top = self.a.here();
        self.a.load_u8(R11, mi(Rdi, R9, 1, 0));
        self.a.alu(Alu::Cmp, R11, R10);
        self.a.jcc(Cc::Ne, next);
        self.a.push(Rdi);
        self.a.push(Rsi);
        self.a.push(Rcx);
        self.a.lea(Rsi, mi(Rdi, R9, 1, 0));
        self.a.mov(Rdi, Rdx);
        self.a.repe_cmpsb();
        self.a.pop(Rcx);
        self.a.pop(Rsi);
        self.a.pop(Rdi);
        self.a.jcc(Cc::E, found);
        self.a.bind(next);
        self.a.inc(R9);
        self.a.alu(Alu::Cmp, R9, R8);
        self.a.jcc(Cc::Be, top);
        self.a.bind(none);
        self.a.movi(Rax, -1);
        self.a.ret();
        self.a.bind(found);
        self.a.mov(Rax, R9);
        self.a.ret();
        self.a.bind(zero);
        self.a.movi(Rax, 0);
        self.a.ret();
    }

    fn rt_str_repeat(&mut self) {
        // (rdi, rsi), rdx = times -> a new string
        let empty = self.a.label();
        let big = self.a.label();
        self.a.test(Rdx, Rdx);
        self.a.jcc(Cc::Le, empty);
        self.a.test(Rsi, Rsi);
        self.a.jcc(Cc::E, empty);
        self.a.mov(Rax, Rsi);
        self.a.imul(Rax, Rdx);
        self.a.jcc(Cc::O, big);
        self.a.push(Rbx);
        self.a.push(R12);
        self.a.push(R13);
        self.a.push(R14);
        self.a.mov(Rbx, Rdi);
        self.a.mov(R12, Rsi);
        self.a.mov(R13, Rdx);
        self.a.mov(R14, Rax);
        self.a.mov(Rdi, Rax);
        self.call_rt(Rt::Alloc);
        self.a.mov(Rdi, Rax);
        let top = self.a.here();
        self.a.mov(Rsi, Rbx);
        self.a.mov(Rcx, R12);
        self.a.rep_movsb();
        self.a.dec(R13);
        self.a.jcc(Cc::Ne, top);
        self.a.mov(Rdx, R14);
        self.a.pop(R14);
        self.a.pop(R13);
        self.a.pop(R12);
        self.a.pop(Rbx);
        self.a.ret();
        self.a.bind(big);
        self.panic_here("out of memory (the repeated string is too long)");
        self.a.bind(empty);
        self.empty_str();
    }

    fn rt_str_replace(&mut self) {
        // (rdi, rsi) = s, (rdx, rcx) = what to find, (r8, r9) = what to put
        // instead -> a new string with every match replaced
        let lp = self.a.label();
        let tail = self.a.label();
        let not_empty = self.a.label();
        self.a.test(Rcx, Rcx);
        self.a.jcc(Cc::Ne, not_empty);
        let dup = self.rt_label(Rt::StrDup);
        self.a.jmp(dup);
        self.a.bind(not_empty);
        for r in [Rbx, R12, R13, R14, R15] {
            self.a.push(r);
        }
        // a string builder [ptr, len, capacity] at rsp, then the new text
        self.a.alui(Alu::Sub, Rsp, 40);
        for k in 0..3 {
            self.a.store_imm(m(Rsp, 8 * k), 0);
        }
        self.a.store(m(Rsp, 24), R8);
        self.a.store(m(Rsp, 32), R9);
        self.a.mov(Rbx, Rdi);
        self.a.mov(R12, Rsi);
        self.a.mov(R13, Rdx);
        self.a.mov(R14, Rcx);
        self.a.bind(lp);
        self.a.mov(Rdi, Rbx);
        self.a.mov(Rsi, R12);
        self.a.mov(Rdx, R13);
        self.a.mov(Rcx, R14);
        self.call_rt(Rt::StrFindByte);
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::S, tail);
        self.a.mov(R15, Rax);
        self.a.mov(Rdi, Rsp);
        self.a.mov(Rsi, Rbx);
        self.a.mov(Rdx, R15);
        self.call_rt(Rt::SbAppend);
        self.a.mov(Rdi, Rsp);
        self.a.load(Rsi, m(Rsp, 24));
        self.a.load(Rdx, m(Rsp, 32));
        self.call_rt(Rt::SbAppend);
        self.a.lea(Rax, mi(R15, R14, 1, 0));
        self.a.alu(Alu::Add, Rbx, Rax);
        self.a.alu(Alu::Sub, R12, Rax);
        self.a.jmp(lp);
        self.a.bind(tail);
        self.a.mov(Rdi, Rsp);
        self.a.mov(Rsi, Rbx);
        self.a.mov(Rdx, R12);
        self.call_rt(Rt::SbAppend);
        self.a.mov(Rdi, Rsp);
        self.call_rt(Rt::SbFinish);
        self.a.alui(Alu::Add, Rsp, 40);
        for r in [R15, R14, R13, R12, Rbx] {
            self.a.pop(r);
        }
        self.a.ret();
    }
}

// ---------- splitting into a string[] ----------
//
// These build a list in rbx: each part becomes a fresh string that the
// list owns. r12 = where the rest of the text starts, r13 = how long it is.

impl<'a> Gen<'a> {
    fn split_start(&mut self) {
        for r in [Rbx, R12, R13, R14, R15] {
            self.a.push(r);
        }
        self.lea_empty_list(Rbx);
        self.a.mov(R12, Rdi);
        self.a.mov(R13, Rsi);
    }

    fn split_end(&mut self) {
        self.a.mov(Rax, Rbx);
        for r in [R15, R14, R13, R12, Rbx] {
            self.a.pop(r);
        }
        self.a.ret();
    }

    /// Adds a copy of (rdi, rsi) to the list in rbx. Keeps r12-r15.
    pub(crate) fn add_part(&mut self) {
        self.call_rt(Rt::StrDup);
        self.a.push(Rax);
        self.a.push(Rdx);
        self.a.mov(Rdi, Rbx);
        self.a.movi(Rsi, 16);
        self.call_rt(Rt::ListAdd);
        self.a.mov(Rbx, Rax);
        self.a.pop(Rcx);
        self.a.pop(R8);
        self.a.store(m(Rdx, 0), R8);
        self.a.store(m(Rdx, 8), Rcx);
    }

    fn rt_str_split(&mut self) {
        // (rdi, rsi) = text, (rdx, rcx) = separator -> string[] of the parts
        // between separators (an empty separator: each letter)
        self.split_start();
        self.a.mov(R14, Rdx);
        self.a.mov(R15, Rcx);
        let letters = self.a.label();
        let last = self.a.label();
        let done = self.a.label();
        self.a.test(R15, R15);
        self.a.jcc(Cc::E, letters);
        let top = self.a.here();
        self.a.mov(Rdi, R12);
        self.a.mov(Rsi, R13);
        self.a.mov(Rdx, R14);
        self.a.mov(Rcx, R15);
        self.call_rt(Rt::StrFindByte);
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::S, last);
        self.a.push(Rax);
        self.a.mov(Rdi, R12);
        self.a.mov(Rsi, Rax);
        self.add_part();
        self.a.pop(Rax);
        self.a.alu(Alu::Add, Rax, R15);
        self.a.alu(Alu::Add, R12, Rax);
        self.a.alu(Alu::Sub, R13, Rax);
        self.a.jmp(top);
        self.a.bind(last);
        self.a.mov(Rdi, R12);
        self.a.mov(Rsi, R13);
        self.add_part();
        self.a.jmp(done);
        // one part per letter: a lead byte and the continuation bytes after it
        self.a.bind(letters);
        let more = self.a.label();
        let got = self.a.label();
        let l = self.a.here();
        self.a.test(R13, R13);
        self.a.jcc(Cc::E, done);
        self.a.movi(Rsi, 1);
        self.a.bind(more);
        self.a.alu(Alu::Cmp, Rsi, R13);
        self.a.jcc(Cc::Ae, got);
        self.a.load_u8(Rax, mi(R12, Rsi, 1, 0));
        self.a.alui32(Alu::And, Rax, 0xC0);
        self.a.alui32(Alu::Cmp, Rax, 0x80);
        self.a.jcc(Cc::Ne, got);
        self.a.inc(Rsi);
        self.a.jmp(more);
        self.a.bind(got);
        self.a.push(Rsi);
        self.a.mov(Rdi, R12);
        self.add_part();
        self.a.pop(Rsi);
        self.a.alu(Alu::Add, R12, Rsi);
        self.a.alu(Alu::Sub, R13, Rsi);
        self.a.jmp(l);
        self.a.bind(done);
        self.split_end();
    }

    fn rt_str_words(&mut self) {
        // (rdi, rsi) -> string[] of the words between spaces, tabs and new lines
        self.split_start();
        let done = self.a.label();
        let skip = self.a.label();
        let wend = self.a.label();
        let top = self.a.here();
        self.a.test(R13, R13);
        self.a.jcc(Cc::E, done);
        self.a.load_u8(Rax, m(R12, 0));
        self.if_space(skip);
        self.a.movi(R14, 0);
        let wl = self.a.here();
        self.a.alu(Alu::Cmp, R14, R13);
        self.a.jcc(Cc::Ae, wend);
        self.a.load_u8(Rax, mi(R12, R14, 1, 0));
        self.if_space(wend);
        self.a.inc(R14);
        self.a.jmp(wl);
        self.a.bind(wend);
        self.a.mov(Rdi, R12);
        self.a.mov(Rsi, R14);
        self.add_part();
        self.a.alu(Alu::Add, R12, R14);
        self.a.alu(Alu::Sub, R13, R14);
        self.a.jmp(top);
        self.a.bind(skip);
        self.a.inc(R12);
        self.a.dec(R13);
        self.a.jmp(top);
        self.a.bind(done);
        self.split_end();
    }

    fn rt_str_lines(&mut self) {
        // (rdi, rsi) -> string[] of the lines, without "\n" or "\r\n"; an
        // ending new line doesn't make an empty last line
        self.split_start();
        let done = self.a.label();
        let part = self.a.label();
        let nocr = self.a.label();
        let last = self.a.label();
        let top = self.a.here();
        self.a.test(R13, R13);
        self.a.jcc(Cc::E, done);
        self.a.movi(R14, 0);
        let ll = self.a.here();
        self.a.alu(Alu::Cmp, R14, R13);
        self.a.jcc(Cc::Ae, part);
        self.a.load_u8(Rax, mi(R12, R14, 1, 0));
        self.a.alui32(Alu::Cmp, Rax, 10);
        self.a.jcc(Cc::E, part);
        self.a.inc(R14);
        self.a.jmp(ll);
        self.a.bind(part);
        self.a.mov(Rsi, R14);
        self.a.test(Rsi, Rsi);
        self.a.jcc(Cc::E, nocr);
        self.a.load_u8(Rax, mi(R12, Rsi, 1, -1));
        self.a.alui32(Alu::Cmp, Rax, 13);
        self.a.jcc(Cc::Ne, nocr);
        self.a.dec(Rsi);
        self.a.bind(nocr);
        self.a.mov(Rdi, R12);
        self.add_part();
        self.a.alu(Alu::Cmp, R14, R13);
        self.a.jcc(Cc::Ae, last);
        self.a.inc(R14);
        self.a.bind(last);
        self.a.alu(Alu::Add, R12, R14);
        self.a.alu(Alu::Sub, R13, R14);
        self.a.jmp(top);
        self.a.bind(done);
        self.split_end();
    }
}

// ---------- program arguments ----------

impl<'a> Gen<'a> {
    fn rt_args_init(&mut self) {
        // At program start: fills `args` (a string[], without the program's
        // own name). Linux: rdi = the stack pointer the program started with
        // (argc, then argv). Windows: the command line, split like the C
        // runtime does it.
        let out = self.bss("args", 8);
        for r in [Rbx, R12, R13, R14, R15] {
            self.a.push(r);
        }
        self.lea_empty_list(Rbx);
        match self.os {
            crate::codegen::Os::Linux => {
                let done = self.a.label();
                self.a.load(R12, m(Rdi, 0));
                self.a.lea(R13, m(Rdi, 8));
                self.a.movi(R14, 1);
                let top = self.a.here();
                self.a.alu(Alu::Cmp, R14, R12);
                self.a.jcc(Cc::Ae, done);
                self.a.load(Rdi, mi(R13, R14, 8, 0));
                self.a.movi(Rsi, 0);
                let got = self.a.label();
                let sl = self.a.here();
                self.a.load_u8(Rax, mi(Rdi, Rsi, 1, 0));
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::E, got);
                self.a.inc(Rsi);
                self.a.jmp(sl);
                self.a.bind(got);
                self.add_part();
                self.a.inc(R14);
                self.a.jmp(top);
                self.a.bind(done);
            }
            crate::codegen::Os::Windows => self.windows_args(),
        }
        self.a.store(out, Rbx);
        for r in [R15, R14, R13, R12, Rbx] {
            self.a.pop(r);
        }
        self.a.ret();
    }

    /// Appends rdx bytes at rsi to the string builder at rsp+8 (inside
    /// windows_args). Keeps rbx, r12-r15.
    fn sb_here(&mut self) {
        self.a.lea(Rdi, m(Rsp, 8));
        self.call_rt(Rt::SbAppend);
    }

    fn windows_args(&mut self) {
        // the command line as UTF-8 in r14
        self.win_call("GetCommandLineW", &[]);
        self.a.mov(R12, Rax);
        let utf8 = |g: &mut Self, buf: R, size: R| {
            g.a.movi(Rcx, 65001);
            g.a.movi(Rdx, 0);
            g.a.mov(R8, R12);
            g.a.movi(R9, -1);
            g.a.movi(R10, 0);
            g.win_call("WideCharToMultiByte", &[buf, size, R10, R10]);
        };
        self.a.movi(R11, 0);
        utf8(self, R11, R11);
        self.a.mov(R13, Rax);
        self.a.mov(Rdi, Rax);
        self.call_rt(Rt::Alloc);
        self.a.mov(R14, Rax);
        utf8(self, R14, R13);
        self.a.mov(R12, R14);
        // a string builder at rsp+8 ([ptr, len, capacity])
        self.a.alui(Alu::Sub, Rsp, 40);
        // skip the program's name: quoted up to the next quote, or up to a space
        let skip_done = self.a.label();
        let quoted = self.a.label();
        self.a.load_u8(Rax, m(R12, 0));
        self.a.alui32(Alu::Cmp, Rax, b'"' as i32);
        self.a.jcc(Cc::E, quoted);
        let plain = self.a.here();
        self.a.load_u8(Rax, m(R12, 0));
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::E, skip_done);
        self.a.alui32(Alu::Cmp, Rax, b' ' as i32);
        self.a.jcc(Cc::E, skip_done);
        self.a.alui32(Alu::Cmp, Rax, b'\t' as i32);
        self.a.jcc(Cc::E, skip_done);
        self.a.inc(R12);
        self.a.jmp(plain);
        self.a.bind(quoted);
        self.a.inc(R12);
        let q = self.a.here();
        self.a.load_u8(Rax, m(R12, 0));
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::E, skip_done);
        self.a.inc(R12);
        self.a.alui32(Alu::Cmp, Rax, b'"' as i32);
        self.a.jcc(Cc::Ne, q);
        self.a.bind(skip_done);
        // each argument
        let done = self.a.label();
        let next_arg = self.a.here();
        let start_arg = self.a.label();
        self.a.load_u8(Rax, m(R12, 0));
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::E, done);
        self.a.alui32(Alu::Cmp, Rax, b' ' as i32);
        let blank = self.a.label();
        self.a.jcc(Cc::E, blank);
        self.a.alui32(Alu::Cmp, Rax, b'\t' as i32);
        self.a.jcc(Cc::Ne, start_arg);
        self.a.bind(blank);
        self.a.inc(R12);
        self.a.jmp(next_arg);
        self.a.bind(start_arg);
        for k in 0..3 {
            self.a.store_imm(m(Rsp, 8 + 8 * k), 0);
        }
        self.a.movi(R15, 0); // inside quotes?
        let end_arg = self.a.label();
        let ch = self.a.here();
        let not_space = self.a.label();
        let backslash = self.a.label();
        let quote = self.a.label();
        let plain_ch = self.a.label();
        self.a.load_u8(Rax, m(R12, 0));
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::E, end_arg);
        self.a.test(R15, R15);
        self.a.jcc(Cc::Ne, not_space);
        self.a.alui32(Alu::Cmp, Rax, b' ' as i32);
        self.a.jcc(Cc::E, end_arg);
        self.a.alui32(Alu::Cmp, Rax, b'\t' as i32);
        self.a.jcc(Cc::E, end_arg);
        self.a.bind(not_space);
        self.a.alui32(Alu::Cmp, Rax, b'\\' as i32);
        self.a.jcc(Cc::E, backslash);
        self.a.alui32(Alu::Cmp, Rax, b'"' as i32);
        self.a.jcc(Cc::E, quote);
        self.a.bind(plain_ch);
        self.a.mov(Rsi, R12);
        self.a.movi(Rdx, 1);
        self.sb_here();
        self.a.inc(R12);
        self.a.jmp(ch);
        // n backslashes: before a quote, they halve and an odd one makes the
        // quote a plain one; anywhere else they're plain
        self.a.bind(backslash);
        self.a.movi(R13, 0);
        let count = self.a.here();
        let counted = self.a.label();
        self.a.load_u8(Rax, mi(R12, R13, 1, 0));
        self.a.alui32(Alu::Cmp, Rax, b'\\' as i32);
        self.a.jcc(Cc::Ne, counted);
        self.a.inc(R13);
        self.a.jmp(count);
        self.a.bind(counted);
        let before_quote = self.a.label();
        self.a.alui32(Alu::Cmp, Rax, b'"' as i32);
        self.a.jcc(Cc::E, before_quote);
        self.a.mov(Rsi, R12);
        self.a.mov(Rdx, R13);
        self.sb_here();
        self.a.alu(Alu::Add, R12, R13);
        self.a.jmp(ch);
        self.a.bind(before_quote);
        self.a.mov(Rsi, R12);
        self.a.mov(Rdx, R13);
        self.a.shr_i(Rdx, 1);
        self.sb_here();
        self.a.alu(Alu::Add, R12, R13);
        self.a.test(R13, R13);
        // odd: the quote is a plain one
        self.a.mov(Rax, R13);
        self.a.alui32(Alu::And, Rax, 1);
        self.a.jcc(Cc::Ne, plain_ch);
        self.a.jmp(ch);
        // a quote starts or ends quoting; "" inside quotes is a plain "
        self.a.bind(quote);
        let toggle = self.a.label();
        self.a.test(R15, R15);
        self.a.jcc(Cc::E, toggle);
        self.a.load_u8(Rax, m(R12, 1));
        self.a.alui32(Alu::Cmp, Rax, b'"' as i32);
        self.a.jcc(Cc::Ne, toggle);
        self.a.inc(R12);
        self.a.jmp(plain_ch);
        self.a.bind(toggle);
        self.a.alui(Alu::Xor, R15, 1);
        self.a.inc(R12);
        self.a.jmp(ch);
        self.a.bind(end_arg);
        self.a.lea(Rdi, m(Rsp, 8));
        self.call_rt(Rt::SbFinish);
        self.a.push(Rax);
        self.a.push(Rdx);
        self.a.mov(Rdi, Rbx);
        self.a.movi(Rsi, 16);
        self.call_rt(Rt::ListAdd);
        self.a.mov(Rbx, Rax);
        self.a.pop(Rcx);
        self.a.pop(R8);
        self.a.store(m(Rdx, 0), R8);
        self.a.store(m(Rdx, 8), Rcx);
        self.a.jmp(next_arg);
        self.a.bind(done);
        self.a.alui(Alu::Add, Rsp, 40);
        self.a.mov(Rdi, R14);
        self.call_rt(Rt::Free);
    }
}

impl<'a> Gen<'a> {
    fn rt_str_to_chars(&mut self) {
        // (rdi, rsi) -> char[] of the letters. A letter starts at every byte
        // that isn't a UTF-8 continuation byte, like .len counts them;
        // anything that decodes past U+10FFFF becomes U+FFFD.
        for r in [Rbx, R12, R13] {
            self.a.push(r);
        }
        self.a.mov(R12, Rdi);
        self.a.mov(R13, Rsi);
        self.call_rt(Rt::StrChars);
        self.a.mov(Rdi, Rax);
        self.a.movi(Rsi, 4);
        self.call_rt(Rt::ListNew);
        self.a.mov(Rbx, Rax);
        // rdi = next byte, rsi = end, rdx = where the next char goes
        self.a.mov(Rdi, R12);
        self.a.lea(Rsi, mi(R12, R13, 1, 0));
        self.a.lea(Rdx, m(Rbx, crate::lists::ITEMS));
        let done = self.a.label();
        let lead = self.a.here();
        self.a.alu(Alu::Cmp, Rdi, Rsi);
        self.a.jcc(Cc::Ae, done);
        self.a.load_u8(Rax, m(Rdi, 0));
        self.a.inc(Rdi);
        // a stray continuation byte isn't a letter
        self.a.mov(Rcx, Rax);
        self.a.alui32(Alu::And, Rcx, 0xC0);
        self.a.alui32(Alu::Cmp, Rcx, 0x80);
        self.a.jcc(Cc::E, lead);
        self.decode_rest();
        self.a.store32(m(Rdx, 0), Rax);
        self.a.alui(Alu::Add, Rdx, 4);
        self.a.jmp(lead);
        self.a.bind(done);
        self.a.mov(Rax, Rbx);
        for r in [R13, R12, Rbx] {
            self.a.pop(r);
        }
        self.a.ret();
    }

    /// rax = a UTF-8 lead byte already read, rdi = the byte after it, rsi =
    /// the end -> rax = the letter, rdi = past it. Changes rcx and r8.
    fn decode_rest(&mut self) {
        // the lead byte's own bits: 0xxxxxxx, 110xxxxx, 1110xxxx, 11110xxx
        let (m2, m3, have) = (self.a.label(), self.a.label(), self.a.label());
        self.a.alui32(Alu::Cmp, Rax, 0x80);
        self.a.jcc(Cc::B, have);
        self.a.alui32(Alu::Cmp, Rax, 0xE0);
        self.a.jcc(Cc::B, m2);
        self.a.alui32(Alu::Cmp, Rax, 0xF0);
        self.a.jcc(Cc::B, m3);
        self.a.alui32(Alu::And, Rax, 0x07);
        self.a.jmp(have);
        self.a.bind(m3);
        self.a.alui32(Alu::And, Rax, 0x0F);
        self.a.jmp(have);
        self.a.bind(m2);
        self.a.alui32(Alu::And, Rax, 0x1F);
        self.a.bind(have);
        // then 6 bits from each continuation byte
        let cont = self.a.here();
        let put = self.a.label();
        self.a.alu(Alu::Cmp, Rdi, Rsi);
        self.a.jcc(Cc::Ae, put);
        self.a.load_u8(Rcx, m(Rdi, 0));
        self.a.mov(R8, Rcx);
        self.a.alui32(Alu::And, R8, 0xC0);
        self.a.alui32(Alu::Cmp, R8, 0x80);
        self.a.jcc(Cc::Ne, put);
        self.a.shl_i(Rax, 6);
        self.a.alui32(Alu::And, Rcx, 0x3F);
        self.a.alu(Alu::Or, Rax, Rcx);
        self.a.inc(Rdi);
        self.a.jmp(cont);
        self.a.bind(put);
        let ok = self.a.label();
        self.a.alui(Alu::Cmp, Rax, 0x10FFFF);
        self.a.jcc(Cc::Be, ok);
        self.a.movi(Rax, 0xFFFD);
        self.a.bind(ok);
    }

    fn rt_str_skip(&mut self) {
        // (rdi, rsi) = string, rdx = n -> rax = the byte where letter n
        // starts: 0 for n <= 0, the length past the end. Keeps rdi, rsi, rdx.
        let (top, next, end, done) = (self.a.label(), self.a.label(), self.a.label(), self.a.label());
        self.a.movi(Rax, 0);
        self.a.test(Rdx, Rdx);
        self.a.jcc(Cc::Le, done);
        self.a.movi(R8, 0);
        self.a.bind(top);
        self.a.alu(Alu::Cmp, Rax, Rsi);
        self.a.jcc(Cc::Ae, end);
        self.a.load_u8(Rcx, mi(Rdi, Rax, 1, 0));
        self.a.alui32(Alu::And, Rcx, 0xC0);
        self.a.alui32(Alu::Cmp, Rcx, 0x80);
        self.a.jcc(Cc::E, next);
        self.a.alu(Alu::Cmp, R8, Rdx);
        self.a.jcc(Cc::E, done);
        self.a.inc(R8);
        self.a.bind(next);
        self.a.inc(Rax);
        self.a.jmp(top);
        self.a.bind(end);
        self.a.mov(Rax, Rsi);
        self.a.bind(done);
        self.a.ret();
    }

    fn rt_str_slice(&mut self) {
        // (rdi, rsi) = string, rdx = from, rcx = to (letters, cut to fit)
        // -> rax, rdx = a new string of the letters from..to
        let empty = self.a.label();
        self.a.push(Rbx);
        self.a.push(R12);
        self.a.mov(R12, Rcx);
        self.call_rt(Rt::StrSkip);
        self.a.mov(Rbx, Rax);
        self.a.mov(Rdx, R12);
        self.call_rt(Rt::StrSkip);
        self.a.alu(Alu::Cmp, Rax, Rbx);
        self.a.jcc(Cc::Be, empty);
        self.a.lea(Rdi, mi(Rdi, Rbx, 1, 0));
        self.a.mov(Rsi, Rax);
        self.a.alu(Alu::Sub, Rsi, Rbx);
        self.a.pop(R12);
        self.a.pop(Rbx);
        let dup = self.rt_label(Rt::StrDup);
        self.a.jmp(dup);
        self.a.bind(empty);
        self.a.pop(R12);
        self.a.pop(Rbx);
        self.lea_lit(Rax, "");
        self.a.movi(Rdx, 0);
        self.a.ret();
    }

    fn rt_str_at(&mut self) {
        // (rdi, rsi) = string, rdx = i -> rax = letter i, or -1 if there's none
        let bad = self.a.label();
        self.a.test(Rdx, Rdx);
        self.a.jcc(Cc::S, bad);
        self.call_rt(Rt::StrSkip);
        self.a.alu(Alu::Cmp, Rax, Rsi);
        self.a.jcc(Cc::Ae, bad);
        self.a.lea(Rsi, mi(Rdi, Rsi, 1, 0));
        self.a.lea(Rdi, mi(Rdi, Rax, 1, 0));
        self.a.load_u8(Rax, m(Rdi, 0));
        self.a.inc(Rdi);
        self.decode_rest();
        self.a.ret();
        self.a.bind(bad);
        self.a.movi(Rax, -1);
        self.a.ret();
    }

    fn rt_str_decode(&mut self) {
        // (rdi, rsi) = string, rdx = a byte where a letter starts -> rax =
        // that letter
        self.a.lea(Rsi, mi(Rdi, Rsi, 1, 0));
        self.a.lea(Rdi, mi(Rdi, Rdx, 1, 0));
        self.a.load_u8(Rax, m(Rdi, 0));
        self.a.inc(Rdi);
        self.decode_rest();
        self.a.ret();
    }

    fn rt_str_next(&mut self) {
        // (rdi, rsi) = string, rdx = a byte (or -1) -> rax = the first byte
        // after it that starts a letter (not 10xxxxxx), or the length
        let (top, done) = (self.a.label(), self.a.label());
        self.a.lea(Rax, m(Rdx, 1));
        self.a.bind(top);
        self.a.alu(Alu::Cmp, Rax, Rsi);
        self.a.jcc(Cc::Ae, done);
        self.a.load_u8(Rcx, mi(Rdi, Rax, 1, 0));
        self.a.alui32(Alu::And, Rcx, 0xC0);
        self.a.alui32(Alu::Cmp, Rcx, 0x80);
        self.a.jcc(Cc::Ne, done);
        self.a.inc(Rax);
        self.a.jmp(top);
        self.a.bind(done);
        self.a.ret();
    }

    fn rt_str_pad(&mut self) {
        // (rdi, rsi) = string, rdx = width, rcx = 1 left, 2 right, 3 in the
        // middle, r8 = 1 to fill with zeros -> rax, rdx = a new string at
        // least `width` letters long (zeros go after a leading minus)
        let (copy, fill, out) = (self.a.label(), self.a.label(), self.a.label());
        for r in [Rbx, R12, R13, R14, R15] {
            self.a.push(r);
        }
        self.a.mov(Rbx, Rdi);
        self.a.mov(R12, Rsi);
        self.a.mov(R13, Rdx);
        self.a.mov(R14, Rcx);
        self.a.mov(R15, R8);
        self.call_rt(Rt::StrChars);
        self.a.alu(Alu::Cmp, Rax, R13);
        self.a.jcc(Cc::Ae, copy);
        // r13 = letters to add, r14 = how many of them go in front
        self.a.alu(Alu::Sub, R13, Rax);
        let (left, mid, front) = (self.a.label(), self.a.label(), self.a.label());
        self.a.alui(Alu::Cmp, R14, 1);
        self.a.jcc(Cc::E, left);
        self.a.alui(Alu::Cmp, R14, 3);
        self.a.jcc(Cc::E, mid);
        self.a.mov(R14, R13);
        self.a.jmp(front);
        self.a.bind(mid);
        self.a.mov(R14, R13);
        self.a.shr_i(R14, 1);
        self.a.jmp(front);
        self.a.bind(left);
        self.a.movi(R14, 0);
        self.a.bind(front);
        self.a.lea(Rdi, mi(R12, R13, 1, 0));
        self.call_rt(Rt::Alloc);
        self.a.push(Rax);
        self.a.mov(Rdi, Rax);
        // a minus goes before the zeros
        let (no_sign, go) = (self.a.label(), self.a.label());
        self.a.test(R15, R15);
        self.a.jcc(Cc::E, no_sign);
        self.a.test(R14, R14);
        self.a.jcc(Cc::E, no_sign);
        self.a.test(R12, R12);
        self.a.jcc(Cc::E, no_sign);
        self.a.load_u8(Rax, m(Rbx, 0));
        self.a.alui(Alu::Cmp, Rax, b'-' as i32);
        self.a.jcc(Cc::Ne, no_sign);
        self.a.store8(m(Rdi, 0), Rax);
        self.a.inc(Rdi);
        self.a.inc(Rbx);
        self.a.dec(R12);
        self.a.bind(no_sign);
        self.a.movi(Rax, b' ' as i64);
        self.a.test(R15, R15);
        self.a.jcc(Cc::E, go);
        self.a.movi(Rax, b'0' as i64);
        self.a.bind(go);
        self.a.mov(Rcx, R14);
        self.a.rep_stosb();
        self.a.mov(Rsi, Rbx);
        self.a.mov(Rcx, R12);
        self.a.rep_movsb();
        self.a.bind(fill);
        self.a.mov(Rcx, R13);
        self.a.alu(Alu::Sub, Rcx, R14);
        self.a.rep_stosb();
        // rax = the start, rdx = how long it came out
        self.a.mov(Rdx, Rdi);
        self.a.pop(Rax);
        self.a.alu(Alu::Sub, Rdx, Rax);
        self.a.jmp(out);
        self.a.bind(copy);
        self.a.mov(Rdi, Rbx);
        self.a.mov(Rsi, R12);
        self.call_rt(Rt::StrDup);
        self.a.bind(out);
        for r in [R15, R14, R13, R12, Rbx] {
            self.a.pop(r);
        }
        self.a.ret();
    }
}
