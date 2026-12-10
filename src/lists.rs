// Lists: runtime routines in machine code, linked in only when used.
//
// A list is one pointer to a heap block: [len][capacity][items...]. Each
// item takes 8 bytes (a string 16: pointer, length). The empty list is a
// shared zero block that is never written: adding to it makes a real one,
// and freeing it does nothing (its heap header is 0), so `int[] xs` costs
// no allocation. A list variable owns its block and its string items.

use crate::codegen::{Gen, Rt};
use crate::x86::*;

pub const LEN: i32 = 0;
pub const CAP: i32 = 8;
pub const ITEMS: i32 = 16;

impl<'a> Gen<'a> {
    /// rax = the shared empty list.
    pub(crate) fn lea_empty_list(&mut self, r: R) {
        let e = self.bss("empty_list", 24);
        self.a.lea(r, Mem { disp: e.disp + 8, ..e });
    }

    pub(crate) fn emit_list_rt(&mut self, r: Rt) {
        match r {
            Rt::ListNew => {
                // rdi = items, rsi = item size -> rax = a list of that many
                // (unset) items
                let empty = self.a.label();
                self.a.test(Rdi, Rdi);
                self.a.jcc(Cc::E, empty);
                self.a.push(Rdi);
                self.a.mov(Rax, Rdi);
                self.a.imul(Rax, Rsi);
                self.a.lea(Rdi, m(Rax, ITEMS));
                self.call_rt(Rt::Alloc);
                self.a.pop(Rcx);
                self.a.store(m(Rax, LEN), Rcx);
                self.a.store(m(Rax, CAP), Rcx);
                self.a.ret();
                self.a.bind(empty);
                self.lea_empty_list(Rax);
                self.a.ret();
            }
            Rt::ListAdd => self.rt_list_add(),
            Rt::ListFree => self.rt_list_free(),
            Rt::ListCopy => self.rt_list_copy(),
            Rt::ListClear => {
                // rdi = list, rsi = 1 if it holds strings: empties it, keeping its room
                self.a.push(Rbx);
                self.a.mov(Rbx, Rdi);
                self.free_items(Rt::Free);
                self.a.store_imm(m(Rbx, LEN), 0);
                self.a.pop(Rbx);
                self.a.ret();
            }
            Rt::SbList => self.rt_sb_list(),
            Rt::ListSlice(li) => self.rt_list_slice(li),
            Rt::ListRepeat(li) => self.rt_list_repeat(li),
            Rt::ListReverse(size) => self.rt_list_reverse(size),
            Rt::ListInsert => {
                // rdi = list, rsi = item size, rdx = index (at most len) ->
                // rax = the list (it may have moved), rdx = where item
                // `index` goes; the items from there on moved up one
                for r in [Rbx, R12, R13] {
                    self.a.push(r);
                }
                self.a.mov(R12, Rsi);
                self.a.mov(R13, Rdx);
                self.call_rt(Rt::ListAdd);
                self.a.mov(Rbx, Rax);
                // (len - 1 - index) items move up, copied from the end
                self.a.load(Rcx, m(Rbx, LEN));
                self.a.dec(Rcx);
                self.a.alu(Alu::Sub, Rcx, R13);
                self.a.imul(Rcx, R12);
                self.a.lea(Rsi, m(Rdx, -1));
                self.a.lea(Rdi, mi(Rdx, R12, 1, -1));
                self.a.std();
                self.a.rep_movsb();
                self.a.cld();
                self.a.mov(Rax, R13);
                self.a.imul(Rax, R12);
                self.a.lea(Rdx, mi(Rbx, Rax, 1, ITEMS));
                self.a.mov(Rax, Rbx);
                for r in [R13, R12, Rbx] {
                    self.a.pop(r);
                }
                self.a.ret();
            }
            Rt::ListRemove => {
                // rdi = list, rsi = item size, rdx = index (inside the list):
                // the items after it move down one (the caller read it first)
                self.a.mov(Rax, Rdx);
                self.a.imul(Rax, Rsi);
                self.a.lea(R8, mi(Rdi, Rax, 1, ITEMS));
                self.a.load(Rcx, m(Rdi, LEN));
                self.a.dec(Rcx);
                self.a.store(m(Rdi, LEN), Rcx);
                self.a.alu(Alu::Sub, Rcx, Rdx);
                self.a.imul(Rcx, Rsi);
                self.a.mov(Rdi, R8);
                self.a.lea(Rsi, mi(R8, Rsi, 1, 0));
                self.a.rep_movsb();
                self.a.ret();
            }
            Rt::ListJoin => self.rt_list_join(),
            Rt::ListSort(..) | Rt::ListRadix(..) | Rt::ListSortS | Rt::ListSortF | Rt::StrCmp => self.emit_sort_rt(r),
            Rt::ListFindInt => {
                // rdi = list, rsi = value, rdx = item size -> rax = the first
                // equal item's index, or -1 (the low bytes say it: both are
                // the same type)
                let yes = self.a.label();
                let no = self.a.label();
                self.a.mov(R11, Rdx);
                self.a.load(Rcx, m(Rdi, LEN));
                self.a.lea(Rdi, m(Rdi, ITEMS));
                self.a.movi(R10, 0);
                self.load_sized_dyn(R9, m(Rsp, 0), R11, false, true);
                let top = self.a.here();
                self.a.alu(Alu::Cmp, R10, Rcx);
                self.a.jcc(Cc::Ae, no);
                self.a.mov(Rax, R10);
                self.a.imul(Rax, R11);
                self.load_sized_dyn(R8, mi(Rdi, Rax, 1, 0), R11, false, false);
                self.a.alu(Alu::Cmp, R8, R9);
                self.a.jcc(Cc::E, yes);
                self.a.inc(R10);
                self.a.jmp(top);
                self.a.bind(yes);
                self.a.mov(Rax, R10);
                self.a.ret();
                self.a.bind(no);
                self.a.movi(Rax, -1);
                self.a.ret();
            }
            Rt::ListFindStr => {
                // rdi = list, (rsi, rdx) = string -> rax = the first equal
                // item's index, or -1
                let (done, found) = (self.a.label(), self.a.label());
                for r in [Rbx, R12, R13, R14] {
                    self.a.push(r);
                }
                self.a.mov(Rbx, Rdi);
                self.a.mov(R12, Rsi);
                self.a.mov(R13, Rdx);
                self.a.movi(R14, 0);
                let top = self.a.here();
                self.a.movi(Rax, -1);
                self.a.alu_m(Alu::Cmp, R14, m(Rbx, LEN));
                self.a.jcc(Cc::Ae, done);
                self.a.mov(Rax, R14);
                self.a.shl_i(Rax, 4);
                self.a.load(Rdi, mi(Rbx, Rax, 1, ITEMS));
                self.a.load(Rsi, mi(Rbx, Rax, 1, ITEMS + 8));
                self.a.mov(Rdx, R12);
                self.a.mov(Rcx, R13);
                self.call_rt(Rt::StrEq);
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::Ne, found);
                self.a.inc(R14);
                self.a.jmp(top);
                self.a.bind(found);
                self.a.mov(Rax, R14);
                self.a.bind(done);
                for r in [R14, R13, R12, Rbx] {
                    self.a.pop(r);
                }
                self.a.ret();
            }
            _ => unreachable!("not a list routine"),
        }
    }

    /// dst = the item at `mem`, `size` (a register: 1, 2, 4 or 8) bytes,
    /// sign- or zero-extended. With `from_rsi`, the value comes from rsi
    /// instead of memory (it's cut to the size, zero-extended).
    fn load_sized_dyn(&mut self, dst: R, mem: Mem, size: R, signed: bool, from_rsi: bool) {
        let (l1, l2, l4, done) = (self.a.label(), self.a.label(), self.a.label(), self.a.label());
        self.a.alui(Alu::Cmp, size, 4);
        self.a.jcc(Cc::E, l4);
        self.a.alui(Alu::Cmp, size, 2);
        self.a.jcc(Cc::E, l2);
        self.a.alui(Alu::Cmp, size, 1);
        self.a.jcc(Cc::E, l1);
        if from_rsi {
            self.a.mov(dst, Rsi);
        } else {
            self.a.load(dst, mem);
        }
        self.a.jmp(done);
        self.a.bind(l4);
        match (from_rsi, signed) {
            (true, _) => self.a.mov32(dst, Rsi),
            (false, true) => self.a.movsxd_m(dst, mem),
            (false, false) => self.a.load32(dst, mem),
        }
        self.a.jmp(done);
        self.a.bind(l2);
        if from_rsi {
            self.a.movzx16(dst, Rsi);
        } else {
            self.a.load_u16(dst, mem);
            if signed {
                self.a.movsx16(dst, dst);
            }
        }
        self.a.jmp(done);
        self.a.bind(l1);
        if from_rsi {
            self.a.movzx8(dst, Rsi);
        } else {
            self.a.load_u8(dst, mem);
        }
        self.a.bind(done);
    }

    fn rt_list_add(&mut self) {
        // rdi = list, rsi = item size -> rax = the list (it may have moved),
        // rdx = where the new last item goes (already counted in len)
        let room = self.a.label();
        let at_least = self.a.label();
        self.a.load(Rax, m(Rdi, LEN));
        self.a.alu_m(Alu::Cmp, Rax, m(Rdi, CAP));
        self.a.jcc(Cc::B, room);
        // full: twice the room, at least 4 items
        self.a.push(Rbx);
        self.a.push(R12);
        self.a.push(R13);
        self.a.mov(Rbx, Rdi);
        self.a.mov(R12, Rsi);
        self.a.load(R13, m(Rbx, CAP));
        self.a.alu(Alu::Add, R13, R13);
        self.a.alui(Alu::Cmp, R13, 4);
        self.a.jcc(Cc::Ae, at_least);
        self.a.movi(R13, 4);
        self.a.bind(at_least);
        self.a.mov(Rdx, R13);
        self.a.imul(Rdx, R12);
        self.a.alui(Alu::Add, Rdx, ITEMS);
        self.a.load(Rsi, m(Rbx, LEN));
        self.a.imul(Rsi, R12);
        self.a.alui(Alu::Add, Rsi, ITEMS);
        self.a.mov(Rdi, Rbx);
        self.call_rt(Rt::Grow);
        self.a.store(m(Rax, CAP), R13);
        self.a.mov(Rdi, Rax);
        self.a.mov(Rsi, R12);
        self.a.pop(R13);
        self.a.pop(R12);
        self.a.pop(Rbx);
        self.a.bind(room);
        self.a.load(Rax, m(Rdi, LEN));
        self.a.lea(Rcx, m(Rax, 1));
        self.a.store(m(Rdi, LEN), Rcx);
        self.a.imul(Rax, Rsi);
        self.a.lea(Rdx, mi(Rdi, Rax, 1, ITEMS));
        self.a.mov(Rax, Rdi);
        self.a.ret();
    }

    /// Frees the string items of the list in rbx with `free` (Free or
    /// WipeFree) if rsi is 1. Keeps rbx.
    fn free_items(&mut self, free: Rt) {
        let done = self.a.label();
        self.a.test(Rsi, Rsi);
        self.a.jcc(Cc::E, done);
        self.a.push(R12);
        self.a.movi(R12, 0);
        let top = self.a.here();
        let end = self.a.label();
        self.a.alu_m(Alu::Cmp, R12, m(Rbx, LEN));
        self.a.jcc(Cc::Ae, end);
        self.a.mov(Rax, R12);
        self.a.shl_i(Rax, 4);
        self.a.load(Rdi, mi(Rbx, Rax, 1, ITEMS));
        self.call_rt(free);
        self.a.inc(R12);
        self.a.jmp(top);
        self.a.bind(end);
        self.a.pop(R12);
        self.a.bind(done);
    }

    fn rt_list_free(&mut self) {
        // rdi = list, rsi = 1 if it holds strings, rdx = 1 to wipe the bytes
        let wipe = self.a.label();
        self.a.push(Rbx);
        self.a.mov(Rbx, Rdi);
        self.a.test(Rdx, Rdx);
        self.a.jcc(Cc::Ne, wipe);
        self.free_items(Rt::Free);
        self.a.mov(Rdi, Rbx);
        self.a.pop(Rbx);
        let free = self.rt_label(Rt::Free);
        self.a.jmp(free);
        self.a.bind(wipe);
        self.free_items(Rt::WipeFree);
        self.a.mov(Rdi, Rbx);
        self.a.pop(Rbx);
        let wf = self.rt_label(Rt::WipeFree);
        self.a.jmp(wf);
    }

    fn rt_list_copy(&mut self) {
        // rdi = list, rsi = item size, rdx = 1 if it holds strings -> rax =
        // a copy with its own strings, exactly as long as needed
        let empty = self.a.label();
        let done = self.a.label();
        self.a.alui_m(Alu::Cmp, m(Rdi, LEN), 0);
        self.a.jcc(Cc::E, empty);
        for r in [Rbx, R12, R13, R14] {
            self.a.push(r);
        }
        self.a.mov(Rbx, Rdi);
        self.a.mov(R12, Rsi);
        self.a.mov(R13, Rdx);
        self.a.load(Rax, m(Rbx, LEN));
        self.a.imul(Rax, R12);
        self.a.lea(Rdi, m(Rax, ITEMS));
        self.call_rt(Rt::Alloc);
        self.a.mov(R14, Rax);
        self.a.load(Rcx, m(Rbx, LEN));
        self.a.imul(Rcx, R12);
        self.a.alui(Alu::Add, Rcx, ITEMS);
        self.a.mov(Rsi, Rbx);
        self.a.mov(Rdi, R14);
        self.a.rep_movsb();
        self.a.load(Rax, m(R14, LEN));
        self.a.store(m(R14, CAP), Rax);
        self.a.test(R13, R13);
        self.a.jcc(Cc::E, done);
        self.a.movi(R12, 0);
        let top = self.a.here();
        self.a.alu_m(Alu::Cmp, R12, m(R14, LEN));
        self.a.jcc(Cc::Ae, done);
        self.a.mov(Rax, R12);
        self.a.shl_i(Rax, 4);
        self.a.load(Rdi, mi(R14, Rax, 1, ITEMS));
        self.a.load(Rsi, mi(R14, Rax, 1, ITEMS + 8));
        self.call_rt(Rt::StrCopy);
        self.a.mov(Rcx, R12);
        self.a.shl_i(Rcx, 4);
        self.a.store(mi(R14, Rcx, 1, ITEMS), Rax);
        self.a.store(mi(R14, Rcx, 1, ITEMS + 8), Rdx);
        self.a.inc(R12);
        self.a.jmp(top);
        self.a.bind(done);
        self.a.mov(Rax, R14);
        for r in [R14, R13, R12, Rbx] {
            self.a.pop(r);
        }
        self.a.ret();
        self.a.bind(empty);
        self.lea_empty_list(Rax);
        self.a.ret();
    }

    pub(crate) fn sb_lit(&mut self, b: R, s: &str) {
        self.a.mov(Rdi, b);
        self.lea_lit(Rsi, s);
        self.a.movi(Rdx, s.len() as i64);
        self.call_rt(Rt::SbAppend);
    }

    fn rt_sb_list(&mut self) {
        // rdi = string builder, rsi = list, rdx = what it holds (0 signed
        // number, 1 unsigned, 2 bool, 3 char, 4 string), rcx = item size:
        // adds "[a, b, c]"
        for r in [Rbx, R12, R13, R14, R15] {
            self.a.push(r);
        }
        self.a.mov(R15, Rcx);
        self.a.mov(Rbx, Rdi);
        self.a.mov(R12, Rsi);
        self.a.mov(R13, Rdx);
        self.a.movi(R14, 0);
        self.sb_lit(Rbx, "[");
        let top = self.a.here();
        let end = self.a.label();
        let first = self.a.label();
        let next = self.a.label();
        let (s, c, b, n) = (self.a.label(), self.a.label(), self.a.label(), self.a.label());
        self.a.alu_m(Alu::Cmp, R14, m(R12, LEN));
        self.a.jcc(Cc::Ae, end);
        self.a.test(R14, R14);
        self.a.jcc(Cc::E, first);
        self.sb_lit(Rbx, ", ");
        self.a.bind(first);
        let d = self.a.label();
        self.a.alui(Alu::Cmp, R13, 5);
        self.a.jcc(Cc::E, d);
        self.a.alui(Alu::Cmp, R13, 4);
        self.a.jcc(Cc::E, s);
        self.a.alui(Alu::Cmp, R13, 3);
        self.a.jcc(Cc::E, c);
        self.a.alui(Alu::Cmp, R13, 2);
        self.a.jcc(Cc::E, b);
        self.a.jmp(n);
        // doubles
        self.a.bind(d);
        self.a.load(Rsi, mi(R12, R14, 8, ITEMS));
        self.a.mov(Rdi, Rbx);
        self.call_rt(Rt::SbDouble);
        self.a.jmp(next);
        // strings in quotes
        self.a.bind(s);
        self.sb_lit(Rbx, "\"");
        self.a.mov(Rax, R14);
        self.a.shl_i(Rax, 4);
        self.a.load(Rsi, mi(R12, Rax, 1, ITEMS));
        self.a.load(Rdx, mi(R12, Rax, 1, ITEMS + 8));
        self.a.mov(Rdi, Rbx);
        self.call_rt(Rt::SbAppend);
        self.sb_lit(Rbx, "\"");
        self.a.jmp(next);
        // chars in single quotes
        self.a.bind(c);
        self.sb_lit(Rbx, "'");
        self.a.load32(Rsi, mi(R12, R14, 4, ITEMS));
        self.a.mov(Rdi, Rbx);
        self.call_rt(Rt::SbChar);
        self.sb_lit(Rbx, "'");
        self.a.jmp(next);
        self.a.bind(b);
        let f = self.a.label();
        self.a.load_u8(Rax, mi(R12, R14, 1, ITEMS));
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::E, f);
        self.sb_lit(Rbx, crate::he_runtime::word("true"));
        self.a.jmp(next);
        self.a.bind(f);
        self.sb_lit(Rbx, crate::he_runtime::word("false"));
        self.a.jmp(next);
        self.a.bind(n);
        let (signed, done) = (self.a.label(), self.a.label());
        self.a.mov(Rax, R14);
        self.a.imul(Rax, R15);
        self.a.test(R13, R13);
        self.a.jcc(Cc::E, signed);
        self.load_sized_dyn(Rsi, mi(R12, Rax, 1, ITEMS), R15, false, false);
        self.a.jmp(done);
        self.a.bind(signed);
        self.load_sized_dyn(Rsi, mi(R12, Rax, 1, ITEMS), R15, true, false);
        self.a.bind(done);
        self.a.mov(Rdi, Rbx);
        self.a.movi(Rdx, 1);
        self.a.alu(Alu::Sub, Rdx, R13);
        self.call_rt(Rt::SbInt);
        self.a.bind(next);
        self.a.inc(R14);
        self.a.jmp(top);
        self.a.bind(end);
        self.sb_lit(Rbx, "]");
        for r in [R15, R14, R13, R12, Rbx] {
            self.a.pop(r);
        }
        self.a.ret();
    }

    fn rt_list_join(&mut self) {
        // rdi = string[], (rsi, rdx) = what goes between -> rax, rdx = one string
        for r in [Rbx, R12, R13, R14] {
            self.a.push(r);
        }
        self.a.alui(Alu::Sub, Rsp, 24);
        for k in 0..3 {
            self.a.store_imm(m(Rsp, 8 * k), 0);
        }
        self.a.mov(Rbx, Rdi);
        self.a.mov(R12, Rsi);
        self.a.mov(R13, Rdx);
        self.a.movi(R14, 0);
        let done = self.a.label();
        let first = self.a.label();
        let top = self.a.here();
        self.a.alu_m(Alu::Cmp, R14, m(Rbx, LEN));
        self.a.jcc(Cc::Ae, done);
        self.a.test(R14, R14);
        self.a.jcc(Cc::E, first);
        self.a.mov(Rdi, Rsp);
        self.a.mov(Rsi, R12);
        self.a.mov(Rdx, R13);
        self.call_rt(Rt::SbAppend);
        self.a.bind(first);
        self.a.mov(Rax, R14);
        self.a.shl_i(Rax, 4);
        self.a.load(Rsi, mi(Rbx, Rax, 1, ITEMS));
        self.a.load(Rdx, mi(Rbx, Rax, 1, ITEMS + 8));
        self.a.mov(Rdi, Rsp);
        self.call_rt(Rt::SbAppend);
        self.a.inc(R14);
        self.a.jmp(top);
        self.a.bind(done);
        self.a.mov(Rdi, Rsp);
        self.call_rt(Rt::SbFinish);
        self.a.alui(Alu::Add, Rsp, 24);
        for r in [R14, R13, R12, Rbx] {
            self.a.pop(r);
        }
        self.a.ret();
    }
}

// ---------- sorting and comparing ----------

/// What a sort compares: numbers (item size, signed), strings or doubles.
/// Lists of whole numbers this long or longer sort by radix.
const RADIX_FROM: i32 = 64;

#[derive(Clone, Copy)]
enum Sorting {
    Num(u8, bool),
    Double,
}

impl<'a> Gen<'a> {
    pub(crate) fn emit_sort_rt(&mut self, r: Rt) {
        match r {
            Rt::StrCmp => {
                // (rdi, rsi) vs (rdx, rcx) -> rax < 0, 0 or > 0, by bytes then length
                let by_len = self.a.label();
                self.a.mov(R9, Rsi);
                self.a.alu(Alu::Sub, R9, Rcx);
                self.a.alu(Alu::Cmp, Rsi, Rcx);
                self.a.cmov(Cc::B, Rcx, Rsi);
                self.a.mov(Rsi, Rdi);
                self.a.mov(Rdi, Rdx);
                self.a.test(Rcx, Rcx);
                self.a.jcc(Cc::E, by_len);
                self.a.repe_cmpsb();
                self.a.jcc(Cc::E, by_len);
                self.a.load_u8(Rax, m(Rsi, -1));
                self.a.load_u8(Rcx, m(Rdi, -1));
                self.a.alu(Alu::Sub, Rax, Rcx);
                self.a.ret();
                self.a.bind(by_len);
                self.a.mov(Rax, R9);
                self.a.ret();
            }
            Rt::ListSort(size, signed) => self.rt_list_sort(Sorting::Num(size, signed)),
            Rt::ListRadix(size, signed) => self.rt_list_radix(size, signed),
            Rt::ListSortS => self.merge_sort(crate::structs::Merge::Str),
            Rt::ListSortF => self.rt_list_sort(Sorting::Double),
            _ => unreachable!(),
        }
    }

    /// dst = the item at `mm`, `size` bytes, sign- or zero-extended.
    pub(crate) fn load_sized(&mut self, dst: R, mm: Mem, size: u8, signed: bool) {
        match (size, signed) {
            (8, _) => self.a.load(dst, mm),
            (4, true) => self.a.movsxd_m(dst, mm),
            (4, false) => self.a.load32(dst, mm),
            (2, _) => {
                self.a.load_u16(dst, mm);
                if signed {
                    self.a.movsx16(dst, dst);
                }
            }
            _ => self.a.load_u8(dst, mm),
        }
    }

    fn rt_list_slice(&mut self, li: u16) {
        // rdi = list, rsi = from, rdx = to (cut to fit) -> rax = a new list
        // of those items, with its own strings and structs
        let lt = crate::ir::Ty::List(li);
        let (item, size) = (lt.elem(), lt.elem_size());
        let shift = size.trailing_zeros() as u8;
        let (a_ok, b_ok, empty, out) = (self.a.label(), self.a.label(), self.a.label(), self.a.label());
        for r in [Rbx, R12, R13, R14] {
            self.a.push(r);
        }
        self.a.mov(Rbx, Rdi);
        self.a.test(Rsi, Rsi);
        self.a.jcc(Cc::Ns, a_ok);
        self.a.movi(Rsi, 0);
        self.a.bind(a_ok);
        self.a.load(Rcx, m(Rbx, LEN));
        self.a.alu(Alu::Cmp, Rdx, Rcx);
        self.a.jcc(Cc::Le, b_ok);
        self.a.mov(Rdx, Rcx);
        self.a.bind(b_ok);
        self.a.alu(Alu::Sub, Rdx, Rsi);
        self.a.jcc(Cc::Le, empty);
        self.a.mov(R12, Rsi);
        self.a.mov(R13, Rdx);
        self.a.mov(Rdi, R13);
        self.a.movi(Rsi, size as i64);
        self.call_rt(Rt::ListNew);
        self.a.mov(R14, Rax);
        self.a.lea(Rdi, m(R14, ITEMS));
        self.a.mov(Rsi, R12);
        self.a.shl_i(Rsi, shift);
        self.a.lea(Rsi, mi(Rbx, Rsi, 1, ITEMS));
        self.a.mov(Rcx, R13);
        self.a.shl_i(Rcx, shift);
        self.a.rep_movsb();
        self.own_items(item);
        self.a.mov(Rax, R14);
        self.a.jmp(out);
        self.a.bind(empty);
        self.lea_empty_list(Rax);
        self.a.bind(out);
        for r in [R14, R13, R12, Rbx] {
            self.a.pop(r);
        }
        self.a.ret();
    }

    /// The r13 items of the new list in r14, copied raw from another list,
    /// get strings and structs of their own (uses rbx).
    fn own_items(&mut self, item: crate::ir::Ty) {
        if item == crate::ir::Ty::Str || item.is_struct() || item.is_list() {
            // rbx = item number
            self.a.movi(Rbx, 0);
            let (top, done) = (self.a.here(), self.a.label());
            self.a.alu(Alu::Cmp, Rbx, R13);
            self.a.jcc(Cc::Ae, done);
            match item {
                crate::ir::Ty::Struct(s) => {
                    self.a.load(Rdi, mi(R14, Rbx, 8, ITEMS));
                    self.call_rt(Rt::StructCopy(s));
                    self.a.store(mi(R14, Rbx, 8, ITEMS), Rax);
                }
                crate::ir::Ty::List(_) => {
                    self.a.load(Rdi, mi(R14, Rbx, 8, ITEMS));
                    self.copy_list_rdi(item);
                    self.a.store(mi(R14, Rbx, 8, ITEMS), Rax);
                }
                _ => {
                    self.a.mov(Rcx, Rbx);
                    self.a.shl_i(Rcx, 4);
                    self.a.load(Rdi, mi(R14, Rcx, 1, ITEMS));
                    self.a.load(Rsi, mi(R14, Rcx, 1, ITEMS + 8));
                    self.call_rt(Rt::StrCopy);
                    self.a.mov(Rcx, Rbx);
                    self.a.shl_i(Rcx, 4);
                    self.a.store(mi(R14, Rcx, 1, ITEMS), Rax);
                    self.a.store(mi(R14, Rcx, 1, ITEMS + 8), Rdx);
                }
            }
            self.a.inc(Rbx);
            self.a.jmp(top);
            self.a.bind(done);
        }
    }

    fn rt_list_repeat(&mut self, li: u16) {
        // rdi = list, rsi = n -> rax = a new list of its items n times over,
        // with strings and structs of its own: one copy, then the copied
        // part doubled until it's all there
        let lt = crate::ir::Ty::List(li);
        let (item, size) = (lt.elem(), lt.elem_size());
        let shift = size.trailing_zeros() as u8;
        let (empty, out, more, copied) = (self.a.label(), self.a.label(), self.a.label(), self.a.label());
        for r in [Rbx, R12, R13, R14] {
            self.a.push(r);
        }
        self.a.mov(Rbx, Rdi);
        self.a.load(Rcx, m(Rbx, LEN));
        self.a.test(Rsi, Rsi);
        self.a.jcc(Cc::Le, empty);
        self.a.test(Rcx, Rcx);
        self.a.jcc(Cc::E, empty);
        self.a.mov(R12, Rcx);
        self.a.shl_i(R12, shift);
        self.a.mov(R13, Rcx);
        self.a.imul(R13, Rsi);
        self.a.mov(Rdi, R13);
        self.a.movi(Rsi, size as i64);
        self.call_rt(Rt::ListNew);
        self.a.mov(R14, Rax);
        self.a.lea(Rdi, m(R14, ITEMS));
        self.a.lea(Rsi, m(Rbx, ITEMS));
        self.a.mov(Rcx, R12);
        self.a.rep_movsb();
        // rdx = bytes there so far, r8 = all of them
        self.a.mov(Rdx, R12);
        self.a.mov(R8, R13);
        self.a.shl_i(R8, shift);
        self.a.bind(more);
        self.a.alu(Alu::Cmp, Rdx, R8);
        self.a.jcc(Cc::Ae, copied);
        self.a.mov(Rcx, R8);
        self.a.alu(Alu::Sub, Rcx, Rdx);
        self.a.alu(Alu::Cmp, Rcx, Rdx);
        self.a.cmov(Cc::A, Rcx, Rdx);
        self.a.lea(Rsi, m(R14, ITEMS));
        self.a.lea(Rdi, mi(R14, Rdx, 1, ITEMS));
        self.a.alu(Alu::Add, Rdx, Rcx);
        self.a.rep_movsb();
        self.a.jmp(more);
        self.a.bind(copied);
        self.own_items(item);
        self.a.mov(Rax, R14);
        self.a.jmp(out);
        self.a.bind(empty);
        self.lea_empty_list(Rax);
        self.a.bind(out);
        for r in [R14, R13, R12, Rbx] {
            self.a.pop(r);
        }
        self.a.ret();
    }

    fn rt_list_reverse(&mut self, size: u8) {
        // rdi = list: turns its items around, where they are
        let done = self.a.label();
        self.a.load(Rcx, m(Rdi, LEN));
        self.a.alui(Alu::Cmp, Rcx, 2);
        self.a.jcc(Cc::B, done);
        self.a.lea(Rsi, m(Rdi, ITEMS));
        self.a.dec(Rcx);
        self.a.shl_i(Rcx, size.trailing_zeros() as u8);
        self.a.lea(Rdx, mi(Rsi, Rcx, 1, 0));
        let top = self.a.here();
        self.a.alu(Alu::Cmp, Rsi, Rdx);
        self.a.jcc(Cc::Ae, done);
        for o in (0..size as i32).step_by(8) {
            let w = size.min(8);
            self.load_sized(R8, m(Rsi, o), w, false);
            self.load_sized(R9, m(Rdx, o), w, false);
            self.store_sized(m(Rsi, o), R9, w);
            self.store_sized(m(Rdx, o), R8, w);
        }
        self.a.alui(Alu::Add, Rsi, size as i32);
        self.a.alui(Alu::Sub, Rdx, size as i32);
        self.a.jmp(top);
        self.a.bind(done);
        self.a.ret();
    }

    pub(crate) fn store_sized(&mut self, mm: Mem, src: R, size: u8) {
        match size {
            8 => self.a.store(mm, src),
            4 => self.a.store32(mm, src),
            2 => self.a.store16(mm, src),
            _ => self.a.store8(mm, src),
        }
    }

    /// Jumps to `yes` if double xmm0 comes before xmm1 when sorting: by
    /// value, with nan after every number.
    pub(crate) fn sort_less_f64(&mut self, yes: Label) {
        let (nan, no) = (self.a.label(), self.a.label());
        self.a.ucomisd(X1, X0);
        self.a.jcc(Cc::P, nan);
        self.a.jcc(Cc::A, yes);
        self.a.jmp(no);
        // one of them is nan: xmm0 comes first if it's the number
        self.a.bind(nan);
        self.a.ucomisd(X0, X0);
        self.a.jcc(Cc::Np, yes);
        self.a.bind(no);
    }

    /// Jumps to `yes` if item i comes before item j (items at rbx).
    fn item_less(&mut self, how: Sorting, i: R, j: R, yes: Label) {
        match how {
            Sorting::Double => {
                self.a.load(R9, mi(Rbx, i, 8, 0));
                self.a.load(R10, mi(Rbx, j, 8, 0));
                self.a.movq_xr(X0, R9);
                self.a.movq_xr(X1, R10);
                self.sort_less_f64(yes);
            }
            Sorting::Num(size, signed) => {
                self.load_sized(R9, mi(Rbx, i, size, 0), size, signed);
                self.load_sized(R10, mi(Rbx, j, size, 0), size, signed);
                self.a.alu(Alu::Cmp, R9, R10);
                self.a.jcc(if signed { Cc::L } else { Cc::B }, yes);
            }
        }
    }

    /// Swaps items i and j (items at rbx).
    fn item_swap(&mut self, how: Sorting, i: R, j: R) {
        let size = match how {
            Sorting::Num(size, _) => size,
            Sorting::Double => 8,
        };
        self.load_sized(R10, mi(Rbx, i, size, 0), size, false);
        self.load_sized(R11, mi(Rbx, j, size, 0), size, false);
        self.store_sized(mi(Rbx, i, size, 0), R11, size);
        self.store_sized(mi(Rbx, j, size, 0), R10, size);
    }

    /// Turns list rdi's doubles into keys that sort as unsigned numbers
    /// (to_keys), or back. Keeps rdi.
    fn double_keys(&mut self, to_keys: bool) {
        let (top, done, neg, put) = (self.a.label(), self.a.label(), self.a.label(), self.a.label());
        self.a.load(Rcx, m(Rdi, LEN));
        self.a.lea(Rsi, m(Rdi, ITEMS));
        self.a.movi(R8, i64::MIN);
        self.a.bind(top);
        self.a.test(Rcx, Rcx);
        self.a.jcc(Cc::E, done);
        self.a.load(Rax, m(Rsi, 0));
        self.a.test(Rax, Rax);
        // a negative double, or a key that was a positive one: flip the
        // sign bit only; else all of it
        self.a.jcc(if to_keys { Cc::S } else { Cc::Ns }, neg);
        self.a.alu(Alu::Xor, Rax, R8);
        self.a.jmp(put);
        self.a.bind(neg);
        self.a.not(Rax);
        self.a.bind(put);
        self.a.store(m(Rsi, 0), Rax);
        self.a.alui(Alu::Add, Rsi, 8);
        self.a.dec(Rcx);
        self.a.jmp(top);
        self.a.bind(done);
    }

    fn rt_list_sort(&mut self, kind: Sorting) {
        // rdi = list of numbers: sorted where it is, smallest first (radix
        // sort from 64 items; fewer: heapsort, no extra memory, n log n
        // steps even for the worst order); one copy of this per item size
        // and kind a program sorts (strings: merge_sort)
        let done = self.a.label();
        let sift = self.a.label();
        // whole numbers, 64 or more: radix sort
        if let Sorting::Num(size, signed) = kind {
            let radix = self.rt_label(Rt::ListRadix(size, signed));
            self.a.alui_m(Alu::Cmp, m(Rdi, LEN), RADIX_FROM);
            self.a.jcc(Cc::Ae, radix);
        }
        // doubles, 64 or more: radix sort too, of keys that order like the
        // numbers do (a negative one's bits all turned over, any other's
        // sign bit set), turned back after
        if let Sorting::Double = kind {
            let few = self.a.label();
            self.a.alui_m(Alu::Cmp, m(Rdi, LEN), RADIX_FROM);
            self.a.jcc(Cc::B, few);
            self.a.push(Rdi);
            self.double_keys(true);
            self.a.load(Rdi, m(Rsp, 0));
            self.call_rt(Rt::ListRadix(8, false));
            self.a.pop(Rdi);
            self.double_keys(false);
            self.a.ret();
            self.a.bind(few);
        }
        for r in [Rbx, R12, R13, R14, R15] {
            self.a.push(r);
        }
        self.a.lea(Rbx, m(Rdi, ITEMS));
        self.a.load(R12, m(Rdi, LEN));
        self.a.alui(Alu::Cmp, R12, 2);
        self.a.jcc(Cc::B, done);
        // make a heap: sift down every parent, the last one first
        self.a.mov(R13, R12);
        self.a.shr_i(R13, 1);
        let build = self.a.here();
        let built = self.a.label();
        self.a.test(R13, R13);
        self.a.jcc(Cc::E, built);
        self.a.dec(R13);
        self.a.mov(R14, R13);
        self.a.mov(R15, R12);
        self.a.call(sift);
        self.a.jmp(build);
        self.a.bind(built);
        // move the largest to the end, one at a time
        self.a.mov(R13, R12);
        let take = self.a.here();
        self.a.dec(R13);
        self.a.jcc(Cc::E, done);
        self.a.movi(R14, 0);
        self.item_swap(kind, R14, R13);
        self.a.mov(R15, R13);
        self.a.call(sift);
        self.a.jmp(take);
        self.a.bind(done);
        for r in [R15, R14, R13, R12, Rbx] {
            self.a.pop(r);
        }
        self.a.ret();
        // sift item r14 down the heap of the first r15 items
        self.a.bind(sift);
        let back = self.a.label();
        let no_right = self.a.label();
        let pick_right = self.a.label();
        let down = self.a.label();
        let top = self.a.here();
        self.a.lea(Rcx, mi(R14, R14, 1, 1));
        self.a.alu(Alu::Cmp, Rcx, R15);
        self.a.jcc(Cc::Ae, back);
        self.a.lea(Rdx, m(Rcx, 1));
        self.a.alu(Alu::Cmp, Rdx, R15);
        self.a.jcc(Cc::Ae, no_right);
        self.item_less(kind, Rcx, Rdx, pick_right);
        self.a.jmp(no_right);
        self.a.bind(pick_right);
        self.a.mov(Rcx, Rdx);
        self.a.bind(no_right);
        self.item_less(kind, R14, Rcx, down);
        self.a.bind(back);
        self.a.ret();
        self.a.bind(down);
        self.item_swap(kind, R14, Rcx);
        self.a.mov(R14, Rcx);
        self.a.jmp(top);
    }

    /// rdi = list of whole numbers (`size` bytes each), 64 or more: sorted
    /// where it is, smallest first, by LSD radix sort. One pass counts every
    /// byte of every item; then a pass per byte puts the items in order by
    /// it, into a buffer and back. A byte all items share is skipped (the
    /// top bytes of small numbers). For signed numbers the top byte's sign
    /// bit counts flipped, so negative ones come first.
    fn rt_list_radix(&mut self, size: u8, signed: bool) {
        let sz = size as i32;
        let hist_bytes = sz * 256 * 8;
        let load = |g: &mut Self, d: R, mem: Mem| match size {
            1 => g.a.load_u8(d, mem),
            2 => g.a.load_u16(d, mem),
            4 => g.a.load32(d, mem),
            _ => g.a.load(d, mem),
        };
        let store = |g: &mut Self, mem: Mem, s: R| match size {
            1 => g.a.store8(mem, s),
            2 => g.a.store16(mem, s),
            4 => g.a.store32(mem, s),
            _ => g.a.store(mem, s),
        };
        // rdx = byte b of rax (with the sign flip for a signed top byte)
        let digit = |g: &mut Self, b: i32| {
            g.a.mov(Rdx, Rax);
            if b > 0 {
                g.a.shr_i(Rdx, (8 * b) as u8);
            }
            g.a.movzx8(Rdx, Rdx);
            if signed && b == sz - 1 {
                g.a.alui32(Alu::Xor, Rdx, 0x80);
            }
        };
        for r in [Rbx, Rbp, R12, R13, R14, R15] {
            self.a.push(r);
        }
        self.a.lea(Rbx, m(Rdi, ITEMS));
        self.a.load(R12, m(Rdi, LEN));
        // one block: the counts, then a buffer as big as the items
        self.a.mov(Rdi, R12);
        if size > 1 {
            self.a.shl_i(Rdi, size.trailing_zeros() as u8);
        }
        self.a.alui(Alu::Add, Rdi, hist_bytes);
        self.call_rt(Rt::Alloc);
        self.a.mov(R13, Rax);
        self.a.lea(R14, m(Rax, hist_bytes));
        self.a.mov(Rdi, R13);
        self.a.movi(Rcx, hist_bytes as i64);
        self.a.movi(Rax, 0);
        self.a.rep_stosb();
        // count every byte of every item
        self.a.movi(Rcx, 0);
        let count = self.a.here();
        load(self, Rax, mi(Rbx, Rcx, size, 0));
        for b in 0..sz {
            digit(self, b);
            self.a.inc_m(mi(R13, Rdx, 8, b * 2048));
        }
        self.a.inc(Rcx);
        self.a.alu(Alu::Cmp, Rcx, R12);
        self.a.jcc(Cc::B, count);
        // r15 = where the items are now, rbp = where they go
        self.a.mov(R15, Rbx);
        self.a.mov(Rbp, R14);
        for b in 0..sz {
            let skip = self.a.label();
            // a byte every item has the same: nothing to do
            load(self, Rax, m(R15, 0));
            digit(self, b);
            self.a.alu_m(Alu::Cmp, R12, mi(R13, Rdx, 8, b * 2048));
            self.a.jcc(Cc::E, skip);
            // counts -> where each byte's items start
            self.a.movi(Rcx, 0);
            self.a.movi(Rdx, 0);
            let sum = self.a.here();
            self.a.load(Rax, mi(R13, Rcx, 8, b * 2048));
            self.a.store(mi(R13, Rcx, 8, b * 2048), Rdx);
            self.a.alu(Alu::Add, Rdx, Rax);
            self.a.inc(Rcx);
            self.a.alui(Alu::Cmp, Rcx, 256);
            self.a.jcc(Cc::B, sum);
            // each item to its place
            self.a.movi(Rcx, 0);
            let put = self.a.here();
            load(self, Rax, mi(R15, Rcx, size, 0));
            digit(self, b);
            self.a.load(R8, mi(R13, Rdx, 8, b * 2048));
            self.a.lea(R9, m(R8, 1));
            self.a.store(mi(R13, Rdx, 8, b * 2048), R9);
            store(self, mi(Rbp, R8, size, 0), Rax);
            self.a.inc(Rcx);
            self.a.alu(Alu::Cmp, Rcx, R12);
            self.a.jcc(Cc::B, put);
            // the buffer is where they are now
            self.a.mov(Rax, R15);
            self.a.mov(R15, Rbp);
            self.a.mov(Rbp, Rax);
            self.a.bind(skip);
        }
        // back into the list if they ended in the buffer
        let home = self.a.label();
        self.a.alu(Alu::Cmp, R15, Rbx);
        self.a.jcc(Cc::E, home);
        self.a.mov(Rdi, Rbx);
        self.a.mov(Rsi, R15);
        self.a.mov(Rcx, R12);
        if size > 1 {
            self.a.shl_i(Rcx, size.trailing_zeros() as u8);
        }
        self.a.rep_movsb();
        self.a.bind(home);
        self.a.mov(Rdi, R13);
        self.call_rt(Rt::Free);
        for r in [R15, R14, R13, R12, Rbp, Rbx] {
            self.a.pop(r);
        }
        self.a.ret();
    }
}
