// Hebrew in the Windows console. cmd (conhost) has no right-to-left support:
// it draws characters in the order they come, so Hebrew shows mirrored.
// rt_write gives text going to a real console through here first: every
// line that has Hebrew (or Arabic) in it is put in display order. Text
// that goes to a file or a pipe is left alone.
//
// A compact Unicode bidi algorithm (UAX #9) per line: the paragraph's
// direction from its first strong letter, W4, W5, W7, N1/N2, levels, L2
// reordering, mirrored brackets, and marks (niqqud, the second half of an
// emoji) kept after their letter. Left out: explicit embeddings and
// bracket pairs (N0). tests/bidi_ref.py is the same algorithm in Python,
// step for step; it agrees with fribidi on ordinary text.

use crate::codegen::Gen;
use crate::x86::*;

const N: i32 = 0;
const RT: i32 = 1;
const LT: i32 = 2;
const EN: i32 = 3;
const CS: i32 = 5;
const ES: i32 = 6;
const ET: i32 = 7;
const MARK: i32 = 0x80;

impl<'a> Gen<'a> {
    pub(crate) fn rt_bidi(&mut self) {
        let entry = self.a.label();
        emit(&mut self.a, entry);
    }
}

/// The routine, at `entry`: rdi = UTF-16 text, rsi = its length in code
/// units, rdx = 2 * length bytes to work in. The text is changed in place.
/// Calls nothing and keeps rbx, rbp, r12-r15 (so a test can run it alone).
pub fn emit(a: &mut Asm, entry: Label) {
    let done = a.label();
    let line = a.label();
    let classify = a.label();
    let reverse = a.label();
    a.bind(entry);
    for r in [Rbx, Rbp, R12, R13, R14, R15] {
        a.push(r);
    }
    a.mov(R12, Rdi);
    a.mov(R13, Rsi);
    // r14 = each unit's type (MARK: takes the one before), r15 = its type
    // while resolving, then its level
    a.mov(R14, Rdx);
    a.lea(R15, mi(R14, R13, 1, 0));
    // the lines: rbx = start, rbp = end (a \r or \n, not included)
    a.movi(Rbx, 0);
    let next_line = a.here();
    a.alu(Alu::Cmp, Rbx, R13);
    a.jcc(Cc::Ae, done);
    a.mov(Rbp, Rbx);
    let scan = a.here();
    let scanned = a.label();
    a.alu(Alu::Cmp, Rbp, R13);
    a.jcc(Cc::Ae, scanned);
    a.load_u16(Rax, mi(R12, Rbp, 2, 0));
    a.alui(Alu::Cmp, Rax, 10);
    a.jcc(Cc::E, scanned);
    a.alui(Alu::Cmp, Rax, 13);
    a.jcc(Cc::E, scanned);
    a.inc(Rbp);
    a.jmp(scan);
    a.bind(scanned);
    let empty = a.label();
    a.alu(Alu::Cmp, Rbp, Rbx);
    a.jcc(Cc::Be, empty);
    a.call(line);
    a.bind(empty);
    a.lea(Rbx, m(Rbp, 1));
    a.jmp(next_line);
    a.bind(done);
    for r in [R15, R14, R13, R12, Rbp, Rbx] {
        a.pop(r);
    }
    a.ret();

    bidi_line(a, line, classify, reverse);
    bidi_classify(a, classify);
    bidi_reverse(a, reverse);
}

/// `for rcx in from..rbp` around `body`; the body jumps to the label it's
/// given to go on with the next rcx.
fn each(a: &mut Asm, from: R, body: impl FnOnce(&mut Asm, Label)) {
    let end = a.label();
    let next = a.label();
    a.mov(Rcx, from);
    let top = a.here();
    a.alu(Alu::Cmp, Rcx, Rbp);
    a.jcc(Cc::Ae, end);
    body(a, next);
    a.bind(next);
    a.inc(Rcx);
    a.jmp(top);
    a.bind(end);
}

/// One line: rbx = start, rbp = end. Uses rax, rcx, rdx, rsi, rdi, r8-r11.
fn bidi_line(a: &mut Asm, line: Label, classify: Label, reverse: Label) {
    let leave = a.label();
    a.bind(line);

    // types; r9 = any right-to-left letter, r11 = the first strong type
    // (the paragraph's direction), r8 = the last type that isn't a mark
    a.movi(R8, N as i64);
    a.movi(R9, 0);
    a.movi(R11, 0);
    each(a, Rbx, |a, _| {
        a.load_u16(Rax, mi(R12, Rcx, 2, 0));
        a.call(classify);
        let not_mark = a.label();
        let stored = a.label();
        a.alui(Alu::Cmp, Rdx, MARK);
        a.jcc(Cc::Ne, not_mark);
        a.mov(Rdx, R8);
        a.alui(Alu::Or, Rdx, MARK);
        a.jmp(stored);
        a.bind(not_mark);
        a.mov(R8, Rdx);
        a.bind(stored);
        a.store8(mi(R14, Rcx, 1, 0), Rdx);
        a.mov(Rax, Rdx);
        a.alui(Alu::And, Rax, 0x7F);
        a.store8(mi(R15, Rcx, 1, 0), Rax);
        let not_r = a.label();
        let known = a.label();
        let set = a.label();
        a.alui(Alu::Cmp, Rax, RT);
        a.jcc(Cc::Ne, not_r);
        a.movi(R9, 1);
        a.bind(not_r);
        a.test(R11, R11);
        a.jcc(Cc::Ne, known);
        a.alui(Alu::Cmp, Rax, RT);
        a.jcc(Cc::E, set);
        a.alui(Alu::Cmp, Rax, LT);
        a.jcc(Cc::Ne, known);
        a.bind(set);
        a.mov(R11, Rax);
        a.bind(known);
    });
    a.test(R9, R9);
    a.jcc(Cc::E, leave);

    // W4: one . , : / + - between two numbers is part of the number
    {
        let end = a.label();
        let next = a.label();
        let check = a.label();
        a.lea(Rcx, m(Rbx, 1));
        let top = a.here();
        a.lea(Rax, m(Rcx, 1));
        a.alu(Alu::Cmp, Rax, Rbp);
        a.jcc(Cc::Ae, end);
        a.load_u8(Rax, mi(R15, Rcx, 1, 0));
        a.alui(Alu::Cmp, Rax, CS);
        a.jcc(Cc::E, check);
        a.alui(Alu::Cmp, Rax, ES);
        a.jcc(Cc::Ne, next);
        a.bind(check);
        a.load_u8(Rax, mi(R15, Rcx, 1, -1));
        a.alui(Alu::Cmp, Rax, EN);
        a.jcc(Cc::Ne, next);
        a.load_u8(Rax, mi(R15, Rcx, 1, 1));
        a.alui(Alu::Cmp, Rax, EN);
        a.jcc(Cc::Ne, next);
        a.movi(Rax, EN as i64);
        a.store8(mi(R15, Rcx, 1, 0), Rax);
        a.bind(next);
        a.inc(Rcx);
        a.jmp(top);
        a.bind(end);
    }

    // W5: % $ # ° ₪ € next to a number are part of it (forwards, then back)
    a.lea(Rsi, m(Rbx, 1));
    each(a, Rsi, |a, next| {
        a.load_u8(Rax, mi(R15, Rcx, 1, 0));
        a.alui(Alu::Cmp, Rax, ET);
        a.jcc(Cc::Ne, next);
        a.load_u8(Rax, mi(R15, Rcx, 1, -1));
        a.alui(Alu::Cmp, Rax, EN);
        a.jcc(Cc::Ne, next);
        a.store8(mi(R15, Rcx, 1, 0), Rax);
    });
    {
        // rcx = i + 1, from the end down to start + 1
        let end = a.label();
        let next = a.label();
        a.lea(Rcx, m(Rbp, -1));
        let top = a.here();
        a.alu(Alu::Cmp, Rcx, Rbx);
        a.jcc(Cc::Be, end);
        a.load_u8(Rax, mi(R15, Rcx, 1, -1));
        a.alui(Alu::Cmp, Rax, ET);
        a.jcc(Cc::Ne, next);
        a.load_u8(Rax, mi(R15, Rcx, 1, 0));
        a.alui(Alu::Cmp, Rax, EN);
        a.jcc(Cc::Ne, next);
        a.store8(mi(R15, Rcx, 1, -1), Rax);
        a.bind(next);
        a.dec(Rcx);
        a.jmp(top);
        a.bind(end);
    }

    // W7: a number after a left-to-right letter is left-to-right (r8 = the
    // last strong type)
    a.mov(R8, R11);
    each(a, Rbx, |a, next| {
        let strong = a.label();
        a.load_u8(Rax, mi(R15, Rcx, 1, 0));
        a.alui(Alu::Cmp, Rax, RT);
        a.jcc(Cc::E, strong);
        a.alui(Alu::Cmp, Rax, LT);
        a.jcc(Cc::E, strong);
        a.alui(Alu::Cmp, Rax, EN);
        a.jcc(Cc::Ne, next);
        a.alui(Alu::Cmp, R8, LT);
        a.jcc(Cc::Ne, next);
        a.movi(Rax, LT as i64);
        a.store8(mi(R15, Rcx, 1, 0), Rax);
        a.jmp(next);
        a.bind(strong);
        a.mov(R8, Rax);
    });

    // N1/N2: a run of neutrals takes the direction on both its sides when
    // they agree (a number counts as right-to-left), else the paragraph's
    {
        let end = a.label();
        a.mov(Rcx, Rbx);
        let top = a.here();
        a.alu(Alu::Cmp, Rcx, Rbp);
        a.jcc(Cc::Ae, end);
        let neutral = a.label();
        a.load_u8(Rax, mi(R15, Rcx, 1, 0));
        strong_or_number(a, neutral);
        a.inc(Rcx);
        a.jmp(top);
        a.bind(neutral);
        // rdx = the end of the run
        a.mov(Rdx, Rcx);
        let run_end = a.label();
        let scan = a.here();
        a.alu(Alu::Cmp, Rdx, Rbp);
        a.jcc(Cc::Ae, run_end);
        a.load_u8(Rax, mi(R15, Rdx, 1, 0));
        let more = a.label();
        strong_or_number(a, more);
        a.jmp(run_end);
        a.bind(more);
        a.inc(Rdx);
        a.jmp(scan);
        a.bind(run_end);
        // r8 = left side, r9 = right side
        let left_done = a.label();
        let has_left = a.label();
        a.alu(Alu::Cmp, Rcx, Rbx);
        a.jcc(Cc::Ne, has_left);
        a.mov(R8, R11);
        a.jmp(left_done);
        a.bind(has_left);
        a.load_u8(R8, mi(R15, Rcx, 1, -1));
        a.alui(Alu::Cmp, R8, EN);
        a.jcc(Cc::Ne, left_done);
        a.movi(R8, RT as i64);
        a.bind(left_done);
        let right_done = a.label();
        let has_right = a.label();
        a.alu(Alu::Cmp, Rdx, Rbp);
        a.jcc(Cc::Ne, has_right);
        a.mov(R9, R11);
        a.jmp(right_done);
        a.bind(has_right);
        a.load_u8(R9, mi(R15, Rdx, 1, 0));
        a.alui(Alu::Cmp, R9, EN);
        a.jcc(Cc::Ne, right_done);
        a.movi(R9, RT as i64);
        a.bind(right_done);
        let same = a.label();
        a.alu(Alu::Cmp, R8, R9);
        a.jcc(Cc::E, same);
        a.mov(R8, R11);
        a.bind(same);
        let fill = a.here();
        a.alu(Alu::Cmp, Rcx, Rdx);
        a.jcc(Cc::Ae, top);
        a.store8(mi(R15, Rcx, 1, 0), R8);
        a.inc(Rcx);
        a.jmp(fill);
        a.bind(end);
    }

    // levels: right-to-left paragraph: R 1, the rest 2; left-to-right: L 0,
    // R 1, numbers 2
    each(a, Rbx, |a, _| {
        let st = a.label();
        a.load_u8(Rax, mi(R15, Rcx, 1, 0));
        a.movi(Rdx, 2);
        let not_r = a.label();
        a.alui(Alu::Cmp, Rax, RT);
        a.jcc(Cc::Ne, not_r);
        a.movi(Rdx, 1);
        a.jmp(st);
        a.bind(not_r);
        a.alui(Alu::Cmp, R11, RT);
        a.jcc(Cc::E, st);
        a.alui(Alu::Cmp, Rax, LT);
        a.jcc(Cc::Ne, st);
        a.movi(Rdx, 0);
        a.bind(st);
        a.store8(mi(R15, Rcx, 1, 0), Rdx);
    });

    // L2: reverse every run at level 2 or more, then at 1 or more
    for lv in [2i64, 1] {
        a.movi(R8, lv);
        let end = a.label();
        a.mov(Rcx, Rbx);
        let top = a.here();
        a.alu(Alu::Cmp, Rcx, Rbp);
        a.jcc(Cc::Ae, end);
        let run = a.label();
        a.load_u8(Rax, mi(R15, Rcx, 1, 0));
        a.alu(Alu::Cmp, Rax, R8);
        a.jcc(Cc::Ae, run);
        a.inc(Rcx);
        a.jmp(top);
        a.bind(run);
        a.mov(Rdx, Rcx);
        let run_end = a.label();
        let scan = a.here();
        a.alu(Alu::Cmp, Rdx, Rbp);
        a.jcc(Cc::Ae, run_end);
        a.load_u8(Rax, mi(R15, Rdx, 1, 0));
        a.alu(Alu::Cmp, Rax, R8);
        a.jcc(Cc::B, run_end);
        a.inc(Rdx);
        a.jmp(scan);
        a.bind(run_end);
        a.mov(Rsi, Rcx);
        a.mov(Rdi, Rdx);
        a.call(reverse);
        a.mov(Rcx, Rdx);
        a.jmp(top);
        a.bind(end);
    }

    // brackets in right-to-left text face the other way
    each(a, Rbx, |a, next| {
        a.load_u8(Rax, mi(R15, Rcx, 1, 0));
        a.test_i(Rax, 1);
        a.jcc(Cc::E, next);
        a.load_u16(Rax, mi(R12, Rcx, 2, 0));
        for (x, y) in [(0x28, 0x29), (0x29, 0x28), (0x5B, 0x5D), (0x5D, 0x5B), (0x7B, 0x7D), (0x7D, 0x7B), (0x3C, 0x3E), (0x3E, 0x3C)] {
            let other = a.label();
            a.alui(Alu::Cmp, Rax, x);
            a.jcc(Cc::Ne, other);
            a.movi(Rax, y);
            a.store16(mi(R12, Rcx, 2, 0), Rax);
            a.jmp(next);
            a.bind(other);
        }
    });

    // marks reversed once (odd level) go back after their letter
    {
        let end = a.label();
        let next = a.label();
        a.mov(Rcx, Rbx);
        let top = a.here();
        a.alu(Alu::Cmp, Rcx, Rbp);
        a.jcc(Cc::Ae, end);
        a.load_u8(Rax, mi(R14, Rcx, 1, 0));
        a.test_i(Rax, MARK);
        a.jcc(Cc::E, next);
        a.load_u8(Rax, mi(R15, Rcx, 1, 0));
        a.test_i(Rax, 1);
        a.jcc(Cc::E, next);
        a.mov(Rdx, Rcx);
        let marks_end = a.label();
        let scan = a.here();
        a.alu(Alu::Cmp, Rdx, Rbp);
        a.jcc(Cc::Ae, marks_end);
        a.load_u8(Rax, mi(R14, Rdx, 1, 0));
        a.test_i(Rax, MARK);
        a.jcc(Cc::E, marks_end);
        a.inc(Rdx);
        a.jmp(scan);
        a.bind(marks_end);
        a.alu(Alu::Cmp, Rdx, Rbp);
        a.jcc(Cc::Ae, next);
        a.mov(Rsi, Rcx);
        a.lea(Rdi, m(Rdx, 1));
        a.call(reverse);
        a.lea(Rcx, m(Rdx, 1));
        a.jmp(top);
        a.bind(next);
        a.inc(Rcx);
        a.jmp(top);
        a.bind(end);
    }

    a.bind(leave);
    a.ret();
}

/// rax = a type: jumps to `neutral` unless it's R, L or a number (then it
/// falls through).
fn strong_or_number(a: &mut Asm, neutral: Label) {
    let strong = a.label();
    for t in [RT, LT, EN] {
        a.alui(Alu::Cmp, Rax, t);
        a.jcc(Cc::E, strong);
    }
    a.jmp(neutral);
    a.bind(strong);
}

/// eax = a UTF-16 unit -> edx = its type (only rdx changes).
fn bidi_classify(a: &mut Asm, classify: Label) {
    let mut outs = vec![];
    let mut to = |a: &mut Asm, t: i32| {
        let l = a.label();
        outs.push((l, t));
        l
    };
    let n = to(a, N);
    let r = to(a, RT);
    let l = to(a, LT);
    let en = to(a, EN);
    let cs = to(a, CS);
    let es = to(a, ES);
    let et = to(a, ET);
    let mk = to(a, MARK);
    let below = |a: &mut Asm, v: i32, go: Label| {
        a.alui(Alu::Cmp, Rax, v);
        a.jcc(Cc::B, go);
    };
    let upto = |a: &mut Asm, v: i32, go: Label| {
        a.alui(Alu::Cmp, Rax, v);
        a.jcc(Cc::Be, go);
    };
    let is = |a: &mut Asm, v: i32, go: Label| {
        a.alui(Alu::Cmp, Rax, v);
        a.jcc(Cc::E, go);
    };
    a.bind(classify);
    let ascii = a.label();
    let latin1 = a.label();
    let wide = a.label();
    let hebrew = a.label();
    let above = a.label();
    below(a, 0x30, ascii);
    upto(a, 0x39, en);
    below(a, 0x41, ascii);
    upto(a, 0x5A, l);
    below(a, 0x61, ascii);
    upto(a, 0x7A, l);
    a.bind(ascii);
    a.alui(Alu::Cmp, Rax, 0x80);
    a.jcc(Cc::Ae, latin1);
    for c in [0x2E, 0x2C, 0x3A, 0x2F] {
        is(a, c, cs);
    }
    is(a, 0x2B, es);
    is(a, 0x2D, es);
    for c in [0x25, 0x24, 0x23] {
        is(a, c, et);
    }
    a.jmp(n);
    a.bind(latin1);
    a.alui(Alu::Cmp, Rax, 0xC0);
    a.jcc(Cc::Ae, wide);
    is(a, 0xB0, et);
    a.jmp(n);
    a.bind(wide);
    below(a, 0x300, l);
    upto(a, 0x36F, mk);
    below(a, 0x591, l);
    a.alui(Alu::Cmp, Rax, 0x5C7);
    a.jcc(Cc::A, above);
    a.bind(hebrew);
    for c in [0x5BE, 0x5C0, 0x5C3, 0x5C6] {
        is(a, c, r);
    }
    a.jmp(mk);
    a.bind(above);
    upto(a, 0x8FF, r);
    is(a, 0x20AA, et);
    is(a, 0x20AC, et);
    is(a, 0x200D, mk);
    below(a, 0x2000, l);
    upto(a, 0x2BFF, n);
    below(a, 0x3000, l);
    upto(a, 0x303F, n);
    below(a, 0xD800, l);
    upto(a, 0xDBFF, n);
    upto(a, 0xDFFF, mk);
    below(a, 0xFB1D, l);
    upto(a, 0xFDFF, r);
    upto(a, 0xFE0F, mk);
    below(a, 0xFE70, l);
    upto(a, 0xFEFF, r);
    a.jmp(l);
    for (lab, t) in outs {
        a.bind(lab);
        a.movi(Rdx, t as i64);
        a.ret();
    }
}

/// Reverses units rsi..rdi (rdi not included) in the text and both type
/// arrays. Changes rax, r9, r10, rsi, rdi.
fn bidi_reverse(a: &mut Asm, reverse: Label) {
    a.bind(reverse);
    a.dec(Rdi);
    let end = a.label();
    let top = a.here();
    a.alu(Alu::Cmp, Rsi, Rdi);
    a.jcc(Cc::Ge, end);
    a.load_u16(Rax, mi(R12, Rsi, 2, 0));
    a.load_u16(R9, mi(R12, Rdi, 2, 0));
    a.store16(mi(R12, Rsi, 2, 0), R9);
    a.store16(mi(R12, Rdi, 2, 0), Rax);
    for base in [R14, R15] {
        a.load_u8(Rax, mi(base, Rsi, 1, 0));
        a.load_u8(R9, mi(base, Rdi, 1, 0));
        a.store8(mi(base, Rsi, 1, 0), R9);
        a.store8(mi(base, Rdi, 1, 0), Rax);
    }
    a.inc(Rsi);
    a.dec(Rdi);
    a.jmp(top);
    a.bind(end);
    a.ret();
}

#[cfg(test)]
mod tests {
    use super::*;

    extern "C" {
        fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut u8;
    }

    /// The routine's machine code, run on this computer.
    pub fn run(text: &str) -> String {
        let mut a = Asm::new();
        let entry = a.label();
        emit(&mut a, entry);
        a.finish(0, &[], 0);
        let code = &a.code;
        let mut units: Vec<u16> = text.encode_utf16().collect();
        let mut work = vec![0u8; units.len() * 2 + 1];
        unsafe {
            // PROT_READ|WRITE|EXEC, MAP_PRIVATE|MAP_ANONYMOUS
            let p = mmap(std::ptr::null_mut(), code.len(), 7, 0x22, -1, 0);
            assert!(!p.is_null() && p as isize != -1);
            std::ptr::copy_nonoverlapping(code.as_ptr(), p, code.len());
            let f: extern "sysv64" fn(*mut u16, usize, *mut u8) = std::mem::transmute(p);
            f(units.as_mut_ptr(), units.len(), work.as_mut_ptr());
        }
        String::from_utf16(&units).unwrap()
    }

    #[test]
    #[cfg(all(target_arch = "x86_64", target_os = "linux"))]
    fn lines_come_out_in_display_order() {
        // (each matches tests/bidi_ref.py and fribidi)
        let cases = [
            ("שלום, עולם!", "!םלוע ,םולש"),
            ("1 — אי-זוגי", "יגוז-יא — 1"),
            ("יש 3.14 תפוחים (טריים)", "(םיירט) םיחופת 3.14 שי"),
            ("hello עולם world", "hello םלוע world"),
            ("בְּרֵאשִׁית", "תישִׁארֵבְּ"),
            ("מחיר: 50% הנחה, 10:30", "10:30 ,החנה 50% :ריחמ"),
            ("abc 123 שלום", "abc 123 םולש"),
            ("x = -5 שלום", "x = -5 םולש"),
            ("שלום -5", "5- םולש"),
            ("[1, 2, 3] רשימה", "המישר [3 ,2 ,1]"),
            ("שלום 😀 עולם", "םלוע 😀 םולש"),
            ("plain english, (no change)", "plain english, (no change)"),
            ("א\nב ג\r\nx", "א\nג ב\r\nx"),
            ("", ""),
        ];
        for (from, want) in cases {
            assert_eq!(run(from), want, "{:?}", from);
        }
    }

    /// KTAVLI_BIDI_FUZZ=file: every line of the file through the routine,
    /// written to file.out (compare with tests/bidi_ref.py).
    #[test]
    fn fuzz_file() {
        let Ok(p) = std::env::var("KTAVLI_BIDI_FUZZ") else { return };
        let text = std::fs::read_to_string(&p).unwrap();
        let out: Vec<String> = text.lines().map(run).collect();
        std::fs::write(format!("{}.out", p), out.join("\n") + "\n").unwrap();
    }
}
