// Optimizer passes over SSA LIR.
//
// simplify: copy propagation, constant folding/propagation (also through
//   phis), algebraic rules, strength reduction (multiply/divide/modulo by
//   constants become shifts or a multiply by a "magic" number), local CSE
// fold_branches: branches on constants, and on comparisons stored in bools
// merge_blocks: straight-line blocks become one, empty jump blocks vanish
// dce: unused pure values
// licm: loop-invariant values move to a preheader
// inline: small functions that call no other Corfli function are copied in
// narrow: extensions whose upper bits nothing reads go (runs last)

use std::collections::{HashMap, HashSet};

use crate::lir::*;
use crate::x86::Cc;

pub fn optimize(f: &mut LFunc) {
    remove_unreachable(f);
    for _ in 0..12 {
        let mut changed = simplify(f);
        if fold_branches(f) | thread_const_phis(f) | fold_sign_tests(f) | thread_known(f) {
            remove_unreachable(f);
            changed = true;
        }
        changed |= merge_blocks(f);
        changed |= forward_loads(f);
        changed |= dce(f);
        changed |= prune_zero_traps(f);
        if !changed {
            break;
        }
    }
    if licm(f) {
        for _ in 0..4 {
            if !(simplify(f) | dce(f)) {
                break;
            }
        }
    }
}

/// An `int` lives sign-extended in a 64-bit register, so lowering puts a
/// movsxd after every + - *. The low 32 bits of those don't depend on the
/// upper bits, so an extension whose result only ever feeds such operations
/// (until another extension) can go. Runs once, right before register
/// allocation: later rewrites could start reading those upper bits.
pub fn narrow(f: &mut LFunc) -> bool {
    let checked = unwrappable(f);
    let w32 = compares_32(f, &rpo(f));
    split_divides(f);
    exit_extensions(f);
    // (after those: exit_extensions may add blocks on the edges out)
    let order = rpo(f);
    let n = f.nv as usize;
    // how many low bits of each value something reads (0, 8, 16, 32 or 64)
    let mut need = vec![0u8; n];
    fn want(need: &mut [u8], changed: &mut bool, v: V, bits: u8) {
        if need[v as usize] < bits {
            need[v as usize] = bits;
            *changed = true;
        }
    }
    loop {
        let mut ch = false;
        for &b in order.iter().rev() {
            let blk = &f.blocks[b];
            let bits = if matches!(blk.term, Term::Br { w32: true, .. }) { 32 } else { 64 };
            for v in term_uses(&blk.term) {
                want(&mut need, &mut ch, v, bits);
            }
            for i in blk.insts.iter().rev() {
                // the low bits of these results only depend on the same
                // low bits of their operands
                match i {
                    // compares of the low halves, and 32-bit divides
                    Inst::Cmp { w32: true, .. } | Inst::Trap { w32: true, .. } | Inst::Bin { op: Op2::SDiv32 | Op2::SRem32 | Op2::UDiv32 | Op2::URem32, .. } => {
                        for v in uses(i) {
                            want(&mut need, &mut ch, v, 32);
                        }
                    }
                    Inst::Copy { d, a } | Inst::Un { d, op: Op1::Neg | Op1::Not, a } => {
                        let k = need[*d as usize];
                        want(&mut need, &mut ch, *a, k);
                    }
                    Inst::Bin { d, op: Op2::Add | Op2::Sub | Op2::Mul | Op2::And | Op2::Or | Op2::Xor, a, b } => {
                        let k = need[*d as usize];
                        want(&mut need, &mut ch, *a, k);
                        if let Opd::V(b) = b {
                            want(&mut need, &mut ch, *b, k);
                        }
                    }
                    Inst::Bin { d, op: Op2::Shl, a, b } => {
                        let k = need[*d as usize];
                        want(&mut need, &mut ch, *a, k);
                        if let Opd::V(b) = b {
                            want(&mut need, &mut ch, *b, 64);
                        }
                    }
                    Inst::Un { d, op, a } if *op != Op1::I2F && *op != Op1::F2I => {
                        let w = match op {
                            Op1::Sx32 | Op1::Zx32 => 32,
                            Op1::Sx16 | Op1::Zx16 => 16,
                            _ => 8,
                        };
                        let k = need[*d as usize].min(w);
                        want(&mut need, &mut ch, *a, k);
                    }
                    Inst::StoreN { addr, v, w } => {
                        match addr.base {
                            Base::Val(b) => want(&mut need, &mut ch, b, 64),
                            Base::Idx(b, i, _) => {
                                want(&mut need, &mut ch, b, 64);
                                want(&mut need, &mut ch, i, 64);
                            }
                            _ => {}
                        }
                        want(&mut need, &mut ch, *v, w * 8);
                    }
                    _ => {
                        for v in uses(i) {
                            want(&mut need, &mut ch, v, 64);
                        }
                    }
                }
            }
            for ph in &blk.phis {
                let k = need[ph.d as usize];
                for &(_, a) in &ph.args {
                    want(&mut need, &mut ch, a, k);
                }
            }
        }
        if !ch {
            break;
        }
    }
    f.low32 = need.iter().map(|&k| k <= 32).collect();
    let sunk = sink_extensions(f, &need, &order);
    let mut alias: Vec<V> = (0..n as V).collect();
    let mut any = !sunk.is_empty();
    for b in &mut f.blocks {
        b.insts.retain(|i| match i {
            Inst::Un { d, op, a } => {
                let w = match op {
                    Op1::Sx32 | Op1::Zx32 => 32,
                    Op1::Sx16 | Op1::Zx16 => 16,
                    Op1::Zx8 => 8,
                    _ => return true,
                };
                let wide = need.get(*d as usize).map(|&k| k > w).unwrap_or(true);
                if wide && !sunk.contains(d) {
                    return true;
                }
                alias[*d as usize] = *a;
                any = true;
                false
            }
            _ => true,
        });
    }
    if any {
        apply_alias(f, &mut alias);
    }
    any || checked || w32
}

/// An int made in a loop and read after it gets a fresh extension right
/// where it's read outside (on the edge out, for a phi). The value already
/// is one, so nothing changes, but then the loop itself may only need its
/// low half, and its own extensions (each round) can go; the ones outside
/// that turn out unneeded go too.
fn exit_extensions(f: &mut LFunc) {
    let order = rpo(f);
    let ints = int_values(f, &order);
    let idom = dominators(f, &order);
    let loops = natural_loops(f, &order, &idom);
    if loops.is_empty() {
        return;
    }
    let mut home: Vec<Option<B>> = vec![None; f.nv as usize];
    for &b in &order {
        for ph in &f.blocks[b].phis {
            home[ph.d as usize] = Some(b);
        }
        for i in &f.blocks[b].insts {
            for d in defs(i) {
                home[d as usize] = Some(b);
            }
        }
    }
    // read at a block outside a loop the value was made in
    let leaves = |v: V, at: B| ints[v as usize] && home[v as usize].is_some_and(|h| loops.iter().any(|(_, l)| l.contains(&h) && !l.contains(&at)));
    let mut edge_block: HashMap<(B, B), B> = HashMap::new();
    for &b in &order {
        // instructions and the branch
        let insts = std::mem::take(&mut f.blocks[b].insts);
        let mut out = Vec::with_capacity(insts.len());
        for mut i in insts {
            if !matches!(i, Inst::Un { op: Op1::Sx32, .. }) {
                let wide: Vec<V> = uses(&i).into_iter().filter(|&u| leaves(u, b)).collect();
                for u in dedup(wide) {
                    let x = f.new_v();
                    out.push(Inst::Un { d: x, op: Op1::Sx32, a: u });
                    map_uses(&mut i, &mut |v| if v == u { x } else { v });
                }
            }
            out.push(i);
        }
        let wide: Vec<V> = term_uses(&f.blocks[b].term).into_iter().filter(|&u| leaves(u, b)).collect();
        for u in dedup(wide) {
            let x = f.new_v();
            out.push(Inst::Un { d: x, op: Op1::Sx32, a: u });
            map_term_uses(&mut f.blocks[b].term, &mut |v| if v == u { x } else { v });
        }
        f.blocks[b].insts = out;
        // phis: the extension at the end of the way in, on a block of its
        // own when that way in is still inside the loop
        for k in 0..f.blocks[b].phis.len() {
            for j in 0..f.blocks[b].phis[k].args.len() {
                let (q, u) = f.blocks[b].phis[k].args[j];
                if !leaves(u, b) {
                    continue;
                }
                let inside = loops.iter().any(|(_, l)| l.contains(&q) && !l.contains(&b));
                let at = if !inside && succs(&f.blocks[q].term).len() <= 1 {
                    q
                } else if let Some(&e) = edge_block.get(&(q, b)) {
                    e
                } else {
                    let e = f.new_block();
                    f.blocks[e].term = Term::Jmp(b);
                    f.blocks[e].preds = vec![q];
                    for t in succs_mut(&mut f.blocks[q].term) {
                        if *t == b {
                            *t = e;
                        }
                    }
                    for x in &mut f.blocks[b].preds {
                        if *x == q {
                            *x = e;
                        }
                    }
                    for ph in &mut f.blocks[b].phis {
                        for (x, _) in &mut ph.args {
                            if *x == q {
                                *x = e;
                            }
                        }
                    }
                    edge_block.insert((q, b), e);
                    e
                };
                let x = f.new_v();
                f.blocks[at].insts.push(Inst::Un { d: x, op: Op1::Sx32, a: u });
                f.blocks[b].phis[k].args[j].1 = x;
                if at != q {
                    f.blocks[b].phis[k].args[j].0 = at;
                }
            }
        }
    }
}

fn dedup(mut v: Vec<V>) -> Vec<V> {
    v.sort_unstable();
    v.dedup();
    v
}

/// A 32-bit divide's result as the raw 32 bits, then an explicit sign
/// extension: narrow can then drop that, or move it out of a loop that
/// only needs the low half (gcd's `x % y` feeding the next divide).
fn split_divides(f: &mut LFunc) {
    for b in 0..f.blocks.len() {
        if !f.blocks[b].insts.iter().any(|i| matches!(i, Inst::Bin { op: Op2::SDiv32 | Op2::SRem32, .. })) {
            continue;
        }
        let insts = std::mem::take(&mut f.blocks[b].insts);
        let mut out = Vec::with_capacity(insts.len() + 2);
        for i in insts {
            match i {
                Inst::Bin { d, op: op @ (Op2::SDiv32 | Op2::SRem32), a, b } => {
                    let raw = f.new_v();
                    out.push(Inst::Bin { d: raw, op, a, b });
                    out.push(Inst::Un { d, op: Op1::Sx32, a: raw });
                }
                i => out.push(i),
            }
        }
        f.blocks[b].insts = out;
    }
}

/// Marks compares of two ints (sign-extended, so their low 32 bits say it
/// all) as 32-bit ones: then nothing needs their upper bits, and narrow can
/// drop the extensions that only kept those right (`d * d <= n` in a loop).
/// Index traps stay 64-bit: their message prints the whole values.
fn compares_32(f: &mut LFunc, order: &[B]) -> bool {
    let ints = int_values(f, order);
    let bounds = nonneg_bounds(f);
    let int = |v: V| ints[v as usize] || bounds.get(&v).is_some_and(|&h| h <= i32::MAX as i64);
    let fits = |o: &Opd| match o {
        Opd::I(c) => (i32::MIN as i64..=i32::MAX as i64).contains(c),
        Opd::V(v) => int(*v),
    };
    let index: Vec<bool> = f.stubs.iter().map(|s| matches!(s, Stub::Index(_))).collect();
    let mut any = false;
    for blk in &mut f.blocks {
        for i in &mut blk.insts {
            match i {
                Inst::Cmp { a, b, w32, .. } if !*w32 && int(*a) && fits(b) => *w32 = true,
                Inst::Trap { a, b, msg, w32, .. } if !*w32 && !index[*msg as usize] && int(*a) && fits(b) => *w32 = true,
                _ => continue,
            }
            any = true;
        }
        if let Term::Br { a, b, w32, .. } = &mut blk.term {
            if !*w32 && int(*a) && fits(b) {
                *w32 = true;
                any = true;
            }
        }
    }
    any
}

/// Removes `sx32(x + c)` when x is an int and the branches leading here
/// already show x + c can't leave int's range, like `n - 1` after
/// `if n < 2 { return }`. Then nothing wrapped, so the value is already
/// sign-extended.
/// Which values certainly hold an int-range number, sign-extended: assume
/// yes for merges and copies, then take it back where it fails.
fn int_values(f: &LFunc, order: &[B]) -> Vec<bool> {
    const MIN: i64 = i32::MIN as i64;
    const MAX: i64 = i32::MAX as i64;
    let n = f.nv as usize;
    let mut ok = vec![false; n];
    // and what's known to lie in 0..=int's top (a counter in a loop)
    let mut sure = vec![false; n];
    for (v, h) in nonneg_bounds(f) {
        if h <= MAX {
            sure[v as usize] = true;
        }
    }
    let mut merges: Vec<(V, Vec<V>)> = vec![];
    for &b in order {
        for ph in &f.blocks[b].phis {
            ok[ph.d as usize] = true;
            merges.push((ph.d, ph.args.iter().map(|&(_, a)| a).collect()));
        }
        for i in &f.blocks[b].insts {
            let yes = match i {
                Inst::Un { op: Op1::Sx32 | Op1::Sx16 | Op1::Zx16 | Op1::Zx8, .. } | Inst::Cmp { .. } => true,
                Inst::Bin { op: Op2::SDiv32 | Op2::SRem32, .. } => true,
                Inst::Param { idx, .. } => f.param_small.get(*idx as usize).copied().unwrap_or(false),
                Inst::Const { v, .. } => (MIN..=MAX).contains(v),
                Inst::LoadN { w, signed, .. } => *w < 4 || *signed,
                Inst::Copy { d, a } => {
                    merges.push((*d, vec![*a]));
                    true
                }
                _ => false,
            };
            for d in defs(i) {
                ok[d as usize] = yes || sure[d as usize];
            }
        }
    }
    loop {
        let mut changed = false;
        for (d, args) in &merges {
            if ok[*d as usize] && !sure[*d as usize] && !args.iter().all(|a| ok[*a as usize]) {
                ok[*d as usize] = false;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    ok
}

fn unwrappable(f: &mut LFunc) -> bool {
    const MIN: i64 = i32::MIN as i64;
    const MAX: i64 = i32::MAX as i64;
    let order = rpo(f);
    let n = f.nv as usize;
    let ok = int_values(f, &order);
    let mut def: Vec<Option<Inst>> = vec![None; n];
    for &b in &order {
        for i in &f.blocks[b].insts {
            for d in defs(i) {
                def[d as usize] = Some(i.clone());
            }
        }
    }
    let idom = dominators(f, &order);
    // the range x has in block b, from the branches that lead there
    let bounds = |b: B, x: V| -> (i64, i64) {
        let (mut lo, mut hi) = (MIN, MAX);
        let mut cur = b;
        // (the entry block is its own idom)
        while let Some(p) = idom[cur].filter(|&p| p != cur) {
            if f.blocks[cur].preds.len() == 1 && f.blocks[cur].preds[0] == p {
                if let Term::Br { cc, a, b: rhs, t, f: e, .. } = &f.blocks[p].term {
                    if t != e {
                        let cc = if cur == *t { *cc } else { invert(*cc) };
                        // x cc k, with k a number or another int
                        let k = match rhs {
                            Opd::I(k) => Some((*k, *k)),
                            Opd::V(v) if ok[*v as usize] => Some((MIN, MAX)),
                            _ => None,
                        };
                        if let (true, Some((klo, khi))) = (*a == x, k) {
                            match cc {
                                Cc::L => hi = hi.min(khi.saturating_sub(1)),
                                Cc::Le => hi = hi.min(khi),
                                Cc::G => lo = lo.max(klo.saturating_add(1)),
                                Cc::Ge => lo = lo.max(klo),
                                _ => {}
                            }
                        }
                    }
                }
            }
            cur = p;
        }
        (lo, hi)
    };
    let mut alias: Vec<V> = (0..n as V).collect();
    let mut any = false;
    for &b in &order {
        for i in &f.blocks[b].insts {
            let Inst::Un { d, op: Op1::Sx32, a } = i else { continue };
            let Some(Inst::Bin { op, a: x, b: Opd::I(c), .. }) = &def[*a as usize] else { continue };
            let c = match op {
                Op2::Add => *c,
                Op2::Sub => c.wrapping_neg(),
                _ => continue,
            };
            if !ok[*x as usize] || c == i64::MIN {
                continue;
            }
            let (lo, hi) = bounds(b, *x);
            if lo.saturating_add(c) >= MIN && hi.saturating_add(c) <= MAX {
                alias[*d as usize] = *a;
                any = true;
            }
        }
    }
    if any {
        for b in &mut f.blocks {
            b.insts.retain(|i| !matches!(i, Inst::Un { d, .. } if alias[*d as usize] != *d));
        }
        apply_alias(f, &mut alias);
    }
    any
}

/// A 32-bit extension inside a loop whose full 64 bits are only read
/// outside that loop (like a sum printed after it): the loop carries the
/// raw value, and a copy of the extension goes right before each reader
/// outside. Gives back the extensions that are no longer needed.
fn sink_extensions(f: &mut LFunc, need: &[u8], order: &[B]) -> HashSet<V> {
    let mut sunk = HashSet::new();
    let idom = dominators(f, order);
    let loops = natural_loops(f, order, &idom);
    if loops.is_empty() {
        return sunk;
    }
    let n = f.nv as usize;
    // where each value is read: (block, instruction index or None = the terminator)
    let mut users: Vec<Vec<(B, Option<usize>)>> = vec![vec![]; n];
    // (phi, its block, the edge's other end)
    let mut phi_users: Vec<Vec<(V, B, B)>> = vec![vec![]; n];
    for &b in order {
        let blk = &f.blocks[b];
        for ph in &blk.phis {
            for &(q, a) in &ph.args {
                phi_users[a as usize].push((ph.d, b, q));
            }
        }
        for (k, i) in blk.insts.iter().enumerate() {
            for u in uses(i) {
                if !users[u as usize].contains(&(b, Some(k))) {
                    users[u as usize].push((b, Some(k)));
                }
            }
        }
        for u in term_uses(&blk.term) {
            if !users[u as usize].contains(&(b, None)) {
                users[u as usize].push((b, None));
            }
        }
    }
    // (block, place) -> extensions to make there: (old value, op, operand)
    let mut moves: HashMap<(B, Option<usize>), Vec<(V, Op1, V)>> = HashMap::new();
    // extensions for a phi where the value leaves the loop, made on that
    // edge: (old value, op, operand, phi, its block, the edge's other end)
    let mut edges: Vec<(V, Op1, V, V, B, B)> = vec![];
    for &bd in order {
        for i in &f.blocks[bd].insts {
            let &Inst::Un { d, op: op @ (Op1::Sx32 | Op1::Zx32), a } = i else { continue };
            if need[d as usize] <= 32 {
                continue;
            }
            let around: Vec<&HashSet<B>> = loops.iter().map(|(_, l)| l).filter(|l| l.contains(&bd)).collect();
            if around.is_empty() {
                continue;
            }
            // a phi that needs the whole value is fine if it's where the
            // value leaves a loop: the extension goes on that edge
            let mut at_exit = vec![];
            let mut inside = false;
            for &(p, bp, q) in &phi_users[d as usize] {
                if need[p as usize] > 32 {
                    if around.iter().all(|l| l.contains(&bp)) {
                        inside = true;
                    } else {
                        at_exit.push((p, bp, q));
                    }
                }
            }
            if inside {
                continue;
            }
            let mut wide = vec![];
            let mut ok = true;
            for &(bu, at) in &users[d as usize] {
                let reads_all = match at {
                    None => true,
                    Some(k) => match &f.blocks[bu].insts[k] {
                        Inst::Copy { d: r, .. }
                        | Inst::Un { d: r, op: Op1::Neg | Op1::Not, .. }
                        | Inst::Bin { d: r, op: Op2::Add | Op2::Sub | Op2::Mul | Op2::And | Op2::Or | Op2::Xor, .. } => {
                            ok &= need[*r as usize] <= 32;
                            false
                        }
                        Inst::Bin { d: r, op: Op2::Shl, a: x, b } => {
                            ok &= *x != d || need[*r as usize] <= 32;
                            matches!(b, Opd::V(y) if *y == d)
                        }
                        Inst::Un { op, .. } => matches!(op, Op1::I2F | Op1::F2I),
                        _ => true,
                    },
                };
                if reads_all {
                    // only worth it if the reader runs less often
                    ok &= !around.iter().all(|l| l.contains(&bu));
                    wide.push((bu, at));
                }
            }
            if !ok || (wide.is_empty() && at_exit.is_empty()) {
                continue;
            }
            sunk.insert(d);
            for w in wide {
                moves.entry(w).or_default().push((d, op, a));
            }
            for (p, bp, q) in at_exit {
                edges.push((d, op, a, p, bp, q));
            }
        }
    }
    // a block of its own on each such edge, for the extensions
    let mut edge_block: HashMap<(B, B), B> = HashMap::new();
    for (d, op, a, p, bp, q) in edges {
        let e = match edge_block.get(&(q, bp)) {
            Some(&e) => e,
            None => {
                let e = f.new_block();
                f.blocks[e].term = Term::Jmp(bp);
                f.blocks[e].preds = vec![q];
                for t in succs_mut(&mut f.blocks[q].term) {
                    if *t == bp {
                        *t = e;
                    }
                }
                for x in &mut f.blocks[bp].preds {
                    if *x == q {
                        *x = e;
                    }
                }
                for ph in &mut f.blocks[bp].phis {
                    for (x, _) in &mut ph.args {
                        if *x == q {
                            *x = e;
                        }
                    }
                }
                edge_block.insert((q, bp), e);
                e
            }
        };
        let v = f.new_v();
        f.blocks[e].insts.push(Inst::Un { d: v, op, a });
        for ph in &mut f.blocks[bp].phis {
            if ph.d == p {
                for (x, val) in &mut ph.args {
                    if *x == e && *val == d {
                        *val = v;
                    }
                }
            }
        }
    }
    if moves.is_empty() {
        return sunk;
    }
    let mut blocks: Vec<B> = moves.keys().map(|(b, _)| *b).collect();
    blocks.sort_unstable();
    blocks.dedup();
    for b in blocks {
        let old = std::mem::take(&mut f.blocks[b].insts);
        let mut out = Vec::with_capacity(old.len() + 2);
        let make = |f: &mut LFunc, out: &mut Vec<Inst>, list: &[(V, Op1, V)]| -> Vec<(V, V)> {
            list.iter()
                .map(|&(d, op, a)| {
                    let v = f.new_v();
                    out.push(Inst::Un { d: v, op, a });
                    (d, v)
                })
                .collect()
        };
        for (k, mut i) in old.into_iter().enumerate() {
            if let Some(list) = moves.get(&(b, Some(k))) {
                let map = make(f, &mut out, list);
                map_uses(&mut i, &mut |x| map.iter().find(|(d, _)| *d == x).map(|(_, v)| *v).unwrap_or(x));
            }
            out.push(i);
        }
        if let Some(list) = moves.get(&(b, None)) {
            let map = make(f, &mut out, list);
            map_term_uses(&mut f.blocks[b].term, &mut |x| map.iter().find(|(d, _)| *d == x).map(|(_, v)| *v).unwrap_or(x));
        }
        f.blocks[b].insts = out;
    }
    sunk
}

/// A division's check for 0 goes where the divisor can't be 0: a branch on
/// the way there already made sure, or for a loop's value, every way into
/// the loop did (`while y != 0 { t := x % y; x = y; y = t }`).
fn prune_zero_traps(f: &mut LFunc) -> bool {
    let order = rpo(f);
    let idom = dominators(f, &order);
    let mut phi_of: HashMap<V, B> = HashMap::new();
    let mut konst: HashMap<V, i64> = HashMap::new();
    for &b in &order {
        for ph in &f.blocks[b].phis {
            phi_of.insert(ph.d, b);
        }
        for i in &f.blocks[b].insts {
            if let Inst::Const { d, v } = i {
                konst.insert(*d, *v);
            }
        }
    }
    // the edge p -> s is only taken when x != 0
    fn edge_says(f: &LFunc, p: B, s: B, x: V) -> bool {
        match &f.blocks[p].term {
            Term::Br { cc: Cc::Ne, a, b: Opd::I(0), t, f: e, .. } => *a == x && *t == s && *e != s,
            Term::Br { cc: Cc::E, a, b: Opd::I(0), t, f: e, .. } => *a == x && *e == s && *t != s,
            _ => false,
        }
    }
    // x != 0 wherever block b runs
    fn nonzero(f: &LFunc, idom: &[Option<B>], phi_of: &HashMap<V, B>, konst: &HashMap<V, i64>, x: V, b: B, depth: u32) -> bool {
        if let Some(&c) = konst.get(&x) {
            return c != 0;
        }
        // a branch above that only lets x != 0 through
        let mut d = b;
        loop {
            if let [p] = f.blocks[d].preds[..] {
                if edge_says(f, p, d, x) {
                    return true;
                }
            }
            match idom[d] {
                Some(u) if u != d => d = u,
                _ => break,
            }
        }
        // a phi whose every value comes in != 0
        if depth < 4 {
            if let Some(&h) = phi_of.get(&x) {
                if let Some(ph) = f.blocks[h].phis.iter().find(|ph| ph.d == x) {
                    return !ph.args.is_empty()
                        && ph.args.iter().all(|&(p, a)| edge_says(f, p, h, a) || nonzero(f, idom, phi_of, konst, a, p, depth + 1));
                }
            }
        }
        false
    }
    let mut gone = vec![];
    for &b in &order {
        for (k, i) in f.blocks[b].insts.iter().enumerate() {
            if let Inst::Trap { cc: Cc::E, a, b: Opd::I(0), .. } = i {
                if nonzero(f, &idom, &phi_of, &konst, *a, b, 0) {
                    gone.push((b, k));
                }
            }
        }
    }
    for &(b, k) in gone.iter().rev() {
        f.blocks[b].insts.remove(k);
    }
    !gone.is_empty()
}

// ---------- helpers ----------

pub fn reachable(f: &LFunc) -> Vec<bool> {
    let mut seen = vec![false; f.blocks.len()];
    let mut stack = vec![0];
    while let Some(b) = stack.pop() {
        if seen[b] {
            continue;
        }
        seen[b] = true;
        stack.extend(succs(&f.blocks[b].term));
    }
    seen
}

/// Blocks in reverse postorder from the entry.
pub fn rpo(f: &LFunc) -> Vec<B> {
    let n = f.blocks.len();
    let mut seen = vec![false; n];
    let mut post = vec![];
    let mut stack: Vec<(B, usize)> = vec![(0, 0)];
    seen[0] = true;
    while let Some((b, i)) = stack.pop() {
        // visiting the last successor first puts the first one right after b
        let mut ss = succs(&f.blocks[b].term);
        ss.reverse();
        if i < ss.len() {
            stack.push((b, i + 1));
            let s = ss[i];
            if !seen[s] {
                seen[s] = true;
                stack.push((s, 0));
            }
        } else {
            post.push(b);
        }
    }
    post.reverse();
    post
}

fn clear_block(b: &mut Block) {
    b.phis.clear();
    b.insts.clear();
    b.term = Term::Unreachable;
    b.preds.clear();
}

pub fn remove_unreachable(f: &mut LFunc) -> bool {
    let r = reachable(f);
    let mut changed = false;
    for (i, b) in f.blocks.iter_mut().enumerate() {
        if !r[i] {
            if !b.insts.is_empty() || !b.phis.is_empty() || !b.preds.is_empty() || !matches!(b.term, Term::Unreachable) {
                clear_block(b);
                changed = true;
            }
            continue;
        }
        let before = b.preds.len();
        b.preds.retain(|p| r[*p]);
        changed |= before != b.preds.len();
        for ph in &mut b.phis {
            ph.args.retain(|(p, _)| r[*p]);
        }
    }
    changed
}

fn resolve(alias: &mut [V], mut v: V) -> V {
    // values made during a pass (by strength reduction) have no alias yet
    if v as usize >= alias.len() {
        return v;
    }
    while alias[v as usize] != v {
        let n = alias[v as usize];
        alias[v as usize] = alias[n as usize];
        v = n;
    }
    v
}

fn apply_alias(f: &mut LFunc, alias: &mut [V]) {
    for b in &mut f.blocks {
        for ph in &mut b.phis {
            for (_, a) in &mut ph.args {
                *a = resolve(alias, *a);
            }
        }
        for i in &mut b.insts {
            map_uses(i, &mut |v| resolve(alias, v));
        }
        map_term_uses(&mut b.term, &mut |v| resolve(alias, v));
    }
}

fn eval2(op: Op2, a: i64, b: i64) -> Option<i64> {
    let s = (b & 63) as u32;
    let (fa, fb) = (f64::from_bits(a as u64), f64::from_bits(b as u64));
    Some(match op {
        Op2::FAdd => (fa + fb).to_bits() as i64,
        Op2::FSub => (fa - fb).to_bits() as i64,
        Op2::FMul => (fa * fb).to_bits() as i64,
        Op2::FDiv => (fa / fb).to_bits() as i64,
        Op2::Add => a.wrapping_add(b),
        Op2::Sub => a.wrapping_sub(b),
        Op2::Mul => a.wrapping_mul(b),
        Op2::And => a & b,
        Op2::Or => a | b,
        Op2::Xor => a ^ b,
        Op2::Shl => a.wrapping_shl(s),
        Op2::Shr => ((a as u64) >> s) as i64,
        Op2::Sar => a >> s,
        Op2::SDiv | Op2::SRem if b == 0 || (a == i64::MIN && b == -1) => return None,
        Op2::SDiv => a / b,
        Op2::SRem => a % b,
        Op2::UDiv | Op2::URem if b == 0 => return None,
        Op2::UDiv => ((a as u64) / (b as u64)) as i64,
        Op2::URem => ((a as u64) % (b as u64)) as i64,
        Op2::MulHiS => ((a as i128 * b as i128) >> 64) as i64,
        Op2::MulHiU => ((a as u64 as u128 * b as u64 as u128) >> 64) as i64,
        Op2::SDiv32 | Op2::SRem32 if b as i32 == 0 || (a as i32 == i32::MIN && b as i32 == -1) => return None,
        Op2::SDiv32 => ((a as i32) / (b as i32)) as i64,
        Op2::SRem32 => ((a as i32) % (b as i32)) as i64,
        Op2::UDiv32 | Op2::URem32 if b as u32 == 0 => return None,
        Op2::UDiv32 => ((a as u32) / (b as u32)) as i64,
        Op2::URem32 => ((a as u32) % (b as u32)) as i64,
    })
}

fn eval1(op: Op1, a: i64) -> i64 {
    match op {
        Op1::Neg => a.wrapping_neg(),
        Op1::Not => !a,
        Op1::Sx16 => a as i16 as i64,
        Op1::Sx32 => a as i32 as i64,
        Op1::Zx8 => a as u8 as i64,
        Op1::Zx16 => a as u16 as i64,
        Op1::Zx32 => a as u32 as i64,
        Op1::I2F => (a as f64).to_bits() as i64,
        Op1::F2I => f64::from_bits(a as u64) as i64,
    }
}

pub fn eval_cc(cc: Cc, a: i64, b: i64) -> bool {
    let (ua, ub) = (a as u64, b as u64);
    match cc {
        Cc::E => a == b,
        Cc::Ne => a != b,
        Cc::L => a < b,
        Cc::Le => a <= b,
        Cc::G => a > b,
        Cc::Ge => a >= b,
        Cc::B => ua < ub,
        Cc::Be => ua <= ub,
        Cc::A => ua > ub,
        Cc::Ae => ua >= ub,
        _ => false,
    }
}

pub fn invert(c: Cc) -> Cc {
    match c {
        Cc::E => Cc::Ne,
        Cc::Ne => Cc::E,
        Cc::L => Cc::Ge,
        Cc::Ge => Cc::L,
        Cc::Le => Cc::G,
        Cc::G => Cc::Le,
        Cc::B => Cc::Ae,
        Cc::Ae => Cc::B,
        Cc::Be => Cc::A,
        Cc::A => Cc::Be,
        c => c,
    }
}

// ---------- magic numbers (Hacker's Delight, chapter 10) ----------

/// (multiplier, shift) for signed 64-bit division by d (|d| >= 2).
pub fn magic_s64(d: i64) -> (i64, u32) {
    let two63: u64 = 1 << 63;
    let ad = d.unsigned_abs();
    let t = two63.wrapping_add((d as u64) >> 63);
    let anc = t.wrapping_sub(1).wrapping_sub(t % ad);
    let mut p = 63u32;
    let mut q1 = two63 / anc;
    let mut r1 = two63.wrapping_sub(q1.wrapping_mul(anc));
    let mut q2 = two63 / ad;
    let mut r2 = two63.wrapping_sub(q2.wrapping_mul(ad));
    loop {
        p += 1;
        q1 = q1.wrapping_mul(2);
        r1 = r1.wrapping_mul(2);
        if r1 >= anc {
            q1 = q1.wrapping_add(1);
            r1 = r1.wrapping_sub(anc);
        }
        q2 = q2.wrapping_mul(2);
        r2 = r2.wrapping_mul(2);
        if r2 >= ad {
            q2 = q2.wrapping_add(1);
            r2 = r2.wrapping_sub(ad);
        }
        let delta = ad.wrapping_sub(r2);
        if !(q1 < delta || (q1 == delta && r1 == 0)) {
            break;
        }
    }
    let mut m = q2.wrapping_add(1) as i64;
    if d < 0 {
        m = m.wrapping_neg();
    }
    (m, p - 64)
}

/// (multiplier, shift) for signed 32-bit division by d (|d| >= 2).
pub fn magic_s32(d: i32) -> (i32, u32) {
    let two31: u32 = 1 << 31;
    let ad = d.unsigned_abs();
    let t = two31.wrapping_add((d as u32) >> 31);
    let anc = t.wrapping_sub(1).wrapping_sub(t % ad);
    let mut p = 31u32;
    let mut q1 = two31 / anc;
    let mut r1 = two31.wrapping_sub(q1.wrapping_mul(anc));
    let mut q2 = two31 / ad;
    let mut r2 = two31.wrapping_sub(q2.wrapping_mul(ad));
    loop {
        p += 1;
        q1 = q1.wrapping_mul(2);
        r1 = r1.wrapping_mul(2);
        if r1 >= anc {
            q1 = q1.wrapping_add(1);
            r1 = r1.wrapping_sub(anc);
        }
        q2 = q2.wrapping_mul(2);
        r2 = r2.wrapping_mul(2);
        if r2 >= ad {
            q2 = q2.wrapping_add(1);
            r2 = r2.wrapping_sub(ad);
        }
        let delta = ad.wrapping_sub(r2);
        if !(q1 < delta || (q1 == delta && r1 == 0)) {
            break;
        }
    }
    let mut m = q2.wrapping_add(1) as i32;
    if d < 0 {
        m = m.wrapping_neg();
    }
    (m, p - 32)
}

/// n / d or n % d for an int (kept sign-extended, so it fits 32 bits) and a
/// constant d that isn't a power of two: the 32-bit magic number fits an
/// instruction, so it's one imul instead of the 128-bit multiply the
/// 64-bit way needs. The product of two 32-bit numbers is exact in 64.
fn divide_by_const32(f: &mut LFunc, out: &mut Vec<Inst>, d_out: V, op: Op2, n: V, d: i64) -> bool {
    let d32 = d as i32;
    if d32 as i64 != d || matches!(d32, 0 | 1 | -1 | i32::MIN) || d32.unsigned_abs().is_power_of_two() {
        return false;
    }
    let emit = |out: &mut Vec<Inst>, f: &mut LFunc, op: Op2, a: V, b: Opd| -> V {
        let v = f.new_v();
        out.push(Inst::Bin { d: v, op, a, b });
        v
    };
    let (m, s) = magic_s32(d32);
    let p = emit(out, f, Op2::Mul, n, Opd::I(m as i64));
    let mut q = emit(out, f, Op2::Sar, p, Opd::I(32));
    if d > 0 && m < 0 {
        q = emit(out, f, Op2::Add, q, Opd::V(n));
    } else if d < 0 && m > 0 {
        q = emit(out, f, Op2::Sub, q, Opd::V(n));
    }
    if s > 0 {
        q = emit(out, f, Op2::Sar, q, Opd::I(s as i64));
    }
    let t = emit(out, f, Op2::Shr, q, Opd::I(63));
    let q = emit(out, f, Op2::Add, q, Opd::V(t));
    if op == Op2::SRem32 {
        let t = emit(out, f, Op2::Mul, q, Opd::I(d));
        out.push(Inst::Bin { d: d_out, op: Op2::Sub, a: n, b: Opd::V(t) });
    } else {
        out.push(Inst::Copy { d: d_out, a: q });
    }
    true
}

/// (multiplier, shift, needs the extra add) for unsigned 64-bit division.
pub fn magic_u64(d: u64) -> (u64, u32, bool) {
    let mut a = false;
    let nc = u64::MAX.wrapping_sub(d.wrapping_neg() % d);
    let mut p = 63u32;
    let mut q1 = (1u64 << 63) / nc;
    let mut r1 = (1u64 << 63).wrapping_sub(q1.wrapping_mul(nc));
    let mut q2 = (u64::MAX >> 1) / d;
    let mut r2 = (u64::MAX >> 1).wrapping_sub(q2.wrapping_mul(d));
    loop {
        p += 1;
        if r1 >= nc.wrapping_sub(r1) {
            q1 = q1.wrapping_mul(2).wrapping_add(1);
            r1 = r1.wrapping_mul(2).wrapping_sub(nc);
        } else {
            q1 = q1.wrapping_mul(2);
            r1 = r1.wrapping_mul(2);
        }
        if r2.wrapping_add(1) >= d.wrapping_sub(r2) {
            if q2 >= (u64::MAX >> 1) {
                a = true;
            }
            q2 = q2.wrapping_mul(2).wrapping_add(1);
            r2 = r2.wrapping_mul(2).wrapping_add(1).wrapping_sub(d);
        } else {
            if q2 >= 1 << 63 {
                a = true;
            }
            q2 = q2.wrapping_mul(2);
            r2 = r2.wrapping_mul(2).wrapping_add(1);
        }
        let delta = d.wrapping_sub(1).wrapping_sub(r2);
        if !(p < 128 && (q1 < delta || (q1 == delta && r1 == 0))) {
            break;
        }
    }
    (q2.wrapping_add(1), p - 64, a)
}

/// A constant operand; one too big for an instruction becomes its own value.
fn big_const(f: &mut LFunc, out: &mut Vec<Inst>, c: i64) -> Opd {
    if c >= i32::MIN as i64 && c <= i32::MAX as i64 {
        return Opd::I(c);
    }
    let d = f.new_v();
    out.push(Inst::Const { d, v: c });
    Opd::V(d)
}

/// Instructions for n / d (or n % d) with a constant d; the result is `d_out`.
fn divide_by_const(f: &mut LFunc, out: &mut Vec<Inst>, d_out: V, op: Op2, n: V, d: i64) -> bool {
    let signed = matches!(op, Op2::SDiv | Op2::SRem);
    let rem = matches!(op, Op2::SRem | Op2::URem);
    let emit = |out: &mut Vec<Inst>, f: &mut LFunc, op: Op2, a: V, b: Opd| -> V {
        let v = f.new_v();
        out.push(Inst::Bin { d: v, op, a, b });
        v
    };
    let q = if signed {
        if d == 0 || d == 1 || d == -1 || d == i64::MIN {
            return false;
        }
        let ad = d.unsigned_abs();
        let mut q = if ad.is_power_of_two() {
            let k = ad.trailing_zeros() as i64;
            let t1 = emit(out, f, Op2::Sar, n, Opd::I(63));
            let t2 = emit(out, f, Op2::Shr, t1, Opd::I(64 - k));
            let t3 = emit(out, f, Op2::Add, n, Opd::V(t2));
            emit(out, f, Op2::Sar, t3, Opd::I(k))
        } else {
            let (m, s) = magic_s64(d);
            let mv = big_const(f, out, m);
            let mut q = emit(out, f, Op2::MulHiS, n, mv);
            if d > 0 && m < 0 {
                q = emit(out, f, Op2::Add, q, Opd::V(n));
            } else if d < 0 && m > 0 {
                q = emit(out, f, Op2::Sub, q, Opd::V(n));
            }
            if s > 0 {
                q = emit(out, f, Op2::Sar, q, Opd::I(s as i64));
            }
            let t = emit(out, f, Op2::Shr, q, Opd::I(63));
            emit(out, f, Op2::Add, q, Opd::V(t))
        };
        if d < 0 && ad.is_power_of_two() {
            let v = f.new_v();
            out.push(Inst::Un { d: v, op: Op1::Neg, a: q });
            q = v;
        }
        q
    } else {
        let du = d as u64;
        if du <= 1 {
            return false;
        }
        if du.is_power_of_two() {
            let k = du.trailing_zeros() as i64;
            if rem {
                out.push(Inst::Bin { d: d_out, op: Op2::And, a: n, b: Opd::I(d - 1) });
            } else {
                out.push(Inst::Bin { d: d_out, op: Op2::Shr, a: n, b: Opd::I(k) });
            }
            return true;
        }
        if du >= 1 << 63 {
            let q = f.new_v();
            out.push(Inst::Cmp { d: q, cc: Cc::Ae, a: n, b: Opd::I(d), w32: false });
            q
        } else {
            let (m, s, add) = magic_u64(du);
            let mv = big_const(f, out, m as i64);
            let q = emit(out, f, Op2::MulHiU, n, mv);
            if add {
                let t = emit(out, f, Op2::Sub, n, Opd::V(q));
                let t = emit(out, f, Op2::Shr, t, Opd::I(1));
                let t = emit(out, f, Op2::Add, t, Opd::V(q));
                emit(out, f, Op2::Shr, t, Opd::I(s as i64 - 1))
            } else if s > 0 {
                emit(out, f, Op2::Shr, q, Opd::I(s as i64))
            } else {
                q
            }
        }
    };
    if rem {
        let t = emit(out, f, Op2::Mul, q, Opd::I(d));
        out.push(Inst::Bin { d: d_out, op: Op2::Sub, a: n, b: Opd::V(t) });
    } else {
        out.push(Inst::Copy { d: d_out, a: q });
    }
    true
}

/// n / d or n % d for an n known to lie in 0..=hi and a constant d > 1:
/// q = (n * m) >> k with m = ceil(2^k / d), no sign fix-up. k is the
/// smallest that makes this exact up to hi (the error n * (m*d - 2^k)
/// stays under 2^k) without the product passing 63 bits.
fn divide_nonneg(f: &mut LFunc, out: &mut Vec<Inst>, d_out: V, rem: bool, n: V, d: i64, hi: i64) -> bool {
    if d <= 1 || hi < 0 {
        return false;
    }
    if (d as u64).is_power_of_two() {
        let (op, b) = if rem { (Op2::And, d - 1) } else { (Op2::Shr, d.trailing_zeros() as i64) };
        out.push(Inst::Bin { d: d_out, op, a: n, b: Opd::I(b) });
        return true;
    }
    let (du, hu) = (d as u128, hi as u128);
    let Some((m, k)) = (1..64u32).find_map(|k| {
        let m = ((1u128 << k) + du - 1) / du;
        let e = m * du - (1u128 << k);
        (hu * e < 1u128 << k && hu * m < 1u128 << 63).then_some((m as i64, k))
    }) else {
        return false;
    };
    let mv = big_const(f, out, m);
    let p = f.new_v();
    out.push(Inst::Bin { d: p, op: Op2::Mul, a: n, b: mv });
    let q = if rem { f.new_v() } else { d_out };
    out.push(Inst::Bin { d: q, op: Op2::Shr, a: p, b: Opd::I(k as i64) });
    if rem {
        let t = f.new_v();
        out.push(Inst::Bin { d: t, op: Op2::Mul, a: q, b: Opd::I(d) });
        out.push(Inst::Bin { d: d_out, op: Op2::Sub, a: n, b: Opd::V(t) });
    }
    true
}

/// Values that are never negative, with the largest each can hold:
/// constants, unsigned loads, masks, remainders, and counters that start
/// at 0 or more and only go up while under a limit (`for i in 0..1000`).
fn nonneg_bounds(f: &LFunc) -> HashMap<V, i64> {
    let order = rpo(f);
    let mut def: HashMap<V, &Inst> = HashMap::new();
    for &b in &order {
        for i in &f.blocks[b].insts {
            for d in defs(i) {
                def.insert(d, i);
            }
        }
    }
    let mut hi: HashMap<V, i64> = HashMap::new();
    let bits = |h: i64| -> i64 { u64::MAX.checked_shr((h as u64).leading_zeros()).unwrap_or(0) as i64 };
    for _ in 0..4 {
        let mut changed = false;
        for &b in &order {
            for ph in &f.blocks[b].phis {
                if hi.contains_key(&ph.d) {
                    continue;
                }
                // each way in: a known value, or the counter stepped up on
                // an edge taken only while it's under a limit
                let mut top = 0i64;
                let mut steps = vec![];
                let ok = ph.args.iter().all(|&(p, v)| {
                    if v == ph.d {
                        return true;
                    }
                    if let Some(&h) = hi.get(&v) {
                        top = top.max(h);
                        return true;
                    }
                    let Some(Inst::Bin { op: Op2::Add, a, b: Opd::I(c), .. }) = def.get(&v) else { return false };
                    if *a != ph.d || *c <= 0 {
                        return false;
                    }
                    // the branch on the way back that keeps the counter (or
                    // the stepped one) under a limit: from p, through blocks
                    // that only jump on
                    let (mut x, mut to) = (p, b);
                    for _ in 0..8 {
                        match &f.blocks[x].term {
                            Term::Br { cc, a: ga, b: lim, t, f: e, .. } if t != e => {
                                let cc = if *t == to { *cc } else { invert(*cc) };
                                let lim = match lim {
                                    Opd::I(n) => Some(*n),
                                    Opd::V(n) => hi.get(n).copied(),
                                };
                                // a bound on what's compared, then on v
                                let under = match (cc, lim) {
                                    (Cc::L, Some(n)) => n.saturating_sub(1),
                                    (Cc::Le, Some(n)) => n,
                                    _ => return false,
                                };
                                let bound = if *ga == v {
                                    under
                                } else if *ga == ph.d {
                                    under.saturating_add(*c)
                                } else {
                                    return false;
                                };
                                top = top.max(bound);
                                steps.push(*c);
                                return true;
                            }
                            _ if f.blocks[x].preds.len() == 1 && succs(&f.blocks[x].term).iter().all(|&s| s == to) => {
                                to = x;
                                x = f.blocks[x].preds[0];
                            }
                            _ => return false,
                        }
                    }
                    false
                });
                if ok && steps.iter().all(|&c| top.checked_add(c).is_some()) {
                    hi.insert(ph.d, top);
                    changed = true;
                }
            }
            for i in &f.blocks[b].insts {
                let k = |o: &Opd| match o {
                    Opd::I(c) if *c >= 0 => Some(*c),
                    Opd::I(_) => None,
                    Opd::V(v) => hi.get(v).copied(),
                };
                let h = match i {
                    Inst::Const { v, .. } if *v >= 0 => Some(*v),
                    Inst::Copy { a, .. } => hi.get(a).copied(),
                    Inst::LoadN { w, signed: false, .. } => Some((1i64 << (8 * *w as u32)) - 1),
                    Inst::Cmp { .. } | Inst::FCmp { .. } => Some(1),
                    Inst::Un { op: Op1::Zx8, .. } => Some(255),
                    Inst::Un { op: Op1::Zx16, .. } => Some(65535),
                    Inst::Un { op: Op1::Zx32, .. } => Some(u32::MAX as i64),
                    Inst::Un { op: Op1::Sx16, a, .. } => hi.get(a).copied().filter(|&h| h <= i16::MAX as i64),
                    Inst::Un { op: Op1::Sx32, a, .. } => hi.get(a).copied().filter(|&h| h <= i32::MAX as i64),
                    Inst::Bin { op, a, b, .. } => {
                        let (ha, hb) = (hi.get(a).copied(), k(b));
                        match op {
                            Op2::And => match (ha, hb) {
                                (Some(x), Some(y)) => Some(x.min(y)),
                                (x, y) => x.or(y),
                            },
                            Op2::Or | Op2::Xor => ha.zip(hb).map(|(x, y)| bits(x.max(y))),
                            Op2::Add => ha.zip(hb).and_then(|(x, y)| x.checked_add(y)),
                            Op2::Mul => ha.zip(hb).and_then(|(x, y)| x.checked_mul(y)),
                            Op2::Shr => match b {
                                Opd::I(s) if (1..64).contains(s) => Some(ha.map_or((u64::MAX >> s) as i64, |x| x >> s)),
                                _ => None,
                            },
                            Op2::Sar => match b {
                                Opd::I(s) if (0..64).contains(s) => ha.map(|x| x >> s),
                                _ => None,
                            },
                            Op2::SDiv | Op2::UDiv | Op2::SDiv32 | Op2::UDiv32 => match b {
                                Opd::I(c) if *c >= 1 && *c <= i32::MAX as i64 => ha.map(|x| x / c),
                                _ => None,
                            },
                            Op2::SRem | Op2::SRem32 => match b {
                                Opd::I(c) if *c >= 1 && *c <= i32::MAX as i64 => ha.map(|x| x.min(c - 1)),
                                _ => None,
                            },
                            Op2::URem | Op2::URem32 => match b {
                                Opd::I(c) if *c >= 1 && *c <= i32::MAX as i64 => Some(ha.map_or(c - 1, |x| x.min(c - 1))),
                                _ => None,
                            },
                            _ => None,
                        }
                    }
                    _ => None,
                };
                if let Some(h) = h {
                    for d in defs(i) {
                        if !hi.contains_key(&d) {
                            hi.insert(d, h);
                            changed = true;
                        }
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    hi
}

/// A load from where the code just stored or loaded, with nothing in
/// between that may have written there, is that value: `ps[k].x += d`
/// then `if ps[k].x > 100.0` reads x once. What's known flows down
/// straight paths and into joins whose ways in all agree; a loop's first
/// block starts knowing nothing, so a loop waiting on memory still reads it.
pub fn forward_loads(f: &mut LFunc) -> bool {
    let order = rpo(f);
    let mut pos = vec![usize::MAX; f.blocks.len()];
    for (k, &b) in order.iter().enumerate() {
        pos[b] = k;
    }
    let mut out: Vec<Vec<(Addr, V)>> = vec![vec![]; f.blocks.len()];
    let mut alias: Vec<V> = (0..f.nv).collect();
    let mut any = false;
    for (k, &b) in order.iter().enumerate() {
        let preds = f.blocks[b].preds.clone();
        let mut known: Vec<(Addr, V)> = if preds.is_empty() || preds.iter().any(|&p| pos[p] >= k) {
            vec![]
        } else {
            out[preds[0]].iter().filter(|e| preds[1..].iter().all(|&p| out[p].contains(e))).copied().collect()
        };
        let mut gone = vec![];
        for (n, i) in f.blocks[b].insts.iter_mut().enumerate() {
            map_uses(i, &mut |v| resolve(&mut alias, v));
            match i {
                Inst::Load { d, addr } => match known.iter().find(|(a, _)| a == addr) {
                    Some(&(_, v)) => {
                        alias[*d as usize] = v;
                        gone.push(n);
                    }
                    None => known.push((*addr, *d)),
                },
                Inst::Store { addr, v } => {
                    let a = *addr;
                    known.retain(|(k, _)| !may_overlap(*k, 8, a, 8));
                    if let Opd::V(v) = v {
                        known.push((a, *v));
                    }
                }
                Inst::StoreN { addr, w, .. } => {
                    let (a, w) = (*addr, *w as i32);
                    known.retain(|(k, _)| !may_overlap(*k, 8, a, w));
                }
                Inst::Call { .. } => known.clear(),
                _ => {}
            }
        }
        if !gone.is_empty() {
            any = true;
            let mut n = 0;
            f.blocks[b].insts.retain(|_| {
                n += 1;
                !gone.contains(&(n - 1))
            });
        }
        out[b] = known;
    }
    if any {
        apply_alias(f, &mut alias);
    }
    any
}

/// Whether w1 bytes at a and w2 bytes at b can share a byte. Different
/// frame slots never do, nor a slot and program memory; through values
/// (pointers) anything can, unless both use the very same base.
fn may_overlap(a: Addr, w1: i32, b: Addr, w2: i32) -> bool {
    match (a.base, b.base) {
        (x, y) if x == y => a.disp < b.disp + w2 && b.disp < a.disp + w1,
        (Base::Slot(_), Base::Slot(_)) | (Base::Slot(_), Base::Rip(_)) | (Base::Rip(_), Base::Slot(_)) => false,
        _ => true,
    }
}

// ---------- simplify ----------

/// Values whose every use is a test against zero (== 0 or != 0).
fn zero_tested(f: &LFunc) -> HashSet<V> {
    let mut all: HashMap<V, usize> = HashMap::new();
    let mut zero: HashMap<V, usize> = HashMap::new();
    for b in &f.blocks {
        for ph in &b.phis {
            for (_, a) in &ph.args {
                *all.entry(*a).or_default() += 1;
            }
        }
        for i in &b.insts {
            for u in uses(i) {
                *all.entry(u).or_default() += 1;
            }
            if let Inst::Cmp { cc: Cc::E | Cc::Ne, a, b: Opd::I(0), .. } = i {
                *zero.entry(*a).or_default() += 1;
            }
        }
        for u in term_uses(&b.term) {
            *all.entry(u).or_default() += 1;
        }
        if let Term::Br { cc: Cc::E | Cc::Ne, a, b: Opd::I(0), .. } = b.term {
            *zero.entry(a).or_default() += 1;
        }
    }
    zero.into_iter().filter(|(v, n)| all.get(v) == Some(n)).map(|(v, _)| v).collect()
}

pub fn simplify(f: &mut LFunc) -> bool {
    let n = f.nv as usize;
    let zero_only = zero_tested(f);
    let mut alias: Vec<V> = (0..n as V).collect();
    let mut konst: HashMap<V, i64> = HashMap::new();
    let mut cmp_def: HashMap<V, (Cc, V, Opd)> = HashMap::new();
    let mut and_def: HashMap<V, (V, i64)> = HashMap::new();
    let mut lea_def: HashMap<V, Addr> = HashMap::new();
    let mut changed = false;
    let order = rpo(f);
    let nonneg = nonneg_bounds(f);

    for &b in &order {
        let blk = b;
        // phis whose inputs agree
        let phis = std::mem::take(&mut f.blocks[b].phis);
        let mut keep = vec![];
        let mut new_consts = vec![];
        for mut ph in phis {
            for (_, a) in &mut ph.args {
                *a = resolve(&mut alias, *a);
            }
            let others: Vec<V> = ph.args.iter().map(|(_, a)| *a).filter(|a| *a != ph.d).collect();
            if others.is_empty() {
                keep.push(ph);
                continue;
            }
            if others.iter().all(|a| *a == others[0]) {
                alias[ph.d as usize] = others[0];
                changed = true;
                continue;
            }
            let c0 = konst.get(&others[0]).copied();
            if let Some(c) = c0 {
                if others.iter().all(|a| konst.get(a) == Some(&c)) {
                    new_consts.push(Inst::Const { d: ph.d, v: c });
                    konst.insert(ph.d, c);
                    changed = true;
                    continue;
                }
            }
            keep.push(ph);
        }
        f.blocks[b].phis = keep;

        let insts = std::mem::take(&mut f.blocks[b].insts);
        let mut out: Vec<Inst> = new_consts;
        let mut cse: HashMap<String, V> = HashMap::new();
        for mut inst in insts {
            map_uses(&mut inst, &mut |v| resolve(&mut alias, v));
            // constant operands become immediates
            let as_imm = |o: &mut Opd, konst: &HashMap<V, i64>| {
                if let Opd::V(v) = o {
                    if let Some(&c) = konst.get(v) {
                        if c >= i32::MIN as i64 && c <= i32::MAX as i64 {
                            *o = Opd::I(c);
                        }
                    }
                }
            };
            match &mut inst {
                Inst::Bin { b, .. } | Inst::Cmp { b, .. } | Inst::Trap { b, .. } => as_imm(b, &konst),
                _ => {}
            }
            let folded: Option<Inst> = match &inst {
                Inst::Copy { d, a } => {
                    alias[*d as usize] = *a;
                    changed = true;
                    continue;
                }
                Inst::Bin { d, op, a, b } => {
                    let (d, mut op, mut a, mut b) = (*d, *op, *a, *b);
                    if let Opd::I(c) = b {
                        // a never negative (a counter, a mask): no sign fix-up
                        if matches!(op, Op2::SDiv32 | Op2::SRem32 | Op2::UDiv32 | Op2::URem32 | Op2::SDiv | Op2::SRem | Op2::UDiv | Op2::URem) && c > 1 && c <= i32::MAX as i64 && !konst.contains_key(&a) {
                            let rem = matches!(op, Op2::SRem32 | Op2::URem32 | Op2::SRem | Op2::URem);
                            let narrow = matches!(op, Op2::SDiv32 | Op2::SRem32 | Op2::UDiv32 | Op2::URem32);
                            if let Some(&h) = nonneg.get(&a).filter(|&&h| !narrow || h <= i32::MAX as i64) {
                                if divide_nonneg(f, &mut out, d, rem, a, c, h) {
                                    changed = true;
                                    continue;
                                }
                            }
                        }
                        if matches!(op, Op2::SDiv32 | Op2::SRem32) && !konst.contains_key(&a) && divide_by_const32(f, &mut out, d, op, a, c) {
                            changed = true;
                            continue;
                        }
                        let wide = match op {
                            Op2::SDiv32 if c != -1 && c != 0 => Some(Op2::SDiv),
                            Op2::SRem32 if c != -1 && c != 0 => Some(Op2::SRem),
                            Op2::UDiv32 if c as u32 != 0 => Some(Op2::UDiv),
                            Op2::URem32 if c as u32 != 0 => Some(Op2::URem),
                            _ => None,
                        };
                        if let Some(w) = wide {
                            if !konst.contains_key(&a) {
                                op = w;
                                changed = true;
                            }
                        }
                    }
                    if let (Some(&ca), Opd::I(cb)) = (konst.get(&a), b) {
                        if let Some(r) = eval2(op, ca, cb) {
                            konst.insert(d, r);
                            out.push(Inst::Const { d, v: r });
                            changed = true;
                            continue;
                        }
                    }
                    if op.commutes() {
                        if let (Some(&ca), Opd::V(bv)) = (konst.get(&a), b) {
                            a = bv;
                            b = Opd::I(ca);
                            changed = true;
                        }
                    }
                    if let Opd::V(bv) = b {
                        if bv == a && matches!(op, Op2::Sub | Op2::Xor) {
                            konst.insert(d, 0);
                            out.push(Inst::Const { d, v: 0 });
                            changed = true;
                            continue;
                        }
                    }
                    // `not` of a comparison is the opposite comparison
                    if let (Op2::Xor, Opd::I(1)) = (op, b) {
                        if let Some(&(cc, x, y)) = cmp_def.get(&a) {
                            cmp_def.insert(d, (invert(cc), x, y));
                            out.push(Inst::Cmp { d, cc: invert(cc), a: x, b: y, w32: false });
                            changed = true;
                            continue;
                        }
                    }
                    if let Opd::I(c) = b {
                        // [x + x*2] + 1 is one lea: [x + x*2 + 1]
                        if let (Op2::Add | Op2::Sub, Some(addr)) = (op, lea_def.get(&a)) {
                            let c = if op == Op2::Sub { c.wrapping_neg() } else { c };
                            if let Some(disp) = (addr.disp as i64).checked_add(c).filter(|x| *x >= i32::MIN as i64 && *x <= i32::MAX as i64) {
                                let addr = Addr { disp: disp as i32, ..*addr };
                                out.push(Inst::Lea { d, addr });
                                lea_def.insert(d, addr);
                                changed = true;
                                continue;
                            }
                        }
                        let identity = match op {
                            Op2::Add | Op2::Sub | Op2::Or | Op2::Xor | Op2::Shl | Op2::Shr | Op2::Sar => c == 0 || (matches!(op, Op2::Shl | Op2::Shr | Op2::Sar) && c & 63 == 0),
                            Op2::Mul | Op2::SDiv | Op2::UDiv => c == 1,
                            Op2::And => c == -1,
                            _ => false,
                        };
                        if identity {
                            alias[d as usize] = a;
                            changed = true;
                            continue;
                        }
                        let zero = match op {
                            Op2::Mul | Op2::And | Op2::MulHiS | Op2::MulHiU => c == 0,
                            Op2::SRem | Op2::URem => c == 1 || (op == Op2::SRem && c == -1),
                            _ => false,
                        };
                        if zero {
                            konst.insert(d, 0);
                            out.push(Inst::Const { d, v: 0 });
                            changed = true;
                            continue;
                        }
                        // on the path where `a & (c - 1) == 0` was just tested, a is a
                        // multiple of c: dividing is a plain shift, the remainder 0
                        if matches!(op, Op2::SDiv | Op2::SRem) && c > 1 && (c as u64).is_power_of_two() && known_multiple(f, blk, a, c, &and_def) {
                            if op == Op2::SRem {
                                konst.insert(d, 0);
                                out.push(Inst::Const { d, v: 0 });
                            } else {
                                out.push(Inst::Bin { d, op: Op2::Sar, a, b: Opd::I(c.trailing_zeros() as i64) });
                            }
                            changed = true;
                            continue;
                        }
                        if matches!(op, Op2::SRem | Op2::URem) && c > 1 && (c as u64).is_power_of_two() && zero_only.contains(&d) {
                            // the remainder is zero exactly when the low bits are
                            out.push(Inst::Bin { d, op: Op2::And, a, b: Opd::I(c - 1) });
                            and_def.insert(d, (a, c - 1));
                            changed = true;
                            continue;
                        }
                        if op == Op2::Mul && c > 1 && (c as u64).is_power_of_two() {
                            op = Op2::Shl;
                            b = Opd::I(c.trailing_zeros() as i64);
                            changed = true;
                        } else if op == Op2::Mul && !konst.contains_key(&a) && matches!(c, 3 | 5 | 9) {
                            // x * 3 = lea [x + x*2]: one quick instruction
                            out.push(Inst::Lea { d, addr: Addr { base: Base::Idx(a, a, (c - 1) as u8), disp: 0 } });
                            changed = true;
                            continue;
                        } else if op == Op2::Mul && !konst.contains_key(&a) && c > 9 && c < 1 << 30 && ((c + 1) as u64).is_power_of_two() | ((c - 1) as u64).is_power_of_two() {
                            // x * 31 = (x << 5) - x, x * 33 = (x << 5) + x:
                            // two 1-cycle steps instead of a 3-cycle imul
                            let up = ((c + 1) as u64).is_power_of_two();
                            let k = if up { (c + 1).trailing_zeros() } else { (c - 1).trailing_zeros() };
                            let t = f.new_v();
                            out.push(Inst::Bin { d: t, op: Op2::Shl, a, b: Opd::I(k as i64) });
                            out.push(Inst::Bin { d, op: if up { Op2::Sub } else { Op2::Add }, a: t, b: Opd::V(a) });
                            changed = true;
                            continue;
                        } else if op == Op2::SDiv && c == -1 {
                            out.push(Inst::Un { d, op: Op1::Neg, a });
                            changed = true;
                            continue;
                        } else if matches!(op, Op2::SDiv | Op2::SRem | Op2::UDiv | Op2::URem) && divide_by_const(f, &mut out, d, op, a, c) {
                            changed = true;
                            continue;
                        }
                    }
                    Some(Inst::Bin { d, op, a, b })
                }
                Inst::Un { d, op, a } => {
                    if let Some(&c) = konst.get(a) {
                        let r = eval1(*op, c);
                        konst.insert(*d, r);
                        out.push(Inst::Const { d: *d, v: r });
                        changed = true;
                        continue;
                    }
                    None
                }
                Inst::Cmp { d, cc, a, b, .. } => {
                    if let (Some(&ca), Opd::I(cb)) = (konst.get(a), b) {
                        let r = eval_cc(*cc, ca, *cb) as i64;
                        konst.insert(*d, r);
                        out.push(Inst::Const { d: *d, v: r });
                        changed = true;
                        continue;
                    }
                    cmp_def.insert(*d, (*cc, *a, *b));
                    None
                }
                Inst::Trap { cc, a, b, .. } => {
                    if let (Some(&ca), Opd::I(cb)) = (konst.get(a), b) {
                        if !eval_cc(*cc, ca, *cb) {
                            changed = true;
                            continue;
                        }
                    }
                    None
                }
                Inst::Const { d, v } => {
                    konst.insert(*d, *v);
                    None
                }
                _ => None,
            };
            let inst = folded.unwrap_or(inst);
            // local common subexpressions
            if let Some(key) = cse_key(&inst) {
                let d = defs(&inst)[0];
                if let Some(&prev) = cse.get(&key) {
                    alias[d as usize] = prev;
                    changed = true;
                    continue;
                }
                cse.insert(key, d);
            }
            if let Inst::Const { d, v } = inst {
                konst.insert(d, v);
            }
            if let Inst::Bin { d, op: Op2::And, a, b: Opd::I(m) } = inst {
                and_def.insert(d, (a, m));
            }
            if let Inst::Lea { d, addr } = inst {
                lea_def.insert(d, addr);
            }
            out.push(inst);
        }
        f.blocks[b].insts = out;
    }
    apply_alias(f, &mut alias);
    changed
}

/// Is block b only reached through a branch that found `x & (c - 1) == 0`?
fn known_multiple(f: &LFunc, b: B, x: V, c: i64, and_def: &HashMap<V, (V, i64)>) -> bool {
    let [p] = f.blocks[b].preds[..] else { return false };
    let (v, zero_side) = match f.blocks[p].term {
        Term::Br { cc: Cc::E, a, b: Opd::I(0), t, .. } => (a, t),
        Term::Br { cc: Cc::Ne, a, b: Opd::I(0), f: fl, .. } => (a, fl),
        _ => return false,
    };
    if zero_side != b {
        return false;
    }
    matches!(and_def.get(&v), Some(&(y, m)) if y == x && m & (c - 1) == c - 1)
}

fn cse_key(i: &Inst) -> Option<String> {
    Some(match i {
        Inst::Const { v, .. } => format!("c{}", v),
        Inst::Bin { op, a, b, .. } => format!("b{:?}{}{:?}", op, a, b),
        Inst::Un { op, a, .. } => format!("u{:?}{}", op, a),
        Inst::Cmp { cc, a, b, .. } => format!("p{:?}{}{:?}", cc, a, b),
        Inst::Lea { addr, .. } => format!("l{:?}", addr),
        _ => return None,
    })
}

// ---------- branches ----------

/// A loop of one block whose round hands its values on in a ring (gcd's
/// x, y = y, x % y) ends each round in copies: three moves, one of them
/// only to break the ring. Two copies of the block, the second with the
/// values' roles moved along, need none: each new value can take the
/// register of the one it replaces (gcc gets there by keeping x in eax).
pub fn unroll_rotations(f: &mut LFunc) -> bool {
    let mut any = false;
    for h in 0..f.blocks.len() {
        let blk = &f.blocks[h];
        if blk.preds.len() != 2 || !blk.preds.contains(&h) || blk.phis.is_empty() || blk.insts.is_empty() || blk.insts.len() > 8 {
            continue;
        }
        let Term::Br { t, f: e, .. } = blk.term else { continue };
        let exit = match (t == h, e == h) {
            (true, false) => e,
            (false, true) => t,
            _ => continue,
        };
        let simple = blk.insts.iter().all(|i| matches!(i, Inst::Const { .. } | Inst::Copy { .. } | Inst::Bin { .. } | Inst::Un { .. } | Inst::Cmp { .. } | Inst::FCmp { .. } | Inst::Load { .. } | Inst::LoadN { .. } | Inst::Lea { .. }));
        if !simple {
            continue;
        }
        let back = |p: &Phi| p.args.iter().find(|(q, _)| *q == h).map(|(_, v)| *v);
        let phis: Vec<V> = blk.phis.iter().map(|p| p.d).collect();
        // a ring: some value's next one is another of the loop's values
        if !blk.phis.iter().any(|p| back(p).is_some_and(|v| v != p.d && phis.contains(&v))) {
            continue;
        }
        // what the block makes is read outside it only by the exit's phis
        let mut mine: HashSet<V> = phis.iter().copied().collect();
        for i in &blk.insts {
            mine.extend(defs(i));
        }
        let outside_ok = f.blocks.iter().enumerate().all(|(b, o)| {
            b == h
                || (o.insts.iter().all(|i| uses(i).iter().all(|u| !mine.contains(u)))
                    && term_uses(&o.term).iter().all(|u| !mine.contains(u))
                    && o.phis.iter().all(|ph| ph.args.iter().all(|(q, v)| !mine.contains(v) || (b == exit && *q == h))))
        });
        if !outside_ok {
            continue;
        }
        // the second copy: a phi there is what it would be next round
        let mut m: HashMap<V, V> = HashMap::new();
        for p in &f.blocks[h].phis {
            if let Some(v) = back(p) {
                m.insert(p.d, v);
            }
        }
        let h2 = f.new_block();
        let mut insts = vec![];
        for i in f.blocks[h].insts.clone() {
            let mut c = i;
            map_uses(&mut c, &mut |v| *m.get(&v).unwrap_or(&v));
            let nd = f.new_v();
            match &mut c {
                Inst::Const { d, .. } | Inst::Copy { d, .. } | Inst::Bin { d, .. } | Inst::Un { d, .. } | Inst::Cmp { d, .. } | Inst::FCmp { d, .. } | Inst::Load { d, .. } | Inst::LoadN { d, .. } | Inst::Lea { d, .. } => {
                    m.insert(*d, nd);
                    *d = nd;
                }
                _ => unreachable!(),
            }
            insts.push(c);
        }
        let mut term = f.blocks[h].term.clone();
        map_term_uses(&mut term, &mut |v| *m.get(&v).unwrap_or(&v));
        f.blocks[h2].insts = insts;
        f.blocks[h2].term = term;
        f.blocks[h2].preds = vec![h];
        // round one goes on to round two, which goes back
        for s in succs_mut(&mut f.blocks[h].term) {
            if *s == h {
                *s = h2;
            }
        }
        for p in &mut f.blocks[h].preds {
            if *p == h {
                *p = h2;
            }
        }
        for ph in &mut f.blocks[h].phis {
            for (q, v) in &mut ph.args {
                if *q == h {
                    *q = h2;
                    *v = *m.get(v).unwrap_or(v);
                }
            }
        }
        f.blocks[exit].preds.push(h2);
        for ph in &mut f.blocks[exit].phis {
            if let Some(&(_, v)) = ph.args.iter().find(|(q, _)| *q == h) {
                ph.args.push((h2, *m.get(&v).unwrap_or(&v)));
            }
        }
        any = true;
    }
    any
}

/// Euclid's loop (x, y = y, x % y until the remainder is 0): when x < y the
/// first remainder is just x, and the first round only swaps them, for a
/// whole divide (each one waits for the last, 10 to 26 cycles). So before
/// the loop, if 0 < x < y, it starts at round two with (y, x). When y is
/// never negative that's one unsigned compare: x - 1 < y - 1. Runs before
/// unroll_rotations (the swap comes in through one merge block, so the
/// loop still has two ways in).
pub fn skip_first_rem(f: &mut LFunc) -> bool {
    let nonneg = nonneg_values(f);
    let mut any = false;
    for h in 0..f.blocks.len() {
        let blk = &f.blocks[h];
        if blk.preds.len() != 2 || !blk.preds.contains(&h) || blk.phis.len() != 2 || blk.insts.len() != 1 {
            continue;
        }
        let Inst::Bin { d: t, op: Op2::SRem32, a: x, b: Opd::V(y) } = blk.insts[0] else { continue };
        let going = match blk.term {
            Term::Br { cc: Cc::Ne, a, b: Opd::I(0), t: to, .. } => a == t && to == h,
            Term::Br { cc: Cc::E, a, b: Opd::I(0), f: to, .. } => a == t && to == h,
            _ => false,
        };
        let pre = *blk.preds.iter().find(|&&p| p != h).unwrap();
        let arg = |v: V, from: B| blk.phis.iter().find(|p| p.d == v).and_then(|p| p.args.iter().find(|(q, _)| *q == from)).map(|(_, a)| *a);
        if !going || x == y || arg(x, h) != Some(y) || arg(y, h) != Some(t) {
            continue;
        }
        let (Some(x0), Some(y0)) = (arg(x, pre), arg(y, pre)) else { continue };
        if !nonneg.get(y0 as usize).copied().unwrap_or(false) {
            continue;
        }
        let (a, s, m) = (f.new_block(), f.new_block(), f.new_block());
        let (xm, ym, xs, ys) = (f.new_v(), f.new_v(), f.new_v(), f.new_v());
        for to in succs_mut(&mut f.blocks[pre].term) {
            if *to == h {
                *to = a;
            }
        }
        f.blocks[a].preds = vec![pre];
        f.blocks[a].insts = vec![Inst::Bin { d: xm, op: Op2::Add, a: x0, b: Opd::I(-1) }, Inst::Bin { d: ym, op: Op2::Add, a: y0, b: Opd::I(-1) }];
        f.blocks[a].term = Term::Br { cc: Cc::B, a: xm, b: Opd::V(ym), t: s, f: m, w32: true };
        f.blocks[s].preds = vec![a];
        f.blocks[s].term = Term::Jmp(m);
        f.blocks[m].preds = vec![a, s];
        f.blocks[m].phis = vec![Phi { d: xs, args: vec![(a, x0), (s, y0)] }, Phi { d: ys, args: vec![(a, y0), (s, x0)] }];
        f.blocks[m].term = Term::Jmp(h);
        let hb = &mut f.blocks[h];
        for p in &mut hb.preds {
            if *p == pre {
                *p = m;
            }
        }
        for ph in &mut hb.phis {
            let start = if ph.d == x { xs } else { ys };
            for (q, v) in &mut ph.args {
                if *q == pre {
                    *q = m;
                    *v = start;
                }
            }
        }
        any = true;
    }
    any
}

/// Values that are never negative, found optimistically: every merge is
/// taken to be one until a way into it shows otherwise. Remainders keep
/// their dividend's sign, so gcd's x and y (x % y feeding the next round)
/// come out as never negative, which nonneg_bounds can't show.
fn nonneg_values(f: &LFunc) -> Vec<bool> {
    let n = f.nv as usize;
    let order = rpo(f);
    let bounds = nonneg_bounds(f);
    // a value: always yes, always no, or yes if all of these are
    let mut yes = vec![false; n];
    let mut deps: Vec<(V, Vec<V>)> = vec![];
    for &b in &order {
        for ph in &f.blocks[b].phis {
            yes[ph.d as usize] = true;
            deps.push((ph.d, ph.args.iter().map(|&(_, a)| a).collect()));
        }
        for i in &f.blocks[b].insts {
            for d in defs(i) {
                if bounds.contains_key(&d) {
                    yes[d as usize] = true;
                    continue;
                }
                match i {
                    Inst::Copy { a, .. } | Inst::Bin { op: Op2::SRem | Op2::SRem32, a, .. } => {
                        yes[d as usize] = true;
                        deps.push((d, vec![*a]));
                    }
                    Inst::Bin { op: Op2::SDiv | Op2::SDiv32, a, b: Opd::V(b), .. } => {
                        yes[d as usize] = true;
                        deps.push((d, vec![*a, *b]));
                    }
                    Inst::Bin { op: Op2::SDiv | Op2::SDiv32, a, b: Opd::I(c), .. } if *c > 0 => {
                        yes[d as usize] = true;
                        deps.push((d, vec![*a]));
                    }
                    _ => {}
                }
            }
        }
    }
    loop {
        let mut changed = false;
        for (d, args) in &deps {
            if yes[*d as usize] && !bounds.contains_key(d) && !args.iter().all(|a| yes[*a as usize]) {
                yes[*d as usize] = false;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    yes
}

/// A branch comparing a never-negative value with a negative number (or
/// with 0 by < or >=) always goes the same way: the `y == -1` test before
/// each x / y, x % y can go when y can't be negative.
fn fold_sign_tests(f: &mut LFunc) -> bool {
    let mut todo = vec![];
    for (b, blk) in f.blocks.iter().enumerate() {
        if let Term::Br { cc, b: Opd::I(c), t, f: e, .. } = blk.term {
            if t != e && (c < 0 || (c == 0 && matches!(cc, Cc::L | Cc::Ge))) {
                todo.push(b);
            }
        }
    }
    if todo.is_empty() {
        return false;
    }
    let nonneg = nonneg_values(f);
    let mut any = false;
    for b in todo {
        let Term::Br { cc, a, b: Opd::I(c), t, f: e, .. } = f.blocks[b].term else { continue };
        if !nonneg[a as usize] {
            continue;
        }
        // a >= 0 > c (or a >= 0 = c for < and >=)
        let taken = match cc {
            Cc::E | Cc::L | Cc::Le if c < 0 => false,
            Cc::Ne | Cc::G | Cc::Ge if c < 0 => true,
            Cc::L => false,
            Cc::Ge => true,
            _ => continue,
        };
        let (keep, gone) = if taken { (t, e) } else { (e, t) };
        f.blocks[b].term = Term::Jmp(keep);
        drop_edge(f, b, gone);
        any = true;
    }
    any
}

fn drop_edge(f: &mut LFunc, from: B, to: B) {
    if let Some(i) = f.blocks[to].preds.iter().position(|p| *p == from) {
        f.blocks[to].preds.remove(i);
    }
    for ph in &mut f.blocks[to].phis {
        ph.args.retain(|(p, _)| *p != from);
    }
}

pub fn fold_branches(f: &mut LFunc) -> bool {
    let mut konst: HashMap<V, i64> = HashMap::new();
    let mut cmp_def: HashMap<V, (Cc, V, Opd)> = HashMap::new();
    for b in &f.blocks {
        for i in &b.insts {
            match i {
                Inst::Const { d, v } => {
                    konst.insert(*d, *v);
                }
                Inst::Cmp { d, cc, a, b, .. } => {
                    cmp_def.insert(*d, (*cc, *a, *b));
                }
                _ => {}
            }
        }
    }
    let mut changed = false;
    for bi in 0..f.blocks.len() {
        let term = f.blocks[bi].term.clone();
        match term {
            Term::Br { cc, a, b, t, f: fl, .. } => {
                let bv = match b {
                    Opd::I(c) => Some(c),
                    Opd::V(v) => konst.get(&v).copied(),
                };
                if let (Some(&ca), Some(cb)) = (konst.get(&a), bv) {
                    let (take, other) = if eval_cc(cc, ca, cb) { (t, fl) } else { (fl, t) };
                    f.blocks[bi].term = Term::Jmp(take);
                    drop_edge(f, bi, other);
                    changed = true;
                    continue;
                }
                if let (Opd::I(0), Cc::Ne | Cc::E) = (b, cc) {
                    if let Some(&(c2, x, y)) = cmp_def.get(&a) {
                        let c2 = if cc == Cc::E { invert(c2) } else { c2 };
                        f.blocks[bi].term = Term::Br { cc: c2, a: x, b: y, t, f: fl, w32: false };
                        changed = true;
                        continue;
                    }
                }
                if let (Opd::V(_), Some(c)) = (b, bv) {
                    f.blocks[bi].term = Term::Br { cc, a, b: Opd::I(c), t, f: fl, w32: false };
                    changed = true;
                }
            }
            Term::Table { v, lo, targets, other } => {
                if let Some(&c) = konst.get(&v) {
                    let i = c.wrapping_sub(lo);
                    let take = if i >= 0 && (i as usize) < targets.len() { targets[i as usize] } else { other };
                    let mut all: Vec<B> = targets.clone();
                    all.push(other);
                    all.sort();
                    all.dedup();
                    f.blocks[bi].term = Term::Jmp(take);
                    for s in all {
                        if s != take {
                            drop_edge(f, bi, s);
                        }
                    }
                    changed = true;
                }
            }
            _ => {}
        }
    }
    changed
}

/// A block that only tests a phi: predecessors that bring a known constant
/// jump straight to the side the test would pick (common after inlining a
/// function that returns true/false).
pub fn thread_const_phis(f: &mut LFunc) -> bool {
    let mut konst: HashMap<V, i64> = HashMap::new();
    let mut uses_n: HashMap<V, usize> = HashMap::new();
    for b in &f.blocks {
        for ph in &b.phis {
            for (_, a) in &ph.args {
                *uses_n.entry(*a).or_default() += 1;
            }
        }
        for i in &b.insts {
            if let Inst::Const { d, v } = i {
                konst.insert(*d, *v);
            }
            for u in uses(i) {
                *uses_n.entry(u).or_default() += 1;
            }
        }
        for u in term_uses(&b.term) {
            *uses_n.entry(u).or_default() += 1;
        }
    }
    let mut changed = false;
    for b in 1..f.blocks.len() {
        if !f.blocks[b].insts.is_empty() || f.blocks[b].phis.len() != 1 {
            continue;
        }
        let Term::Br { cc, a, b: Opd::I(c), t, f: fl, .. } = f.blocks[b].term else { continue };
        let pd = f.blocks[b].phis[0].d;
        if a != pd || t == b || fl == b {
            continue;
        }
        // the phi may only feed this test (and phis right after it)
        let in_targets: usize = [t, fl].iter().map(|&x| f.blocks[x].phis.iter().map(|ph| ph.args.iter().filter(|(p, v)| *p == b && *v == pd).count()).sum::<usize>()).sum();
        if uses_n.get(&pd).copied().unwrap_or(0) != 1 + in_targets {
            continue;
        }
        let args = f.blocks[b].phis[0].args.clone();
        for (p, v) in args {
            let Some(&k) = konst.get(&v) else { continue };
            let target = if eval_cc(cc, k, c) { t } else { fl };
            if p == b || f.blocks[target].preds.contains(&p) {
                continue;
            }
            retarget(&mut f.blocks[p].term, b, target);
            f.blocks[target].preds.push(p);
            for ph in &mut f.blocks[target].phis {
                if let Some(&(_, x)) = ph.args.iter().find(|(q, _)| *q == b) {
                    ph.args.push((p, if x == pd { v } else { x }));
                }
            }
            f.blocks[b].preds.retain(|q| *q != p);
            f.blocks[b].phis[0].args.retain(|(q, _)| *q != p);
            changed = true;
        }
    }
    changed
}

/// What's known of a value's lowest bit (0 even, 1 odd) from how it's
/// made, given what's known of its operands.
fn parity_of(i: &Inst, par: &HashMap<V, i64>) -> Option<(V, i64)> {
    let p = |v: &V| par.get(v).copied();
    let opd = |o: &Opd| match o {
        Opd::I(c) => Some(c & 1),
        Opd::V(v) => p(v),
    };
    match i {
        Inst::Const { d, v } => Some((*d, v & 1)),
        Inst::Copy { d, a } => p(a).map(|x| (*d, x)),
        Inst::Un { d, op, a } => match op {
            // (a sign extension keeps the low bit; -x has x's)
            Op1::Neg | Op1::Sx16 | Op1::Sx32 => p(a).map(|x| (*d, x)),
            Op1::Not => p(a).map(|x| (*d, x ^ 1)),
            _ => None,
        },
        Inst::Bin { d, op, a, b } => {
            let (pa, pb) = (p(a), opd(b));
            let r = match op {
                Op2::Add | Op2::Sub | Op2::Xor => pa.zip(pb).map(|(x, y)| x ^ y),
                Op2::Mul | Op2::And => match (pa, pb) {
                    (Some(0), _) | (_, Some(0)) => Some(0),
                    (Some(1), Some(1)) => Some(1),
                    _ => None,
                },
                Op2::Or => match (pa, pb) {
                    (Some(1), _) | (_, Some(1)) => Some(1),
                    (Some(0), Some(0)) => Some(0),
                    _ => None,
                },
                Op2::Shl => matches!(b, Opd::I(c) if *c >= 1).then_some(0),
                _ => None,
            };
            r.map(|x| (*d, x))
        }
        // base + index * scale + disp
        Inst::Lea { d, addr: Addr { base: Base::Idx(b, x, sc), disp } } => {
            let px = if sc % 2 == 0 { Some(0) } else { p(x) };
            p(b).zip(px).map(|(y, z)| (*d, y ^ z ^ (*disp as i64 & 1)))
        }
        Inst::Lea { d, addr: Addr { base: Base::Val(b), disp } } => p(b).map(|y| (*d, y ^ (*disp as i64 & 1))),
        _ => None,
    }
}

/// A branch whose outcome is known along one way into its block (a
/// constant, or an even number compared with an odd one: the x != 1 after
/// x = 3 * x + 1 for an odd x in collatz) goes straight to that outcome:
/// the block's few pure instructions are copied into that predecessor. Only
/// when what the block makes is used through its successors' phis, or
/// past its other successor that only it leads to.
pub fn thread_known(f: &mut LFunc) -> bool {
    let order = rpo(f);
    let idom = dominators(f, &order);
    // the low bits known from how values are made
    let mut par: HashMap<V, i64> = HashMap::new();
    let mut konst: HashMap<V, i64> = HashMap::new();
    for _ in 0..3 {
        for &b in &order {
            for ph in &f.blocks[b].phis {
                let ps: Vec<Option<i64>> = ph.args.iter().map(|(_, v)| par.get(v).copied()).collect();
                if let Some(Some(x)) = ps.first() {
                    if ps.iter().all(|q| *q == Some(*x)) {
                        par.insert(ph.d, *x);
                    }
                }
            }
            for i in &f.blocks[b].insts {
                if let Inst::Const { d, v } = i {
                    konst.insert(*d, *v);
                }
                if let Some((d, x)) = parity_of(i, &par) {
                    par.insert(d, x);
                }
            }
        }
    }
    // who uses what, and where
    let mut used_in: HashMap<V, Vec<B>> = HashMap::new();
    let mut phi_uses: HashMap<V, Vec<(B, B)>> = HashMap::new();
    for (bi, blk) in f.blocks.iter().enumerate() {
        for ph in &blk.phis {
            for (pb, v) in &ph.args {
                phi_uses.entry(*v).or_default().push((bi, *pb));
            }
        }
        for i in &blk.insts {
            for u in uses(i) {
                used_in.entry(u).or_default().push(bi);
            }
        }
        for u in term_uses(&blk.term) {
            used_in.entry(u).or_default().push(bi);
        }
    }
    let mut changed = false;
    for b in 1..f.blocks.len() {
        let Term::Br { cc, a, b: Opd::I(c), t, f: fl, .. } = f.blocks[b].term else { continue };
        if !matches!(cc, Cc::E | Cc::Ne) || t == b || fl == b || f.blocks[b].insts.len() > 6 {
            continue;
        }
        if !f.blocks[b].phis.iter().any(|ph| ph.d == a) {
            continue;
        }
        let pure = f.blocks[b].insts.iter().all(|i| match i {
            Inst::Bin { op, .. } => !matches!(op, Op2::SDiv | Op2::SRem | Op2::UDiv | Op2::URem | Op2::SDiv32 | Op2::SRem32 | Op2::UDiv32 | Op2::URem32),
            Inst::Const { .. } | Inst::Copy { .. } | Inst::Un { .. } | Inst::Cmp { .. } | Inst::Lea { .. } => true,
            _ => false,
        });
        if !pure {
            continue;
        }
        let made: Vec<V> = f.blocks[b].phis.iter().map(|ph| ph.d).chain(f.blocks[b].insts.iter().flat_map(defs)).collect();
        for p in f.blocks[b].preds.clone() {
            if p == b || !matches!(f.blocks[p].term, Term::Jmp(x) if x == b) {
                continue;
            }
            let Some(&(_, vp)) = f.blocks[b].phis.iter().find(|ph| ph.d == a).and_then(|ph| ph.args.iter().find(|(q, _)| *q == p)) else { continue };
            // what p knows: the branch into it on x & 1, then its own work
            let mut local = par.clone();
            if let [q] = f.blocks[p].preds[..] {
                if let Term::Br { cc: qc, a: qa, b: Opd::I(0), t: qt, f: qf, .. } = f.blocks[q].term {
                    if matches!(qc, Cc::E | Cc::Ne) && qt != qf {
                        let and1 = f.blocks.iter().flat_map(|bk| bk.insts.iter()).find_map(|i| match i {
                            Inst::Bin { d, op: Op2::And, a: x, b: Opd::I(1) } if *d == qa => Some(*x),
                            _ => None,
                        });
                        if let Some(x) = and1 {
                            // the low bit is 0 on E's true way and Ne's false way
                            let zero = (p == qt) == (qc == Cc::E);
                            local.insert(x, if zero { 0 } else { 1 });
                            for i in &f.blocks[p].insts {
                                if let Some((d, y)) = parity_of(i, &local) {
                                    local.insert(d, y);
                                }
                            }
                        }
                    }
                }
            }
            let ne = match (konst.get(&vp), local.get(&vp)) {
                (Some(&k), _) => k != c,
                (None, Some(&y)) if y != (c & 1) => true,
                _ => continue,
            };
            let s = if (cc == Cc::Ne) == ne { t } else { fl };
            let o = if s == t { fl } else { t };
            if s == b || f.blocks[s].preds.contains(&p) {
                continue;
            }
            // b's values: only through phis, or past o that only b leads to
            let o_only_b = f.blocks[o].preds == [b] && o != s;
            let fine = made.iter().all(|v| {
                used_in.get(v).map(|bs| bs.iter().all(|&ub| ub == b || (o_only_b && dominates(&idom, o, ub)))).unwrap_or(true)
                    && phi_uses.get(v).map(|ps| ps.iter().all(|&(ub, pb)| pb == b || (o_only_b && dominates(&idom, o, ub)))).unwrap_or(true)
            });
            if !fine {
                continue;
            }
            // b's work, copied into p with p's values for b's phis
            let mut vmap: HashMap<V, V> = HashMap::new();
            for ph in &f.blocks[b].phis {
                if let Some(&(_, v)) = ph.args.iter().find(|(q, _)| *q == p) {
                    vmap.insert(ph.d, v);
                }
            }
            let mut copies = vec![];
            for i in f.blocks[b].insts.clone() {
                let mut ni = i.clone();
                map_uses(&mut ni, &mut |v| vmap.get(&v).copied().unwrap_or(v));
                for d in defs(&i) {
                    let nd = f.new_v();
                    vmap.insert(d, nd);
                }
                match &mut ni {
                    Inst::Const { d, .. } | Inst::Copy { d, .. } | Inst::Bin { d, .. } | Inst::Un { d, .. } | Inst::Cmp { d, .. } | Inst::Lea { d, .. } => {
                        *d = vmap[d];
                    }
                    _ => {}
                }
                copies.push(ni);
            }
            f.blocks[p].insts.extend(copies);
            f.blocks[p].term = Term::Jmp(s);
            for ph in &mut f.blocks[s].phis {
                if let Some(&(_, x)) = ph.args.iter().find(|(q, _)| *q == b) {
                    ph.args.push((p, vmap.get(&x).copied().unwrap_or(x)));
                }
            }
            f.blocks[s].preds.push(p);
            f.blocks[b].preds.retain(|q| *q != p);
            for ph in &mut f.blocks[b].phis {
                ph.args.retain(|(q, _)| *q != p);
            }
            changed = true;
            // one change a block a round: the maps above are stale now
            break;
        }
        if changed {
            break;
        }
    }
    changed
}

fn retarget(t: &mut Term, from: B, to: B) {
    for s in succs_mut(t) {
        if *s == from {
            *s = to;
        }
    }
}

pub fn merge_blocks(f: &mut LFunc) -> bool {
    let mut changed = false;
    let r = reachable(f);
    for b in 0..f.blocks.len() {
        if !r[b] {
            continue;
        }
        // a block that only jumps on: send its predecessors straight on
        if b != 0 && f.blocks[b].insts.is_empty() && f.blocks[b].phis.is_empty() {
            if let Term::Jmp(c) = f.blocks[b].term {
                if c != b && f.blocks[c].phis.is_empty() {
                    let preds = f.blocks[b].preds.clone();
                    if preds.iter().all(|p| !f.blocks[c].preds.contains(p)) && !preds.is_empty() {
                        for p in &preds {
                            retarget(&mut f.blocks[*p].term, b, c);
                        }
                        f.blocks[c].preds.retain(|p| *p != b);
                        f.blocks[c].preds.extend(preds);
                        clear_block(&mut f.blocks[b]);
                        changed = true;
                        continue;
                    }
                }
            }
        }
        // straight-line pair: b always goes to s and s only comes from b
        loop {
            let Term::Jmp(s) = f.blocks[b].term else { break };
            if s == b || s == 0 || f.blocks[s].preds != [b] || !f.blocks[s].phis.is_empty() {
                break;
            }
            let moved = std::mem::take(&mut f.blocks[s].insts);
            let term = std::mem::replace(&mut f.blocks[s].term, Term::Unreachable);
            f.blocks[s].preds.clear();
            f.blocks[b].insts.extend(moved);
            let mut seen = vec![];
            for x in succs(&term) {
                if seen.contains(&x) {
                    continue;
                }
                seen.push(x);
                for p in &mut f.blocks[x].preds {
                    if *p == s {
                        *p = b;
                    }
                }
                for ph in &mut f.blocks[x].phis {
                    for (p, _) in &mut ph.args {
                        if *p == s {
                            *p = b;
                        }
                    }
                }
            }
            f.blocks[b].term = term;
            changed = true;
        }
    }
    changed
}

// ---------- dead code ----------

pub fn dce(f: &mut LFunc) -> bool {
    let mut changed = false;
    loop {
        let mut used: HashSet<V> = HashSet::new();
        for b in &f.blocks {
            for ph in &b.phis {
                for (_, a) in &ph.args {
                    if *a != ph.d {
                        used.insert(*a);
                    }
                }
            }
            for i in &b.insts {
                used.extend(uses(i));
            }
            used.extend(term_uses(&b.term));
        }
        let mut removed = false;
        for b in &mut f.blocks {
            let n = b.insts.len() + b.phis.len();
            b.phis.retain(|ph| used.contains(&ph.d));
            b.insts.retain(|i| !(is_pure(i) && defs(i).iter().all(|d| !used.contains(d))));
            removed |= n != b.insts.len() + b.phis.len();
        }
        if !removed {
            break;
        }
        changed = true;
    }
    changed
}

// ---------- loop-invariant code motion ----------

/// Immediate dominators (Cooper, Harvey and Kennedy), indexed by block.
pub fn dominators(f: &LFunc, order: &[B]) -> Vec<Option<B>> {
    let mut num = vec![usize::MAX; f.blocks.len()];
    for (i, &b) in order.iter().enumerate() {
        num[b] = i;
    }
    let mut idom: Vec<Option<B>> = vec![None; f.blocks.len()];
    idom[0] = Some(0);
    let mut changed = true;
    while changed {
        changed = false;
        for &b in order.iter().skip(1) {
            let mut new: Option<B> = None;
            for &p in &f.blocks[b].preds {
                if idom[p].is_none() {
                    continue;
                }
                new = Some(match new {
                    None => p,
                    Some(mut x) => {
                        let mut y = p;
                        while x != y {
                            while num[x] > num[y] {
                                x = idom[x].unwrap();
                            }
                            while num[y] > num[x] {
                                y = idom[y].unwrap();
                            }
                        }
                        x
                    }
                });
            }
            if new.is_some() && idom[b] != new {
                idom[b] = new;
                changed = true;
            }
        }
    }
    idom
}

pub(crate) fn dominates(idom: &[Option<B>], a: B, mut b: B) -> bool {
    loop {
        if a == b {
            return true;
        }
        match idom[b] {
            Some(p) if p != b => b = p,
            _ => return false,
        }
    }
}

fn hoistable(i: &Inst) -> bool {
    match i {
        Inst::Bin { op, b, .. } => match op {
            Op2::SDiv | Op2::SRem | Op2::SDiv32 | Op2::SRem32 => matches!(b, Opd::I(c) if *c != 0 && *c != -1),
            Op2::UDiv | Op2::URem | Op2::UDiv32 | Op2::URem32 => matches!(b, Opd::I(c) if *c != 0),
            _ => true,
        },
        Inst::Un { .. } | Inst::Cmp { .. } => true,
        Inst::Const { v, .. } => *v < i32::MIN as i64 || *v > i32::MAX as i64,
        _ => false,
    }
}

/// A load of the word at offset 0 of a heap block (a list's length).
fn is_header_load(i: &Inst) -> bool {
    matches!(i, Inst::Load { addr: Addr { base: Base::Val(_), disp: 0 }, .. })
}

/// Could this change the word at offset 0 of some heap block?
fn writes_header(i: &Inst) -> bool {
    match i {
        Inst::Call { .. } => true,
        Inst::Store { addr, .. } | Inst::StoreN { addr, .. } | Inst::VStoreF { addr, .. } => addr.disp == 0,
        _ => false,
    }
}

/// Natural loops as (header, blocks in the loop), innermost first.
fn natural_loops(f: &LFunc, order: &[B], idom: &[Option<B>]) -> Vec<(B, HashSet<B>)> {
    let mut loops: HashMap<B, HashSet<B>> = HashMap::new();
    for &s in order {
        for h in succs(&f.blocks[s].term) {
            if idom[h].is_some() && dominates(idom, h, s) {
                let body = loops.entry(h).or_insert_with(|| HashSet::from([h]));
                let mut stack = vec![s];
                while let Some(x) = stack.pop() {
                    if body.insert(x) {
                        stack.extend(f.blocks[x].preds.iter().copied());
                    }
                }
            }
        }
    }
    let mut list: Vec<(B, HashSet<B>)> = loops.into_iter().collect();
    list.sort_by_key(|(h, body)| (body.len(), *h));
    list
}

pub fn licm(f: &mut LFunc) -> bool {
    let order = rpo(f);
    let idom = dominators(f, &order);
    let mut list = natural_loops(f, &order, &idom);
    let mut changed = false;
    for li in 0..list.len() {
        let (h, body) = list[li].clone();
        let outside: Vec<B> = f.blocks[h].preds.iter().copied().filter(|p| !body.contains(p)).collect();
        if outside.is_empty() {
            continue;
        }
        // where every value is defined
        let mut def_block: HashMap<V, B> = HashMap::new();
        for (bi, b) in f.blocks.iter().enumerate() {
            for ph in &b.phis {
                def_block.insert(ph.d, bi);
            }
            for i in &b.insts {
                for d in defs(i) {
                    def_block.insert(d, bi);
                }
            }
        }
        let mut hoisted: Vec<Inst> = vec![];
        let mut moved: HashSet<V> = HashSet::new();
        let body_order: Vec<B> = order.iter().copied().filter(|b| body.contains(b)).collect();
        // a list's length (or a struct's first field) can't change in a loop
        // with no call and no store at offset 0 of anything: its load can
        // go before the loop (item stores land past a list's header, and
        // blocks don't overlap)
        let headers_stay = body_order.iter().all(|&b| f.blocks[b].insts.iter().all(|i| !writes_header(i)));
        for &b in &body_order {
            let insts = std::mem::take(&mut f.blocks[b].insts);
            let mut keep = vec![];
            for i in insts {
                let invariant = (hoistable(&i) || (headers_stay && is_header_load(&i)))
                    && uses(&i).iter().all(|u| moved.contains(u) || def_block.get(u).map(|db| !body.contains(db)).unwrap_or(true));
                if invariant {
                    moved.extend(defs(&i));
                    hoisted.push(i);
                } else {
                    keep.push(i);
                }
            }
            f.blocks[b].insts = keep;
        }
        if hoisted.is_empty() {
            continue;
        }
        changed = true;
        let pre = preheader(f, h, &outside);
        f.blocks[pre].insts.extend(hoisted);
        // the preheader sits inside every loop around this one
        for (oh, ob) in list.iter_mut().skip(li + 1) {
            if *oh != h && ob.contains(&h) {
                ob.insert(pre);
            }
        }
    }
    changed
}

/// A block that runs right before the loop, outside it.
fn preheader(f: &mut LFunc, h: B, outside: &[B]) -> B {
    if outside.len() == 1 {
        let p = outside[0];
        if matches!(f.blocks[p].term, Term::Jmp(x) if x == h) {
            return p;
        }
    }
    let pre = f.new_block();
    for &p in outside {
        retarget(&mut f.blocks[p].term, h, pre);
    }
    f.blocks[pre].preds = outside.to_vec();
    f.blocks[pre].term = Term::Jmp(h);
    f.blocks[h].preds.retain(|p| !outside.contains(p));
    f.blocks[h].preds.push(pre);
    let phis = std::mem::take(&mut f.blocks[h].phis);
    let mut new_phis = vec![];
    let mut pre_phis = vec![];
    for mut ph in phis {
        let (out, inn): (Vec<(B, V)>, Vec<(B, V)>) = ph.args.iter().copied().partition(|(p, _)| outside.contains(p));
        let v = if out.len() == 1 || out.iter().all(|(_, v)| *v == out[0].1) {
            out[0].1
        } else {
            let d = f.new_v();
            pre_phis.push(Phi { d, args: out });
            d
        };
        ph.args = inn;
        ph.args.push((pre, v));
        new_phis.push(ph);
    }
    f.blocks[h].phis = new_phis;
    f.blocks[pre].phis = pre_phis;
    pre
}

// ---------- inlining ----------

fn size(f: &LFunc) -> usize {
    f.blocks.iter().map(|b| b.insts.iter().filter(|i| !matches!(i, Inst::Const { .. } | Inst::Param { .. })).count() + 1).sum()
}

pub fn calls_fns(f: &LFunc) -> bool {
    f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i, Inst::Call { f: Callee::Fn(_), .. })))
}

/// Can calls to this function be replaced by its body?
pub fn inlinable(f: &LFunc) -> bool {
    !calls_fns(f) && size(f) <= 40
}

/// Nested loops that each sum into their own total, added up at the end
/// (fib after its copies of itself: `acc0 += acc1 + n`), sum into one: the
/// inner total starts at the outer one instead of 0, and the outer add goes.
/// Fewer values stay alive across calls, so they fit in registers. Only for
/// plain 64-bit adds (after narrow), which give the same bits in any order.
pub fn forward_sums(f: &mut LFunc) -> bool {
    let order = rpo(f);
    let idom = dominators(f, &order);
    let n = f.nv as usize;
    let mut def_block = vec![usize::MAX; n];
    let mut def: Vec<Option<(B, usize)>> = vec![None; n];
    let mut uses_of: Vec<Vec<V>> = vec![vec![]; n];
    let mut phi_uses = vec![0usize; n];
    let mut term_use = vec![false; n];
    for &b in &order {
        for ph in &f.blocks[b].phis {
            def_block[ph.d as usize] = b;
            for &(_, a) in &ph.args {
                phi_uses[a as usize] += 1;
            }
        }
        for (k, i) in f.blocks[b].insts.iter().enumerate() {
            for d in defs(i) {
                def_block[d as usize] = b;
                def[d as usize] = Some((b, k));
            }
            match defs(i).first() {
                Some(d) => {
                    for u in uses(i) {
                        uses_of[u as usize].push(*d);
                    }
                }
                // read by a store or a call that gives nothing back: that
                // value stays as it is
                None => {
                    for u in uses(i) {
                        term_use[u as usize] = true;
                    }
                }
            }
        }
        for u in term_uses(&f.blocks[b].term) {
            term_use[u as usize] = true;
        }
    }
    let add_of = |v: V| -> Option<(V, Opd)> {
        let (b, k) = def[v as usize]?;
        match &f.blocks[b].insts[k] {
            Inst::Bin { op: Op2::Add, a, b, .. } => Some((*a, *b)),
            _ => None,
        }
    };
    let is_zero = |v: V| matches!(def[v as usize].map(|(b, k)| &f.blocks[b].insts[k]), Some(Inst::Const { v: 0, .. }));
    let only_use = |v: V| -> Option<V> {
        if phi_uses[v as usize] == 0 && !term_use[v as usize] && uses_of[v as usize].len() == 1 {
            Some(uses_of[v as usize][0])
        } else {
            None
        }
    };
    // (phi block, phi, its 0, the outer total, the add that goes)
    let mut changes: Vec<(B, V, V, V, V)> = vec![];
    for &h in &order {
        for ph in &f.blocks[h].phis {
            let p = ph.d;
            if ph.args.len() != 2 {
                continue;
            }
            // starts at 0 from outside the loop; inside it only grows by adds
            let Some(&(pre, zero)) = ph.args.iter().find(|(_, a)| is_zero(*a)) else { continue };
            let Some(&(_, upd)) = ph.args.iter().find(|(_, a)| *a != zero) else { continue };
            if phi_uses[p as usize] != 0 || term_use[p as usize] || uses_of[p as usize].len() != 2 {
                continue;
            }
            match add_of(upd) {
                Some((a, Opd::V(b))) if (a == p) != (b == p) => {}
                _ => continue,
            }
            if !uses_of[p as usize].contains(&upd) || phi_uses[upd as usize] != 1 || !uses_of[upd as usize].is_empty() || term_use[upd as usize] {
                continue;
            }
            // read once more, after the loop: e = p + q, and e only goes
            // into t = x + e
            let Some(&e) = uses_of[p as usize].iter().find(|&&u| u != upd) else { continue };
            match add_of(e) {
                Some((a, Opd::V(b))) if (a == p) != (b == p) => {}
                _ => continue,
            }
            let Some(t) = only_use(e) else { continue };
            let Some((ta, Opd::V(tb))) = add_of(t) else { continue };
            let x = if tb == e && ta != e {
                ta
            } else if ta == e && tb != e {
                tb
            } else {
                continue;
            };
            // x has to exist where the loop starts
            let xb = def_block[x as usize];
            if xb == usize::MAX || !dominates(&idom, xb, pre) {
                continue;
            }
            changes.push((h, p, zero, x, t));
        }
    }
    let any = !changes.is_empty();
    for (h, p, zero, x, t) in changes {
        for ph in &mut f.blocks[h].phis {
            if ph.d == p {
                for (_, a) in &mut ph.args {
                    if *a == zero {
                        *a = x;
                    }
                }
            }
        }
        let (tb, tk) = def[t as usize].unwrap();
        let Inst::Bin { a, b, .. } = f.blocks[tb].insts[tk].clone() else { unreachable!() };
        let e = if a == x { match b { Opd::V(v) => v, _ => unreachable!() } } else { a };
        f.blocks[tb].insts[tk] = Inst::Copy { d: t, a: e };
    }
    any
}

/// `h = h * 31 + i` in a loop is (h << 5) - h + i: three steps that each
/// wait for the one before, and the next round waits for all of them.
/// Adds and subtracts give the same bits in any order (they wrap), so a
/// sum is put together again with the terms that are ready first going
/// first: (h << 5) + (i - h) is two steps. Only when that's shorter. Runs
/// after narrow, whose extensions would split the sums.
pub fn shorten_chains(f: &mut LFunc) -> bool {
    let mut reads = vec![0u32; f.nv as usize];
    for blk in &f.blocks {
        for i in &blk.insts {
            for u in uses(i) {
                reads[u as usize] += 1;
            }
        }
        for u in term_uses(&blk.term) {
            reads[u as usize] += 1;
        }
        for ph in &blk.phis {
            for &(_, a) in &ph.args {
                reads[a as usize] += 1;
            }
        }
    }
    let mut any = false;
    for b in 0..f.blocks.len() {
        any |= shorten_block(f, b, &reads);
    }
    any
}

/// `n % d == 0` in a loop that tries one d after another: nothing waits
/// for one remainder before the next can start, so what counts is how many
/// divides the CPU gets through, and its double divider is faster at that
/// than idiv (5 cycles a divide on Zen 4, 4 on Intel, against ~6). Every
/// 32-bit whole number is exact as a double, and the double quotient cut
/// toward zero is exactly idiv's (it's never within half a unit of the next
/// whole number), so x / y and x % y on ints whose result doesn't go round
/// the loop (into a phi) use it. idiv stays where a round waits for the
/// last one (gcd): there the double way's extra steps would be slower.
pub fn float_divides(f: &mut LFunc) -> bool {
    let order = rpo(f);
    let idom = dominators(f, &order);
    let loops = natural_loops(f, &order, &idom);
    // who reads each value
    let mut readers: HashMap<V, Vec<V>> = HashMap::new();
    let mut to_phi: HashSet<V> = HashSet::new();
    for blk in &f.blocks {
        for i in &blk.insts {
            for u in uses(i) {
                readers.entry(u).or_default().extend(defs(i));
            }
        }
        for ph in &blk.phis {
            for &(_, a) in &ph.args {
                to_phi.insert(a);
            }
        }
    }
    let mut todo = vec![];
    for (h, body) in &loops {
        let _ = h;
        for &b in body {
            for (k, i) in f.blocks[b].insts.iter().enumerate() {
                let Inst::Bin { d, op: Op2::SDiv32 | Op2::SRem32 | Op2::UDiv32 | Op2::URem32, b: Opd::V(_), .. } = i else { continue };
                // everything worked out from d, and whether any of it goes
                // into a phi
                let mut seen = HashSet::from([*d]);
                let mut stack = vec![*d];
                let mut carried = false;
                while let Some(v) = stack.pop() {
                    if to_phi.contains(&v) {
                        carried = true;
                        break;
                    }
                    for &r in readers.get(&v).map(|r| r.as_slice()).unwrap_or(&[]) {
                        if seen.insert(r) {
                            stack.push(r);
                        }
                    }
                }
                if !carried && !todo.contains(&(b, k)) {
                    todo.push((b, k));
                }
            }
        }
    }
    // later places in a block first, so earlier ones keep their place
    todo.sort_by(|x, y| y.cmp(x));
    for &(b, k) in &todo {
        let Inst::Bin { d, op, a, b: Opd::V(y) } = f.blocks[b].insts[k].clone() else { unreachable!() };
        let signed = matches!(op, Op2::SDiv32 | Op2::SRem32);
        let wide = if signed { Op1::Sx32 } else { Op1::Zx32 };
        let (a64, y64, fa, fy, fq) = (f.new_v(), f.new_v(), f.new_v(), f.new_v(), f.new_v());
        let mut seq = vec![
            Inst::Un { d: a64, op: wide, a },
            Inst::Un { d: y64, op: wide, a: y },
            Inst::Un { d: fa, op: Op1::I2F, a: a64 },
            Inst::Un { d: fy, op: Op1::I2F, a: y64 },
            Inst::Bin { d: fq, op: Op2::FDiv, a: fa, b: Opd::V(fy) },
        ];
        if matches!(op, Op2::SDiv32 | Op2::UDiv32) {
            seq.push(Inst::Un { d, op: Op1::F2I, a: fq });
        } else {
            let (q, qy) = (f.new_v(), f.new_v());
            seq.push(Inst::Un { d: q, op: Op1::F2I, a: fq });
            seq.push(Inst::Bin { d: qy, op: Op2::Mul, a: q, b: Opd::V(y64) });
            seq.push(Inst::Bin { d, op: Op2::Sub, a: a64, b: Opd::V(qy) });
        }
        f.blocks[b].insts.splice(k..k + 1, seq);
    }
    !todo.is_empty()
}

/// One term of a sum: subtracted or not, the value, when it's ready.
type Term3 = (bool, V, u32);

fn shorten_block(f: &mut LFunc, b: B, reads: &[u32]) -> bool {
    let insts = &f.blocks[b].insts;
    let mut at: HashMap<V, usize> = HashMap::new();
    let mut ready: HashMap<V, u32> = HashMap::new();
    for (k, i) in insts.iter().enumerate() {
        let late = uses(i).iter().map(|u| ready.get(u).copied().unwrap_or(0)).max().unwrap_or(0);
        let cost = match i {
            Inst::Bin { op: Op2::Mul | Op2::MulHiS | Op2::MulHiU, .. } => 3,
            Inst::Bin { op: Op2::SDiv | Op2::SRem | Op2::UDiv | Op2::URem | Op2::SDiv32 | Op2::SRem32 | Op2::UDiv32 | Op2::URem32, .. } => 12,
            Inst::Load { .. } | Inst::LoadN { .. } => 4,
            _ => 1,
        };
        for d in defs(i) {
            at.insert(d, k);
            ready.insert(d, late + cost);
        }
    }
    let sum_at = |v: V| -> Option<usize> { at.get(&v).copied().filter(|&k| matches!(insts[k], Inst::Bin { op: Op2::Add | Op2::Sub, .. })) };
    // a sum read only by a later sum of the block is part of that one
    let mut inner: HashSet<V> = HashSet::new();
    for i in insts {
        if let Inst::Bin { op: Op2::Add | Op2::Sub, a, b, .. } = i {
            for v in [Some(*a), if let Opd::V(v) = b { Some(*v) } else { None }].into_iter().flatten() {
                if reads[v as usize] == 1 && sum_at(v).is_some() {
                    inner.insert(v);
                }
            }
        }
    }
    // root's place -> what goes there; places that go
    let mut plans: HashMap<usize, Vec<Inst>> = HashMap::new();
    let mut gone: HashSet<usize> = HashSet::new();
    let mut fresh = f.nv;
    for (k, i) in insts.iter().enumerate() {
        let Inst::Bin { d: root, op: Op2::Add | Op2::Sub, .. } = i else { continue };
        if inner.contains(root) {
            continue;
        }
        // the terms
        let mut terms: Vec<Term3> = vec![];
        let mut konst: i64 = 0;
        let mut parts = vec![];
        let mut todo = vec![(false, *root)];
        while let Some((neg, v)) = todo.pop() {
            let Some(j) = sum_at(v).filter(|_| v == *root || inner.contains(&v)) else {
                terms.push((neg, v, ready.get(&v).copied().unwrap_or(0)));
                continue;
            };
            parts.push(j);
            let Inst::Bin { op, a, b, .. } = &insts[j] else { unreachable!() };
            todo.push((neg, *a));
            let nb = neg != (*op == Op2::Sub);
            match b {
                Opd::V(x) => todo.push((nb, *x)),
                Opd::I(c) => konst = if nb { konst.wrapping_sub(*c) } else { konst.wrapping_add(*c) },
            }
        }
        if terms.len() < 2 || terms.len() > 16 || !terms.iter().any(|t| !t.0) || i32::try_from(konst).is_err() {
            continue;
        }
        // put together: the constant into the earliest term, then the two
        // earliest each time
        terms.sort_by_key(|t| t.2);
        let mut seq = vec![];
        let new_v = |fresh: &mut u32| {
            *fresh += 1;
            *fresh - 1
        };
        if konst != 0 {
            let (neg, v, r) = terms[0];
            let d = new_v(&mut fresh);
            // -(v - c) = -v + c
            seq.push(Inst::Bin { d, op: if neg { Op2::Sub } else { Op2::Add }, a: v, b: Opd::I(konst) });
            terms[0] = (neg, d, r + 1);
        }
        while terms.len() > 1 {
            terms.sort_by_key(|t| t.2);
            let (n1, x, r1) = terms.remove(0);
            let (n2, y, r2) = terms.remove(0);
            let d = new_v(&mut fresh);
            let (inst, neg) = match (n1, n2) {
                (false, false) => (Inst::Bin { d, op: Op2::Add, a: x, b: Opd::V(y) }, false),
                (false, true) => (Inst::Bin { d, op: Op2::Sub, a: x, b: Opd::V(y) }, false),
                (true, false) => (Inst::Bin { d, op: Op2::Sub, a: y, b: Opd::V(x) }, false),
                (true, true) => (Inst::Bin { d, op: Op2::Add, a: x, b: Opd::V(y) }, true),
            };
            seq.push(inst);
            terms.push((neg, d, r1.max(r2) + 1));
        }
        let (neg, last, r) = terms[0];
        if neg || r >= ready[root] {
            fresh -= seq.len() as u32;
            continue;
        }
        // the last one makes the root's own value
        if let Some(Inst::Bin { d, .. }) = seq.last_mut() {
            *d = *root;
        }
        let _ = last;
        fresh -= 1;
        gone.extend(parts.iter().copied().filter(|&j| j != k));
        plans.insert(k, seq);
    }
    if plans.is_empty() {
        return false;
    }
    f.nv = fresh;
    let old = std::mem::take(&mut f.blocks[b].insts);
    let mut out = Vec::with_capacity(old.len());
    for (k, i) in old.into_iter().enumerate() {
        if let Some(seq) = plans.remove(&k) {
            out.extend(seq);
        } else if !gone.contains(&k) {
            out.push(i);
        }
    }
    f.blocks[b].insts = out;
    true
}

/// How many copies of itself a small recursive function gets.
pub const SELF_DEPTH: usize = 3;

/// A small function that still calls itself once (after the tail-call
/// rewrite) gets a copy of `base` (itself, before any copies) at that call:
/// each copy means fewer calls.
pub fn inline_self(f: &mut LFunc, me: usize, base: &LFunc) -> bool {
    let mut sites = vec![];
    for (b, blk) in f.blocks.iter().enumerate() {
        for (i, inst) in blk.insts.iter().enumerate() {
            if let Inst::Call { f: Callee::Fn(id), .. } = inst {
                if *id == me {
                    sites.push((b, i));
                }
            }
        }
    }
    if sites.len() != 1 || size(base) > 40 || size(f) > 400 {
        return false;
    }
    let (b, i) = sites[0];
    inline_at(f, b, i, base);
    true
}

/// A function that starts by checking for an easy case and returns it
/// right away (`if n < 2 { return n }`) gets a small copy of just that: the
/// check, the easy return, and a call of the whole function for the rest.
/// Copied into a caller, the easy case needs no call at all (fib's leaves
/// are half of its calls). Made from the function before the tail-call
/// rewrite, which moves the check into a loop.
pub fn easy_stub(callee: &LFunc, id: usize) -> Option<LFunc> {
    let cheap = |i: &Inst| match i {
        Inst::Param { .. } | Inst::Const { .. } | Inst::Copy { .. } | Inst::Un { .. } | Inst::Cmp { .. } => true,
        // a division can fault; it stays in the function
        Inst::Bin { op, .. } => !matches!(op, Op2::SDiv | Op2::SRem | Op2::UDiv | Op2::URem | Op2::SDiv32 | Op2::SRem32 | Op2::UDiv32 | Op2::URem32),
        _ => false,
    };
    let b0 = callee.blocks.first()?;
    if !b0.phis.is_empty() || b0.insts.len() > 12 || !b0.insts.iter().all(cheap) {
        return None;
    }
    let Term::Br { t, f: other, .. } = b0.term else { return None };
    let easy = [t, other].into_iter().find(|&e| {
        let blk = &callee.blocks[e];
        e != 0 && blk.phis.is_empty() && blk.preds == [0] && blk.insts.len() <= 8 && blk.insts.iter().all(cheap) && matches!(blk.term, Term::Ret(_))
    })?;
    let slow = if easy == t { other } else { t };
    if slow == easy {
        return None;
    }
    let mut params: Vec<(u32, V)> = b0.insts.iter().filter_map(|i| if let Inst::Param { d, idx } = i { Some((*idx, *d)) } else { None }).collect();
    params.sort_unstable();
    if params.len() as u32 != callee.param_words || params.iter().enumerate().any(|(k, p)| p.0 != k as u32) {
        return None;
    }
    let Term::Ret(vals) = &callee.blocks[easy].term else { return None };
    let mut s = callee.clone();
    let c = s.new_block();
    let rets: Vec<V> = (0..vals.len()).map(|_| s.new_v()).collect();
    s.blocks[c].insts.push(Inst::Call { rets: rets.clone(), f: Callee::Fn(id), args: params.iter().map(|p| p.1).collect() });
    s.blocks[c].term = Term::Ret(rets);
    s.blocks[c].preds = vec![0];
    if let Term::Br { t, f, .. } = &mut s.blocks[0].term {
        if *t == slow {
            *t = c;
        }
        if *f == slow {
            *f = c;
        }
    }
    // only the check and the easy return are left: no slots or messages
    s.slots.clear();
    s.stubs.clear();
    Some(s)
}

/// Puts the easy-case check of each callee that has one (see easy_stub)
/// in front of its calls. Returns true if any call got one.
pub fn inline_easy<'a>(f: &mut LFunc, stubs: impl Fn(usize) -> Option<&'a LFunc>) -> bool {
    let mut sites = vec![];
    for (b, blk) in f.blocks.iter().enumerate() {
        for (i, inst) in blk.insts.iter().enumerate() {
            if let Inst::Call { f: Callee::Fn(id), .. } = inst {
                if stubs(*id).is_some() {
                    sites.push((b, i, *id));
                }
            }
        }
    }
    if sites.is_empty() || size(f) > 2000 {
        return false;
    }
    // from the back, so splitting a block keeps the earlier places valid
    sites.sort_unstable_by(|a, b| (b.0, b.1).cmp(&(a.0, a.1)));
    for (b, i, id) in sites {
        inline_at(f, b, i, stubs(id).unwrap());
    }
    true
}

/// Copies small callees into `f`. Returns true if anything was inlined.
pub fn inline_calls<'a>(f: &mut LFunc, me: usize, done: impl Fn(usize) -> Option<&'a LFunc>) -> bool {
    let mut count = 0;
    let mut any = false;
    'scan: loop {
        if count >= 64 || size(f) > 4000 {
            break;
        }
        for b in 0..f.blocks.len() {
            for i in 0..f.blocks[b].insts.len() {
                if let Inst::Call { f: Callee::Fn(id), .. } = f.blocks[b].insts[i] {
                    if id == me {
                        continue;
                    }
                    let Some(callee) = done(id) else { continue };
                    if !inlinable(callee) {
                        continue;
                    }
                    inline_at(f, b, i, callee);
                    count += 1;
                    any = true;
                    continue 'scan;
                }
            }
        }
        break;
    }
    any
}

fn inline_at(f: &mut LFunc, b: B, i: usize, callee: &LFunc) {
    let Inst::Call { rets, args, .. } = f.blocks[b].insts[i].clone() else { unreachable!() };
    // the code after the call moves to a new block
    let cont = f.new_block();
    let tail = f.blocks[b].insts.split_off(i + 1);
    f.blocks[b].insts.pop();
    let term = std::mem::replace(&mut f.blocks[b].term, Term::Unreachable);
    let mut seen = vec![];
    for x in succs(&term) {
        if seen.contains(&x) {
            continue;
        }
        seen.push(x);
        for p in &mut f.blocks[x].preds {
            if *p == b {
                *p = cont;
            }
        }
        for ph in &mut f.blocks[x].phis {
            for (p, _) in &mut ph.args {
                if *p == b {
                    *p = cont;
                }
            }
        }
    }
    f.blocks[cont].insts = tail;
    f.blocks[cont].term = term;

    // new names for the callee's values, blocks, slots and messages
    let mut vmap: Vec<V> = (0..callee.nv).map(|_| f.new_v()).collect();
    for cb in &callee.blocks {
        for inst in &cb.insts {
            if let Inst::Param { d, idx } = inst {
                vmap[*d as usize] = args[*idx as usize];
            }
        }
    }
    let live = reachable(callee);
    let mut bmap = vec![usize::MAX; callee.blocks.len()];
    for (cb, &ok) in live.iter().enumerate() {
        if ok {
            bmap[cb] = f.new_block();
        }
    }
    let smap: Vec<u32> = callee.slots.iter().map(|&w| f.slot(w)).collect();
    let stub0 = f.stubs.len() as u32;
    f.stubs.extend(callee.stubs.iter().cloned());

    let mv = |v: V| vmap[v as usize];
    let mut returns: Vec<(B, Vec<V>)> = vec![];
    for (cb, blk) in callee.blocks.iter().enumerate() {
        if !live[cb] {
            continue;
        }
        let nb = bmap[cb];
        let phis = blk.phis.iter().map(|ph| Phi { d: mv(ph.d), args: ph.args.iter().map(|(p, v)| (bmap[*p], mv(*v))).collect() }).collect();
        let mut insts = vec![];
        for inst in &blk.insts {
            if let Inst::Param { .. } = inst {
                continue;
            }
            let mut ni = inst.clone();
            match &mut ni {
                Inst::Load { addr, .. } | Inst::LoadN { addr, .. } | Inst::Lea { addr, .. } | Inst::Store { addr, .. } | Inst::StoreN { addr, .. } => {
                    if let Base::Slot(s) = addr.base {
                        addr.base = Base::Slot(smap[s as usize]);
                    }
                }
                Inst::Trap { msg, .. } => *msg += stub0,
                _ => {}
            }
            match &mut ni {
                Inst::Const { d, .. }
                | Inst::Copy { d, .. }
                | Inst::Bin { d, .. }
                | Inst::Un { d, .. }
                | Inst::Cmp { d, .. }
                | Inst::FCmp { d, .. }
                | Inst::Load { d, .. }
                | Inst::LoadN { d, .. }
                | Inst::Lea { d, .. } => *d = mv(*d),
                Inst::Call { rets, .. } => {
                    for r in rets {
                        *r = mv(*r);
                    }
                }
                _ => {}
            }
            map_uses(&mut ni, &mut |v| mv(v));
            insts.push(ni);
        }
        let term = match &blk.term {
            Term::Ret(vals) => {
                returns.push((nb, vals.iter().map(|v| mv(*v)).collect()));
                Term::Jmp(cont)
            }
            t => {
                let mut t = t.clone();
                for s in succs_mut(&mut t) {
                    *s = bmap[*s];
                }
                map_term_uses(&mut t, &mut |v| mv(v));
                t
            }
        };
        let preds = if cb == 0 { vec![b] } else { blk.preds.iter().map(|p| bmap[*p]).collect() };
        f.blocks[nb] = Block { phis, insts, term, preds };
    }
    f.blocks[b].term = Term::Jmp(bmap[0]);
    f.blocks[cont].preds = returns.iter().map(|(rb, _)| *rb).collect();

    // the call's results
    let mut head = vec![];
    for (k, &r) in rets.iter().enumerate() {
        let mut args = vec![];
        for (rb, vals) in &returns {
            let v = match vals.get(k) {
                Some(&v) => v,
                None => {
                    let z = f.new_v();
                    f.blocks[*rb].insts.push(Inst::Const { d: z, v: 0 });
                    z
                }
            };
            args.push((*rb, v));
        }
        match args.len() {
            0 => head.push(Inst::Const { d: r, v: 0 }),
            1 => head.push(Inst::Copy { d: r, a: args[0].1 }),
            _ => f.blocks[cont].phis.push(Phi { d: r, args }),
        }
    }
    head.extend(std::mem::take(&mut f.blocks[cont].insts));
    f.blocks[cont].insts = head;
}

// ---------- tail recursion ----------

enum Site {
    /// return f(...)
    Plain { b: B, call: usize },
    /// return wrap(other op f(...))
    Acc { b: B, call: usize, other: V },
}

/// `return f(x)` and `return a + f(x)` (also `*`) in f become a loop back to
/// the start, with an accumulator for the `+`/`*`. The calls still happen in
/// the same order, so anything they print comes out the same way.
pub fn tail_recursion(f: &mut LFunc, me: usize) -> bool {
    let live = reachable(f);
    let mut def_lea_slot: HashSet<V> = HashSet::new();
    for b in &f.blocks {
        for i in &b.insts {
            if let Inst::Lea { d, addr } = i {
                if let Base::Slot(_) = addr.base {
                    def_lea_slot.insert(*d);
                }
            }
        }
    }
    let mut sites: Vec<Site> = vec![];
    let mut acc: Option<(Op2, Option<Op1>)> = None;
    let mut others: Vec<B> = vec![];
    for (bi, blk) in f.blocks.iter().enumerate() {
        if !live[bi] {
            continue;
        }
        let Term::Ret(vals) = &blk.term else { continue };
        let n = blk.insts.len();
        let self_call = |k: usize| -> Option<&Vec<V>> {
            match blk.insts.get(k) {
                Some(Inst::Call { f: Callee::Fn(id), rets, .. }) if *id == me => Some(rets),
                _ => None,
            }
        };
        // return f(...)
        if n >= 1 {
            if let Some(rets) = self_call(n - 1) {
                if *rets == *vals && !rets.is_empty() {
                    sites.push(Site::Plain { b: bi, call: n - 1 });
                    continue;
                }
            }
        }
        // return wrap(x op f(...))
        if vals.len() == 1 {
            let r = vals[0];
            let (wrap, s, tail) = match blk.insts.last() {
                Some(Inst::Un { d, op, a }) if *d == r && !matches!(op, Op1::Neg | Op1::Not) => (Some(*op), *a, 2),
                _ => (None, r, 1),
            };
            if n >= tail + 1 {
                if let Some(Inst::Bin { d, op, a, b: Opd::V(bv) }) = blk.insts.get(n - tail) {
                    if *d == s && matches!(op, Op2::Add | Op2::Mul) {
                        if let Some(rets) = self_call(n - tail - 1) {
                            if rets.len() == 1 {
                                let c = rets[0];
                                let other = if *a == c && *bv != c {
                                    Some(*bv)
                                } else if *bv == c && *a != c {
                                    Some(*a)
                                } else {
                                    None
                                };
                                if let Some(other) = other {
                                    if acc.is_some() && acc != Some((*op, wrap)) {
                                        return false;
                                    }
                                    acc = Some((*op, wrap));
                                    sites.push(Site::Acc { b: bi, call: n - tail - 1, other });
                                    continue;
                                }
                            }
                        }
                    }
                }
            }
        }
        others.push(bi);
    }
    if sites.is_empty() {
        return false;
    }
    // an argument pointing into this call's own frame would be clobbered
    for s in &sites {
        let (Site::Plain { b, call } | Site::Acc { b, call, .. }) = s;
        if let Inst::Call { args, .. } = &f.blocks[*b].insts[*call] {
            if args.iter().any(|a| def_lea_slot.contains(a)) {
                return false;
            }
        }
    }
    if acc.is_some() && others.iter().any(|&b| matches!(&f.blocks[b].term, Term::Ret(v) if v.len() != 1)) {
        return false;
    }

    // the entry keeps only the parameters; everything else moves to a loop head
    let head = f.new_block();
    let entry = std::mem::take(&mut f.blocks[0].insts);
    let (params, rest): (Vec<Inst>, Vec<Inst>) = entry.into_iter().partition(|i| matches!(i, Inst::Param { .. }));
    f.blocks[0].insts = params.clone();
    f.blocks[head].insts = rest;
    let term = std::mem::replace(&mut f.blocks[0].term, Term::Jmp(head));
    let mut seen = vec![];
    for x in succs(&term) {
        if seen.contains(&x) {
            continue;
        }
        seen.push(x);
        for p in &mut f.blocks[x].preds {
            if *p == 0 {
                *p = head;
            }
        }
        for ph in &mut f.blocks[x].phis {
            for (p, _) in &mut ph.args {
                if *p == 0 {
                    *p = head;
                }
            }
        }
    }
    f.blocks[head].term = term;
    f.blocks[head].preds = vec![0];
    // each parameter becomes a phi in the loop head
    let mut pmap: HashMap<V, V> = HashMap::new();
    let mut pvals: Vec<V> = vec![];
    for p in &params {
        if let Inst::Param { d, .. } = p {
            let phi = f.new_v();
            pmap.insert(*d, phi);
            pvals.push(*d);
            f.blocks[head].phis.push(Phi { d: phi, args: vec![(0, *d)] });
        }
    }
    for (bi, blk) in f.blocks.iter_mut().enumerate() {
        if bi == 0 {
            continue;
        }
        for ph in &mut blk.phis {
            if bi == head {
                continue;
            }
            for (_, a) in &mut ph.args {
                if let Some(&n) = pmap.get(a) {
                    *a = n;
                }
            }
        }
        for i in &mut blk.insts {
            map_uses(i, &mut |v| *pmap.get(&v).unwrap_or(&v));
        }
        map_term_uses(&mut blk.term, &mut |v| *pmap.get(&v).unwrap_or(&v));
    }
    let acc_phi = acc.map(|(op, _)| {
        let id = f.new_v();
        f.blocks[0].insts.push(Inst::Const { d: id, v: if op == Op2::Mul { 1 } else { 0 } });
        let phi = f.new_v();
        f.blocks[head].phis.push(Phi { d: phi, args: vec![(0, id)] });
        phi
    });
    let combine = |f: &mut LFunc, b: B, x: V| -> V {
        let (op, wrap) = acc.unwrap();
        let d = f.new_v();
        f.blocks[b].insts.push(Inst::Bin { d, op, a: acc_phi.unwrap(), b: Opd::V(x) });
        match wrap {
            Some(w) => {
                let e = f.new_v();
                f.blocks[b].insts.push(Inst::Un { d: e, op: w, a: d });
                e
            }
            None => d,
        }
    };
    for s in sites {
        let (b, call, other) = match s {
            Site::Plain { b, call } => (b, call, None),
            Site::Acc { b, call, other } => (b, call, Some(other)),
        };
        let Inst::Call { args, .. } = f.blocks[b].insts[call].clone() else { unreachable!() };
        f.blocks[b].insts.truncate(call);
        // `other` was found before the parameters became phis
        let other = other.map(|o| *pmap.get(&o).unwrap_or(&o));
        let new_acc = match (acc_phi, other) {
            (Some(_), Some(o)) => Some(combine(f, b, o)),
            (Some(p), None) => Some(p),
            _ => None,
        };
        f.blocks[b].term = Term::Jmp(head);
        f.blocks[head].preds.push(b);
        for (k, ph) in f.blocks[head].phis.iter_mut().enumerate() {
            if k < args.len() {
                ph.args.push((b, args[k]));
            } else if let Some(a) = new_acc {
                ph.args.push((b, a));
            }
        }
    }
    if acc_phi.is_some() {
        for b in others {
            let Term::Ret(vals) = f.blocks[b].term.clone() else { continue };
            let t = combine(f, b, vals[0]);
            f.blocks[b].term = Term::Ret(vec![t]);
        }
    }
    let _ = pvals;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lcg(s: &mut u64) -> u64 {
        *s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        *s
    }

    #[test]
    fn signed_magic_divides_32() {
        let mut s = 7u64;
        let mut ds: Vec<i32> = (2..300).chain([641, 1000, 12345, 65537, 1_000_000_007, i32::MAX, i32::MIN + 1]).collect();
        ds.extend(ds.clone().iter().map(|d| -d));
        for &d in &ds {
            if d.unsigned_abs().is_power_of_two() {
                continue;
            }
            let (m, sh) = magic_s32(d);
            for k in 0..2000 {
                let n: i32 = match k {
                    0 => 0,
                    1 => i32::MIN,
                    2 => i32::MAX,
                    3 => -1,
                    4 => 1,
                    _ => (lcg(&mut s) >> (lcg(&mut s) % 40)) as i32,
                };
                // the same steps as divide_by_const32, in 64 bits
                let n64 = n as i64;
                let mut q = (n64 * m as i64) >> 32;
                if d > 0 && m < 0 {
                    q += n64;
                } else if d < 0 && m > 0 {
                    q -= n64;
                }
                q >>= sh;
                q += ((q as u64) >> 63) as i64;
                assert_eq!(q, n64 / d as i64, "{} / {}", n, d);
            }
        }
    }

    #[test]
    fn signed_magic_divides() {
        let mut s = 1u64;
        let ds: Vec<i64> = vec![3, 5, 6, 7, 9, 10, 11, 100, 641, 1000, 12345, -3, -7, -10, -1000, i64::MAX, i64::MIN + 1, 1 << 40, -(1 << 33), 3_000_000_007];
        for &d in &ds {
            let (m, sh) = magic_s64(d);
            for k in 0..3000 {
                let n: i64 = match k {
                    0 => 0,
                    1 => i64::MIN,
                    2 => i64::MAX,
                    3 => -1,
                    _ => lcg(&mut s) as i64 >> (lcg(&mut s) % 64),
                };
                let mut q = ((n as i128 * m as i128) >> 64) as i64;
                if d > 0 && m < 0 {
                    q = q.wrapping_add(n);
                } else if d < 0 && m > 0 {
                    q = q.wrapping_sub(n);
                }
                q >>= sh;
                q = q.wrapping_add(((q as u64) >> 63) as i64);
                assert_eq!(q, n / d, "{} / {}", n, d);
            }
        }
    }

    #[test]
    fn unsigned_magic_divides() {
        let mut s = 7u64;
        let ds: Vec<u64> = vec![3, 5, 6, 7, 9, 10, 11, 100, 641, 1000, 12345, (1 << 63) - 1, 3_000_000_007, u64::MAX / 3];
        for &d in &ds {
            let (m, sh, add) = magic_u64(d);
            for k in 0..3000 {
                let n: u64 = match k {
                    0 => 0,
                    1 => u64::MAX,
                    _ => lcg(&mut s) >> (lcg(&mut s) % 64),
                };
                let q0 = ((n as u128 * m as u128) >> 64) as u64;
                let q = if add { (((n - q0) >> 1) + q0) >> (sh - 1) } else { q0 >> sh };
                assert_eq!(q, n / d, "{} / {}", n, d);
            }
        }
    }
}
