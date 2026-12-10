// Register allocation: leave SSA (phis become parallel copies on edges),
// work out exactly where each value is alive (a list of ranges with holes),
// let copies share a register when their values never live at the same
// time, then give registers out in order, spilling the values that are used
// least (uses inside loops count much more) when they run out. Constants and
// fixed addresses get no register; they're rebuilt where they're used.
// Doubles (what double arithmetic makes, and copies of it) get xmm registers
// the same way; one alive across a call goes to the stack, since calls can
// change every xmm register.

use crate::lir::*;
use crate::opt::{dominators, rpo};
use crate::x86::R::{self, *};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Loc {
    None,
    Reg(R),
    /// xmm0..xmm13
    Xmm(u8),
    Spill(u32),
    Const(i64),
    Addr(Addr),
}

/// xmm registers values get (xmm14 and xmm15 are for instructions).
const XMMS: u8 = 14;

/// Changed by calls; used for values that don't live across one.
pub const CALLER: [R; 5] = [Rsi, Rdi, R8, R9, R10];
/// Kept by calls (and saved by the function that uses them). With no frame
/// pointer, rbp is one of them.
pub const CALLEE: [R; 6] = [Rbx, R12, R13, R14, R15, Rbp];
const ARGS: [R; 6] = [Rdi, Rsi, Rdx, Rcx, R8, R9];

pub struct Alloc {
    pub loc: Vec<Loc>,
    pub order: Vec<B>,
    pub saved: Vec<R>,
}

struct Bits(Vec<u64>);

impl Bits {
    fn new(n: usize) -> Bits {
        Bits(vec![0; n.div_ceil(64)])
    }
    fn set(&mut self, i: usize) {
        self.0[i / 64] |= 1 << (i % 64);
    }
    fn has(&self, i: usize) -> bool {
        self.0[i / 64] & (1 << (i % 64)) != 0
    }
    fn union_with(&mut self, o: &Bits) -> bool {
        let mut changed = false;
        for (a, b) in self.0.iter_mut().zip(&o.0) {
            let n = *a | *b;
            changed |= n != *a;
            *a = n;
        }
        changed
    }
    fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.0.iter().enumerate().flat_map(|(w, &bits)| (0..64).filter(move |i| bits & (1 << i) != 0).map(move |i| w * 64 + i))
    }
}

type Ranges = Vec<(usize, usize)>;

fn normalize(r: &mut Ranges) {
    r.sort();
    let mut out: Ranges = vec![];
    for &(s, e) in r.iter() {
        match out.last_mut() {
            Some(last) if s <= last.1 + 1 => last.1 = last.1.max(e),
            _ => out.push((s, e)),
        }
    }
    *r = out;
}

fn overlap(a: &Ranges, b: &Ranges) -> bool {
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        let (x, y) = (a[i], b[j]);
        if x.1 < y.0 {
            i += 1;
        } else if y.1 < x.0 {
            j += 1;
        } else {
            return true;
        }
    }
    false
}

fn merge(a: &Ranges, b: &Ranges) -> Ranges {
    let mut r: Ranges = a.iter().chain(b.iter()).copied().collect();
    normalize(&mut r);
    r
}

/// Does a call happen while the value is alive (and not just at its edge)?
fn crosses(r: &Ranges, calls: &[usize]) -> bool {
    r.iter().any(|&(s, e)| {
        let i = calls.partition_point(|&c| c <= s);
        i < calls.len() && calls[i] < e
    })
}

/// An edge from a block with several exits to a block with phis gets its
/// own block, so the copies for the phis have somewhere to go.
fn split_critical(f: &mut LFunc) {
    let n = f.blocks.len();
    for p in 0..n {
        let mut ss = succs(&f.blocks[p].term);
        ss.sort();
        ss.dedup();
        if ss.len() < 2 {
            continue;
        }
        for s in ss {
            if f.blocks[s].phis.is_empty() {
                continue;
            }
            let e = f.new_block();
            f.blocks[e].term = Term::Jmp(s);
            f.blocks[e].preds = vec![p];
            for t in succs_mut(&mut f.blocks[p].term) {
                if *t == s {
                    *t = e;
                }
            }
            for q in &mut f.blocks[s].preds {
                if *q == p {
                    *q = e;
                }
            }
            for ph in &mut f.blocks[s].phis {
                for (q, _) in &mut ph.args {
                    if *q == p {
                        *q = e;
                    }
                }
            }
        }
    }
}

fn remove_phis(f: &mut LFunc) {
    for s in 0..f.blocks.len() {
        if f.blocks[s].phis.is_empty() {
            continue;
        }
        let phis = std::mem::take(&mut f.blocks[s].phis);
        let preds = f.blocks[s].preds.clone();
        for p in preds {
            let copies: Vec<(V, V)> = phis.iter().filter_map(|ph| ph.args.iter().find(|(q, _)| *q == p).map(|(_, v)| (ph.d, *v))).collect();
            if !copies.is_empty() {
                f.blocks[p].insts.push(Inst::ParCopy(copies));
            }
        }
    }
}

/// How many loops each block is in.
fn loop_depth(f: &LFunc, order: &[B]) -> Vec<u32> {
    let idom = dominators(f, order);
    let dominates = |a: B, mut b: B| loop {
        if a == b {
            return true;
        }
        match idom[b] {
            Some(p) if p != b => b = p,
            _ => return false,
        }
    };
    let mut depth = vec![0u32; f.blocks.len()];
    for &s in order {
        for h in succs(&f.blocks[s].term) {
            if idom[h].is_some() && dominates(h, s) {
                let mut body = vec![false; f.blocks.len()];
                body[h] = true;
                let mut stack = vec![s];
                while let Some(x) = stack.pop() {
                    if !body[x] {
                        body[x] = true;
                        stack.extend(f.blocks[x].preds.iter().copied());
                    }
                }
                for (b, inside) in body.iter().enumerate() {
                    if *inside {
                        depth[b] += 1;
                    }
                }
            }
        }
    }
    depth
}

pub fn allocate(f: &mut LFunc) -> Alloc {
    split_critical(f);
    remove_phis(f);
    let order = rpo(f);
    let nv = f.nv as usize;
    let nb = f.blocks.len();
    let mut loc = vec![Loc::None; nv];

    // values that are cheaper to rebuild than to keep
    let mut remat = vec![false; nv];
    for &b in &order {
        for i in &f.blocks[b].insts {
            match i {
                Inst::Const { d, v } if *v >= i32::MIN as i64 && *v <= i32::MAX as i64 => {
                    loc[*d as usize] = Loc::Const(*v);
                    remat[*d as usize] = true;
                }
                Inst::Lea { d, addr } if matches!(addr.base, Base::Slot(_) | Base::Rip(_)) => {
                    loc[*d as usize] = Loc::Addr(*addr);
                    remat[*d as usize] = true;
                }
                _ => {}
            }
        }
    }

    // doubles: what double arithmetic makes, and values made only by
    // copies of doubles (a loop's `s` in `s += ...`); constants count as
    // possible doubles there but don't make one
    let mut fl = vec![false; nv];
    // two-lane vectors (vector.rs): 16 bytes, so always in a register
    let mut vector = vec![false; nv];
    let mut copy_srcs: Vec<Vec<V>> = vec![vec![]; nv];
    let mut other_def = vec![false; nv];
    let mut is_const = vec![false; nv];
    for &b in &order {
        for i in &f.blocks[b].insts {
            match i {
                Inst::Bin { d, op: Op2::FAdd | Op2::FSub | Op2::FMul | Op2::FDiv, .. } | Inst::Un { d, op: Op1::I2F, .. } => fl[*d as usize] = true,
                Inst::VLoad2 { d, .. } | Inst::VAdd { d, .. } | Inst::VZero { d } | Inst::VLoadF { d, .. } | Inst::VBinF { d, .. } | Inst::VSplatF { d, .. } | Inst::VPackF { d, .. } => {
                    fl[*d as usize] = true;
                    vector[*d as usize] = true;
                }
                Inst::VLo { d, .. } | Inst::VHi { d, .. } => fl[*d as usize] = true,
                Inst::ParCopy(c) => {
                    for &(d, s) in c {
                        copy_srcs[d as usize].push(s);
                    }
                }
                Inst::Copy { d, a } => copy_srcs[*d as usize].push(*a),
                Inst::Const { d, .. } => {
                    is_const[*d as usize] = true;
                    other_def[*d as usize] = true;
                }
                _ => {
                    for d in defs(i) {
                        other_def[d as usize] = true;
                    }
                }
            }
        }
    }
    // an 8-byte load that only double arithmetic uses is a double too
    // (a struct's double field): movsd straight into an xmm register
    let mut loads = vec![false; nv];
    for &b in &order {
        for i in &f.blocks[b].insts {
            if let Inst::Load { d, .. } = i {
                loads[*d as usize] = true;
            }
        }
    }
    // (storing it, or flipping its sign bit (`-x`), works from either)
    let mut only_float = loads.clone();
    let mut float_read = vec![false; nv];
    for &b in &order {
        for i in &f.blocks[b].insts {
            let fu: Vec<V> = match i {
                Inst::Bin { op: Op2::FAdd | Op2::FSub | Op2::FMul | Op2::FDiv, a, b, .. } => {
                    let mut u = vec![*a];
                    if let Opd::V(v) = b {
                        u.push(*v);
                    }
                    u
                }
                Inst::FCmp { a, b, .. } => vec![*a, *b],
                Inst::Un { op: Op1::F2I, a, .. } => vec![*a],
                _ => vec![],
            };
            for &u in &fu {
                float_read[u as usize] = true;
            }
            let either: Vec<V> = match i {
                Inst::Store { v: Opd::V(v), .. } => vec![*v],
                Inst::Bin { op: Op2::Xor, a, b: Opd::I(i64::MIN), .. } => vec![*a],
                _ => vec![],
            };
            for u in uses(i) {
                if !fu.contains(&u) && !either.contains(&u) {
                    only_float[u as usize] = false;
                }
            }
        }
        for u in term_uses(&f.blocks[b].term) {
            only_float[u as usize] = false;
        }
    }
    for v in 0..nv {
        if loads[v] && only_float[v] && float_read[v] {
            fl[v] = true;
        }
    }
    let mut maybe: Vec<bool> = (0..nv).map(|v| !fl[v] && !other_def[v] && !copy_srcs[v].is_empty()).collect();
    let mut changed = true;
    while changed {
        changed = false;
        for v in 0..nv {
            if maybe[v] && copy_srcs[v].iter().any(|&s| !(fl[s as usize] || maybe[s as usize] || is_const[s as usize])) {
                maybe[v] = false;
                changed = true;
            }
        }
    }
    changed = true;
    while changed {
        changed = false;
        for v in 0..nv {
            if maybe[v] && !fl[v] && copy_srcs[v].iter().any(|&s| fl[s as usize]) {
                fl[v] = true;
                changed = true;
            }
            if fl[v] && !vector[v] && copy_srcs[v].iter().any(|&s| vector[s as usize]) {
                vector[v] = true;
                changed = true;
            }
        }
    }
    // a constant only double arithmetic uses is read from memory there
    // (`divsd x, [1.0]`), not kept in a register
    let mut double_only = is_const.clone();
    for &b in &order {
        for i in &f.blocks[b].insts {
            let mut float_use = vec![];
            match i {
                Inst::Bin { op: Op2::FAdd | Op2::FSub | Op2::FMul | Op2::FDiv, a, b, .. } => {
                    float_use.push(*a);
                    if let Opd::V(v) = b {
                        float_use.push(*v);
                    }
                }
                Inst::FCmp { a, b, .. } => float_use.extend([*a, *b]),
                Inst::Un { op: Op1::F2I, a, .. } | Inst::VSplatF { a, .. } => float_use.push(*a),
                Inst::VPackF { lo, hi, .. } => float_use.extend([*lo, *hi]),
                Inst::ParCopy(c) => float_use.extend(c.iter().filter(|(d, _)| fl[*d as usize]).map(|(_, s)| *s)),
                Inst::Copy { d, a } if fl[*d as usize] => float_use.push(*a),
                _ => {}
            }
            for u in uses(i) {
                if !float_use.contains(&u) {
                    double_only[u as usize] = false;
                }
            }
        }
        for u in term_uses(&f.blocks[b].term) {
            double_only[u as usize] = false;
        }
    }
    for &b in &order {
        for i in &f.blocks[b].insts {
            if let Inst::Const { d, v } = i {
                if double_only[*d as usize] && !remat[*d as usize] {
                    loc[*d as usize] = Loc::Const(*v);
                    remat[*d as usize] = true;
                }
            }
        }
    }

    // positions: uses at even numbers, definitions right after
    let mut bstart = vec![0usize; nb];
    let mut bend = vec![0usize; nb];
    let mut calls: Vec<usize> = vec![];
    let mut p = 0;
    for &b in &order {
        // the block's own start comes before its first instruction, so a
        // value alive on entry is alive across a call that comes first
        bstart[b] = p;
        p += 2;
        for i in &f.blocks[b].insts {
            if let Inst::Call { .. } = i {
                calls.push(p);
            }
            p += 2;
        }
        bend[b] = p;
        p += 2;
    }

    // which values are alive on entry to each block
    let mut gen: Vec<Bits> = (0..nb).map(|_| Bits::new(nv)).collect();
    let mut kill: Vec<Bits> = (0..nb).map(|_| Bits::new(nv)).collect();
    for &b in &order {
        let (g, k) = (&mut gen[b], &mut kill[b]);
        for i in &f.blocks[b].insts {
            for u in uses(i) {
                if !remat[u as usize] && !k.has(u as usize) {
                    g.set(u as usize);
                }
            }
            for d in defs(i) {
                k.set(d as usize);
            }
        }
        for u in term_uses(&f.blocks[b].term) {
            if !remat[u as usize] && !k.has(u as usize) {
                g.set(u as usize);
            }
        }
    }
    let mut live_in: Vec<Bits> = (0..nb).map(|_| Bits::new(nv)).collect();
    let mut live_out: Vec<Bits> = (0..nb).map(|_| Bits::new(nv)).collect();
    let mut changed = true;
    while changed {
        changed = false;
        for &b in order.iter().rev() {
            let mut out = Bits::new(nv);
            for s in succs(&f.blocks[b].term) {
                out.union_with(&live_in[s]);
            }
            let mut inn = Bits::new(nv);
            inn.union_with(&out);
            for (w, kw) in inn.0.iter_mut().zip(&kill[b].0) {
                *w &= !kw;
            }
            inn.union_with(&gen[b]);
            changed |= live_in[b].union_with(&inn);
            live_out[b] = out;
        }
    }

    // exact live ranges, and how much each value is used
    let depth = loop_depth(f, &order);
    let mut ranges: Vec<Ranges> = vec![vec![]; nv];
    let mut weight = vec![0u64; nv];
    let mut used = vec![false; nv];
    for &b in &order {
        let w = 8u64.pow(depth[b].min(6));
        let mut open: std::collections::HashMap<usize, (usize, usize)> = std::collections::HashMap::new();
        for v in live_out[b].iter() {
            open.insert(v, (bstart[b], bend[b]));
            used[v] = true;
        }
        for u in term_uses(&f.blocks[b].term) {
            let u = u as usize;
            if remat[u] {
                continue;
            }
            used[u] = true;
            weight[u] += w;
            let e = open.entry(u).or_insert((bstart[b], bend[b]));
            e.1 = e.1.max(bend[b]);
        }
        let insts = &f.blocks[b].insts;
        for (k, i) in insts.iter().enumerate().rev() {
            let at = bstart[b] + 2 + 2 * k;
            for d in defs(i) {
                let d = d as usize;
                if remat[d] {
                    continue;
                }
                weight[d] += w;
                match open.remove(&d) {
                    Some((_, e)) => ranges[d].push((at + 1, e)),
                    None => ranges[d].push((at + 1, at + 1)),
                }
            }
            for u in uses(i) {
                let u = u as usize;
                if remat[u] {
                    continue;
                }
                used[u] = true;
                weight[u] += w;
                let e = open.entry(u).or_insert((bstart[b], at));
                e.1 = e.1.max(at);
            }
        }
        for (v, (_, e)) in open {
            ranges[v].push((bstart[b], e));
        }
    }
    for r in &mut ranges {
        normalize(r);
    }

    // registers a value would like: where an argument goes, or arrives
    let mut hint: Vec<Option<R>> = vec![None; nv];
    for &b in &order {
        for i in &f.blocks[b].insts {
            match i {
                Inst::Call { args, .. } => {
                    for (k, &a) in args.iter().take(6).enumerate() {
                        if CALLER.contains(&ARGS[k]) && hint[a as usize].is_none() {
                            hint[a as usize] = Some(ARGS[k]);
                        }
                    }
                }
                Inst::Param { d, idx } if (*idx as usize) < 6 => hint[*d as usize] = Some(ARGS[*idx as usize]),
                _ => {}
            }
        }
    }

    // a copy's two ends share a register when they're never alive together
    let mut group: Vec<usize> = (0..nv).collect();
    fn root(g: &mut [usize], mut v: usize) -> usize {
        while g[v] != v {
            g[v] = g[g[v]];
            v = g[v];
        }
        v
    }
    let mut copies: Vec<(usize, usize, u64)> = vec![];
    for &b in &order {
        let w = 8u64.pow(depth[b].min(6));
        for i in &f.blocks[b].insts {
            if let Inst::ParCopy(c) = i {
                for &(d, s) in c {
                    copies.push((d as usize, s as usize, w));
                }
            }
        }
    }
    // copies inside loops first: those matter most
    copies.sort_by_key(|c| std::cmp::Reverse(c.2));
    for (d, s, _) in copies {
        if remat[s] || remat[d] || !used[d] || !used[s] || fl[d] != fl[s] {
            continue;
        }
        let (rd, rs) = (root(&mut group, d), root(&mut group, s));
        if rd == rs || overlap(&ranges[rd], &ranges[rs]) {
            continue;
        }
        // a double alive across a call lives on the stack: the loop's own
        // total (`sy` in `sy += p.y`, printed after a call) keeps its xmm
        // register, and only the copy after the loop goes to the stack
        if fl[d] && crosses(&ranges[rd], &calls) != crosses(&ranges[rs], &calls) {
            continue;
        }
        group[rs] = rd;
        ranges[rd] = merge(&ranges[rd], &ranges[rs]);
        weight[rd] += weight[rs];
        if hint[rd].is_none() {
            hint[rd] = hint[rs];
        }
    }

    // give out registers, earliest start first
    let roots: Vec<usize> = (0..nv).map(|v| root(&mut group, v)).collect();
    let mut todo: Vec<usize> = (0..nv).filter(|&v| roots[v] == v && used[v] && !remat[v] && !ranges[v].is_empty()).collect();
    todo.sort_by_key(|&v| (ranges[v][0].0, v));
    let (mut xtodo, todo): (Vec<usize>, Vec<usize>) = todo.into_iter().partition(|&v| fl[v]);
    // vectors take their registers first: they can't be spilled
    xtodo.sort_by_key(|&v| !vector[v]);
    // a double op's result likes its first operand's register when that
    // one ends there: `s += a; s += b` then adds in place, with no move
    // between the two adds (that move held basel back on Intel)
    let mut pref: Vec<Option<usize>> = vec![None; nv];
    for &b in &order {
        for i in &f.blocks[b].insts {
            if let Inst::Bin { d, op: Op2::FAdd | Op2::FSub | Op2::FMul | Op2::FDiv, a, .. } = i {
                pref[*d as usize] = Some(*a as usize);
            }
        }
    }
    let mut xocc: Vec<Vec<usize>> = vec![vec![]; XMMS as usize];
    for v in xtodo {
        if crosses(&ranges[v], &calls) {
            assert!(!vector[v], "a vector lives across a call");
            loc[v] = Loc::Spill(f.slot(1));
            continue;
        }
        let fits = |x: u8| xocc[x as usize].iter().all(|&o| !overlap(&ranges[o], &ranges[v]));
        let want = pref[v].and_then(|a| match loc[roots[a]] {
            Loc::Xmm(x) => Some(x),
            _ => None,
        });
        let free = want.filter(|&x| fits(x)).or_else(|| (0..XMMS).find(|&x| fits(x)));
        let chosen = match free {
            Some(x) => Some(x),
            None => {
                let mut best: Option<(u64, u8)> = None;
                for x in 0..XMMS {
                    let cost: u64 = xocc[x as usize].iter().filter(|&&o| overlap(&ranges[o], &ranges[v])).map(|&o| if vector[o] { u64::MAX / 4 } else { weight[o] }).sum();
                    if best.map(|(c, _)| cost < c).unwrap_or(true) {
                        best = Some((cost, x));
                    }
                }
                match best {
                    Some((cost, x)) if cost < weight[v] => {
                        let (out, keep): (Vec<usize>, Vec<usize>) = xocc[x as usize].iter().partition(|&&o| overlap(&ranges[o], &ranges[v]));
                        xocc[x as usize] = keep;
                        for o in out {
                            loc[o] = Loc::Spill(f.slot(1));
                        }
                        Some(x)
                    }
                    _ => None,
                }
            }
        };
        match chosen {
            Some(x) => {
                xocc[x as usize].push(v);
                loc[v] = Loc::Xmm(x);
            }
            None => {
                assert!(!vector[v], "no xmm register left for a vector");
                loc[v] = Loc::Spill(f.slot(1));
            }
        }
    }
    // a value copied at the same moment as others (a loop's x, y = y, t)
    // would rather not sit where one of the others goes: that makes a
    // cycle, three moves instead of two
    let mut beside: Vec<Vec<usize>> = vec![vec![]; nv];
    for &b in &order {
        for i in &f.blocks[b].insts {
            if let Inst::ParCopy(c) = i {
                for &(_, s) in c {
                    for &(d2, s2) in c {
                        if s2 != s {
                            beside[roots[s as usize]].push(roots[d2 as usize]);
                        }
                    }
                }
            }
        }
    }
    let all: Vec<R> = CALLER.iter().chain(CALLEE.iter()).copied().collect();
    let mut occupants: Vec<Vec<usize>> = vec![vec![]; 16];
    let mut saved: Vec<R> = vec![];
    for v in todo {
        let cands: Vec<R> = if crosses(&ranges[v], &calls) { CALLEE.to_vec() } else { all.clone() };
        let is_free = |r: R, occupants: &Vec<Vec<usize>>, ranges: &Vec<Ranges>| occupants[r as usize].iter().all(|&o| !overlap(&ranges[o], &ranges[v]));
        let taken: Vec<R> = beside[v].iter().filter_map(|&d| if let Loc::Reg(r) = loc[d] { Some(r) } else { None }).collect();
        let pick = hint[v]
            .filter(|r| cands.contains(r) && is_free(*r, &occupants, &ranges))
            .or_else(|| cands.iter().copied().find(|&r| !taken.contains(&r) && is_free(r, &occupants, &ranges)))
            .or_else(|| cands.iter().copied().find(|&r| is_free(r, &occupants, &ranges)));
        let chosen = match pick {
            Some(r) => Some(r),
            None => {
                // evict from the register whose overlapping values cost least
                let mut best: Option<(u64, R)> = None;
                for &r in &cands {
                    let cost: u64 = occupants[r as usize].iter().filter(|&&o| overlap(&ranges[o], &ranges[v])).map(|&o| weight[o]).sum();
                    if best.map(|(c, _)| cost < c).unwrap_or(true) {
                        best = Some((cost, r));
                    }
                }
                match best {
                    Some((cost, r)) if cost < weight[v] => {
                        let (out, keep): (Vec<usize>, Vec<usize>) = occupants[r as usize].iter().partition(|&&o| overlap(&ranges[o], &ranges[v]));
                        occupants[r as usize] = keep;
                        for o in out {
                            let s = f.slot(1);
                            loc[o] = Loc::Spill(s);
                        }
                        Some(r)
                    }
                    _ => None,
                }
            }
        };
        match chosen {
            Some(r) => {
                occupants[r as usize].push(v);
                loc[v] = Loc::Reg(r);
                if CALLEE.contains(&r) && !saved.contains(&r) {
                    saved.push(r);
                }
            }
            None => {
                let s = f.slot(1);
                loc[v] = Loc::Spill(s);
            }
        }
    }
    for v in 0..nv {
        let r = roots[v];
        if r != v && !remat[v] {
            loc[v] = loc[r];
        }
    }
    // a callee-saved register only counts if a value still sits in it
    saved.retain(|r| occupants[*r as usize].iter().any(|&o| loc[o] == Loc::Reg(*r)));
    saved.sort_by_key(|r| CALLEE.iter().position(|x| x == r));
    Alloc { loc, order, saved }
}
