// Structs: runtime routines in machine code, one of each per struct type,
// linked in only when used.
//
// A struct value is one pointer to its own heap block holding the fields
// (packed biggest first, see check.rs collect_structs). Like a list it is
// copied on `:=` and owns its strings, lists and inner structs. A field
// that was moved out of a struct about to be freed is left as 0, so the
// routines below skip null pointers.

use crate::codegen::{Gen, Rt};
use crate::ir::{item_size, struct_def, Ty};
use crate::lists::{ITEMS, LEN};
use crate::x86::*;

/// What merge_sort sorts by.
#[derive(Clone, Copy)]
pub(crate) enum Merge {
    /// structs, by field f of struct id
    Field(u16, u16),
    /// strings
    Str,
}

impl<'a> Gen<'a> {
    pub(crate) fn emit_struct_rt(&mut self, r: Rt) {
        match r {
            Rt::StructFree(id) => self.rt_struct_free(id),
            Rt::StructCopy(id) => self.rt_struct_copy(id),
            Rt::SbStruct(id) => self.rt_sb_struct(id),
            Rt::SbEnumList(id) => {
                // rdi = string builder, rsi = a list of enums: adds "[a, b]"
                for r in [Rbx, R12, R13] {
                    self.a.push(r);
                }
                self.a.mov(Rbx, Rdi);
                self.a.mov(R12, Rsi);
                self.a.movi(R13, 0);
                self.sb_lit(Rbx, "[");
                let (top, end, first) = (self.a.here(), self.a.label(), self.a.label());
                self.a.alu_m(Alu::Cmp, R13, m(R12, LEN));
                self.a.jcc(Cc::Ae, end);
                self.a.test(R13, R13);
                self.a.jcc(Cc::E, first);
                self.sb_lit(Rbx, ", ");
                self.a.bind(first);
                self.a.mov(Rdi, Rbx);
                self.a.load_u8(Rsi, mi(R12, R13, 1, ITEMS));
                self.call_rt(Rt::SbEnum(id));
                self.a.inc(R13);
                self.a.jmp(top);
                self.a.bind(end);
                self.sb_lit(Rbx, "]");
                for r in [R13, R12, Rbx] {
                    self.a.pop(r);
                }
                self.a.ret();
            }
            Rt::SbEnum(id) => {
                // rdi = string builder, rsi = the value: adds its name
                let def = crate::ir::enum_def(id);
                let mut ls = vec![];
                for k in 0..def.members.len() {
                    let l = self.a.label();
                    self.a.alui(Alu::Cmp, Rsi, k as i32);
                    self.a.jcc(Cc::E, l);
                    ls.push(l);
                }
                self.a.ret();
                for (l, name) in ls.into_iter().zip(&def.members) {
                    self.a.bind(l);
                    self.lea_lit(Rsi, name);
                    self.a.movi(Rdx, name.len() as i64);
                    let app = self.rt_label(Rt::SbAppend);
                    self.a.jmp(app);
                }
            }
            Rt::StructListFree(id) => self.rt_struct_list_free(id, false),
            Rt::StructListClear(id) => self.rt_struct_list_free(id, true),
            Rt::StructListCopy(id) => self.rt_struct_list_copy(id),
            Rt::SbStructList(id) => self.rt_sb_struct_list(id),
            Rt::NestedFree(li) => self.rt_nested_free(li, false),
            Rt::NestedClear(li) => self.rt_nested_free(li, true),
            Rt::NestedCopy(li) => self.rt_nested_copy(li),
            Rt::SbNested(li) => self.rt_sb_nested(li),
            Rt::ListFindNested(li) => self.rt_list_find_nested(li),
            Rt::SbOpt(li, raw) => self.rt_sb_opt(li, raw),
            Rt::ListEq(i) => self.rt_list_eq(i),
            Rt::StructEq(id) => self.rt_struct_eq(id),
            Rt::ListFindStruct(id) => self.rt_list_find_struct(id),
            Rt::ListSortBy(id, f) => self.rt_list_sort_by(id, f),
            _ => unreachable!(),
        }
    }

    fn rt_struct_free(&mut self, id: u16) {
        // rdi = struct (or 0): frees it and what it owns
        let def = struct_def(id);
        let done = self.a.label();
        self.a.test(Rdi, Rdi);
        self.a.jcc(Cc::E, done);
        let owned: Vec<_> = def.fields.iter().filter(|f| f.ty == Ty::Str || f.ty.is_list() || f.ty.is_struct()).cloned().collect();
        if !owned.is_empty() {
            self.a.push(Rbx);
            self.a.mov(Rbx, Rdi);
            for f in &owned {
                self.a.load(Rdi, m(Rbx, f.off));
                match f.ty {
                    Ty::Str => self.call_rt(Rt::Free),
                    Ty::Struct(s) => self.call_rt(Rt::StructFree(s)),
                    t => {
                        let skip = self.a.label();
                        self.a.test(Rdi, Rdi);
                        self.a.jcc(Cc::E, skip);
                        self.free_list_rdi(t);
                        self.a.bind(skip);
                    }
                }
            }
            self.a.mov(Rdi, Rbx);
            self.a.pop(Rbx);
        }
        let free = self.rt_label(Rt::Free);
        self.a.jmp(free);
        self.a.bind(done);
        self.a.ret();
    }

    fn rt_struct_copy(&mut self, id: u16) {
        // rdi = struct -> rax = a copy with its own strings, lists and structs
        let def = struct_def(id);
        self.a.push(Rbx);
        self.a.push(R12);
        self.a.mov(Rbx, Rdi);
        self.a.movi(Rdi, def.size as i64);
        self.call_rt(Rt::Alloc);
        self.a.mov(R12, Rax);
        for k in 0..def.size / 8 {
            self.a.load(Rax, m(Rbx, 8 * k));
            self.a.store(m(R12, 8 * k), Rax);
        }
        for f in &def.fields {
            match f.ty {
                Ty::Str => {
                    self.a.load(Rdi, m(R12, f.off));
                    self.a.load(Rsi, m(R12, f.off + 8));
                    self.call_rt(Rt::StrCopy);
                    self.a.store(m(R12, f.off), Rax);
                    self.a.store(m(R12, f.off + 8), Rdx);
                }
                Ty::List(_) => {
                    self.a.load(Rdi, m(R12, f.off));
                    self.copy_list_rdi(f.ty);
                    self.a.store(m(R12, f.off), Rax);
                }
                Ty::Struct(s) => {
                    self.a.load(Rdi, m(R12, f.off));
                    self.call_rt(Rt::StructCopy(s));
                    self.a.store(m(R12, f.off), Rax);
                }
                _ => {}
            }
        }
        self.a.mov(Rax, R12);
        self.a.pop(R12);
        self.a.pop(Rbx);
        self.a.ret();
    }

    fn rt_sb_struct(&mut self, id: u16) {
        // rdi = string builder, rsi = struct: adds `Name(a = 1, b = "x")`
        let def = struct_def(id);
        self.a.push(Rbx);
        self.a.push(R12);
        self.a.mov(Rbx, Rdi);
        self.a.mov(R12, Rsi);
        for (k, f) in def.fields.iter().enumerate() {
            let head = if k == 0 { format!("{}({} = ", def.name, f.name) } else { format!(", {} = ", f.name) };
            self.sb_lit(Rbx, &head);
            let at = m(R12, f.off);
            self.sb_value(f.ty, at, false);
        }
        let tail = if def.fields.is_empty() { format!("{}()", def.name) } else { ")".to_string() };
        self.sb_lit(Rbx, &tail);
        self.a.pop(R12);
        self.a.pop(Rbx);
        self.a.ret();
    }

    /// Adds the text of the value of type t at `at` to the string builder
    /// in rbx, the way it shows in a struct or list (strings and chars in
    /// quotes), or `raw` (as print shows them alone).
    fn sb_value(&mut self, t: Ty, at: Mem, raw: bool) {
    match t {
            Ty::Str => {
                if !raw {
                    self.sb_lit(Rbx, "\"");
                }
                self.a.load(Rsi, at);
                self.a.load(Rdx, Mem { disp: at.disp + 8, ..at });
                self.a.mov(Rdi, Rbx);
                self.call_rt(Rt::SbAppend);
                if !raw {
                    self.sb_lit(Rbx, "\"");
                }
            }
            Ty::Char => {
                if !raw {
                    self.sb_lit(Rbx, "'");
                }
                self.a.load32(Rsi, at);
                self.a.mov(Rdi, Rbx);
                self.call_rt(Rt::SbChar);
                if !raw {
                    self.sb_lit(Rbx, "'");
                }
            }
            Ty::Bool => {
                let (f, done) = (self.a.label(), self.a.label());
                self.a.load_u8(Rax, at);
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::E, f);
                self.sb_lit(Rbx, crate::he_runtime::word("true"));
                self.a.jmp(done);
                self.a.bind(f);
                self.sb_lit(Rbx, crate::he_runtime::word("false"));
                self.a.bind(done);
            }
            Ty::F64 | Ty::Addr => {
                self.a.load(Rsi, at);
                self.a.mov(Rdi, Rbx);
                self.call_rt(if t == Ty::F64 { Rt::SbDouble } else { Rt::SbHex });
            }
            Ty::List(_) => {
                self.a.load(Rsi, at);
                self.a.mov(Rdi, Rbx);
                self.sb_list_rsi(t);
            }
            Ty::Struct(s) => {
                self.a.load(Rsi, at);
                self.a.mov(Rdi, Rbx);
                self.call_rt(Rt::SbStruct(s));
            }
            Ty::Enum(e) => {
                self.a.load_u8(Rsi, at);
                self.a.mov(Rdi, Rbx);
                self.call_rt(Rt::SbEnum(e));
            }
            t => {
                self.load_sized(Rsi, at, item_size(t) as u8, t.is_signed());
                self.a.mov(Rdi, Rbx);
                self.a.movi(Rdx, t.is_signed() as i64);
                self.call_rt(Rt::SbInt);
            }
        }
    }

    fn rt_sb_opt(&mut self, li: u16, raw: bool) {
        // rdi = string builder, rsi = an optional (a list of at most one):
        // adds its value, or "none"
        let (has, done) = (self.a.label(), self.a.label());
        self.a.push(Rbx);
        self.a.push(R12);
        self.a.mov(Rbx, Rdi);
        self.a.mov(R12, Rsi);
        self.a.alui_m(Alu::Cmp, m(R12, LEN), 0);
        self.a.jcc(Cc::Ne, has);
        self.sb_lit(Rbx, crate::he_runtime::word("none"));
        self.a.jmp(done);
        self.a.bind(has);
        self.sb_value(Ty::List(li).elem(), m(R12, ITEMS), raw);
        self.a.bind(done);
        self.a.pop(R12);
        self.a.pop(Rbx);
        self.a.ret();
    }

    fn rt_struct_list_free(&mut self, id: u16, clear: bool) {
        // rdi = a list of structs: frees each struct, then the list (clear:
        // keeps the list's room and makes it empty)
        self.a.push(Rbx);
        self.a.push(R12);
        self.a.mov(Rbx, Rdi);
        self.a.movi(R12, 0);
        let (top, end) = (self.a.here(), self.a.label());
        self.a.alu_m(Alu::Cmp, R12, m(Rbx, LEN));
        self.a.jcc(Cc::Ae, end);
        self.a.load(Rdi, mi(Rbx, R12, 8, ITEMS));
        self.call_rt(Rt::StructFree(id));
        self.a.inc(R12);
        self.a.jmp(top);
        self.a.bind(end);
        if clear {
            self.a.store_imm(m(Rbx, LEN), 0);
            self.a.pop(R12);
            self.a.pop(Rbx);
            self.a.ret();
        } else {
            self.a.mov(Rdi, Rbx);
            self.a.pop(R12);
            self.a.pop(Rbx);
            let free = self.rt_label(Rt::Free);
            self.a.jmp(free);
        }
    }

    fn rt_nested_free(&mut self, li: u16, clear: bool) {
        // rdi = a list of lists: frees each list in it, then it (clear:
        // keeps its room and makes it empty)
        let inner = Ty::List(li).elem();
        self.a.push(Rbx);
        self.a.push(R12);
        self.a.mov(Rbx, Rdi);
        self.a.movi(R12, 0);
        let (top, end) = (self.a.here(), self.a.label());
        self.a.alu_m(Alu::Cmp, R12, m(Rbx, LEN));
        self.a.jcc(Cc::Ae, end);
        self.a.load(Rdi, mi(Rbx, R12, 8, ITEMS));
        self.free_list_rdi(inner);
        self.a.inc(R12);
        self.a.jmp(top);
        self.a.bind(end);
        if clear {
            self.a.store_imm(m(Rbx, LEN), 0);
            self.a.pop(R12);
            self.a.pop(Rbx);
            self.a.ret();
        } else {
            self.a.mov(Rdi, Rbx);
            self.a.pop(R12);
            self.a.pop(Rbx);
            let free = self.rt_label(Rt::Free);
            self.a.jmp(free);
        }
    }

    fn rt_nested_copy(&mut self, li: u16) {
        // rdi = a list of lists -> rax = a copy with lists of its own
        let inner = Ty::List(li).elem();
        self.a.push(Rbx);
        self.a.push(R12);
        self.a.movi(Rsi, 8);
        self.a.movi(Rdx, 0);
        self.call_rt(Rt::ListCopy);
        self.a.mov(Rbx, Rax);
        self.a.movi(R12, 0);
        let (top, end) = (self.a.here(), self.a.label());
        self.a.alu_m(Alu::Cmp, R12, m(Rbx, LEN));
        self.a.jcc(Cc::Ae, end);
        self.a.load(Rdi, mi(Rbx, R12, 8, ITEMS));
        self.copy_list_rdi(inner);
        self.a.store(mi(Rbx, R12, 8, ITEMS), Rax);
        self.a.inc(R12);
        self.a.jmp(top);
        self.a.bind(end);
        self.a.mov(Rax, Rbx);
        self.a.pop(R12);
        self.a.pop(Rbx);
        self.a.ret();
    }

    fn rt_sb_nested(&mut self, li: u16) {
        // rdi = string builder, rsi = a list of lists: adds "[[1, 2], [3]]"
        let inner = Ty::List(li).elem();
        for r in [Rbx, R12, R13] {
            self.a.push(r);
        }
        self.a.mov(Rbx, Rdi);
        self.a.mov(R12, Rsi);
        self.a.movi(R13, 0);
        self.sb_lit(Rbx, "[");
        let (top, end, first) = (self.a.here(), self.a.label(), self.a.label());
        self.a.alu_m(Alu::Cmp, R13, m(R12, LEN));
        self.a.jcc(Cc::Ae, end);
        self.a.test(R13, R13);
        self.a.jcc(Cc::E, first);
        self.sb_lit(Rbx, ", ");
        self.a.bind(first);
        self.a.mov(Rdi, Rbx);
        self.a.load(Rsi, mi(R12, R13, 8, ITEMS));
        self.sb_list_rsi(inner);
        self.a.inc(R13);
        self.a.jmp(top);
        self.a.bind(end);
        self.sb_lit(Rbx, "]");
        for r in [R13, R12, Rbx] {
            self.a.pop(r);
        }
        self.a.ret();
    }

    fn rt_list_find_nested(&mut self, li: u16) {
        // rdi = a list of lists, rsi = a list -> rax = the first equal
        // one's index, or -1
        let Ty::List(inner) = Ty::List(li).elem() else { unreachable!() };
        let (top, yes, no, out) = (self.a.label(), self.a.label(), self.a.label(), self.a.label());
        for r in [Rbx, R12, R13, R14] {
            self.a.push(r);
        }
        self.a.mov(Rbx, Rdi);
        self.a.mov(R12, Rsi);
        self.a.load(R13, m(Rbx, LEN));
        self.a.movi(R14, 0);
        self.a.bind(top);
        self.a.alu(Alu::Cmp, R14, R13);
        self.a.jcc(Cc::Ae, no);
        self.a.load(Rdi, mi(Rbx, R14, 8, ITEMS));
        self.a.mov(Rsi, R12);
        self.call_rt(Rt::ListEq(inner));
        self.a.test32(Rax, Rax);
        self.a.jcc(Cc::Ne, yes);
        self.a.inc(R14);
        self.a.jmp(top);
        self.a.bind(yes);
        self.a.mov(Rax, R14);
        self.a.jmp(out);
        self.a.bind(no);
        self.a.movi(Rax, -1);
        self.a.bind(out);
        for r in [R14, R13, R12, Rbx] {
            self.a.pop(r);
        }
        self.a.ret();
    }

    fn rt_struct_list_copy(&mut self, id: u16) {
        // rdi = a list of structs -> rax = a copy with its own structs
        self.a.push(Rbx);
        self.a.push(R12);
        self.a.movi(Rsi, 8);
        self.a.movi(Rdx, 0);
        self.call_rt(Rt::ListCopy);
        self.a.mov(Rbx, Rax);
        self.a.movi(R12, 0);
        let (top, end) = (self.a.here(), self.a.label());
        self.a.alu_m(Alu::Cmp, R12, m(Rbx, LEN));
        self.a.jcc(Cc::Ae, end);
        self.a.load(Rdi, mi(Rbx, R12, 8, ITEMS));
        self.call_rt(Rt::StructCopy(id));
        self.a.store(mi(Rbx, R12, 8, ITEMS), Rax);
        self.a.inc(R12);
        self.a.jmp(top);
        self.a.bind(end);
        self.a.mov(Rax, Rbx);
        self.a.pop(R12);
        self.a.pop(Rbx);
        self.a.ret();
    }

    fn rt_sb_struct_list(&mut self, id: u16) {
        // rdi = string builder, rsi = a list of structs: adds "[A(..), A(..)]"
        for r in [Rbx, R12, R13] {
            self.a.push(r);
        }
        self.a.mov(Rbx, Rdi);
        self.a.mov(R12, Rsi);
        self.a.movi(R13, 0);
        self.sb_lit(Rbx, "[");
        let (top, end, first) = (self.a.here(), self.a.label(), self.a.label());
        self.a.alu_m(Alu::Cmp, R13, m(R12, LEN));
        self.a.jcc(Cc::Ae, end);
        self.a.test(R13, R13);
        self.a.jcc(Cc::E, first);
        self.sb_lit(Rbx, ", ");
        self.a.bind(first);
        self.a.mov(Rdi, Rbx);
        self.a.load(Rsi, mi(R12, R13, 8, ITEMS));
        self.call_rt(Rt::SbStruct(id));
        self.a.inc(R13);
        self.a.jmp(top);
        self.a.bind(end);
        self.sb_lit(Rbx, "]");
        for r in [R13, R12, Rbx] {
            self.a.pop(r);
        }
        self.a.ret();
    }

    /// Jumps to `ne` unless the values of type `t` at `a` and `b` are equal
    /// (`==`). Changes the scratch registers.
    fn eq_values(&mut self, t: Ty, a: Mem, b: Mem, ne: Label) {
        match t {
            Ty::Str => {
                self.a.load(Rdi, a);
                self.a.load(Rsi, Mem { disp: a.disp + 8, ..a });
                self.a.load(Rdx, b);
                self.a.load(Rcx, Mem { disp: b.disp + 8, ..b });
                self.call_rt(Rt::StrEq);
                self.a.test32(Rax, Rax);
                self.a.jcc(Cc::E, ne);
            }
            Ty::F64 => {
                // nan is equal to nothing; 0 and -0 are equal
                self.a.load(Rax, a);
                self.a.movq_xr(X0, Rax);
                self.a.load(Rcx, b);
                self.a.movq_xr(X1, Rcx);
                self.a.ucomisd(X0, X1);
                self.a.jcc(Cc::P, ne);
                self.a.jcc(Cc::Ne, ne);
            }
            Ty::List(i) => {
                self.a.load(Rdi, a);
                self.a.load(Rsi, b);
                self.call_rt(Rt::ListEq(i));
                self.a.test32(Rax, Rax);
                self.a.jcc(Cc::E, ne);
            }
            Ty::Struct(s) => {
                self.a.load(Rdi, a);
                self.a.load(Rsi, b);
                self.call_rt(Rt::StructEq(s));
                self.a.test32(Rax, Rax);
                self.a.jcc(Cc::E, ne);
            }
            t => {
                let size = item_size(t) as u8;
                self.load_sized(Rax, a, size, false);
                self.load_sized(Rcx, b, size, false);
                self.a.alu(Alu::Cmp, Rax, Rcx);
                self.a.jcc(Cc::Ne, ne);
            }
        }
    }

    fn rt_struct_eq(&mut self, id: u16) {
        // rdi, rsi = structs -> rax = 1 if every field is equal
        let def = struct_def(id);
        let (ne, out) = (self.a.label(), self.a.label());
        self.a.push(Rbx);
        self.a.push(R12);
        self.a.mov(Rbx, Rdi);
        self.a.mov(R12, Rsi);
        for f in &def.fields {
            self.eq_values(f.ty, m(Rbx, f.off), m(R12, f.off), ne);
        }
        self.a.movi(Rax, 1);
        self.a.jmp(out);
        self.a.bind(ne);
        self.a.movi(Rax, 0);
        self.a.bind(out);
        self.a.pop(R12);
        self.a.pop(Rbx);
        self.a.ret();
    }

    fn rt_list_eq(&mut self, li: u16) {
        // rdi, rsi = lists -> rax = 1 if they're as long and their items equal
        let lt = Ty::List(li);
        let (item, size) = (lt.elem(), lt.elem_size());
        let (ne, yes) = (self.a.label(), self.a.label());
        self.a.load(Rcx, m(Rdi, LEN));
        self.a.alu_m(Alu::Cmp, Rcx, m(Rsi, LEN));
        self.a.jcc(Cc::Ne, ne);
        self.a.test(Rcx, Rcx);
        self.a.jcc(Cc::E, yes);
        if matches!(item, Ty::Str | Ty::F64 | Ty::Struct(_) | Ty::List(_)) {
            // item by item; r15 = how far in, in bytes
            let (all, differ) = (self.a.label(), self.a.label());
            for r in [Rbx, R12, R13, R15] {
                self.a.push(r);
            }
            self.a.mov(Rbx, Rdi);
            self.a.mov(R12, Rsi);
            self.a.mov(R13, Rcx);
            self.a.shl_i(R13, size.trailing_zeros() as u8);
            self.a.movi(R15, 0);
            let top = self.a.here();
            self.a.alu(Alu::Cmp, R15, R13);
            self.a.jcc(Cc::Ae, all);
            self.eq_values(item, mi(Rbx, R15, 1, ITEMS), mi(R12, R15, 1, ITEMS), differ);
            self.a.alui(Alu::Add, R15, size);
            self.a.jmp(top);
            for (l, to) in [(all, yes), (differ, ne)] {
                self.a.bind(l);
                for r in [R15, R13, R12, Rbx] {
                    self.a.pop(r);
                }
                self.a.jmp(to);
            }
        } else {
            // whole numbers, chars, bools: the same bytes exactly when equal
            self.a.shl_i(Rcx, size.trailing_zeros() as u8);
            self.a.lea(Rdi, m(Rdi, ITEMS));
            self.a.lea(Rsi, m(Rsi, ITEMS));
            self.a.repe_cmpsb();
            self.a.jcc(Cc::Ne, ne);
        }
        self.a.bind(yes);
        self.a.movi(Rax, 1);
        self.a.ret();
        self.a.bind(ne);
        self.a.movi(Rax, 0);
        self.a.ret();
    }

    fn rt_list_find_struct(&mut self, id: u16) {
        // rdi = a list of structs, rsi = a struct -> rax = the first equal
        // item's index, or -1
        let (top, yes, no, out) = (self.a.label(), self.a.label(), self.a.label(), self.a.label());
        for r in [Rbx, R12, R13, R14] {
            self.a.push(r);
        }
        self.a.mov(Rbx, Rdi);
        self.a.mov(R12, Rsi);
        self.a.load(R13, m(Rbx, LEN));
        self.a.movi(R14, 0);
        self.a.bind(top);
        self.a.alu(Alu::Cmp, R14, R13);
        self.a.jcc(Cc::Ae, no);
        self.a.load(Rdi, mi(Rbx, R14, 8, ITEMS));
        self.a.mov(Rsi, R12);
        self.call_rt(Rt::StructEq(id));
        self.a.test32(Rax, Rax);
        self.a.jcc(Cc::Ne, yes);
        self.a.inc(R14);
        self.a.jmp(top);
        self.a.bind(yes);
        self.a.mov(Rax, R14);
        self.a.jmp(out);
        self.a.bind(no);
        self.a.movi(Rax, -1);
        self.a.bind(out);
        for r in [R14, R13, R12, Rbx] {
            self.a.pop(r);
        }
        self.a.ret();
    }

    /// Jumps to `yes` if field `f` of struct rdi is less than of struct rsi.
    /// Changes the scratch registers.
    fn field_less(&mut self, id: u16, f: u16, yes: Label) {
        let fd = struct_def(id).fields[f as usize].clone();
        match fd.ty {
            Ty::Str => {
                self.a.load(Rdx, m(Rsi, fd.off));
                self.a.load(Rcx, m(Rsi, fd.off + 8));
                self.a.load(Rax, m(Rdi, fd.off + 8));
                self.a.load(Rdi, m(Rdi, fd.off));
                self.a.mov(Rsi, Rax);
                self.call_rt(Rt::StrCmp);
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::S, yes);
            }
            Ty::F64 => {
                self.a.load(Rax, m(Rdi, fd.off));
                self.a.movq_xr(X0, Rax);
                self.a.load(Rcx, m(Rsi, fd.off));
                self.a.movq_xr(X1, Rcx);
                self.sort_less_f64(yes);
            }
            t => {
                let size = item_size(t) as u8;
                self.load_sized(Rax, m(Rdi, fd.off), size, t.is_signed());
                self.load_sized(Rcx, m(Rsi, fd.off), size, t.is_signed());
                self.a.alu(Alu::Cmp, Rax, Rcx);
                self.a.jcc(if t.is_signed() { Cc::L } else { Cc::B }, yes);
            }
        }
    }

    fn rt_list_sort_by(&mut self, id: u16, f: u16) {
        self.merge_sort(Merge::Field(id, f));
    }

    /// rdi = a list: sorted where it is, smallest first, equal items
    /// keeping their order (a merge sort, bottom up, into a second block
    /// and back): structs by a field (8-byte items, pointers), or strings
    /// (16-byte items). Places in it are kept in bytes, so both go the same
    /// way.
    pub(crate) fn merge_sort(&mut self, key: Merge) {
        // frame: [0] n, [8] from, [16] to, [24] run width, [32] lo, [40] mid,
        // [48] hi, [56] the list's items (all but `from` and `to` in bytes)
        let size: i32 = match key {
            Merge::Field(..) => 8,
            Merge::Str => 16,
        };
        let (done, pass, passes_done, run, runs_done, merge, take_left, take_right, rest, next) = (
            self.a.label(),
            self.a.label(),
            self.a.label(),
            self.a.label(),
            self.a.label(),
            self.a.label(),
            self.a.label(),
            self.a.label(),
            self.a.label(),
            self.a.label(),
        );
        for r in [Rbx, R12, R13, R14, R15] {
            self.a.push(r);
        }
        self.a.alui(Alu::Sub, Rsp, 64);
        self.a.load(Rax, m(Rdi, LEN));
        self.a.alui(Alu::Cmp, Rax, 2);
        self.a.jcc(Cc::B, done);
        self.a.shl_i(Rax, size.trailing_zeros() as u8);
        self.a.store(m(Rsp, 0), Rax);
        self.a.lea(Rcx, m(Rdi, ITEMS));
        self.a.store(m(Rsp, 56), Rcx);
        self.a.store(m(Rsp, 8), Rcx);
        self.a.mov(Rdi, Rax);
        self.call_rt(Rt::Alloc);
        self.a.store(m(Rsp, 16), Rax);
        self.a.store_imm(m(Rsp, 24), size);
        // each pass merges pairs of sorted runs of `width` into runs twice as long
        self.a.bind(pass);
        self.a.load(Rax, m(Rsp, 24));
        self.a.alu_m(Alu::Cmp, Rax, m(Rsp, 0));
        self.a.jcc(Cc::Ae, passes_done);
        self.a.store_imm(m(Rsp, 32), 0);
        self.a.bind(run);
        self.a.load(Rax, m(Rsp, 32));
        self.a.alu_m(Alu::Cmp, Rax, m(Rsp, 0));
        self.a.jcc(Cc::Ae, runs_done);
        // mid = min(lo + width, n), hi = min(lo + 2 width, n)
        for (slot, twice) in [(40, false), (48, true)] {
            let ok = self.a.label();
            self.a.load(Rcx, m(Rsp, 24));
            if twice {
                self.a.shl_i(Rcx, 1);
            }
            self.a.alu(Alu::Add, Rcx, Rax);
            self.a.alu_m(Alu::Cmp, Rcx, m(Rsp, 0));
            self.a.jcc(Cc::Be, ok);
            self.a.load(Rcx, m(Rsp, 0));
            self.a.bind(ok);
            self.a.store(m(Rsp, slot), Rcx);
        }
        // rbx = i (left run), r12 = j (right run), r13 = k (out), r14 = from, r15 = to
        self.a.mov(Rbx, Rax);
        self.a.load(R12, m(Rsp, 40));
        self.a.mov(R13, Rax);
        self.a.load(R14, m(Rsp, 8));
        self.a.load(R15, m(Rsp, 16));
        self.a.bind(merge);
        self.a.alu_m(Alu::Cmp, Rbx, m(Rsp, 40));
        self.a.jcc(Cc::Ae, rest);
        self.a.alu_m(Alu::Cmp, R12, m(Rsp, 48));
        self.a.jcc(Cc::Ae, take_left);
        // the right one goes first only if it's less: that keeps ties in order
        match key {
            Merge::Field(id, f) => {
                self.a.load(Rdi, mi(R14, R12, 1, 0));
                self.a.load(Rsi, mi(R14, Rbx, 1, 0));
                self.field_less(id, f, take_right);
            }
            Merge::Str => {
                self.a.load(Rdi, mi(R14, R12, 1, 0));
                self.a.load(Rsi, mi(R14, R12, 1, 8));
                self.a.load(Rdx, mi(R14, Rbx, 1, 0));
                self.a.load(Rcx, mi(R14, Rbx, 1, 8));
                self.call_rt(Rt::StrCmp);
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::S, take_right);
            }
        }
        self.a.bind(take_left);
        self.merge_take(Rbx, size);
        self.a.jmp(merge);
        self.a.bind(take_right);
        self.merge_take(R12, size);
        self.a.jmp(merge);
        // the left run is used up: the rest of the right one
        self.a.bind(rest);
        self.a.alu_m(Alu::Cmp, R12, m(Rsp, 48));
        self.a.jcc(Cc::Ae, next);
        self.merge_take(R12, size);
        self.a.jmp(rest);
        self.a.bind(next);
        self.a.load(Rax, m(Rsp, 24));
        self.a.shl_i(Rax, 1);
        self.a.alu_mr(Alu::Add, m(Rsp, 32), Rax);
        self.a.jmp(run);
        self.a.bind(runs_done);
        self.a.load(Rax, m(Rsp, 8));
        self.a.load(Rcx, m(Rsp, 16));
        self.a.store(m(Rsp, 8), Rcx);
        self.a.store(m(Rsp, 16), Rax);
        self.a.load(Rax, m(Rsp, 24));
        self.a.shl_i(Rax, 1);
        self.a.store(m(Rsp, 24), Rax);
        self.a.jmp(pass);
        // the sorted items are in `from`: back into the list if that's the
        // second block, which is freed either way
        self.a.bind(passes_done);
        let (back, free) = (self.a.label(), self.a.label());
        self.a.load(Rsi, m(Rsp, 8));
        self.a.alu_m(Alu::Cmp, Rsi, m(Rsp, 56));
        self.a.jcc(Cc::Ne, back);
        self.a.load(Rdi, m(Rsp, 16));
        self.a.jmp(free);
        self.a.bind(back);
        self.a.load(Rdi, m(Rsp, 56));
        self.a.load(Rcx, m(Rsp, 0));
        self.a.rep_movsb();
        self.a.load(Rdi, m(Rsp, 8));
        self.a.bind(free);
        self.call_rt(Rt::Free);
        self.a.bind(done);
        self.a.alui(Alu::Add, Rsp, 64);
        for r in [R15, R14, R13, R12, Rbx] {
            self.a.pop(r);
        }
        self.a.ret();
    }

    /// The item at byte `at` of `from` (r14) to the out place (r13, of
    /// `to`, r15); both move on by an item.
    fn merge_take(&mut self, at: R, size: i32) {
        self.a.load(Rax, mi(R14, at, 1, 0));
        self.a.store(mi(R15, R13, 1, 0), Rax);
        if size == 16 {
            self.a.load(Rax, mi(R14, at, 1, 8));
            self.a.store(mi(R15, R13, 1, 8), Rax);
        }
        self.a.alui(Alu::Add, at, size);
        self.a.alui(Alu::Add, R13, size);
    }
}
