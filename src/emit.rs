// Allocated LIR -> x86-64.
//
// Calling convention for Corfli functions (the runtime uses the same one):
// argument words in rdi rsi rdx rcx r8 r9, the rest on the stack; results
// in rax rdx (rcx); rbx rbp r12-r15 survive a call. There's no frame
// pointer: the stack is reached through rsp, and rbp holds a value like
// the others. rax rcx rdx r11 are
// never given to values, so instructions can use them freely; so are xmm14
// and xmm15 (doubles live in xmm0-xmm13 while no call is in the way).

use crate::codegen::Gen;
use crate::lir::Base;
use crate::lir::*;
use crate::opt::invert;
use crate::regalloc::{Alloc, Loc};
use crate::x86::*;

const ARGS: [R; 6] = [Rdi, Rsi, Rdx, Rcx, R8, R9];
const RETS: [R; 3] = [Rax, Rdx, Rcx];

/// Where a parallel move reads from or writes to (Mem = offset from the
/// return address, see Em::fm).
#[derive(Clone, Copy, PartialEq, Debug)]
enum P {
    Reg(R),
    Xmm(u8),
    Mem(i32),
    Const(i64),
    Addr(Addr),
}

/// A double operand: a register, or memory (a stack slot, a constant).
enum XO {
    X(u8),
    M(Mem),
}

#[derive(Clone, Copy)]
enum O {
    R(R),
    I(i32),
    M(Mem),
}

fn fits(c: i64) -> bool {
    c >= i32::MIN as i64 && c <= i32::MAX as i64
}

#[derive(Clone, Copy)]
enum Fused {
    /// `if x > y` on doubles: ucomisd, then one jump
    Doubles(Cc, V, V),
    /// `if x & m == 0`: test x, m
    Mask(V, i64),
}

struct Em<'e, 'a> {
    g: &'e mut Gen<'a>,
    blocks: &'e [Block],
    loc: &'e [Loc],
    off: Vec<i32>,
    /// how far below the return address rsp is (saved registers + slots),
    /// and what's pushed on top for a call
    vb: i32,
    pushed: i32,
    saved: Vec<R>,
    labels: Vec<Label>,
    stubs: Vec<Label>,
    /// which stubs are index ones; and each index trap's own stub: label,
    /// where the index and the length are, and the stub with the place
    index: Vec<bool>,
    index_sites: Vec<(Label, R, O, u32)>,
    fwd: Vec<B>,
    /// each block's dominator, and the block being emitted
    idom: Vec<Option<B>>,
    cur: B,
    /// how many times each value is read
    reads: Vec<u32>,
    /// a test left for the branch after it to do itself
    fused: Option<Fused>,
    /// values only read in their low 32 bits (from narrow)
    low32: &'e [bool],
    /// a load the next instruction reads straight from memory
    folded: Option<(V, Addr)>,
}

pub fn emit(g: &mut Gen, fid: usize, f: &LFunc, al: &Alloc) {
    let labels: Vec<Label> = f.blocks.iter().map(|_| g.a.label()).collect();
    let stubs: Vec<Label> = f.stubs.iter().map(|_| g.a.label()).collect();
    let mut off = vec![];
    let mut base = 8 * al.saved.len() as i32;
    for &w in &f.slots {
        base += 8 * w as i32;
        off.push(-base);
    }
    let frame = base - 8 * al.saved.len() as i32;
    let index = f.stubs.iter().map(|s| matches!(s, Stub::Index(_))).collect();
    let mut e = Em { g, blocks: &f.blocks, loc: &al.loc, off, vb: base, pushed: 0, saved: al.saved.clone(), labels, stubs, index, index_sites: vec![], fwd: vec![], idom: crate::opt::dominators(f, &al.order), cur: 0, reads: vec![0; f.nv as usize], fused: None, low32: &f.low32, folded: None };
    for blk in &f.blocks {
        let phi_args = blk.phis.iter().flat_map(|ph| ph.args.iter().map(|&(_, v)| v));
        for v in blk.insts.iter().flat_map(uses).chain(term_uses(&blk.term)).chain(phi_args) {
            e.reads[v as usize] += 1;
        }
    }

    let l = e.g.fn_labels[fid];
    e.g.a.bind(l);
    for &r in &e.saved.clone() {
        e.g.a.push(r);
    }
    if frame > 0 {
        let mut left = frame;
        if e.g.os == crate::codegen::Os::Windows {
            // Windows grows the stack one guard page at a time
            while left >= 4096 {
                e.g.a.alui(Alu::Sub, Rsp, 4096);
                e.g.a.alui_m(Alu::Or, m(Rsp, 0), 0);
                left -= 4096;
            }
        }
        if left > 0 {
            e.g.a.alui(Alu::Sub, Rsp, left);
        }
    }
    // the arguments move to where the allocator put them
    let mut moves = vec![];
    for i in &f.blocks[0].insts {
        if let Inst::Param { d, idx } = i {
            let src = if (*idx as usize) < 6 { P::Reg(ARGS[*idx as usize]) } else { P::Mem(8 + 8 * (*idx as i32 - 6)) };
            if let Some(dst) = e.p(*d) {
                moves.push((src, dst));
            }
        }
    }
    e.par_move(moves);

    // blocks that would only jump on (their copies all turned out empty)
    // aren't emitted; jumps go straight to where they lead
    let mut fwd: Vec<B> = (0..f.blocks.len()).collect();
    for &b in &al.order {
        if b == 0 || !f.blocks[b].phis.is_empty() {
            continue;
        }
        let empty = f.blocks[b].insts.iter().all(|i| match i {
            Inst::ParCopy(c) => c.iter().all(|&(d, s)| e.p(d).is_none() || e.p(d) == Some(e.src(s))),
            _ => false,
        });
        if let (true, Term::Jmp(t)) = (empty, &f.blocks[b].term) {
            fwd[b] = *t;
        }
    }
    for b in 0..fwd.len() {
        let mut t = fwd[b];
        let mut n = 0;
        while fwd[t] != t && n < 64 {
            t = fwd[t];
            n += 1;
        }
        fwd[b] = t;
    }
    let shown: Vec<B> = al.order.iter().copied().filter(|&b| fwd[b] == b).collect();
    for b in 0..f.blocks.len() {
        e.labels[b] = e.labels[fwd[b]];
    }
    e.fwd = fwd;
    for (k, &b) in shown.iter().enumerate() {
        e.cur = b;
        let next = shown.get(k + 1).copied();
        // a loop starts on a 16-byte line when that takes at most 10 bytes
        // of NOPs, else on an 8-byte one, as gcc does: Intel's decoders
        // fetch 16 bytes at a time. The NOPs run once per entry to the
        // loop, not once a round.
        // where the code really lands: Linux code starts 16 bytes into a
        // 32-byte line (after the ELF headers), Windows code on one
        let phase = if e.g.os == crate::codegen::Os::Linux { 16 } else { 0 };
        let pos = e.g.a.pos() + phase;
        let (to32, to16, to8) = ((32 - pos % 32) % 32, (16 - pos % 16) % 16, (8 - pos % 8) % 8);
        // a divide in a loop starts a 32-byte line: idiv comes from
        // microcode and takes a whole way of the 3 Intel's decoded-
        // instruction cache has per 32 bytes; sharing the line with too
        // much else leaves it uncached, and the loop runs from the slow
        // decoders (primes 1.12x -> 1.00x of gcc on an i7)
        let divides = f.blocks[b].insts.iter().any(|i| matches!(i, Inst::Bin { op: Op2::SDiv | Op2::SRem | Op2::UDiv | Op2::URem | Op2::SDiv32 | Op2::SRem32 | Op2::UDiv32 | Op2::URem32, .. }));
        let in_loop = || (0..f.blocks.len()).any(|h| f.blocks[h].preds.iter().any(|&p| crate::opt::dominates(&e.idom, h, p) && crate::opt::dominates(&e.idom, h, b) && crate::opt::dominates(&e.idom, b, p)));
        if divides && to32 <= 15 && in_loop() {
            e.g.a.nops(to32);
        } else if starts_loop(f, &e.idom, b) {
            e.g.a.nops(if to16 <= 10 { to16 } else { to8 });
        }
        let lb = e.labels[b];
        e.g.a.bind(lb);
        e.body(b);
        e.term(&f.blocks[b].term, next);
    }
    for (i, s) in f.stubs.iter().enumerate() {
        let Stub::Text(text) = s else { continue };
        let l = e.stubs[i];
        e.g.a.bind(l);
        e.g.lea_lit(Rdi, text);
        e.g.a.movi(Rsi, text.len() as i64);
        let p = e.g.rt_label(crate::codegen::Rt::Panic);
        e.g.a.jmp(p);
    }
    // an index trap jumps here with the index and the length still where
    // they were compared
    for (l, ra, o, msg) in std::mem::take(&mut e.index_sites) {
        let Stub::Index(place) = &f.stubs[msg as usize] else { unreachable!() };
        e.g.a.bind(l);
        // (a stack operand is read before the push moves rsp)
        match o {
            O::R(r) => e.g.a.mov(R11, r),
            O::I(c) => e.g.a.movi(R11, c as i64),
            O::M(mm) => e.g.a.load(R11, mm),
        }
        e.g.a.mov(Rdi, ra);
        e.g.a.mov(Rsi, R11);
        e.g.lea_lit(Rdx, place);
        e.g.a.movi(Rcx, place.len() as i64);
        let p = e.g.rt_label(crate::codegen::Rt::IndexError);
        e.g.a.jmp(p);
    }
}

/// A block a loop goes round to: the loop's first block, or, when that is
/// small enough to be copied to the loop's end (see Term::Jmp below), the
/// block it leads to inside the loop, where the copy then jumps.
fn starts_loop(f: &LFunc, idom: &[Option<B>], b: B) -> bool {
    let head = |h: B| f.blocks[h].preds.iter().any(|&p| crate::opt::dominates(idom, h, p));
    let small = |h: B| f.blocks[h].insts.len() <= 4 && f.blocks[h].insts.iter().all(|i| !matches!(i, Inst::Call { .. })) && matches!(f.blocks[h].term, Term::Br { .. });
    // (copied only where the way back is a jump of its own, not a branch)
    let copied = |h: B| {
        small(h)
            && f.blocks[h].preds.iter().any(|&p| {
                crate::opt::dominates(idom, h, p) && matches!(f.blocks[p].term, Term::Jmp(t) if t == h) && f.blocks[p].insts.iter().any(|i| !matches!(i, Inst::ParCopy(_)))
            })
    };
    head(b) || f.blocks[b].preds.iter().any(|&h| head(h) && copied(h) && crate::opt::dominates(idom, h, b))
}

impl<'e, 'a> Em<'e, 'a> {
    /// The stack at offset o from the return address.
    fn fm(&self, o: i32) -> Mem {
        m(Rsp, o + self.vb + self.pushed)
    }

    fn p(&self, v: V) -> Option<P> {
        match self.loc[v as usize] {
            Loc::None => None,
            Loc::Reg(r) => Some(P::Reg(r)),
            Loc::Xmm(x) => Some(P::Xmm(x)),
            Loc::Spill(s) => Some(P::Mem(self.off[s as usize])),
            Loc::Const(c) => Some(P::Const(c)),
            Loc::Addr(a) => Some(P::Addr(a)),
        }
    }

    fn src(&self, v: V) -> P {
        self.p(v).unwrap_or(P::Const(0))
    }

    fn addr_mem(&mut self, a: Addr, scratch: R) -> Mem {
        match a.base {
            Base::Slot(s) => self.fm(self.off[s as usize] + a.disp),
            Base::Rip(t) => ripd(t, a.disp),
            Base::Val(v) => {
                let r = self.reg_of(v, scratch);
                m(r, a.disp)
            }
            Base::Idx(v, i, s) => {
                let r = self.reg_of(v, scratch);
                let x = self.reg_of(i, Rcx);
                mi(r, x, s, a.disp)
            }
        }
    }

    /// A register holding v (v's own, or `scratch` loaded with it).
    fn reg_of(&mut self, v: V, scratch: R) -> R {
        match self.src(v) {
            P::Reg(r) => r,
            other => {
                self.mov_p(other, P::Reg(scratch));
                scratch
            }
        }
    }

    /// Puts v into register r.
    fn into(&mut self, r: R, v: V) {
        let s = self.src(v);
        self.mov_p(s, P::Reg(r));
    }

    fn dest(&self, v: V) -> R {
        match self.loc[v as usize] {
            Loc::Reg(r) => r,
            _ => Rax,
        }
    }

    /// v's result is in r: store it where v lives.
    fn finish(&mut self, v: V, r: R) {
        if let Some(d) = self.p(v) {
            if let P::Reg(_) | P::Xmm(_) | P::Mem(_) = d {
                self.mov_p(P::Reg(r), d);
            }
        }
    }

    /// The 8 bytes of a constant, in the program's data.
    fn flit(&mut self, c: i64) -> Mem {
        let t = self.g.a.bytes(&c.to_le_bytes());
        ripd(t, 0)
    }

    /// An xmm register holding a double (its own, or `scratch` loaded).
    fn xreg_of(&mut self, o: Opd, scratch: u8) -> u8 {
        let s = match o {
            Opd::V(v) => self.src(v),
            Opd::I(c) => P::Const(c),
        };
        match s {
            P::Xmm(x) => x,
            other => {
                self.mov_p(other, P::Xmm(scratch));
                scratch
            }
        }
    }

    /// A double operand as an instruction can take it.
    fn xopd(&mut self, o: Opd, scratch: u8) -> XO {
        let s = match o {
            Opd::V(v) => self.src(v),
            Opd::I(c) => P::Const(c),
        };
        match s {
            P::Xmm(x) => XO::X(x),
            P::Mem(off) => XO::M(self.fm(off)),
            P::Const(c) => XO::M(self.flit(c)),
            other => {
                self.mov_p(other, P::Xmm(scratch));
                XO::X(scratch)
            }
        }
    }

    fn opd(&mut self, b: Opd, scratch: R) -> O {
        let c = match b {
            Opd::I(c) => Some(c),
            Opd::V(v) => match self.src(v) {
                P::Const(c) => Some(c),
                P::Reg(r) => return O::R(r),
                P::Xmm(x) => {
                    self.g.a.movq_rx(scratch, X::n(x));
                    return O::R(scratch);
                }
                P::Mem(o) => return O::M(self.fm(o)),
                P::Addr(a) => {
                    let mm = self.addr_mem(a, scratch);
                    self.g.a.lea(scratch, mm);
                    return O::R(scratch);
                }
            },
        };
        let c = c.unwrap();
        if fits(c) {
            O::I(c as i32)
        } else {
            self.g.a.movi(scratch, c);
            O::R(scratch)
        }
    }

    fn alu_o(&mut self, op: Alu, dst: R, o: O) {
        match o {
            O::R(r) => self.g.a.alu(op, dst, r),
            O::I(c) => self.g.a.alui(op, dst, c),
            O::M(mm) => self.g.a.alu_m(op, dst, mm),
        }
    }

    /// cmp of a with b, of all 64 bits or (w32) of the low 32
    fn compare(&mut self, a: V, b: Opd, w32: bool) -> (R, O) {
        let ra = self.reg_of(a, Rax);
        let o = self.opd(b, R11);
        match (w32, o) {
            // against 0: test r, r says the same, a byte shorter
            (false, O::I(0)) => self.g.a.test(ra, ra),
            (true, O::I(0)) => self.g.a.test32(ra, ra),
            (false, o) => self.alu_o(Alu::Cmp, ra, o),
            (true, O::R(r)) => self.g.a.alu32(Alu::Cmp, ra, r),
            (true, O::I(c)) => self.g.a.alui32(Alu::Cmp, ra, c),
            (true, O::M(mm)) => self.g.a.alu_m32(Alu::Cmp, ra, mm),
        }
        (ra, o)
    }

    /// The operand in a register (for instructions that need one).
    fn opd_reg(&mut self, b: Opd, scratch: R) -> R {
        match self.opd(b, scratch) {
            O::R(r) => r,
            O::I(c) => {
                self.g.a.movi(scratch, c as i64);
                scratch
            }
            O::M(mm) => {
                self.g.a.load(scratch, mm);
                scratch
            }
        }
    }

    fn mov_p(&mut self, s: P, d: P) {
        if s == d {
            return;
        }
        match (s, d) {
            (P::Reg(a), P::Reg(b)) => self.g.a.mov(b, a),
            (P::Mem(o), P::Reg(b)) => self.g.a.load(b, self.fm(o)),
            (P::Reg(a), P::Mem(o)) => self.g.a.store(self.fm(o), a),
            (P::Mem(o1), P::Mem(o2)) => {
                self.g.a.load(Rax, self.fm(o1));
                self.g.a.store(self.fm(o2), Rax);
            }
            (P::Const(c), P::Reg(b)) => self.g.a.movi(b, c),
            (P::Const(c), P::Mem(o)) => {
                if fits(c) {
                    self.g.a.store_imm(self.fm(o), c as i32);
                } else {
                    self.g.a.movi(Rax, c);
                    self.g.a.store(self.fm(o), Rax);
                }
            }
            (P::Addr(a), P::Reg(b)) => {
                let mm = self.addr_mem(a, R11);
                self.g.a.lea(b, mm);
            }
            (P::Addr(a), P::Mem(o)) => {
                let mm = self.addr_mem(a, R11);
                self.g.a.lea(Rax, mm);
                self.g.a.store(self.fm(o), Rax);
            }
            (P::Xmm(a), P::Xmm(b)) => self.g.a.movaps(X::n(b), X::n(a)),
            (P::Xmm(a), P::Reg(b)) => self.g.a.movq_rx(b, X::n(a)),
            (P::Reg(a), P::Xmm(b)) => self.g.a.movq_xr(X::n(b), a),
            (P::Mem(o), P::Xmm(b)) => self.g.a.movsd_load(X::n(b), self.fm(o)),
            (P::Xmm(a), P::Mem(o)) => self.g.a.movsd_store(self.fm(o), X::n(a)),
            (P::Const(0), P::Xmm(b)) => self.g.a.xorps(X::n(b), X::n(b)),
            (P::Const(c), P::Xmm(b)) => {
                let mm = self.flit(c);
                self.g.a.movsd_load(X::n(b), mm);
            }
            (P::Addr(a), P::Xmm(b)) => {
                let mm = self.addr_mem(a, R11);
                self.g.a.lea(R11, mm);
                self.g.a.movq_xr(X::n(b), R11);
            }
            _ => unreachable!("can't move into a constant"),
        }
    }

    /// Moves that all happen at once (sources are read before any write).
    fn par_move(&mut self, moves: Vec<(P, P)>) {
        let mut moves: Vec<(P, P)> = moves.into_iter().filter(|(s, d)| s != d).collect();
        while !moves.is_empty() {
            let ready = (0..moves.len()).find(|&i| !moves.iter().enumerate().any(|(j, (s, _))| j != i && *s == moves[i].1));
            match ready {
                Some(i) => {
                    let (s, d) = moves.remove(i);
                    self.mov_p(s, d);
                }
                None => {
                    // a cycle: park one destination's old value in r11 (or
                    // xmm15 for a double)
                    let d = moves[0].1;
                    let park = if let P::Xmm(_) = d { P::Xmm(15) } else { P::Reg(R11) };
                    self.mov_p(d, park);
                    for (s, _) in &mut moves {
                        if *s == d {
                            *s = park;
                        }
                    }
                }
            }
        }
    }

    fn inst(&mut self, i: &Inst) {
        match i {
            Inst::Param { .. } => {}
            Inst::Const { d, v } => {
                // small constants are rebuilt where they're used; big ones
                // (movabs) are loaded once into their register
                if let Loc::Reg(_) | Loc::Spill(_) = self.loc[*d as usize] {
                    let t = self.dest(*d);
                    self.g.a.movi(t, *v);
                    self.finish(*d, t);
                }
            }
            Inst::Lea { d, addr } => {
                if matches!(addr.base, Base::Slot(_) | Base::Rip(_)) {
                    return; // rebuilt where it's used
                }
                let t = self.dest(*d);
                let mm = self.addr_mem(*addr, R11);
                self.g.a.lea(t, mm);
                self.finish(*d, t);
            }
            Inst::Copy { d, a } => {
                let (s, dd) = (self.src(*a), self.p(*d));
                if let Some(dd) = dd {
                    self.par_move(vec![(s, dd)]);
                }
            }
            Inst::Bin { d, op, a, b } => self.bin(*d, *op, *a, *b),
            Inst::Un { d, op: Op1::I2F, a } => {
                let dx = match self.loc[*d as usize] {
                    Loc::Xmm(x) => x,
                    _ => 15,
                };
                let s = self.reg_of(*a, R11);
                self.g.a.cvtsi2sd(X::n(dx), s);
                if let Some(dd) = self.p(*d) {
                    self.mov_p(P::Xmm(dx), dd);
                }
            }
            Inst::Un { d, op: Op1::F2I, a } => {
                let x = self.xreg_of(Opd::V(*a), 15);
                let t = self.dest(*d);
                self.g.a.cvttsd2si(t, X::n(x));
                self.finish(*d, t);
            }
            Inst::FCmp { d, cc, a, b } => {
                self.ucomisd_of(*cc, *a, *b);
                let t = self.dest(*d);
                match cc {
                    Cc::G | Cc::L => self.g.a.setcc(Cc::A, t),
                    Cc::Ge | Cc::Le => self.g.a.setcc(Cc::Ae, t),
                    Cc::E => {
                        self.g.a.setcc(Cc::E, t);
                        self.g.a.setcc(Cc::Np, R11);
                        self.g.a.alu32(Alu::And, t, R11);
                    }
                    _ => {
                        self.g.a.setcc(Cc::Ne, t);
                        self.g.a.setcc(Cc::P, R11);
                        self.g.a.alu32(Alu::Or, t, R11);
                    }
                }
                self.g.a.movzx8(t, t);
                self.finish(*d, t);
            }
            Inst::Un { d, op, a } => {
                let t = self.dest(*d);
                match op {
                    Op1::Neg | Op1::Not => {
                        self.into(t, *a);
                        if *op == Op1::Neg {
                            self.g.a.neg(t);
                        } else {
                            self.g.a.not(t);
                        }
                    }
                    _ => {
                        let s = self.reg_of(*a, R11);
                        match op {
                            Op1::Sx16 => self.g.a.movsx16(t, s),
                            Op1::Sx32 => self.g.a.movsxd(t, s),
                            Op1::Zx8 => self.g.a.movzx8(t, s),
                            Op1::Zx16 => self.g.a.movzx16(t, s),
                            _ => self.g.a.mov32(t, s),
                        }
                    }
                }
                self.finish(*d, t);
            }
            Inst::Cmp { d, cc, a, b, w32 } => {
                self.compare(*a, *b, *w32);
                let t = self.dest(*d);
                self.g.a.setcc(*cc, t);
                self.g.a.movzx8(t, t);
                self.finish(*d, t);
            }
            Inst::Load { d, addr } => {
                let mm = self.addr_mem(*addr, R11);
                if let Loc::Xmm(x) = self.loc[*d as usize] {
                    self.g.a.movsd_load(X::n(x), mm);
                    return;
                }
                let t = self.dest(*d);
                self.g.a.load(t, mm);
                self.finish(*d, t);
            }
            Inst::LoadN { d, addr, w, signed } => {
                let mm = self.addr_mem(*addr, R11);
                let t = self.dest(*d);
                match (w, signed) {
                    (1, _) => self.g.a.load_u8(t, mm),
                    (2, false) => self.g.a.load_u16(t, mm),
                    (2, true) => {
                        self.g.a.load_u16(t, mm);
                        self.g.a.movsx16(t, t);
                    }
                    (4, false) => self.g.a.load32(t, mm),
                    (4, true) => self.g.a.movsxd_m(t, mm),
                    _ => self.g.a.load(t, mm),
                }
                self.finish(*d, t);
            }
            Inst::StoreN { addr, v, w } => {
                let mm = self.addr_mem(*addr, R11);
                let r = self.reg_of(*v, Rax);
                match w {
                    1 => self.g.a.store8(mm, r),
                    2 => self.g.a.store16(mm, r),
                    4 => self.g.a.store32(mm, r),
                    _ => self.g.a.store(mm, r),
                }
            }
            Inst::Store { addr, v } => {
                let mm = self.addr_mem(*addr, R11);
                let c = match v {
                    Opd::I(c) => Some(*c),
                    Opd::V(x) => match self.src(*x) {
                        P::Const(c) => Some(c),
                        _ => None,
                    },
                };
                if let Opd::V(x) = v {
                    if let P::Xmm(r) = self.src(*x) {
                        self.g.a.movsd_store(mm, X::n(r));
                        return;
                    }
                }
                match c {
                    Some(c) if fits(c) => self.g.a.store_imm(mm, c as i32),
                    Some(c) => {
                        self.g.a.movi(Rax, c);
                        self.g.a.store(mm, Rax);
                    }
                    None => {
                        let Opd::V(x) = v else { unreachable!() };
                        let r = self.reg_of(*x, Rax);
                        self.g.a.store(mm, r);
                    }
                }
            }
            Inst::Call { rets, f, args } => {
                let extra = args.len().saturating_sub(6);
                for &v in args.iter().skip(6).rev() {
                    match self.src(v) {
                        P::Reg(r) => self.g.a.push(r),
                        P::Const(c) if fits(c) => self.g.a.push_i(c as i32),
                        s => {
                            self.mov_p(s, P::Reg(Rax));
                            self.g.a.push(Rax);
                        }
                    }
                    self.pushed += 8;
                }
                let moves: Vec<(P, P)> = args.iter().take(6).enumerate().map(|(k, &v)| (self.src(v), P::Reg(ARGS[k]))).collect();
                self.par_move(moves);
                match f {
                    Callee::Fn(id) => {
                        let l = self.g.fn_labels[*id];
                        self.g.a.call(l);
                    }
                    Callee::Rt(r) => self.g.call_rt(*r),
                    Callee::Spawn(id) | Callee::Thread(id) => {
                        self.g.spawn_call(*id, extra as u32, matches!(f, Callee::Thread(_)));
                    }
                }
                if extra > 0 {
                    self.g.a.alui(Alu::Add, Rsp, 8 * extra as i32);
                    self.pushed -= 8 * extra as i32;
                }
                let moves: Vec<(P, P)> = rets.iter().enumerate().filter_map(|(k, &v)| self.p(v).map(|d| (P::Reg(RETS[k]), d))).collect();
                self.par_move(moves);
            }
            Inst::Trap { cc, a, b, msg, w32 } => {
                let (ra, o) = self.compare(*a, *b, *w32);
                if self.index[*msg as usize] {
                    let l = self.g.a.label();
                    self.g.a.jcc(*cc, l);
                    self.index_sites.push((l, ra, o, *msg));
                } else {
                    let l = self.stubs[*msg as usize];
                    self.g.a.jcc(*cc, l);
                }
            }
            Inst::ParCopy(c) => {
                let moves: Vec<(P, P)> = c.iter().filter_map(|&(d, s)| self.p(d).map(|dd| (self.src(s), dd))).collect();
                self.par_move(moves);
            }
            Inst::VZero { d } => {
                let x = self.vreg(*d);
                self.g.a.pxor(x, x);
            }
            Inst::VLoad2 { d, addr, w, signed } => {
                let mm = self.addr_mem(*addr, R11);
                let x = self.vreg(*d);
                if *w == 8 {
                    self.g.a.movdqu_load(x, mm);
                } else {
                    self.g.a.pmov_x(x, mm, *w, *signed);
                }
            }
            Inst::VAdd { d, a, b } => {
                let (x, xa, xb) = (self.vreg(*d), self.vreg(*a), self.vreg(*b));
                if x == xb {
                    self.g.a.paddq(x, xa);
                } else {
                    if x != xa {
                        self.g.a.movaps(x, xa);
                    }
                    self.g.a.paddq(x, xb);
                }
            }
            Inst::VLoadF { d, addr } => {
                let mm = self.addr_mem(*addr, R11);
                let x = self.vreg(*d);
                self.g.a.movupd_load(x, mm);
            }
            Inst::VStoreF { addr, v } => {
                let mm = self.addr_mem(*addr, R11);
                let x = self.vreg(*v);
                self.g.a.movupd_store(mm, x);
            }
            Inst::VBinF { d, op, a, b } => {
                let code = match op {
                    Op2::FAdd => 0x58,
                    Op2::FMul => 0x59,
                    Op2::FSub => 0x5C,
                    _ => 0x5E,
                };
                let (x, xa, xb) = (self.vreg(*d), self.vreg(*a), self.vreg(*b));
                if x == xb && x != xa {
                    if op.commutes() {
                        self.g.a.pd(code, x, xa);
                    } else {
                        // a - b into b's own register: by way of xmm15
                        self.g.a.movaps(X::X15, xa);
                        self.g.a.pd(code, X::X15, xb);
                        self.g.a.movaps(x, X::X15);
                    }
                } else {
                    if x != xa {
                        self.g.a.movaps(x, xa);
                    }
                    self.g.a.pd(code, x, xb);
                }
            }
            Inst::VSplatF { d, a } => {
                let x = self.vreg(*d);
                match self.xopd(Opd::V(*a), 15) {
                    XO::X(r) => self.g.a.movddup(x, X::n(r)),
                    XO::M(mm) => self.g.a.movddup_m(x, mm),
                }
            }
            Inst::VPackF { d, lo, hi } => {
                // both in registers (a spilled double is 8 bytes; unpcklpd
                // would read 16)
                let x = self.vreg(*d);
                let xh = X::n(self.xreg_of(Opd::V(*hi), 14));
                let xl = X::n(self.xreg_of(Opd::V(*lo), 15));
                if x == xh && x != xl {
                    self.g.a.movaps(X::X14, xh);
                    self.g.a.movaps(x, xl);
                    self.g.a.pd(0x14, x, X::X14);
                } else {
                    if x != xl {
                        self.g.a.movaps(x, xl);
                    }
                    self.g.a.pd(0x14, x, xh);
                }
            }
            Inst::VLo { d, a } => {
                let xa = self.vreg(*a);
                if let Some(dd) = self.p(*d) {
                    self.mov_p(P::Xmm(xa as u8), dd);
                }
            }
            Inst::VHi { d, a } => {
                // the high lane down, into d's register (or xmm15 first)
                let xa = self.vreg(*a);
                let dx = match self.loc[*d as usize] {
                    Loc::Xmm(x) => X::n(x),
                    _ => X::X15,
                };
                self.g.a.pshufd(dx, xa, 0xEE);
                if let Some(dd) = self.p(*d) {
                    self.mov_p(P::Xmm(dx as u8), dd);
                }
            }
            Inst::VSum { d, a } => {
                // high lane down next to the low one, add, out to a register
                let xa = self.vreg(*a);
                self.g.a.pshufd(X::X15, xa, 0xEE);
                self.g.a.paddq(X::X15, xa);
                let t = self.dest(*d);
                self.g.a.movq_rx(t, X::X15);
                self.finish(*d, t);
            }
        }
    }

    /// A vector's xmm register (regalloc never spills vectors).
    fn vreg(&self, v: V) -> X {
        match self.loc[v as usize] {
            Loc::Xmm(x) => X::n(x),
            l => panic!("vector v{v} not in an xmm register: {l:?}"),
        }
    }

    fn bin(&mut self, d: V, op: Op2, a: V, b: Opd) {
        if let Op2::FAdd | Op2::FSub | Op2::FMul | Op2::FDiv = op {
            // into d's own xmm register (or xmm15): a first, then b with it
            let mut dx = match self.loc[d as usize] {
                Loc::Xmm(x) => x,
                _ => 15,
            };
            let (mut a, mut b) = (Opd::V(a), b);
            let folded = self.folded;
            if let Some((ld, _)) = folded {
                if a == Opd::V(ld) {
                    std::mem::swap(&mut a, &mut b);
                }
            }
            let is_folded = |o: Opd| matches!((o, folded), (Opd::V(v), Some((ld, _))) if v == ld);
            let in_dx = |e: &Self, o: Opd| !is_folded(o) && matches!(o, Opd::V(v) if e.src(v) == P::Xmm(dx));
            if in_dx(self, b) && !in_dx(self, a) {
                // writing a there would lose b
                if op.commutes() {
                    std::mem::swap(&mut a, &mut b);
                } else {
                    dx = 15;
                }
            }
            let sa = match a {
                Opd::V(v) => self.src(v),
                Opd::I(c) => P::Const(c),
            };
            self.mov_p(sa, P::Xmm(dx));
            let x = X::n(dx);
            let bo = match folded {
                Some((_, addr)) if is_folded(b) => XO::M(self.addr_mem(addr, R11)),
                _ => self.xopd(b, 14),
            };
            match (op, bo) {
                (Op2::FAdd, XO::X(r)) => self.g.a.addsd(x, X::n(r)),
                (Op2::FSub, XO::X(r)) => self.g.a.subsd(x, X::n(r)),
                (Op2::FMul, XO::X(r)) => self.g.a.mulsd(x, X::n(r)),
                (_, XO::X(r)) => self.g.a.divsd(x, X::n(r)),
                (Op2::FAdd, XO::M(mm)) => self.g.a.addsd_m(x, mm),
                (Op2::FSub, XO::M(mm)) => self.g.a.subsd_m(x, mm),
                (Op2::FMul, XO::M(mm)) => self.g.a.mulsd_m(x, mm),
                (_, XO::M(mm)) => self.g.a.divsd_m(x, mm),
            }
            if let Some(dd) = self.p(d) {
                self.mov_p(P::Xmm(dx), dd);
            }
            return;
        }
        match op {
            Op2::Add | Op2::Sub | Op2::And | Op2::Or | Op2::Xor | Op2::Mul => {
                let t = self.dest(d);
                // a + c / a - c / a + b into a third register: one lea
                if let (Op2::Add | Op2::Sub, P::Reg(ra)) = (op, self.src(a)) {
                    if ra != t {
                        let c = match b {
                            Opd::I(c) => Some(c),
                            Opd::V(v) => match self.src(v) {
                                P::Const(c) => Some(c),
                                _ => None,
                            },
                        };
                        let c = c.map(|c| if op == Op2::Sub { c.wrapping_neg() } else { c });
                        if let Some(c) = c.filter(|c| fits(*c)) {
                            self.g.a.lea(t, m(ra, c as i32));
                            self.finish(d, t);
                            return;
                        }
                        if let (Op2::Add, Opd::V(v)) = (op, b) {
                            if let P::Reg(rb) = self.src(v) {
                                self.g.a.lea(t, mi(ra, rb, 1, 0));
                                self.finish(d, t);
                                return;
                            }
                        }
                    }
                }
                let mut o = self.opd(b, R11);
                if let O::R(r) = o {
                    if r == t && self.src(a) != P::Reg(t) {
                        // b already sits where the result goes
                        if op.commutes() && op != Op2::Mul {
                            let alu = match op {
                                Op2::Add => Alu::Add,
                                Op2::And => Alu::And,
                                Op2::Or => Alu::Or,
                                _ => Alu::Xor,
                            };
                            let oa = self.opd(Opd::V(a), R11);
                            self.alu_o(alu, t, oa);
                            self.finish(d, t);
                            return;
                        }
                        if op == Op2::Sub {
                            // a - b by way of r11: b then waits one step
                            // (sub), not two (neg, add); the movs are free
                            self.into(R11, a);
                            self.alu_o(Alu::Sub, R11, O::R(t));
                            self.g.a.mov(t, R11);
                            self.finish(d, t);
                            return;
                        }
                        self.g.a.mov(R11, r);
                        o = O::R(R11);
                    }
                }
                self.into(t, a);
                if op == Op2::Mul {
                    match o {
                        O::R(r) => self.g.a.imul(t, r),
                        O::I(c) => self.g.a.imul_i(t, t, c),
                        O::M(mm) => {
                            self.g.a.load(R11, mm);
                            self.g.a.imul(t, R11);
                        }
                    }
                } else {
                    let alu = match op {
                        Op2::Add => Alu::Add,
                        Op2::Sub => Alu::Sub,
                        Op2::And => Alu::And,
                        Op2::Or => Alu::Or,
                        _ => Alu::Xor,
                    };
                    self.alu_o(alu, t, o);
                }
                self.finish(d, t);
            }
            Op2::Shl | Op2::Shr | Op2::Sar => {
                let t = self.dest(d);
                let c = match b {
                    Opd::I(c) => Some(c),
                    Opd::V(v) => match self.src(v) {
                        P::Const(c) => Some(c),
                        _ => None,
                    },
                };
                match c {
                    Some(c) => {
                        self.into(t, a);
                        let n = (c & 63) as u8;
                        match op {
                            Op2::Shl => self.g.a.shl_i(t, n),
                            Op2::Shr => self.g.a.shr_i(t, n),
                            _ => self.g.a.sar_i(t, n),
                        }
                    }
                    None => {
                        let Opd::V(v) = b else { unreachable!() };
                        self.into(Rcx, v);
                        self.into(t, a);
                        match op {
                            Op2::Shl => self.g.a.shl_cl(t),
                            Op2::Shr => self.g.a.shr_cl(t),
                            _ => self.g.a.sar_cl(t),
                        }
                    }
                }
                self.finish(d, t);
            }
            Op2::SDiv32 | Op2::SRem32 | Op2::UDiv32 | Op2::URem32 => {
                let r = self.opd_reg(b, R11);
                self.into(Rax, a);
                let signed = matches!(op, Op2::SDiv32 | Op2::SRem32);
                if signed {
                    self.g.a.cdq();
                    self.g.a.idiv32(r);
                } else {
                    self.g.a.movi(Rdx, 0);
                    self.g.a.div32(r);
                }
                let out = if matches!(op, Op2::SDiv32 | Op2::UDiv32) { Rax } else { Rdx };
                let t = self.dest(d);
                // back to the normal 64-bit form of the value, unless only
                // its low 32 bits are ever read
                if self.low32.get(d as usize).copied().unwrap_or(false) {
                    self.g.a.mov32(t, out);
                } else if signed {
                    self.g.a.movsxd(t, out);
                } else {
                    self.g.a.mov32(t, out);
                }
                self.finish(d, t);
            }
            Op2::FAdd | Op2::FSub | Op2::FMul | Op2::FDiv => unreachable!("handled above"),
            Op2::SDiv | Op2::SRem | Op2::UDiv | Op2::URem | Op2::MulHiS | Op2::MulHiU => {
                let r = self.opd_reg(b, R11);
                self.into(Rax, a);
                match op {
                    Op2::SDiv | Op2::SRem => {
                        self.g.a.cqo();
                        self.g.a.idiv(r);
                    }
                    Op2::UDiv | Op2::URem => {
                        self.g.a.movi(Rdx, 0);
                        self.g.a.div(r);
                    }
                    Op2::MulHiS => self.g.a.imul1(r),
                    _ => self.g.a.mul(r),
                }
                let out = if matches!(op, Op2::SDiv | Op2::UDiv) { Rax } else { Rdx };
                self.finish(d, out);
            }
        }
    }

    /// ucomisd for `a cc b` on doubles: for < and <= the other way round,
    /// so the flags read as `above`. Its second operand may be in memory.
    fn ucomisd_of(&mut self, cc: Cc, a: V, b: V) {
        let (x, y) = if matches!(cc, Cc::L | Cc::Le) { (b, a) } else { (a, b) };
        let xr = X::n(self.xreg_of(Opd::V(x), 14));
        match self.xopd(Opd::V(y), 15) {
            XO::X(r) => self.g.a.ucomisd(xr, X::n(r)),
            XO::M(mm) => self.g.a.ucomisd_m(xr, mm),
        }
    }

    /// A block's instructions. A compare whose only reader is the branch
    /// ending the block is left for that branch (no 0/1 in between).
    fn body(&mut self, b: B) {
        let blk = &self.blocks[b];
        let mut upto = blk.insts.len();
        if let Term::Br { a: ba, b: Opd::I(0), cc: Cc::Ne | Cc::E, .. } = blk.term {
            if self.reads[ba as usize] == 1 {
                match blk.insts.last() {
                    Some(Inst::FCmp { d, cc: fc @ (Cc::G | Cc::L | Cc::Ge | Cc::Le), a, b: fb }) if *d == ba => {
                        upto -= 1;
                        self.fused = Some(Fused::Doubles(*fc, *a, *fb));
                    }
                    Some(Inst::Bin { d, op: Op2::And, a, b: Opd::I(m) }) if *d == ba && fits(*m) => {
                        upto -= 1;
                        self.fused = Some(Fused::Mask(*a, *m));
                    }
                    _ => {}
                }
            }
        }
        let insts = &blk.insts[..upto];
        let mut k = 0;
        while k < insts.len() {
            // a double loaded only for the arithmetic right after it: that
            // reads it from memory itself (addsd x, [mem])
            if let (Inst::Load { d, addr }, Some(Inst::Bin { op, a, b, .. })) = (&insts[k], insts.get(k + 1)) {
                let float = matches!(op, Op2::FAdd | Op2::FSub | Op2::FMul | Op2::FDiv);
                let second = *b == Opd::V(*d) && *a != *d;
                let first = *a == *d && *b != Opd::V(*d) && op.commutes();
                if float && self.reads[*d as usize] == 1 && (second || first) {
                    self.folded = Some((*d, *addr));
                    self.inst(&insts[k + 1]);
                    self.folded = None;
                    k += 2;
                    continue;
                }
            }
            self.inst(&insts[k]);
            k += 1;
        }
    }

    fn term(&mut self, t: &Term, next: Option<B>) {
        match t {
            Term::Jmp(b) => {
                let b = self.fwd[*b];
                if next == Some(b) {
                    return;
                }
                // a jump to a small block that ends in a branch: a copy of
                // that block goes right here instead. A loop then tests at
                // its bottom, and each side of an if carries its own end of
                // the loop (no jump to a shared one)
                let blk = &self.blocks[b];
                if blk.insts.len() <= 4 && blk.insts.iter().all(|i| !matches!(i, Inst::Call { .. })) && matches!(blk.term, Term::Br { .. }) {
                    let (t, here) = (blk.term.clone(), self.cur);
                    self.cur = b;
                    self.body(b);
                    self.term(&t, next);
                    self.cur = here;
                    return;
                }
                let l = self.labels[b];
                self.g.a.jmp(l);
            }
            Term::Br { cc, a, b, t, f, w32 } => {
                let (t2, f2) = (self.fwd[*t], self.fwd[*f]);
                let (t, f) = (&t2, &f2);
                let cc = &match self.fused.take() {
                    Some(Fused::Mask(x, m)) => {
                        let r = self.reg_of(x, Rax);
                        self.g.a.test_i(r, m as i32);
                        *cc
                    }
                    Some(Fused::Doubles(fc, fa, fb)) => {
                        // a > b is `above` after ucomisd a, b: false when
                        // either is NaN (that sets the carry and zero flags)
                        self.ucomisd_of(fc, fa, fb);
                        let c = if matches!(fc, Cc::G | Cc::L) { Cc::A } else { Cc::Ae };
                        if *cc == Cc::Ne { c } else { invert(c) }
                    }
                    None => {
                        self.compare(*a, *b, *w32);
                        *cc
                    }
                };
                let (lt, lf) = (self.labels[*t], self.labels[*f]);
                // a jump to a block every way here went through is a loop
                // going round again: when neither side comes next, that one
                // is the branch, so the usual way takes one jump, not two
                let back = |e: &Self, b: B| crate::opt::dominates(&e.idom, b, e.cur);
                if next == Some(*t) || (next != Some(*f) && back(self, *f) && !back(self, *t)) {
                    self.g.a.jcc(invert(*cc), lf);
                    if next != Some(*t) {
                        self.g.a.jmp(lt);
                    }
                } else {
                    self.g.a.jcc(*cc, lt);
                    if next != Some(*f) {
                        self.g.a.jmp(lf);
                    }
                }
            }
            Term::Ret(vals) => {
                let moves: Vec<(P, P)> = vals.iter().enumerate().map(|(k, &v)| (self.src(v), P::Reg(RETS[k]))).collect();
                self.par_move(moves);
                let frame = self.vb - 8 * self.saved.len() as i32;
                if frame > 0 {
                    self.g.a.alui(Alu::Add, Rsp, frame);
                }
                for &r in self.saved.clone().iter().rev() {
                    self.g.a.pop(r);
                }
                self.g.a.ret();
            }
            Term::Table { v, lo, targets, other } => {
                self.into(Rax, *v);
                if *lo != 0 {
                    self.g.a.movi(Rcx, *lo);
                    self.g.a.alu(Alu::Sub, Rax, Rcx);
                }
                let span = targets.len() as i64 - 1;
                if fits(span) {
                    self.g.a.alui(Alu::Cmp, Rax, span as i32);
                } else {
                    self.g.a.movi(Rcx, span);
                    self.g.a.alu(Alu::Cmp, Rax, Rcx);
                }
                let lo_l = self.labels[*other];
                self.g.a.jcc(Cc::A, lo_l);
                let table = self.g.a.label();
                self.g.a.lea(Rcx, rip(Target::Label(table)));
                self.g.a.movsxd_m(Rax, mi(Rcx, Rax, 4, 0));
                self.g.a.alu(Alu::Add, Rax, Rcx);
                self.g.a.jmp_r(Rax);
                self.g.a.bind(table);
                for &tb in targets {
                    let l = self.labels[tb];
                    self.g.a.table_entry(l, table);
                }
            }
            Term::Exit(v) => {
                self.into(Rax, *v);
                self.g.exit_rax();
            }
            Term::Unreachable | Term::Open => {}
        }
    }
}
