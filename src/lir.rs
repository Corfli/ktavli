// Low-level IR for the optimizing backend: SSA values (virtual registers)
// in basic blocks. Every value is a 64-bit integer; a string is two values
// (pointer, length). Memory is only used for variables whose address is
// taken, string builders and globals that functions share.

use crate::codegen::Rt;
use crate::x86::{Cc, Target};

pub type V = u32;
pub type B = usize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Op2 {
    Add,
    Sub,
    Mul,
    And,
    Or,
    Xor,
    Shl,
    Shr,
    Sar,
    SDiv,
    SRem,
    UDiv,
    URem,
    /// The same on 32-bit values (the CPU's 32-bit divide is faster).
    SDiv32,
    SRem32,
    UDiv32,
    URem32,
    /// High 64 bits of the 128-bit product.
    MulHiS,
    MulHiU,
    /// On doubles (their bits).
    FAdd,
    FSub,
    FMul,
    FDiv,
}

impl Op2 {
    pub fn commutes(self) -> bool {
        matches!(self, Op2::Add | Op2::Mul | Op2::And | Op2::Or | Op2::Xor | Op2::MulHiS | Op2::MulHiU | Op2::FAdd | Op2::FMul)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Op1 {
    Neg,
    Not,
    Sx16,
    Sx32,
    Zx8,
    Zx16,
    Zx32,
    /// A signed whole number to a double.
    I2F,
    /// A double cut toward zero to a signed whole number (it must fit).
    F2I,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Opd {
    V(V),
    I(i64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Base {
    /// A frame slot (index into LFunc::slots).
    Slot(u32),
    /// Program data, writable memory or a label.
    Rip(Target),
    /// Whatever address a value holds.
    Val(V),
    /// A value plus another times 1, 2, 4 or 8: list item i is
    /// [list + i*size + ITEMS], one instruction.
    Idx(V, V, u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Addr {
    pub base: Base,
    pub disp: i32,
}

impl Addr {
    pub fn plus(self, d: i32) -> Addr {
        Addr { disp: self.disp + d, ..self }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Callee {
    Fn(usize),
    Rt(Rt),
    /// Start a task running this function (gives the task's handle).
    Spawn(usize),
    /// Start a thread running this function (see threads.rs).
    Thread(usize),
}

#[derive(Clone, Debug)]
pub enum Inst {
    /// The idx-th argument word.
    Param { d: V, idx: u32 },
    Const { d: V, v: i64 },
    Copy { d: V, a: V },
    Bin { d: V, op: Op2, a: V, b: Opd },
    Un { d: V, op: Op1, a: V },
    /// d = (a cc b) ? 1 : 0
    /// w32: compare only the low 32 bits (narrow sets it when both sides
    /// are ints, whose upper bits it may then stop keeping)
    Cmp { d: V, cc: Cc, a: V, b: Opd, w32: bool },
    /// d = (a cc b) ? 1 : 0 for doubles (L Le G Ge E Ne); false if either
    /// is NaN, except for Ne.
    FCmp { d: V, cc: Cc, a: V, b: V },
    Load { d: V, addr: Addr },
    Store { addr: Addr, v: Opd },
    /// A load of w bytes (1, 2 or 4), sign- or zero-extended to 64 bits.
    LoadN { d: V, addr: Addr, w: u8, signed: bool },
    /// A store of the low w bytes of v.
    StoreN { addr: Addr, v: V, w: u8 },
    Lea { d: V, addr: Addr },
    Call { rets: Vec<V>, f: Callee, args: Vec<V> },
    /// Stops the program with stub message `msg` if (a cc b).
    Trap { cc: Cc, a: V, b: Opd, msg: u32, w32: bool },
    /// Copies that happen at the same time (made when leaving SSA).
    ParCopy(Vec<(V, V)>),
    // vectors (see vector.rs): two 64-bit lanes in an xmm register
    /// two list items of w bytes at addr, each widened to a 64-bit lane
    VLoad2 { d: V, addr: Addr, w: u8, signed: bool },
    /// lane by lane d = a + b
    VAdd { d: V, a: V, b: V },
    /// both lanes 0
    VZero { d: V },
    /// a's two lanes added up, as a plain value
    VSum { d: V, a: V },
    // pairs of doubles (vector.rs pair_doubles): two lanes in an xmm
    /// the two doubles at addr
    VLoadF { d: V, addr: Addr },
    /// a's two doubles to addr
    VStoreF { addr: Addr, v: V },
    /// lane by lane: FAdd, FSub, FMul or FDiv
    VBinF { d: V, op: Op2, a: V, b: V },
    /// the double a in both lanes
    VSplatF { d: V, a: V },
    /// the double lo in lane 0, hi in lane 1
    VPackF { d: V, lo: V, hi: V },
    /// one lane of a, as a plain double
    VLo { d: V, a: V },
    VHi { d: V, a: V },
}

#[derive(Clone, Debug)]
pub enum Term {
    Open,
    Jmp(B),
    Br { cc: Cc, a: V, b: Opd, t: B, f: B, w32: bool },
    Ret(Vec<V>),
    /// Jump table: v - lo indexes targets, anything else goes to `other`.
    Table { v: V, lo: i64, targets: Vec<B>, other: B },
    Exit(V),
    Unreachable,
}

#[derive(Clone, Debug)]
pub struct Phi {
    pub d: V,
    pub args: Vec<(B, V)>,
}

#[derive(Clone, Debug)]
pub struct Block {
    pub phis: Vec<Phi>,
    pub insts: Vec<Inst>,
    pub term: Term,
    pub preds: Vec<B>,
}

/// What a trap writes when it stops the program.
#[derive(Clone, Debug)]
pub enum Stub {
    /// the whole message, with its place
    Text(String),
    /// "index i is outside the list (length n)", from the trap's two
    /// values, then this place
    Index(String),
}

#[derive(Default, Clone)]
pub struct LFunc {
    pub blocks: Vec<Block>,
    pub nv: u32,
    /// Size in 8-byte words of each frame slot.
    pub slots: Vec<u32>,
    pub stubs: Vec<Stub>,
    pub param_words: u32,
    /// Parameter words that always hold a value in int's range, kept
    /// sign-extended (int, int.short, byte, bool...).
    pub param_small: Vec<bool>,
    /// Values whose upper 32 bits nothing reads (narrow fills it in).
    pub low32: Vec<bool>,
}

impl LFunc {
    pub fn new_v(&mut self) -> V {
        self.nv += 1;
        self.nv - 1
    }
    pub fn new_block(&mut self) -> B {
        self.blocks.push(Block { phis: vec![], insts: vec![], term: Term::Open, preds: vec![] });
        self.blocks.len() - 1
    }
    pub fn slot(&mut self, words: u32) -> u32 {
        self.slots.push(words.max(1));
        self.slots.len() as u32 - 1
    }
}

pub fn succs(t: &Term) -> Vec<B> {
    match t {
        Term::Jmp(b) => vec![*b],
        Term::Br { t, f, .. } => vec![*t, *f],
        Term::Table { targets, other, .. } => {
            let mut v = targets.clone();
            v.push(*other);
            v
        }
        _ => vec![],
    }
}

pub fn succs_mut(t: &mut Term) -> Vec<&mut B> {
    match t {
        Term::Jmp(b) => vec![b],
        Term::Br { t, f, .. } => vec![t, f],
        Term::Table { targets, other, .. } => {
            let mut v: Vec<&mut B> = targets.iter_mut().collect();
            v.push(other);
            v
        }
        _ => vec![],
    }
}

fn addr_uses(a: &Addr, out: &mut Vec<V>) {
    match a.base {
        Base::Val(v) => out.push(v),
        Base::Idx(v, i, _) => {
            out.push(v);
            out.push(i);
        }
        _ => {}
    }
}

fn opd_uses(o: &Opd, out: &mut Vec<V>) {
    if let Opd::V(v) = o {
        out.push(*v);
    }
}

pub fn uses(i: &Inst) -> Vec<V> {
    let mut out = vec![];
    match i {
        Inst::Param { .. } | Inst::Const { .. } => {}
        Inst::Copy { a, .. } | Inst::Un { a, .. } => out.push(*a),
        Inst::Bin { a, b, .. } | Inst::Cmp { a, b, .. } | Inst::Trap { a, b, .. } => {
            out.push(*a);
            opd_uses(b, &mut out);
        }
        Inst::Load { addr, .. } | Inst::LoadN { addr, .. } | Inst::Lea { addr, .. } => addr_uses(addr, &mut out),
        Inst::Store { addr, v } => {
            addr_uses(addr, &mut out);
            opd_uses(v, &mut out);
        }
        Inst::StoreN { addr, v, .. } => {
            addr_uses(addr, &mut out);
            out.push(*v);
        }
        Inst::Call { args, .. } => out.extend(args.iter().copied()),
        Inst::ParCopy(c) => out.extend(c.iter().map(|(_, s)| *s)),
        Inst::VPackF { lo, hi, .. } => out.extend([*lo, *hi]),
        Inst::FCmp { a, b, .. } | Inst::VAdd { a, b, .. } | Inst::VBinF { a, b, .. } => {
            out.push(*a);
            out.push(*b);
        }
        Inst::VLoad2 { addr, .. } | Inst::VLoadF { addr, .. } => addr_uses(addr, &mut out),
        Inst::VStoreF { addr, v } => {
            addr_uses(addr, &mut out);
            out.push(*v);
        }
        Inst::VZero { .. } => {}
        Inst::VSum { a, .. } | Inst::VSplatF { a, .. } | Inst::VLo { a, .. } | Inst::VHi { a, .. } => out.push(*a),
    }
    out
}

pub fn defs(i: &Inst) -> Vec<V> {
    match i {
        Inst::Param { d, .. }
        | Inst::Const { d, .. }
        | Inst::Copy { d, .. }
        | Inst::Bin { d, .. }
        | Inst::Un { d, .. }
        | Inst::Cmp { d, .. }
        | Inst::Load { d, .. }
        | Inst::LoadN { d, .. }
        | Inst::FCmp { d, .. }
        | Inst::VLoad2 { d, .. }
        | Inst::VAdd { d, .. }
        | Inst::VZero { d }
        | Inst::VSum { d, .. }
        | Inst::VLoadF { d, .. }
        | Inst::VBinF { d, .. }
        | Inst::VSplatF { d, .. }
        | Inst::VPackF { d, .. }
        | Inst::VLo { d, .. }
        | Inst::VHi { d, .. }
        | Inst::Lea { d, .. } => vec![*d],
        Inst::Call { rets, .. } => rets.clone(),
        Inst::ParCopy(c) => c.iter().map(|(d, _)| *d).collect(),
        Inst::Store { .. } | Inst::StoreN { .. } | Inst::Trap { .. } | Inst::VStoreF { .. } => vec![],
    }
}

pub fn term_uses(t: &Term) -> Vec<V> {
    let mut out = vec![];
    match t {
        Term::Br { a, b, .. } => {
            out.push(*a);
            opd_uses(b, &mut out);
        }
        Term::Ret(vs) => out.extend(vs.iter().copied()),
        Term::Table { v, .. } | Term::Exit(v) => out.push(*v),
        _ => {}
    }
    out
}

/// The memory address an instruction reads or writes, if it has one.
pub fn addr_mut(i: &mut Inst) -> Option<&mut Addr> {
    match i {
        Inst::Load { addr, .. } | Inst::LoadN { addr, .. } | Inst::Store { addr, .. } | Inst::StoreN { addr, .. } | Inst::Lea { addr, .. } | Inst::VLoad2 { addr, .. } | Inst::VLoadF { addr, .. } | Inst::VStoreF { addr, .. } => Some(addr),
        _ => None,
    }
}

/// Has no effect besides its result (so it can go if the result is unused).
pub fn is_pure(i: &Inst) -> bool {
    matches!(i, Inst::Const { .. } | Inst::Copy { .. } | Inst::Bin { .. } | Inst::Un { .. } | Inst::Cmp { .. } | Inst::FCmp { .. } | Inst::Load { .. } | Inst::LoadN { .. } | Inst::Lea { .. })
}

/// Rewrites every value an instruction reads.
pub fn map_uses(i: &mut Inst, f: &mut impl FnMut(V) -> V) {
    let fo = |o: &mut Opd, f: &mut dyn FnMut(V) -> V| {
        if let Opd::V(v) = o {
            *v = f(*v);
        }
    };
    let fa = |a: &mut Addr, f: &mut dyn FnMut(V) -> V| match &mut a.base {
        Base::Val(v) => *v = f(*v),
        Base::Idx(v, i, _) => {
            *v = f(*v);
            *i = f(*i);
        }
        _ => {}
    };
    match i {
        Inst::Param { .. } | Inst::Const { .. } => {}
        Inst::Copy { a, .. } | Inst::Un { a, .. } => *a = f(*a),
        Inst::Bin { a, b, .. } | Inst::Cmp { a, b, .. } | Inst::Trap { a, b, .. } => {
            *a = f(*a);
            fo(b, f);
        }
        Inst::Load { addr, .. } | Inst::LoadN { addr, .. } | Inst::Lea { addr, .. } => fa(addr, f),
        Inst::Store { addr, v } => {
            fa(addr, f);
            fo(v, f);
        }
        Inst::StoreN { addr, v, .. } => {
            fa(addr, f);
            *v = f(*v);
        }
        Inst::Call { args, .. } => {
            for a in args {
                *a = f(*a);
            }
        }
        Inst::FCmp { a, b, .. } | Inst::VAdd { a, b, .. } | Inst::VBinF { a, b, .. } => {
            *a = f(*a);
            *b = f(*b);
        }
        Inst::VPackF { lo, hi, .. } => {
            *lo = f(*lo);
            *hi = f(*hi);
        }
        Inst::VLoad2 { addr, .. } | Inst::VLoadF { addr, .. } => fa(addr, f),
        Inst::VStoreF { addr, v } => {
            fa(addr, f);
            *v = f(*v);
        }
        Inst::VZero { .. } => {}
        Inst::VSum { a, .. } | Inst::VSplatF { a, .. } | Inst::VLo { a, .. } | Inst::VHi { a, .. } => *a = f(*a),
        Inst::ParCopy(c) => {
            for (_, s) in c {
                *s = f(*s);
            }
        }
    }
}

pub fn map_term_uses(t: &mut Term, f: &mut impl FnMut(V) -> V) {
    match t {
        Term::Br { a, b, .. } => {
            *a = f(*a);
            if let Opd::V(v) = b {
                *v = f(*v);
            }
        }
        Term::Ret(vs) => {
            for v in vs {
                *v = f(*v);
            }
        }
        Term::Table { v, .. } | Term::Exit(v) => *v = f(*v),
        _ => {}
    }
}

/// Text form of a function, for CORFLI_DUMP=1.
pub fn dump(f: &LFunc, name: &str, loc: Option<&[crate::regalloc::Loc]>) -> String {
    use std::fmt::Write;
    let mut s = String::new();
    let v = |x: V| match loc {
        Some(l) => format!("v{}{}", x, match l[x as usize] {
            crate::regalloc::Loc::Reg(r) => format!("@{:?}", r),
            crate::regalloc::Loc::Spill(k) => format!("@s{}", k),
            _ => String::new(),
        }),
        None => format!("v{}", x),
    };
    let _ = writeln!(s, "fn {}:", name);
    for (bi, b) in f.blocks.iter().enumerate() {
        if matches!(b.term, Term::Unreachable) && b.insts.is_empty() && b.preds.is_empty() {
            continue;
        }
        let _ = writeln!(s, " b{} preds {:?}", bi, b.preds);
        for ph in &b.phis {
            let _ = writeln!(s, "   {} = phi {:?}", v(ph.d), ph.args.iter().map(|(p, a)| format!("b{}:{}", p, v(*a))).collect::<Vec<_>>());
        }
        for i in &b.insts {
            let ds: Vec<String> = defs(i).iter().map(|d| v(*d)).collect();
            let us: Vec<String> = uses(i).iter().map(|u| v(*u)).collect();
            let kind = match i {
                Inst::Param { idx, .. } => format!("param {}", idx),
                Inst::Const { v, .. } => format!("const {}", v),
                Inst::Copy { .. } => "copy".into(),
                Inst::Bin { op, b, .. } => format!("{:?} {:?}", op, b),
                Inst::Un { op, .. } => format!("{:?}", op),
                Inst::Cmp { cc, b, w32, .. } => format!("cmp{} {:?} {:?}", if *w32 { "32" } else { "" }, cc, b),
                Inst::FCmp { cc, .. } => format!("fcmp {:?}", cc),
                Inst::Load { addr, .. } => format!("load {:?}", addr),
                Inst::Store { addr, v } => format!("store {:?} {:?}", addr, v),
                Inst::LoadN { addr, w, signed, .. } => format!("load{}{} {:?}", if *signed { "s" } else { "u" }, w * 8, addr),
                Inst::StoreN { addr, w, .. } => format!("store{} {:?}", w * 8, addr),
                Inst::Lea { addr, .. } => format!("lea {:?}", addr),
                Inst::Call { f, .. } => format!("call {:?}", f),
                Inst::Trap { cc, b, msg, w32, .. } => format!("trap{} {:?} {:?} #{}", if *w32 { "32" } else { "" }, cc, b, msg),
                Inst::ParCopy(_) => "parcopy".into(),
                Inst::VLoad2 { addr, w, signed, .. } => format!("vload2 {}{} {:?}", if *signed { "s" } else { "u" }, w * 8, addr),
                Inst::VAdd { .. } => "vadd".into(),
                Inst::VZero { .. } => "vzero".into(),
                Inst::VSum { .. } => "vsum".into(),
                Inst::VLoadF { addr, .. } => format!("vloadf {:?}", addr),
                Inst::VStoreF { addr, .. } => format!("vstoref {:?}", addr),
                Inst::VBinF { op, .. } => format!("v{:?}", op),
                Inst::VSplatF { .. } => "vsplatf".into(),
                Inst::VPackF { .. } => "vpackf".into(),
                Inst::VLo { .. } => "vlo".into(),
                Inst::VHi { .. } => "vhi".into(),
            };
            let _ = writeln!(s, "   {} = {} ({})", ds.join(","), kind, us.join(","));
        }
        let _ = writeln!(s, "   -> {:?} uses {:?}", b.term, term_uses(&b.term).iter().map(|u| v(*u)).collect::<Vec<_>>());
    }
    s
}
