// Loops that add up a list's whole numbers go four items a round with SSE
// (gcc does the same): `for i in 0..xs.len { total += xs[i] }`. Adds of
// whole numbers give the same bits in any order, so two accumulators of
// two 64-bit lanes each come to the same total; the plain loop does the
// last few items. Runs after narrow, right before registers are given out.

use std::collections::{HashMap, HashSet};

use crate::lir::*;
use crate::x86::{Cc, Target};

/// A loop like this, all in one block h that jumps back to itself:
///   i = phi(pre: i0, h: i1)      acc = phi(pre: a0, h: a1)
///   x = load [list + i*w + ITEMS]
///   a1 = acc + x                 i1 = i + 1
///   if i1 < n: h else exit
struct SumLoop {
    pre: B,
    exit: B,
    i0: V,
    i1: V,
    a0: V,
    a1: V,
    n: Opd,
    list: V,
    w: u8,
    signed: bool,
}

pub fn sum_loops(f: &mut LFunc) -> bool {
    let mut any = false;
    for h in 0..f.blocks.len() {
        if let Some(l) = match_loop(f, h) {
            rewrite(f, h, &l);
            any = true;
        }
    }
    any
}

fn match_loop(f: &LFunc, h: B) -> Option<SumLoop> {
    let blk = &f.blocks[h];
    if blk.preds.len() != 2 || !blk.preds.contains(&h) || blk.phis.len() != 2 || blk.insts.len() != 3 {
        return None;
    }
    let pre = *blk.preds.iter().find(|&&p| p != h)?;
    let Term::Br { cc: Cc::L, a: i1, b: n, t, f: exit, .. } = blk.term else { return None };
    if t != h || exit == h {
        return None;
    }
    let arg = |ph: &Phi, from: B| ph.args.iter().find(|(p, _)| *p == from).map(|(_, v)| *v);
    // the instruction that makes v, in h
    let def = |v: V| blk.insts.iter().find(|i| defs(i).contains(&v));
    // the counter: i1 = i + 1
    let Some(Inst::Bin { op: Op2::Add, a: i, b: Opd::I(1), .. }) = def(i1) else { return None };
    let i = *i;
    let ci = blk.phis.iter().find(|ph| ph.d == i)?;
    if arg(ci, h)? != i1 {
        return None;
    }
    let i0 = arg(ci, pre)?;
    // the total: a1 = acc + x
    let ca = blk.phis.iter().find(|ph| ph.d != i)?;
    let acc = ca.d;
    let a1 = arg(ca, h)?;
    let a0 = arg(ca, pre)?;
    let Some(Inst::Bin { op: Op2::Add, a: s1, b: Opd::V(s2), .. }) = def(a1) else { return None };
    let x = if *s1 == acc && *s2 != acc {
        *s2
    } else if *s2 == acc && *s1 != acc {
        *s1
    } else {
        return None;
    };
    // the item: x = load [list + i*w + ITEMS]
    let (list, w, signed) = match def(x)? {
        Inst::LoadN { addr: Addr { base: Base::Idx(l, ii, s), disp }, w, signed, .. } if *ii == i && *s == *w && *disp == crate::lists::ITEMS => (*l, *w, *signed),
        Inst::Load { addr: Addr { base: Base::Idx(l, ii, 8), disp }, .. } if *ii == i && *disp == crate::lists::ITEMS => (*l, 8, true),
        _ => return None,
    };
    // the list and the end come from before the loop
    let inside = |v: V| blk.phis.iter().any(|ph| ph.d == v) || def(v).is_some();
    if inside(list) || matches!(n, Opd::V(v) if inside(v)) {
        return None;
    }
    // nothing else reads what the loop makes; the total leaves it only
    // through a phi of the exit block
    let mine = [i, acc, x, i1, a1];
    for (b, other) in f.blocks.iter().enumerate() {
        if b == h {
            continue;
        }
        for ins in &other.insts {
            if uses(ins).iter().any(|u| mine.contains(u)) {
                return None;
            }
        }
        if term_uses(&other.term).iter().any(|u| mine.contains(u)) {
            return None;
        }
        for ph in &other.phis {
            for &(p, v) in &ph.args {
                if mine.contains(&v) && !(b == exit && p == h && (v == a1 || v == i1)) {
                    return None;
                }
            }
        }
    }
    // in h: x only in a1, i only in the load and i1, acc only in a1
    let count = |v: V| blk.insts.iter().map(|ins| uses(ins).iter().filter(|&&u| u == v).count()).sum::<usize>() + term_uses(&blk.term).iter().filter(|&&u| u == v).count();
    if count(x) != 1 || count(acc) != 1 || count(i) != 2 {
        return None;
    }
    Some(SumLoop { pre, exit, i0, i1, a0, a1, n, list, w, signed })
}

fn rewrite(f: &mut LFunc, h: B, l: &SumLoop) {
    let v0 = f.new_block();
    let vl = f.new_block();
    let vx = f.new_block();
    // pre goes to v0 now, which decides: four at a time, or the plain loop
    for t in succs_mut(&mut f.blocks[l.pre].term) {
        if *t == h {
            *t = v0;
        }
    }
    f.blocks[v0].preds = vec![l.pre];
    for p in &mut f.blocks[h].preds {
        if *p == l.pre {
            *p = v0;
        }
    }
    for ph in &mut f.blocks[h].phis {
        for (p, _) in &mut ph.args {
            if *p == l.pre {
                *p = v0;
            }
        }
    }
    // v0: n as a value; go four at a time if 8 or more are left
    let mut ins = vec![];
    let n = match l.n {
        Opd::V(v) => v,
        Opd::I(c) => {
            let d = f.new_v();
            ins.push(Inst::Const { d, v: c });
            d
        }
    };
    let left = f.new_v();
    ins.push(Inst::Bin { d: left, op: Op2::Sub, a: n, b: Opd::V(l.i0) });
    let lim = f.new_v();
    ins.push(Inst::Bin { d: lim, op: Op2::Sub, a: n, b: Opd::I(3) });
    let zero = f.new_v();
    ins.push(Inst::VZero { d: zero });
    f.blocks[v0].insts = ins;
    f.blocks[v0].term = Term::Br { cc: Cc::L, a: left, b: Opd::I(8), t: h, f: vl, w32: false };
    // vl: items iv..iv+3 into two accumulators
    let (iv, iv1, va, va1, vb, vb1, x0, x1) = (f.new_v(), f.new_v(), f.new_v(), f.new_v(), f.new_v(), f.new_v(), f.new_v(), f.new_v());
    f.blocks[vl].preds = vec![v0, vl];
    f.blocks[vl].phis = vec![
        Phi { d: iv, args: vec![(v0, l.i0), (vl, iv1)] },
        Phi { d: va, args: vec![(v0, zero), (vl, va1)] },
        Phi { d: vb, args: vec![(v0, zero), (vl, vb1)] },
    ];
    let at = |k: i32| Addr { base: Base::Idx(l.list, iv, l.w), disp: crate::lists::ITEMS + k * l.w as i32 };
    f.blocks[vl].insts = vec![
        Inst::VLoad2 { d: x0, addr: at(0), w: l.w, signed: l.signed },
        Inst::VLoad2 { d: x1, addr: at(2), w: l.w, signed: l.signed },
        Inst::VAdd { d: va1, a: va, b: x0 },
        Inst::VAdd { d: vb1, a: vb, b: x1 },
        Inst::Bin { d: iv1, op: Op2::Add, a: iv, b: Opd::I(4) },
    ];
    f.blocks[vl].term = Term::Br { cc: Cc::L, a: iv1, b: Opd::V(lim), t: vl, f: vx, w32: false };
    // vx: the lanes added up; the plain loop does what's left
    let (both, sum, acc2) = (f.new_v(), f.new_v(), f.new_v());
    f.blocks[vx].preds = vec![vl];
    f.blocks[vx].insts = vec![
        Inst::VAdd { d: both, a: va1, b: vb1 },
        Inst::VSum { d: sum, a: both },
        Inst::Bin { d: acc2, op: Op2::Add, a: l.a0, b: Opd::V(sum) },
    ];
    f.blocks[vx].term = Term::Br { cc: Cc::L, a: iv1, b: l.n, t: h, f: l.exit, w32: false };
    f.blocks[h].preds.push(vx);
    for ph in &mut f.blocks[h].phis {
        if ph.args.iter().any(|(p, v)| *p == h && *v == l.i1) {
            ph.args.push((vx, iv1));
        } else {
            ph.args.push((vx, acc2));
        }
    }
    f.blocks[l.exit].preds.push(vx);
    for ph in &mut f.blocks[l.exit].phis {
        let from_h = ph.args.iter().find(|(p, _)| *p == h).map(|(_, v)| *v);
        let v = match from_h {
            Some(v) if v == l.i1 => iv1,
            Some(v) if v == l.a1 => acc2,
            Some(v) => v,
            None => continue,
        };
        ph.args.push((vx, v));
    }
}

// ---------- pairs of doubles ----------
//
// Two stores of doubles to neighbouring addresses whose values are worked
// out the same way (`p.x += p.vx * d; p.y += p.vy * d`) become one: both
// lanes loaded at once, one mulpd, one addpd, one movupd store (gcc does
// the same, and with struct fields x, y next to vx, vy it's twice the
// work per instruction). Runs right before registers are given out.

/// One step of the two lanes' work: lane 0's value, lane 1's value, and
/// how both come about.
#[derive(Clone)]
enum Pair {
    /// two doubles at addr and addr + 8
    Load(Addr),
    /// the same value in both lanes
    Splat(V),
    /// the same constant (its bits) in both lanes
    SplatK(i64),
    Op(Op2, usize, usize),
}

struct Plan {
    first: usize,
    second: usize,
    /// lane 0's store address; the steps, children before parents
    addr: Addr,
    nodes: Vec<(Pair, V, V)>,
    root: usize,
}

pub fn pair_doubles(f: &mut LFunc) -> bool {
    let mut any = false;
    for b in 0..f.blocks.len() {
        for _ in 0..8 {
            let Some(plan) = find_pair(f, b) else { break };
            apply_pair(f, b, plan);
            any = true;
        }
    }
    any
}

fn writes(i: &Inst) -> Option<(Addr, i32)> {
    match i {
        Inst::Store { addr, .. } => Some((*addr, 8)),
        Inst::StoreN { addr, w, .. } => Some((*addr, *w as i32)),
        Inst::VStoreF { addr, .. } => Some((*addr, 16)),
        _ => None,
    }
}

/// Whether two stretches of memory can share a byte (as forward_loads).
fn overlap(a: Addr, wa: i32, b: Addr, wb: i32) -> bool {
    match (a.base, b.base) {
        (x, y) if x == y => a.disp < b.disp + wb && b.disp < a.disp + wa,
        (Base::Slot(x), Base::Slot(y)) => x == y,
        (Base::Slot(_), Base::Rip(_)) | (Base::Rip(_), Base::Slot(_)) => false,
        _ => true,
    }
}

fn find_pair(f: &LFunc, b: B) -> Option<Plan> {
    let insts = &f.blocks[b].insts;
    let mut at: HashMap<V, usize> = HashMap::new();
    for (k, i) in insts.iter().enumerate() {
        for d in defs(i) {
            at.insert(d, k);
        }
    }
    for i1 in 0..insts.len() {
        let Inst::Store { addr: a1, v: Opd::V(v1) } = insts[i1] else { continue };
        for i2 in i1 + 1..insts.len() {
            let Inst::Store { addr: a2, v: Opd::V(v2) } = insts[i2] else { continue };
            if a1.base != a2.base || (a2.disp - a1.disp).abs() != 8 || !matches!(a1.base, Base::Val(_)) {
                continue;
            }
            let (lo, x0, x1) = if a1.disp < a2.disp { (a1, v1, v2) } else { (a2, v2, v1) };
            let mut nodes = vec![];
            let mut memo = HashMap::new();
            let Some(root) = pair_tree(insts, &at, x0, x1, &mut nodes, &mut memo, 0) else { continue };
            if !matches!(nodes[root].0, Pair::Op(..)) {
                continue;
            }
            let plan = Plan { first: i1, second: i2, addr: lo, nodes, root };
            if safe(f, b, &at, &plan) {
                return Some(plan);
            }
        }
    }
    None
}

fn pair_tree(insts: &[Inst], at: &HashMap<V, usize>, x0: V, x1: V, nodes: &mut Vec<(Pair, V, V)>, memo: &mut HashMap<(V, V), usize>, depth: u32) -> Option<usize> {
    if let Some(&n) = memo.get(&(x0, x1)) {
        return Some(n);
    }
    if depth > 4 || nodes.len() > 16 {
        return None;
    }
    let def = |v: V| -> Option<&Inst> { at.get(&v).map(|&k| &insts[k]) };
    let node = if x0 == x1 {
        Pair::Splat(x0)
    } else {
        match (def(x0)?, def(x1)?) {
            (Inst::Load { addr: a0, .. }, Inst::Load { addr: a1, .. }) if a0.base == a1.base && a1.disp == a0.disp + 8 => Pair::Load(*a0),
            (Inst::Bin { op: o0, a: p0, b: q0, .. }, Inst::Bin { op: o1, a: p1, b: q1, .. }) if o0 == o1 && matches!(o0, Op2::FAdd | Op2::FSub | Op2::FMul | Op2::FDiv) => {
                let side = |nodes: &mut Vec<(Pair, V, V)>, memo: &mut HashMap<(V, V), usize>, a: Opd, b: Opd| -> Option<usize> {
                    match (a, b) {
                        (Opd::V(a), Opd::V(b)) => pair_tree(insts, at, a, b, nodes, memo, depth + 1),
                        (Opd::I(a), Opd::I(b)) if a == b => {
                            nodes.push((Pair::SplatK(a), 0, 0));
                            Some(nodes.len() - 1)
                        }
                        _ => None,
                    }
                };
                let mark = nodes.len();
                let l = side(nodes, memo, Opd::V(*p0), Opd::V(*p1));
                let r = l.and_then(|_| side(nodes, memo, *q0, *q1));
                match (l, r) {
                    (Some(l), Some(r)) => Pair::Op(*o0, l, r),
                    _ if o0.commutes() => {
                        nodes.truncate(mark);
                        memo.retain(|_, n| *n < mark);
                        // lane 1 written the other way round
                        let (Opd::V(q0v), Opd::V(q1v)) = (*q0, *q1) else { return None };
                        let l = pair_tree(insts, at, *p0, q1v, nodes, memo, depth + 1)?;
                        let r = pair_tree(insts, at, q0v, *p1, nodes, memo, depth + 1)?;
                        Pair::Op(*o0, l, r)
                    }
                    _ => return None,
                }
            }
            _ => return None,
        }
    };
    nodes.push((node, x0, x1));
    memo.insert((x0, x1), nodes.len() - 1);
    Some(nodes.len() - 1)
}

/// The values the pair replaces (both lanes), with where each was made.
fn members(plan: &Plan) -> Vec<V> {
    let mut out = vec![];
    for (n, x0, x1) in &plan.nodes {
        if matches!(n, Pair::Load(_) | Pair::Op(..)) {
            out.push(*x0);
            out.push(*x1);
        }
    }
    out
}

/// Doing both lanes where the first store was keeps every load reading
/// what it read before, and every reader seeing what it saw.
fn safe(f: &LFunc, b: B, at: &HashMap<V, usize>, plan: &Plan) -> bool {
    let insts = &f.blocks[b].insts;
    let (first, second) = (plan.first, plan.second);
    let mine: HashSet<V> = members(plan).into_iter().collect();
    let gone = |k: usize| k == first || k == second || defs(&insts[k]).iter().any(|d| mine.contains(d));
    // what the pair reads from outside it is there at `first`
    for (n, _, _) in &plan.nodes {
        let outside: Vec<V> = match n {
            Pair::Splat(v) => vec![*v],
            Pair::Load(a) => addr_vals(a),
            _ => vec![],
        };
        if outside.iter().any(|v| at.get(v).is_some_and(|&k| k >= first)) {
            return false;
        }
    }
    // each load keeps reading the same memory
    for (n, x0, x1) in &plan.nodes {
        let Pair::Load(a) = n else { continue };
        for (x, lane) in [(*x0, *a), (*x1, a.plus(8))] {
            let j = at[&x];
            let (from, to) = if j < first { (j + 1, first) } else { (first, j) };
            for k in from..to {
                if k != first && gone(k) {
                    continue;
                }
                if matches!(insts[k], Inst::Call { .. }) || writes(&insts[k]).is_some_and(|(w, n)| overlap(w, n, lane, 8)) {
                    return false;
                }
            }
        }
    }
    // the second store moves up to `first`: nothing in between reads or
    // writes where it goes (other than the pair itself)
    let Inst::Store { addr: a2, .. } = insts[second] else { return false };
    for k in first + 1..second {
        if gone(k) {
            continue;
        }
        let i = &insts[k];
        let reads = match i {
            Inst::Load { addr, .. } => overlap(*addr, 8, a2, 8),
            Inst::LoadN { addr, w, .. } => overlap(*addr, *w as i32, a2, 8),
            Inst::VLoad2 { .. } | Inst::VLoadF { .. } | Inst::Call { .. } => true,
            _ => false,
        };
        if reads || writes(i).is_some_and(|(w, n)| overlap(w, n, a2, 8)) {
            return false;
        }
    }
    // a value of the pair read elsewhere in the block is read after `first`
    for (k, i) in insts.iter().enumerate() {
        if gone(k) {
            continue;
        }
        if uses(i).iter().any(|u| mine.contains(u)) && k < first {
            return false;
        }
    }
    true
}

fn addr_vals(a: &Addr) -> Vec<V> {
    match a.base {
        Base::Val(v) => vec![v],
        Base::Idx(x, y, _) => vec![x, y],
        _ => vec![],
    }
}

fn apply_pair(f: &mut LFunc, b: B, plan: Plan) {
    // who reads each value of the pair besides the pair
    let mine: HashSet<V> = members(&plan).into_iter().collect();
    let insts = std::mem::take(&mut f.blocks[b].insts);
    let mut read_elsewhere: HashSet<V> = HashSet::new();
    for (bi, blk) in f.blocks.iter().enumerate() {
        let list: &[Inst] = if bi == b { &insts } else { &blk.insts };
        for (k, i) in list.iter().enumerate() {
            if bi == b && (k == plan.first || k == plan.second || defs(i).iter().any(|d| mine.contains(d))) {
                continue;
            }
            for u in uses(i) {
                if mine.contains(&u) {
                    read_elsewhere.insert(u);
                }
            }
        }
        for u in term_uses(&blk.term) {
            if mine.contains(&u) {
                read_elsewhere.insert(u);
            }
        }
        for ph in &blk.phis {
            for &(_, v) in &ph.args {
                if mine.contains(&v) {
                    read_elsewhere.insert(v);
                }
            }
        }
    }
    // the pair, children first
    let mut seq = vec![];
    let mut vec_of: Vec<V> = vec![0; plan.nodes.len()];
    for (k, (n, x0, x1)) in plan.nodes.iter().enumerate() {
        let d = f.new_v();
        match n {
            Pair::Load(a) => seq.push(Inst::VLoadF { d, addr: *a }),
            Pair::Splat(v) => seq.push(Inst::VSplatF { d, a: *v }),
            Pair::SplatK(c) => {
                let kv = f.new_v();
                seq.push(Inst::Const { d: kv, v: *c });
                seq.push(Inst::VSplatF { d, a: kv });
            }
            Pair::Op(op, l, r) => seq.push(Inst::VBinF { d, op: *op, a: vec_of[*l], b: vec_of[*r] }),
        }
        vec_of[k] = d;
        if matches!(n, Pair::Load(_) | Pair::Op(..)) {
            if read_elsewhere.contains(x0) {
                seq.push(Inst::VLo { d: *x0, a: d });
            }
            if read_elsewhere.contains(x1) {
                seq.push(Inst::VHi { d: *x1, a: d });
            }
        }
    }
    seq.push(Inst::VStoreF { addr: plan.addr, v: vec_of[plan.root] });
    let mut out = Vec::with_capacity(insts.len());
    for (k, i) in insts.into_iter().enumerate() {
        if k == plan.first {
            out.append(&mut seq);
            continue;
        }
        if k == plan.second || defs(&i).iter().any(|d| mine.contains(d)) {
            continue;
        }
        out.push(i);
    }
    f.blocks[b].insts = out;
}

// ---------- two rounds at once ----------
//
// `s += 1.0 / (x * x)` in a counting loop: each round's divide waits for
// nothing from the round before, but the CPU only starts a double divide
// every few cycles (5 on Zen 4), and that sets the pace. divpd does two
// for the same price. So a loop like that first goes two rounds at a time:
// both rounds' values are worked out in the two lanes, then added to the
// total one after the other, low lane first: the very same adds in the
// same order, so the same bits. The plain loop does the last one or two.
// Only when a divide gets paired (adds and multiplies alone gain nothing).
// On Intel's Skylake to Rocket Lake cores a double add takes as long (4
// cycles) as a divide takes to start, so the adds set the pace there and
// pairing only costs: the program checks the CPU once (codegen.rs
// pair_gate) and sets the word at PAIR_OFF to 1, and the plain loop runs.

/// Stands for the program's `pair_off` word until codegen gives it a place.
pub const PAIR_OFF: u32 = 0x7FFF_FFF0;

/// How a value of the loop looks in the paired rounds.
#[derive(Clone, Copy, PartialEq)]
enum Lanes {
    /// the same in both rounds (made before the loop, or a constant)
    Same(V),
    /// one plain value per round
    Two(V, V),
    /// both rounds in one xmm register
    Vec(V),
}

/// A loop of the shape the pass knows: header h with exactly two phis,
/// the counter c (+1 a round) and the double total s.
struct Rounds {
    h: B,
    pre: B,
    c: V,
    c0: V,
    s: V,
    s0: V,
    /// s1 = s op y (FAdd or FSub), the total's update in h
    root: usize,
    y: V,
    /// the next round runs while (counter + ahead) cc n
    cc: Cc,
    n: Opd,
    ahead: i64,
    /// the round's own instructions in h (y's, in order)
    tree: Vec<usize>,
}

pub fn pair_rounds(f: &mut LFunc) -> bool {
    let mut any = false;
    for h in 0..f.blocks.len() {
        if let Some(r) = match_rounds(f, h) {
            any |= build_rounds(f, &r);
        }
    }
    any
}

fn match_rounds(f: &LFunc, h: B) -> Option<Rounds> {
    let blk = &f.blocks[h];
    if blk.preds.len() != 2 || blk.phis.len() != 2 {
        return None;
    }
    let arg = |ph: &Phi, from: B| ph.args.iter().find(|(p, _)| *p == from).map(|(_, v)| *v);
    let def = |v: V| blk.insts.iter().position(|i| defs(i).contains(&v));
    // the back edge: h itself (test at the bottom) or a latch that only
    // counts (test at the top)
    let (pre, latch) = if blk.preds.contains(&h) {
        (*blk.preds.iter().find(|&&p| p != h)?, h)
    } else {
        let l = *blk.preds.iter().find(|&&p| {
            let lb = &f.blocks[p];
            lb.preds == [h] && lb.phis.is_empty() && lb.insts.len() == 1 && matches!(lb.term, Term::Jmp(t) if t == h)
        })?;
        (*blk.preds.iter().find(|&&p| p != l)?, l)
    };
    // the counter: c1 = c + 1 comes back round
    let (mut c, mut c1) = (None, None);
    for ph in &blk.phis {
        let back = arg(ph, latch)?;
        let inc = if latch == h { def(back).map(|k| &blk.insts[k]) } else { f.blocks[latch].insts.first().filter(|i| defs(i) == [back]) };
        if let Some(Inst::Bin { op: Op2::Add, a, b: Opd::I(1), .. }) = inc {
            if *a == ph.d {
                c = Some(ph.d);
                c1 = Some(back);
            }
        }
    }
    let (c, c1) = (c?, c1?);
    let cph = blk.phis.iter().find(|ph| ph.d == c)?;
    let sph = blk.phis.iter().find(|ph| ph.d != c)?;
    let (s, c0, s0) = (sph.d, arg(cph, pre)?, arg(sph, pre)?);
    let s1 = arg(sph, latch)?;
    if !blk.insts.iter().any(|i| defs(i) == [s1]) || s1 == c1 {
        return None;
    }
    // the total: s1 = s + y or s - y
    let root = def(s1)?;
    let y = match &blk.insts[root] {
        Inst::Bin { op: Op2::FAdd, a, b: Opd::V(b), .. } if *a == s && *b != s => *b,
        Inst::Bin { op: Op2::FAdd, a, b: Opd::V(b), .. } if *b == s && *a != s => *a,
        Inst::Bin { op: Op2::FSub, a, b: Opd::V(b), .. } if *a == s && *b != s => *b,
        _ => return None,
    };
    // when the loop goes on, as a test on the counter
    let (cc, n, ahead) = match blk.term {
        Term::Br { cc, a, b, t, f: e, w32: true } if latch == h && a == c1 && t == h && e != h => (cc, b, 2),
        Term::Br { cc, a, b, t, f: e, w32: true } if latch != h && a == c && (t == latch) != (e == latch) => (if t == latch { cc } else { crate::opt::invert(cc) }, b, 1),
        _ => return None,
    };
    if !matches!(cc, Cc::L | Cc::Le) || matches!(n, Opd::V(v) if v == c || def(v).is_some()) {
        return None;
    }
    // every other instruction of h works out y, from the counter and
    // values made before the loop; nothing else reads them
    let mut tree = vec![];
    for (k, i) in blk.insts.iter().enumerate() {
        if k == root || (latch == h && defs(i) == [c1]) {
            continue;
        }
        let pure = matches!(i, Inst::Const { .. } | Inst::Copy { .. } | Inst::Bin { .. } | Inst::Un { .. } | Inst::Cmp { .. } | Inst::FCmp { .. } | Inst::Lea { .. });
        let traps = matches!(i, Inst::Bin { op: Op2::SDiv | Op2::SRem | Op2::UDiv | Op2::URem | Op2::SDiv32 | Op2::SRem32 | Op2::UDiv32 | Op2::URem32, .. });
        if !pure || traps || uses(i).iter().any(|u| *u == s || *u == s1 || *u == c1) {
            return None;
        }
        tree.push(k);
    }
    if tree.is_empty() || tree.len() > 24 {
        return None;
    }
    let mine: HashSet<V> = tree.iter().flat_map(|&k| defs(&blk.insts[k])).collect();
    for (b, other) in f.blocks.iter().enumerate() {
        let mut read: Vec<V> = other.insts.iter().enumerate().filter(|(k, _)| b != h || (*k != root && !tree.contains(k))).flat_map(|(_, i)| uses(i)).collect();
        read.extend(term_uses(&other.term));
        read.extend(other.phis.iter().flat_map(|ph| ph.args.iter().map(|(_, v)| *v)));
        if read.iter().any(|v| mine.contains(v)) {
            return None;
        }
    }
    Some(Rounds { h, pre, c, c0, s, s0, root, y, cc, n, ahead, tree })
}

fn build_rounds(f: &mut LFunc, r: &Rounds) -> bool {
    let insts = f.blocks[r.h].insts.clone();
    // which values differ between the two rounds, and which can be one
    // xmm register: 0 the same, 1 two plain values, 2 a vector
    let mut kind: HashMap<V, u8> = HashMap::from([(r.c, 1)]);
    let mut worth = false;
    for &k in &r.tree {
        let i = &insts[k];
        let m = uses(i).iter().map(|u| kind.get(u).copied().unwrap_or(0)).max().unwrap_or(0);
        let kd = match i {
            Inst::Bin { op: Op2::FAdd | Op2::FSub | Op2::FMul | Op2::FDiv, .. } if m > 0 => {
                worth |= matches!(i, Inst::Bin { op: Op2::FDiv, .. });
                2
            }
            _ if m > 0 => 1,
            _ => 0,
        };
        for d in defs(i) {
            kind.insert(d, kd);
        }
    }
    if !worth {
        return false;
    }
    let (chk, pl) = (f.new_block(), f.new_block());
    let mut first: Vec<Inst> = vec![];
    let mut body: Vec<Inst> = vec![];
    // the counter and the end as exact 64-bit values
    let c0x = f.new_v();
    first.push(Inst::Un { d: c0x, op: Op1::Sx32, a: r.c0 });
    let n64 = f.new_v();
    match r.n {
        Opd::V(v) => first.push(Inst::Un { d: n64, op: Op1::Sx32, a: v }),
        Opd::I(k) => first.push(Inst::Const { d: n64, v: k as i32 as i64 }),
    }
    let (lim0, off, gap, lim) = (f.new_v(), f.new_v(), f.new_v(), f.new_v());
    first.push(Inst::Bin { d: lim0, op: Op2::Sub, a: n64, b: Opd::I(r.ahead) });
    // on a CPU where pairing doesn't pay, the end moves out of reach
    first.push(Inst::Load { d: off, addr: Addr { base: Base::Rip(Target::Bss(PAIR_OFF)), disp: 0 } });
    first.push(Inst::Bin { d: gap, op: Op2::Shl, a: off, b: Opd::I(40) });
    first.push(Inst::Bin { d: lim, op: Op2::Sub, a: lim0, b: Opd::V(gap) });
    let (ip, ihi, ip2, sp, sp1, sp2) = (f.new_v(), f.new_v(), f.new_v(), f.new_v(), f.new_v(), f.new_v());
    body.push(Inst::Bin { d: ihi, op: Op2::Add, a: ip, b: Opd::I(1) });
    let mut lanes: HashMap<V, Lanes> = HashMap::from([(r.c, Lanes::Two(ip, ihi))]);
    // packs and splats made so far, by their lanes
    let mut splat: HashMap<(V, V), V> = HashMap::new();
    let mut split: HashMap<V, (V, V)> = HashMap::new();
    let lane = |lanes: &HashMap<V, Lanes>, v: V| lanes.get(&v).copied().unwrap_or(Lanes::Same(v));
    // as one vector (the same value's splat is made once, before the loop)
    let vec_of = |f: &mut LFunc, first: &mut Vec<Inst>, body: &mut Vec<Inst>, splat: &mut HashMap<(V, V), V>, l: Lanes| -> V {
        match l {
            Lanes::Vec(v) => v,
            Lanes::Two(a, b) => *splat.entry((a, b)).or_insert_with(|| {
                let d = f.new_v();
                body.push(Inst::VPackF { d, lo: a, hi: b });
                d
            }),
            Lanes::Same(v) => *splat.entry((v, v)).or_insert_with(|| {
                let d = f.new_v();
                first.push(Inst::VSplatF { d, a: v });
                d
            }),
        }
    };
    // as one plain value per round
    let two_of = |f: &mut LFunc, body: &mut Vec<Inst>, split: &mut HashMap<V, (V, V)>, l: Lanes| -> (V, V) {
        match l {
            Lanes::Two(a, b) => (a, b),
            Lanes::Same(v) => (v, v),
            Lanes::Vec(v) => *split.entry(v).or_insert_with(|| {
                let (lo, hi) = (f.new_v(), f.new_v());
                body.push(Inst::VLo { d: lo, a: v });
                body.push(Inst::VHi { d: hi, a: v });
                (lo, hi)
            }),
        }
    };
    for &k in &r.tree {
        let i = &insts[k];
        let old = defs(i);
        match kind.get(&old[0]).copied().unwrap_or(0) {
            0 => {
                // the same both rounds: once, before the loop
                let mut c = i.clone();
                map_uses(&mut c, &mut |u| match lane(&lanes, u) {
                    Lanes::Same(x) => x,
                    _ => unreachable!(),
                });
                for d in &old {
                    let n = f.new_v();
                    set_def(&mut c, *d, n);
                    lanes.insert(*d, Lanes::Same(n));
                }
                first.push(c);
            }
            1 => {
                let mut pair = [i.clone(), i.clone()];
                let mut news = vec![];
                for (side, c) in pair.iter_mut().enumerate() {
                    let mut want = vec![];
                    map_uses(c, &mut |u| {
                        want.push(u);
                        u
                    });
                    let mut got = HashMap::new();
                    for u in want {
                        let (a, b) = two_of(f, &mut body, &mut split, lane(&lanes, u));
                        got.insert(u, if side == 0 { a } else { b });
                    }
                    map_uses(c, &mut |u| got[&u]);
                    let mut nd = vec![];
                    for d in &old {
                        let n = f.new_v();
                        set_def(c, *d, n);
                        nd.push(n);
                    }
                    news.push(nd);
                }
                for (j, d) in old.iter().enumerate() {
                    lanes.insert(*d, Lanes::Two(news[0][j], news[1][j]));
                }
                body.extend(pair);
            }
            _ => {
                let Inst::Bin { op, a, b, .. } = i else { unreachable!() };
                let la = lane(&lanes, *a);
                let lb = match b {
                    Opd::V(v) => lane(&lanes, *v),
                    Opd::I(bits) => {
                        let kv = f.new_v();
                        first.push(Inst::Const { d: kv, v: *bits });
                        Lanes::Same(kv)
                    }
                };
                let va = vec_of(f, &mut first, &mut body, &mut splat, la);
                let vb = vec_of(f, &mut first, &mut body, &mut splat, lb);
                let d = f.new_v();
                body.push(Inst::VBinF { d, op: *op, a: va, b: vb });
                lanes.insert(old[0], Lanes::Vec(d));
            }
        }
    }
    // the two rounds' adds to the total, in order
    let (y0, y1) = two_of(f, &mut body, &mut split, lane(&lanes, r.y));
    let Inst::Bin { op, a, b: Opd::V(b), .. } = insts[r.root].clone() else { unreachable!() };
    for (d, acc, yv) in [(sp1, sp, y0), (sp2, sp1, y1)] {
        let pick = |x: V| if x == r.s { acc } else { yv };
        body.push(Inst::Bin { d, op, a: pick(a), b: Opd::V(pick(b)) });
    }
    body.push(Inst::Bin { d: ip2, op: Op2::Add, a: ip, b: Opd::I(2) });
    // chk: two rounds at a time if there are three or more to go
    for t in succs_mut(&mut f.blocks[r.pre].term) {
        if *t == r.h {
            *t = chk;
        }
    }
    f.blocks[chk].preds = vec![r.pre];
    f.blocks[chk].insts = first;
    f.blocks[chk].term = Term::Br { cc: r.cc, a: c0x, b: Opd::V(lim), t: pl, f: r.h, w32: false };
    f.blocks[pl].preds = vec![chk, pl];
    f.blocks[pl].phis = vec![Phi { d: ip, args: vec![(chk, c0x), (pl, ip2)] }, Phi { d: sp, args: vec![(chk, r.s0), (pl, sp2)] }];
    f.blocks[pl].insts = body;
    f.blocks[pl].term = Term::Br { cc: r.cc, a: ip2, b: Opd::V(lim), t: pl, f: r.h, w32: false };
    // h: from chk where it was from pre, and from the paired loop
    let hb = &mut f.blocks[r.h];
    for p in &mut hb.preds {
        if *p == r.pre {
            *p = chk;
        }
    }
    hb.preds.push(pl);
    for ph in &mut hb.phis {
        for (p, _) in &mut ph.args {
            if *p == r.pre {
                *p = chk;
            }
        }
        ph.args.push((pl, if ph.d == r.c { ip2 } else { sp2 }));
    }
    let _ = r.s0;
    true
}

/// Renames the value an instruction makes.
fn set_def(i: &mut Inst, from: V, to: V) {
    match i {
        Inst::Const { d, .. } | Inst::Copy { d, .. } | Inst::Bin { d, .. } | Inst::Un { d, .. } | Inst::Cmp { d, .. } | Inst::FCmp { d, .. } | Inst::Lea { d, .. } if *d == from => *d = to,
        _ => {}
    }
}
