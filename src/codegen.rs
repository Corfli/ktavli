// Typed IR -> x86-64 machine code.
//
// Phase 1 is a plain stack machine: every value is computed into rax (rdx
// holds a string's length) and temporaries go on the machine stack. Every
// variable lives in memory, so `x.address` always means something. Phase 3
// replaces this with SSA, an optimizer and register allocation.
//
// Strings are (pointer, length). The 8 bytes before the pointer say who owns
// the bytes: 0 = read-only data in the program, anything else = a heap block
// (see runtime.rs). Each string variable owns its own heap block.

use std::collections::{HashMap, HashSet};

use crate::ast::{BinOp, UnOp};
use crate::diag::{SourceFile, Span};
use crate::ir::*;
use crate::x86::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Os {
    Linux,
    Windows,
}

impl Os {
    pub fn name(self) -> &'static str {
        match self {
            Os::Linux => "linux",
            Os::Windows => "windows",
        }
    }
}

pub struct Opts {
    pub os: Os,
    pub debug: bool,
    /// Use the optimizing backend (SSA, register allocation).
    pub optimize: bool,
    /// Obfuscation level, 0 = off (see obf.rs).
    pub obf: u8,
}

pub struct Image {
    pub asm: Asm,
    pub entry: Label,
    pub bss: u32,
    /// The packing plan, when this is an obfuscated build (`corfli build -b`).
    pub obf: Option<crate::obf::Obf>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Loc {
    Frame(i32),
    Bss(u32),
}

impl Loc {
    pub(crate) fn at(self, k: i32) -> Mem {
        match self {
            Loc::Frame(o) => m(Rbp, o + 8 * k),
            Loc::Bss(o) => ripd(Target::Bss(o), 8 * k),
        }
    }
}

/// Where a variable lives.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Store {
    Direct(Loc),
    /// Replaced from another block: `p` points at the current home, and each
    /// `:=` moves the value to the other home, so the address always changes.
    Dyn { p: Loc, a: Loc, b: Loc },
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub(crate) enum Rt {
    Write,
    Panic,
    OsAlloc,
    Alloc,
    Grow,
    Free,
    WipeFree,
    StrCopy,
    SbAppend,
    SbInt,
    SbHex,
    SbChar,
    SbFinish,
    SbDouble,
    U64ToF64,
    F64ToU64,
    ParseDouble,
    StrIsDouble,
    Scale10,
    FMod,
    MSqrt,
    MFloor,
    MCeil,
    MRound,
    MAbsF,
    MAbsI,
    MMinF,
    MMaxF,
    MMinI,
    MMaxI,
    MMinU,
    MMaxU,
    MSin,
    MCos,
    MTan,
    MAtan,
    MAtan2,
    MExp,
    MLog,
    MLog2,
    MLog10,
    MPow,
    StrEq,
    StrChars,
    Refill,
    ReadLine,
    ParseInt,
    Input,
    EchoOff,
    EchoOn,
    SigInt,
    /// a stack overflow: says so (Linux: a SIGSEGV handler on its own
    /// stack; Windows: a vectored exception handler)
    StackOverflow,
    SigReturn,
    CtrlHandler,
    // tasks and time (see runtime.rs)
    TaskSpawn,
    TaskWorker,
    TaskFinish,
    TaskAwait,
    TaskDetach,
    TaskIsDone,
    TaskDrain,
    // threads (see threads.rs)
    ThreadStart,
    ThreadEntry,
    ThreadJoin,
    ThreadAdopt,
    ThreadDone,
    ThreadDrop,
    /// a list of threads: wait for each and drop what it gave back; wait
    /// for each and give a list of what they gave back (items this big)
    ThreadListDrop,
    ThreadAwaitAll(u8),
    /// frees the arguments a thread running this function was given, or
    /// what it gave back; true: the arguments were all pushed (the
    /// stack-machine backend's calls)
    ThreadFree(u32, bool),
    Cores,
    // what `unsafe` allows (see system.rs)
    Sys,
    Win(u16, u8),
    WinFn(u16),
    Memory,
    Schedule,
    Switch,
    ReadyPush,
    ReadyPushFront,
    HeapPush,
    HeapPop,
    StackNew,
    StackFree,
    ClockNs,
    VdsoFind,
    Clock,
    WaitMs,
    WaitMsF,
    WaitNs,
    SleepUntil,
    // string methods (see strings.rs)
    StrUpper,
    StrLower,
    StrCase,
    StrDup,
    StrTrim,
    StrFindByte,
    StrContains,
    StrFind,
    StrStarts,
    StrEnds,
    StrRepeat,
    StrReplace,
    StrSplit,
    StrWords,
    StrLines,
    StrToChars,
    StrIsInt,
    StrSkip,
    StrSlice,
    StrAt,
    StrDecode,
    StrNext,
    ArgsInit,
    // lists (see lists.rs)
    ListNew,
    ListAdd,
    ListFree,
    ListCopy,
    ListClear,
    SbList,
    ListInsert,
    ListRemove,
    ListJoin,
    ListFindInt,
    ListFindStr,
    /// sorting a list: item size, and true if signed (numbers, chars, bools)
    ListSort(u8, bool),
    /// ListSort for 64 items or more: radix sort (see lists.rs)
    ListRadix(u8, bool),
    ListSortS,
    ListSortF,
    StrCmp,
    /// a copy of some items, per list type; turning items around, per item size
    ListSlice(u16),
    /// a list's items n times over, per list type
    ListRepeat(u16),
    ListReverse(u8),
    // structs (see structs.rs), one routine of each per struct type
    StructFree(u16),
    StructCopy(u16),
    SbStruct(u16),
    /// adds an enum value's name; a list of them
    SbEnum(u16),
    SbEnumList(u16),
    /// ends the program (rax = exit code)
    Exit,
    /// stops with "index i is outside the list (length n)"
    IndexError,
    /// colors and the cursor back to normal, if stdout is a terminal
    ScreenRestore,
    /// formats: a double with N decimals (doubles.rs), padding (strings.rs)
    FmtFixed,
    StrPad,
    // random numbers (see random.rs)
    RandNext,
    RandRange,
    RandDouble,
    RandSeed,
    ListShuffle(u8),
    // keys (see keys.rs)
    Key,
    KeyByte,
    KeyWait,
    KeyRaw,
    KeyRestore,
    // commands (see term.rs)
    TermExec,
    TermRun,
    TermCapture,
    TermCode,
    /// a string's block becomes a builder's (see ir::self_append)
    SbAdopt,
    // files (see files.rs)
    FilePath,
    FileOpen,
    FileErr,
    FileRead,
    FileWrite,
    FileExists,
    FileDelete,
    // lists of one struct type
    StructListFree(u16),
    StructListCopy(u16),
    StructListClear(u16),
    SbStructList(u16),
    /// a stable sort of a list of structs, by one field
    ListSortBy(u16, u16),
    // equality, one routine per list / struct type
    ListEq(u16),
    StructEq(u16),
    ListFindStruct(u16),
    /// lists of lists (by the outer list's number): see structs.rs
    NestedFree(u16),
    NestedClear(u16),
    NestedCopy(u16),
    SbNested(u16),
    ListFindNested(u16),
    /// an optional's text: its value, or none (raw: as print shows it alone)
    SbOpt(u16, bool),
    /// Hebrew in the Windows console: a line in display order (bidi.rs)
    Bidi,
}

/// Where a slot's value is (see slot_loc).
#[derive(Clone, Copy)]
enum SlotLoc {
    Var(Place),
    /// a frame slot holding the value's address
    Mem(Loc),
}

#[derive(Clone, Copy, Debug)]
enum Cleanup {
    Var(VarKey),
    Temp(Loc),
}

struct LoopCx {
    brk: Label,
    cont: Label,
    depth: usize,
}

#[derive(Default)]
struct FnCx {
    fid: usize,
    frame: i32,
    store: HashMap<(VarKey, u32), Store>,
    cur: HashMap<VarKey, u32>,
    scopes: Vec<Vec<Cleanup>>,
    loops: Vec<LoopCx>,
    exit: Option<Label>,
    ret_slot: Option<Loc>,
    stubs: Vec<(Label, String)>,
    /// index errors: where to jump, the index and list registers, the place
    index_stubs: Vec<(Label, R, R, String)>,
    stub_map: HashMap<String, Label>,
}

pub(crate) struct Gen<'a> {
    pub(crate) prog: &'a Program,
    /// the globals each function may change (see effects.rs)
    pub(crate) writes: Vec<crate::effects::Writes>,
    pub(crate) srcs: &'a [SourceFile],
    pub(crate) os: Os,
    debug: bool,
    pub(crate) unicode: bool,
    /// The message for a stack overflow, naming the functions that call
    /// themselves; empty when nothing does (then no handler is set up).
    pub(crate) overflow: String,
    /// A loop reads `pair_off` (vector.rs pair_rounds): start checks the CPU.
    pub(crate) pair_gate: bool,
    pub(crate) a: Asm,
    pub(crate) fn_labels: Vec<Label>,
    pub(crate) rt_labels: HashMap<Rt, Label>,
    rt_done: HashSet<Rt>,
    bss_size: u32,
    bss_named: HashMap<&'static str, u32>,
    pub(crate) gstore: Vec<Store>,
    f: FnCx,
    /// The program starts threads: the allocator and random() keep their
    /// state in each thread's own block (see threads.rs)
    pub(crate) threads: bool,
}

fn needs_copy(e: &Expr) -> bool {
    match &e.kind {
        EK::Index(l, _) | EK::Field(l, _) => !is_temp(l),
        k => matches!(k, EK::Load(_) | EK::Args),
    }
}

/// A string made fresh by this expression, that nobody else owns.
fn is_temp(e: &Expr) -> bool {
    match (&e.kind, e.ty) {
        // taken out of a list or struct that's thrown away right after
        (EK::Index(l, _) | EK::Field(l, _) | EK::OptValue(l), t) if owns_heap(t) => is_temp(l),
        // .or() gives a value of its own
        (EK::OptOr(..), t) if owns_heap(t) => true,
        (k, Ty::Str) => matches!(k, EK::Concat(_) | EK::Call(..) | EK::Await(_) | EK::Method(..) | EK::ListPop(_) | EK::ListRemove(..) | EK::File(..) | EK::Key(_) | EK::Input { .. }),
        (k, Ty::List(_)) => matches!(k, EK::ListLit(_) | EK::Call(..) | EK::Method(..) | EK::AwaitAll(_) | EK::Await(_) | EK::ListPop(_) | EK::ListRemove(..)),
        (k, Ty::Struct(_)) => matches!(k, EK::StructNew(..) | EK::Call(..) | EK::ListPop(_) | EK::ListRemove(..) | EK::Await(_)),
        _ => false,
    }
}

/// The error when text isn't a number of type `to`.
pub(crate) fn parse_msg(to: Ty) -> String {
    if to == Ty::F64 {
        return "this text isn't a number".to_string();
    }
    format!("this text isn't a whole number that fits in {} ({} to {})", to.name(), to.min(), to.max())
}

/// The doubles just outside the range of whole-number type `t`: a double
/// cut toward zero fits when it's above the first and below the second (for
/// int.long, at least the first: -2^63 is exact).
pub(crate) fn double_range(t: Ty) -> (f64, f64) {
    if t == Ty::I64 {
        return (-9223372036854775808.0, 9223372036854775808.0);
    }
    if t == Ty::U64 {
        return (-1.0, 18446744073709551616.0);
    }
    (t.min() as f64 - 1.0, t.max() as f64 + 1.0)
}

/// What a list holds, for printing it (see SbList).
pub(crate) fn list_kind(t: Ty) -> i64 {
    match t.elem() {
        Ty::F64 => 5,
        Ty::Str => 4,
        Ty::Char => 3,
        Ty::Bool => 2,
        e if e.is_signed() => 0,
        _ => 1,
    }
}

/// Does a value of this type own heap memory that has to be freed?
fn owns_heap(t: Ty) -> bool {
    t == Ty::Str || t.is_list() || t.is_struct()
}

fn range_text(t: Ty) -> String {
    format!("{} to {}", t.min(), t.max())
}

pub fn generate(prog: &Program, srcs: &[SourceFile], opts: &Opts) -> Image {
    let mut g = Gen {
        writes: crate::effects::global_writes(prog),
        prog,
        srcs,
        os: opts.os,
        debug: opts.debug,
        unicode: prog.unicode_output,
        overflow: overflow_message(prog),
        pair_gate: false,
        a: Asm::new(),
        fn_labels: vec![],
        rt_labels: HashMap::new(),
        rt_done: HashSet::new(),
        bss_size: 0,
        bss_named: HashMap::new(),
        gstore: vec![],
        f: FnCx::default(),
        threads: crate::threads::used(prog),
    };
    for _ in &prog.funcs {
        let l = g.a.label();
        g.fn_labels.push(l);
    }
    for v in &prog.globals {
        let slots = v.vers.iter().map(|t| t.slots()).max().unwrap_or(1).max(1);
        let st = if v.dynamic {
            let p = g.bss_alloc(8);
            let a = g.bss_alloc(8 * slots);
            let b = g.bss_alloc(8 * slots);
            Store::Dyn { p: Loc::Bss(p), a: Loc::Bss(a), b: Loc::Bss(b) }
        } else {
            Store::Direct(Loc::Bss(g.bss_alloc(8 * slots)))
        };
        g.gstore.push(st);
    }
    if opts.optimize {
        optimized(&mut g);
    } else {
        for fid in reachable(prog) {
            g.func(fid);
        }
    }
    g.runtime_all();
    let real = g.start();
    g.runtime_all();
    let bss = g.bss_size;
    // An obfuscated build wraps everything in a decryptor stub, which becomes
    // the entry point (see obf.rs).
    let (entry, obf) = if opts.obf > 0 {
        let plan = crate::obf::emit_stub(&mut g.a, opts.os, opts.obf, real);
        (plan.stub, Some(plan))
    } else {
        (real, None)
    };
    Image { asm: g.a, entry, bss, obf }
}

fn optimized(g: &mut Gen) {
    let prog = g.prog;
    let shared = crate::lower::shared_globals(prog);
    let order = reachable(prog);
    // lowered on all cores; what each function asked for (literals, named
    // memory, runtime routines) given out after, in function order
    let all = crate::par::map(order.clone(), |fid| crate::lower::lower(&*g, fid, &shared));
    let mut lowered: HashMap<usize, crate::lir::LFunc> = HashMap::new();
    for (&fid, (mut f, w)) in order.iter().zip(all) {
        let lits: Vec<Target> = w.lits.iter().map(|s| rip_target(g.lit(s))).collect();
        let bss: Vec<Target> = w.bss.iter().map(|&(name, size)| rip_target(g.bss(name, size))).collect();
        for r in w.rts {
            g.rt_label(r);
        }
        crate::lower::resolve(&mut f, &lits, &bss);
        lowered.insert(fid, f);
    }
    crate::stage("lower");
    // callees first, so their optimized bodies can be inlined. Functions
    // that call each other (a group) go one after another as before; a
    // group goes once every group it calls is done, so groups go on all
    // cores in waves, each function seeing just the callees it did alone
    let post = call_postorder(prog);
    let mut done: HashMap<usize, crate::lir::LFunc> = HashMap::new();
    let mut easy: HashMap<usize, crate::lir::LFunc> = HashMap::new();
    for wave in call_waves(prog, &post) {
        let work: Vec<Vec<(usize, crate::lir::LFunc)>> = wave.iter().map(|grp| grp.iter().filter_map(|f| lowered.remove(f).map(|l| (*f, l))).collect()).collect();
        let finished = crate::par::map(work, |grp| optimize_group(grp, &done, &easy));
        for (fid, f, stub) in finished.into_iter().flatten() {
            if let Some(s) = stub {
                easy.insert(fid, s);
            }
            done.insert(fid, f);
        }
    }
    crate::stage("optimize");
    // functions that are still called after inlining
    let mut live = vec![false; prog.funcs.len()];
    let mut stack = vec![prog.main];
    while let Some(f) = stack.pop() {
        if live[f] {
            continue;
        }
        live[f] = true;
        for b in &done[&f].blocks {
            for i in &b.insts {
                if let crate::lir::Inst::Call { f: crate::lir::Callee::Fn(id) | crate::lir::Callee::Spawn(id) | crate::lir::Callee::Thread(id), .. } = i {
                    stack.push(*id);
                }
            }
        }
    }
    // the rest of each function on all cores; then emitted in order
    let dump = std::env::var("CORFLI_DUMP").ok();
    let work: Vec<(usize, crate::lir::LFunc)> = order.iter().filter(|&&fid| live[fid]).map(|&fid| (fid, done.remove(&fid).unwrap())).collect();
    let ready = crate::par::map(work, |(fid, mut f)| {
        let name = &prog.funcs[fid].name;
        let mut text = String::new();
        // CORFLI_DUMP=pre: the optimized code before narrow
        if dump.as_deref() == Some("pre") {
            text += &crate::lir::dump(&f, name, None);
        }
        crate::opt::skip_first_rem(&mut f);
        crate::opt::unroll_rotations(&mut f);
        crate::opt::narrow(&mut f);
        while crate::opt::forward_sums(&mut f) {}
        crate::opt::shorten_chains(&mut f);
        crate::opt::float_divides(&mut f);
        crate::vector::sum_loops(&mut f);
        crate::vector::pair_doubles(&mut f);
        crate::vector::pair_rounds(&mut f);
        // CORFLI_DUMP=ssa: the code before registers are given out
        if dump.as_deref() == Some("ssa") {
            text += &crate::lir::dump(&f, name, None);
        }
        let al = crate::regalloc::allocate(&mut f);
        if dump.is_some() {
            text += &crate::lir::dump(&f, name, Some(&al.loc));
        }
        (fid, f, al, text)
    });
    crate::stage("narrow, registers");
    // paired loops read the program's pair_off word
    let pair = Target::Bss(crate::vector::PAIR_OFF);
    let mut ready = ready;
    for (_, f, _, _) in ready.iter_mut() {
        for b in &mut f.blocks {
            for i in &mut b.insts {
                if let crate::lir::Inst::Load { addr: crate::lir::Addr { base: crate::lir::Base::Rip(t), .. }, .. } = i {
                    if *t == pair {
                        *t = rip_target(g.bss("pair_off", 8));
                        g.pair_gate = true;
                    }
                }
            }
        }
    }
    for (fid, f, al, text) in ready {
        eprint!("{}", text);
        crate::emit::emit(g, fid, &f, &al);
    }
    crate::stage("emit");
}

fn rip_target(m: Mem) -> Target {
    match m.base {
        crate::x86::Base::Rip(t) => t,
        _ => unreachable!(),
    }
}

/// One group of functions that call each other, optimized in order: each
/// sees the finished callees, the group's own earlier members, and its
/// own easy stub, as it would have one at a time.
fn optimize_group(grp: Vec<(usize, crate::lir::LFunc)>, done: &HashMap<usize, crate::lir::LFunc>, easy: &HashMap<usize, crate::lir::LFunc>) -> Vec<(usize, crate::lir::LFunc, Option<crate::lir::LFunc>)> {
    let mut mine: Vec<(usize, crate::lir::LFunc, Option<crate::lir::LFunc>)> = vec![];
    for (fid, mut f) in grp {
        crate::opt::optimize(&mut f);
        let stub = crate::opt::easy_stub(&f, fid);
        if crate::opt::tail_recursion(&mut f, fid) {
            crate::opt::optimize(&mut f);
        }
        if crate::opt::inline_calls(&mut f, fid, |id| done.get(&id).or_else(|| mine.iter().find(|m| m.0 == id).map(|m| &m.1))) {
            crate::opt::optimize(&mut f);
        }
        // a small function that calls itself gets copies of itself, each
        // inside the last: fewer calls (gcc does the same with fib)
        let base = f.clone();
        for _ in 0..crate::opt::SELF_DEPTH {
            if !crate::opt::inline_self(&mut f, fid, &base) {
                break;
            }
            crate::opt::optimize(&mut f);
        }
        let stubs = |id: usize| if id == fid { stub.as_ref() } else { easy.get(&id).or_else(|| mine.iter().find(|m| m.0 == id).and_then(|m| m.2.as_ref())) };
        if crate::opt::inline_easy(&mut f, stubs) {
            crate::opt::optimize(&mut f);
        }
        mine.push((fid, f, stub));
    }
    mine
}

/// The program's functions in groups that call each other (in call
/// postorder within a group), in waves: a group's callees are all in
/// earlier waves.
fn call_waves(prog: &Program, post: &[usize]) -> Vec<Vec<Vec<usize>>> {
    let n = prog.funcs.len();
    let mut rank = vec![usize::MAX; n];
    for (k, &f) in post.iter().enumerate() {
        rank[f] = k;
    }
    let callees: Vec<Vec<usize>> = (0..n)
        .map(|f| {
            if rank[f] == usize::MAX {
                return vec![];
            }
            let mut c = vec![];
            calls_stmts(&prog.funcs[f].body, &mut c);
            c.retain(|&g| rank[g] != usize::MAX);
            c
        })
        .collect();
    // Tarjan's strongly connected components
    struct T<'c> {
        callees: &'c [Vec<usize>],
        index: Vec<usize>,
        low: Vec<usize>,
        on: Vec<bool>,
        stack: Vec<usize>,
        next: usize,
        comp: Vec<usize>,
        comps: Vec<Vec<usize>>,
    }
    fn visit(t: &mut T, v: usize) {
        t.index[v] = t.next;
        t.low[v] = t.next;
        t.next += 1;
        t.stack.push(v);
        t.on[v] = true;
        for k in 0..t.callees[v].len() {
            let w = t.callees[v][k];
            if t.index[w] == usize::MAX {
                visit(t, w);
                t.low[v] = t.low[v].min(t.low[w]);
            } else if t.on[w] {
                t.low[v] = t.low[v].min(t.index[w]);
            }
        }
        if t.low[v] == t.index[v] {
            let mut c = vec![];
            loop {
                let w = t.stack.pop().unwrap();
                t.on[w] = false;
                t.comp[w] = t.comps.len();
                c.push(w);
                if w == v {
                    break;
                }
            }
            t.comps.push(c);
        }
    }
    let mut t = T { callees: &callees, index: vec![usize::MAX; n], low: vec![0; n], on: vec![false; n], stack: vec![], next: 0, comp: vec![usize::MAX; n], comps: vec![] };
    for &f in post {
        if t.index[f] == usize::MAX {
            visit(&mut t, f);
        }
    }
    // components come out callees first: each one's wave is one past its
    // callees' latest
    let mut wave = vec![0usize; t.comps.len()];
    for (c, members) in t.comps.iter().enumerate() {
        let w = members.iter().flat_map(|&f| callees[f].iter()).map(|&g| t.comp[g]).filter(|&d| d != c).map(|d| wave[d] + 1).max().unwrap_or(0);
        wave[c] = w;
    }
    let mut waves: Vec<Vec<Vec<usize>>> = vec![vec![]; wave.iter().max().map_or(0, |m| m + 1)];
    for (c, mut members) in t.comps.into_iter().enumerate() {
        members.sort_by_key(|&f| rank[f]);
        waves[wave[c]].push(members);
    }
    waves
}


/// Every reachable function after all the functions it calls (cycles aside).
fn call_postorder(prog: &Program) -> Vec<usize> {
    fn visit(prog: &Program, f: usize, seen: &mut Vec<bool>, out: &mut Vec<usize>) {
        if seen[f] {
            return;
        }
        seen[f] = true;
        let mut calls = vec![];
        calls_stmts(&prog.funcs[f].body, &mut calls);
        for c in calls {
            visit(prog, c, seen, out);
        }
        out.push(f);
    }
    let mut seen = vec![false; prog.funcs.len()];
    let mut out = vec![];
    visit(prog, prog.main, &mut seen, &mut out);
    out
}

/// Functions the program can actually call, starting from main.
fn reachable(prog: &Program) -> Vec<usize> {
    let mut seen = vec![false; prog.funcs.len()];
    let mut order = vec![];
    let mut stack = vec![prog.main];
    while let Some(f) = stack.pop() {
        if seen[f] {
            continue;
        }
        seen[f] = true;
        order.push(f);
        let mut calls = vec![];
        for s in &prog.funcs[f].body {
            calls_stmt(s, &mut calls);
        }
        stack.extend(calls.into_iter().rev());
    }
    order
}

/// The stack-overflow message: it names the functions that call
/// themselves (directly or through others), since only those can go that
/// deep. "" when there are none.
fn overflow_message(prog: &Program) -> String {
    let n = prog.funcs.len();
    let callees: Vec<Vec<usize>> = prog
        .funcs
        .iter()
        .map(|f| {
            let mut out = vec![];
            calls_stmts(&f.body, &mut out);
            out
        })
        .collect();
    let mut looping = vec![];
    for f in 0..n {
        // can f get back to itself?
        let mut seen = vec![false; n];
        let mut stack = callees[f].clone();
        while let Some(g) = stack.pop() {
            if g == f {
                looping.push(f);
                break;
            }
            if g < n && !std::mem::replace(&mut seen[g], true) {
                stack.extend(callees[g].iter().copied());
            }
        }
    }
    if looping.is_empty() {
        return String::new();
    }
    let names: Vec<String> = looping.iter().take(3).map(|&f| format!("`{}`", prog.funcs[f].name)).collect();
    if looping.len() == 1 {
        crate::he_runtime::stack_overflow(Some(&names[0]), &[])
    } else {
        crate::he_runtime::stack_overflow(None, &names)
    }
}

fn calls_stmts(ss: &[Stmt], out: &mut Vec<usize>) {
    for s in ss {
        calls_stmt(s, out);
    }
}

fn calls_stmt(s: &Stmt, out: &mut Vec<usize>) {
    match s {
        Stmt::Decl(_, e) | Stmt::Replace(_, e) | Stmt::Assign(_, e, _) | Stmt::OpAssign(_, _, e, _) | Stmt::Expr(e) => calls_expr(e, out),
        Stmt::Return(Some(e)) => calls_expr(e, out),
        Stmt::If(arms, els) => {
            for (c, b) in arms {
                calls_expr(c, out);
                calls_stmts(b, out);
            }
            if let Some(b) = els {
                calls_stmts(b, out);
            }
        }
        Stmt::While(c, b) => {
            calls_expr(c, out);
            calls_stmts(b, out);
        }
        Stmt::For { start, end, body, .. } => {
            calls_expr(start, out);
            calls_expr(end, out);
            calls_stmts(body, out);
        }
        Stmt::Switch { subject, cases, default } => {
            if let Some(e) = subject {
                calls_expr(e, out);
            }
            for c in cases {
                for p in &c.pats {
                    if let Pat::Cond(e) = p {
                        calls_expr(e, out);
                    }
                }
                calls_stmts(&c.body, out);
            }
            if let Some(b) = default {
                calls_stmts(b, out);
            }
        }
        Stmt::Print(ps) => calls_pieces(ps, out),
        Stmt::Assert(c, ps) => {
            calls_expr(c, out);
            calls_pieces(ps, out);
        }
        Stmt::ListAdd(s, v) | Stmt::SetField { at: s, value: v, .. } => {
            calls_slot(s, out);
            calls_expr(v, out);
        }
        Stmt::ListClear(s) => calls_slot(s, out),
        Stmt::ListInsert { list, index, value, .. } => {
            calls_slot(list, out);
            calls_expr(index, out);
            calls_expr(value, out);
        }
        _ => {}
    }
}

fn calls_slot(s: &Slot, out: &mut Vec<usize>) {
    for i in s.indexes() {
        calls_expr(i, out);
    }
}

fn calls_pieces(ps: &[Piece], out: &mut Vec<usize>) {
    for p in ps {
        if let Piece::Val(e) = p {
            calls_expr(e, out);
        }
    }
}

fn calls_expr(e: &Expr, out: &mut Vec<usize>) {
    match &e.kind {
        EK::Call(f, args) | EK::Spawn(f, args) | EK::Thread(f, args) => {
            out.push(*f);
            for a in args {
                if let Arg::Val(v) = a {
                    calls_expr(v, out);
                }
            }
        }
        EK::Method(_, args) | EK::ListLit(args) | EK::StructNew(_, args) | EK::File(_, args) => {
            for a in args {
                calls_expr(a, out);
            }
        }
        EK::Index(a, b) => {
            calls_expr(a, out);
            calls_expr(b, out);
        }
        EK::ListLen(a) | EK::Parse(a) | EK::Field(a, _) => calls_expr(a, out),
        EK::ListPop(s) => calls_slot(s, out),
        EK::ListRemove(s, a) => {
            calls_slot(s, out);
            calls_expr(a, out);
        }
        EK::Unary(_, a) | EK::Cast(a) | EK::StrLen(a) | EK::OptValue(a) | EK::Exit(a) | EK::Wait(a, _) | EK::Key(a) => calls_expr(a, out),
        EK::Binary(_, a, b) | EK::StrEq(a, b) | EK::StrAt(a, b) | EK::StrDecode(a, b) | EK::StrNext(a, b) | EK::OptOr(a, b) | EK::RandRange(a, b) => {
            calls_expr(a, out);
            calls_expr(b, out);
        }
        EK::Concat(ps) => calls_pieces(ps, out),
        EK::Input { prompt, .. } => calls_pieces(prompt, out),
        _ => {}
    }
}

fn plus(mm: Mem, d: i32) -> Mem {
    Mem { disp: mm.disp + d, ..mm }
}

fn cc_for(op: BinOp, signed: bool) -> Cc {
    match (op, signed) {
        (BinOp::Eq, _) => Cc::E,
        (BinOp::Ne, _) => Cc::Ne,
        (BinOp::Lt, true) => Cc::L,
        (BinOp::Le, true) => Cc::Le,
        (BinOp::Gt, true) => Cc::G,
        (BinOp::Ge, true) => Cc::Ge,
        (BinOp::Lt, false) => Cc::B,
        (BinOp::Le, false) => Cc::Be,
        (BinOp::Gt, false) => Cc::A,
        (BinOp::Ge, false) => Cc::Ae,
        _ => unreachable!("not a comparison"),
    }
}

fn invert(c: Cc) -> Cc {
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
        _ => unreachable!(),
    }
}

impl<'a> Gen<'a> {
    // ---------- small helpers ----------

    pub(crate) fn bss_alloc(&mut self, size: u32) -> u32 {
        let o = (self.bss_size + 7) & !7;
        self.bss_size = o + size.max(8);
        o
    }

    /// A named piece of zeroed writable memory, shared by the runtime.
    pub(crate) fn bss(&mut self, name: &'static str, size: u32) -> Mem {
        let o = match self.bss_named.get(name) {
            Some(&o) => o,
            None => {
                let o = self.bss_alloc(size);
                self.bss_named.insert(name, o);
                o
            }
        };
        ripd(Target::Bss(o), 0)
    }

    /// A string literal: 8 zero bytes (= "not on the heap") then the text.
    pub(crate) fn lit(&mut self, s: &str) -> Mem {
        let mut b = vec![0u8; 8];
        b.extend_from_slice(s.as_bytes());
        ripd(self.a.bytes(&b), 8)
    }

    pub(crate) fn lea_lit(&mut self, r: R, s: &str) {
        let mm = self.lit(s);
        self.a.lea(r, mm);
    }

    pub(crate) fn rt_label(&mut self, r: Rt) -> Label {
        if let Some(&l) = self.rt_labels.get(&r) {
            return l;
        }
        let l = self.a.label();
        self.rt_labels.insert(r, l);
        l
    }

    pub(crate) fn call_rt(&mut self, r: Rt) {
        let l = self.rt_label(r);
        self.a.call(l);
    }

    fn runtime_all(&mut self) {
        loop {
            let mut todo: Vec<Rt> = self.rt_labels.keys().filter(|r| !self.rt_done.contains(r)).copied().collect();
            if todo.is_empty() {
                break;
            }
            todo.sort();
            for r in todo {
                self.rt_done.insert(r);
                let l = self.rt_labels[&r];
                self.a.bind(l);
                self.emit_rt(r);
            }
        }
    }

    /// Calls a Windows API function with the stack aligned and shadow space.
    /// Arguments 1-4 go in rcx, rdx, r8, r9; `extra` registers hold the rest.
    pub(crate) fn win_call(&mut self, name: &'static str, extra: &[R]) {
        self.a.push(Rbx);
        self.a.mov(Rbx, Rsp);
        self.a.alui(Alu::And, Rsp, -16);
        let n = extra.len() as i32;
        self.a.alui(Alu::Sub, Rsp, 32 + (n + 1) / 2 * 16);
        for (i, r) in extra.iter().enumerate() {
            self.a.store(m(Rsp, 32 + 8 * i as i32), *r);
        }
        self.a.call_import(name);
        self.a.mov(Rsp, Rbx);
        self.a.pop(Rbx);
    }

    pub(crate) fn sys(&mut self, n: i64) {
        self.a.movi(Rax, n);
        self.a.syscall();
    }

    /// Ends the program with the exit code in rax.
    pub(crate) fn exit_rax(&mut self) {
        let l = self.rt_label(Rt::Exit);
        self.a.jmp(l);
    }

    fn slot(&mut self, n: u32) -> Loc {
        self.f.frame += 8 * n.max(1) as i32;
        Loc::Frame(-self.f.frame)
    }

    /// A jump target for `cmp idx, [list + LEN]` failing: the error names
    /// the index and the length.
    fn index_stub(&mut self, sp: Span, idx: R, list: R) -> Label {
        let f = &self.srcs[sp.file as usize];
        let (line, col) = f.line_col(sp.lo as usize);
        let place = format!("  --> {}:{}:{}\n", f.display, line, col);
        let l = self.a.label();
        self.f.index_stubs.push((l, idx, list, place));
        l
    }

    /// A jump target that reports a runtime error at `sp` and stops.
    fn stub(&mut self, sp: Span, msg: &str) -> Label {
        let f = &self.srcs[sp.file as usize];
        let (line, col) = f.line_col(sp.lo as usize);
        let text = format!("{}{}\n  --> {}:{}:{}\n", crate::he_runtime::error_word(), crate::he_runtime::msg(msg), f.display, line, col);
        if let Some(&l) = self.f.stub_map.get(&text) {
            return l;
        }
        let l = self.a.label();
        self.f.stub_map.insert(text.clone(), l);
        self.f.stubs.push((l, text));
        l
    }

    fn var(&self, key: VarKey) -> &'a Var {
        let prog = self.prog;
        match key {
            VarKey::Local(i) => &prog.funcs[self.f.fid].locals[i as usize],
            VarKey::Global(g) => &prog.globals[g as usize],
        }
    }

    fn storage(&self, r: VarRef) -> Store {
        match r.key {
            VarKey::Global(g) => self.gstore[g as usize],
            VarKey::Local(_) => {
                if self.var(r.key).dynamic {
                    self.f.store[&(r.key, 0)]
                } else {
                    self.f.store[&(r.key, r.ver)]
                }
            }
        }
    }

    /// Memory of a variable's first slot (may load r11).
    fn var_base(&mut self, r: VarRef) -> Mem {
        match self.storage(r) {
            Store::Direct(l) => l.at(0),
            Store::Dyn { p, .. } => {
                self.a.load(R11, p.at(0));
                m(R11, 0)
            }
        }
    }

    /// Memory of a place's first slot (may load r11).
    fn place_mem(&mut self, p: &Place) -> Mem {
        match p {
            Place::Var(r) => self.var_base(*r),
            Place::Deref(r) => {
                let mm = self.var_base(*r);
                self.a.load(R11, mm);
                m(R11, 0)
            }
        }
    }

    fn slot_ty(&self, s: &Slot) -> Ty {
        s.ty(self.place_ty(&s.root))
    }

    /// Works out where a slot's value is: the indexes on the way first, then
    /// the pointers from the variable inward; a field's address is kept in a
    /// frame slot. Changes the scratch registers.
    fn slot_loc(&mut self, s: &Slot) -> SlotLoc {
        if s.path.is_empty() {
            return SlotLoc::Var(s.root);
        }
        let mut idx = vec![];
        for i in s.indexes() {
            self.expr(i);
            let l = self.slot(1);
            self.a.store(l.at(0), Rax);
            idx.push(l);
        }
        let mut ty = self.place_ty(&s.root);
        let mm = self.place_mem(&s.root);
        self.a.load(Rdi, mm);
        let mut idx = idx.into_iter();
        for (n, st) in s.path.iter().enumerate() {
            if n > 0 {
                self.a.load(Rdi, m(Rdi, 0));
            }
            match st {
                Step::Field(i) => {
                    let Ty::Struct(id) = ty else { unreachable!() };
                    let f = crate::ir::struct_def(id).fields[*i as usize].clone();
                    self.a.lea(Rdi, m(Rdi, f.off));
                    ty = f.ty;
                }
                Step::Item(_) => {
                    ty = ty.elem();
                    self.a.mov(Rcx, Rdi);
                    let l = idx.next().unwrap();
                    self.a.load(Rdx, l.at(0));
                    self.item_addr(Rcx, Rdx, ty, s.span);
                }
            }
        }
        let l = self.slot(1);
        self.a.store(l.at(0), Rdi);
        SlotLoc::Mem(l)
    }

    /// The memory a slot's value is in (worked out again each time, since
    /// calls change r11).
    fn slot_mem(&mut self, l: SlotLoc) -> Mem {
        match l {
            SlotLoc::Var(p) => self.place_mem(&p),
            SlotLoc::Mem(f) => {
                self.a.load(R11, f.at(0));
                m(R11, 0)
            }
        }
    }

    fn place_ty(&self, p: &Place) -> Ty {
        let r = p.var();
        let v = self.var(r.key);
        v.vers[(r.ver as usize).min(v.vers.len() - 1)]
    }

    /// Does this version of the variable own its string (so it must free it)?
    fn owned(&self, key: VarKey, ver: u32) -> bool {
        let v = self.var(key);
        match v.kind {
            LocalKind::MutParam(_) | LocalKind::Borrowed => false,
            LocalKind::Param(_) => ver > 0 || v.dynamic,
            _ => true,
        }
    }

    fn store_val(&mut self, mm: Mem, t: Ty) {
        match t {
            Ty::Str => {
                self.a.store(mm, Rax);
                self.a.store(plus(mm, 8), Rdx);
            }
            Ty::Void | Ty::Never => {}
            _ => self.a.store(mm, Rax),
        }
    }

    fn load_val(&mut self, mm: Mem, t: Ty) {
        match t {
            Ty::Str => {
                self.a.load(Rax, mm);
                self.a.load(Rdx, plus(mm, 8));
            }
            Ty::Void | Ty::Never => {}
            _ => self.a.load(Rax, mm),
        }
    }

    /// Brings rax back to the normal 64-bit form of `ty` (wrapping).
    fn wrap(&mut self, ty: Ty) {
        match ty {
            Ty::I16 => self.a.movsx16(Rax, Rax),
            Ty::I32 => self.a.movsxd(Rax, Rax),
            Ty::U8 => self.a.movzx8(Rax, Rax),
            Ty::U16 => self.a.movzx16(Rax, Rax),
            Ty::U32 | Ty::Char => self.a.mov32(Rax, Rax),
            _ => {}
        }
    }

    /// Jumps to `l` if rax (64-bit math) doesn't fit in the narrower `ty`.
    fn check_fit(&mut self, ty: Ty, l: Label) {
        self.a.mov(Rcx, Rax);
        self.wrap(ty);
        self.a.alu(Alu::Cmp, Rax, Rcx);
        self.a.jcc(Cc::Ne, l);
    }

    /// Stops the program if `r` holds a file error kind (negative).
    fn file_errors(&mut self, r: R, op: FileOp, sp: Span) {
        for k in 1..=3 {
            let l = self.stub(sp, &crate::files::file_error(op, k));
            self.cmp_imm(r, -k);
            self.a.jcc(Cc::E, l);
        }
        let l = self.stub(sp, &crate::files::file_error(op, 0));
        self.a.test(r, r);
        self.a.jcc(Cc::S, l);
    }

    fn cmp_imm(&mut self, r: R, v: i64) {
        if v >= i32::MIN as i64 && v <= i32::MAX as i64 {
            self.a.alui(Alu::Cmp, r, v as i32);
        } else {
            let s = if r == Rcx { Rdx } else { Rcx };
            self.a.movi(s, v);
            self.a.alu(Alu::Cmp, r, s);
        }
    }

    // ---------- functions ----------

    fn func(&mut self, fid: usize) {
        let prog = self.prog;
        let f = &prog.funcs[fid];
        self.a.bind(self.fn_labels[fid]);
        self.a.push(Rbp);
        self.a.mov(Rbp, Rsp);
        let patch = self.a.sub_rsp_patchable();
        let exit = self.a.label();
        self.f = FnCx { fid, exit: Some(exit), ..FnCx::default() };

        // parameters were pushed first-to-last, so the first is highest
        let total: i32 = f.params.iter().map(|(t, mt)| if *mt { 1 } else { t.slots() as i32 }).sum();
        let mut ploc = vec![];
        let mut c = 0;
        for (t, mt) in &f.params {
            let s = if *mt { 1 } else { t.slots() as i32 };
            ploc.push(Loc::Frame(16 + 8 * (total - c - s)));
            c += s;
        }
        for (i, v) in f.locals.iter().enumerate() {
            let key = VarKey::Local(i as u32);
            let maxs = v.vers.iter().map(|t| t.slots()).max().unwrap_or(1).max(1);
            if v.dynamic {
                let p = self.slot(1);
                let a = self.slot(maxs);
                let b = self.slot(maxs);
                self.f.store.insert((key, 0), Store::Dyn { p, a, b });
            } else {
                for (ver, t) in v.vers.iter().enumerate() {
                    let loc = match (v.kind, ver) {
                        (LocalKind::Param(pi) | LocalKind::MutParam(pi), 0) => ploc[pi as usize],
                        _ => self.slot(t.slots()),
                    };
                    self.f.store.insert((key, ver as u32), Store::Direct(loc));
                }
            }
        }
        self.f.scopes.push(vec![]);
        for (i, v) in f.locals.iter().enumerate() {
            let LocalKind::Param(pi) = v.kind else { continue };
            let key = VarKey::Local(i as u32);
            self.f.cur.insert(key, 0);
            self.f.scopes[0].push(Cleanup::Var(key));
            if let Store::Dyn { p, a, .. } = self.f.store[&(key, 0)] {
                // a parameter that gets replaced from inner blocks: give it
                // its own copy, so replacing it never frees the caller's string
                let src = ploc[pi as usize];
                let t = v.vers[0];
                self.load_val(src.at(0), t);
                if t == Ty::Str {
                    self.a.mov(Rdi, Rax);
                    self.a.mov(Rsi, Rdx);
                    self.call_rt(Rt::StrCopy);
                }
                self.store_val(a.at(0), t);
                self.a.lea(Rax, a.at(0));
                self.a.store(p.at(0), Rax);
            }
        }
        for s in &f.body {
            self.stmt(s);
        }
        self.emit_drops(0);
        self.a.bind(exit);
        self.a.mov(Rsp, Rbp);
        self.a.pop(Rbp);
        self.a.ret();
        for (l, idx, list, place) in std::mem::take(&mut self.f.index_stubs) {
            self.a.bind(l);
            self.a.push(idx);
            self.a.load(R11, m(list, crate::lists::LEN));
            self.a.push(R11);
            self.a.pop(Rsi);
            self.a.pop(Rdi);
            self.lea_lit(Rdx, &place);
            self.a.movi(Rcx, place.len() as i64);
            let p = self.rt_label(Rt::IndexError);
            self.a.jmp(p);
        }
        let stubs = std::mem::take(&mut self.f.stubs);
        for (l, text) in stubs {
            self.a.bind(l);
            self.lea_lit(Rdi, &text);
            self.a.movi(Rsi, text.len() as i64);
            let p = self.rt_label(Rt::Panic);
            self.a.jmp(p);
        }
        let size = (self.f.frame + 15) & !15;
        self.a.patch32(patch, size);
    }

    fn start(&mut self) -> Label {
        let entry = self.a.here();
        if self.pair_gate {
            self.pair_gate();
        }
        if !self.overflow.is_empty() {
            self.catch_overflow();
        }
        if self.os == Os::Linux && self.uses_rt(Rt::ClockNs) {
            // the clock without a system call: the kernel's vDSO (its place
            // is in the auxiliary vector, after argv and the environment)
            self.a.mov(Rdi, Rsp);
            self.call_rt(Rt::VdsoFind);
        }
        if self.threads && self.os == Os::Linux {
            self.thread_main();
        }
        if self.os == Os::Linux && self.uses_rt(Rt::TermExec) {
            // a command gets the program's environment, which is after argv
            let sp = self.bss("start_sp", 8);
            self.a.store(sp, Rsp);
        }
        if self.os == Os::Linux && self.uses_rt(Rt::ArgsInit) {
            // the stack holds argc and argv right now
            self.a.mov(Rdi, Rsp);
            self.call_rt(Rt::ArgsInit);
        }
        if self.os == Os::Windows {
            let handles = self.bss("handles", 24);
            // a GUI program (see pe.rs) started from a terminal prints there
            let gui = self.rt_labels.keys().any(|r| matches!(r, Rt::Win(id, _) if crate::ir::win_name(*id) == "user32.CreateWindowExW"));
            if gui {
                let has = self.a.label();
                self.a.movi(Rcx, -11);
                self.win_call("GetStdHandle", &[]);
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::Ne, has);
                self.a.movi(Rcx, -1);
                self.win_call("AttachConsole", &[]);
                self.a.bind(has);
            }
            for (fd, n) in [(0, -10), (1, -11), (2, -12)] {
                self.a.movi(Rcx, n);
                self.win_call("GetStdHandle", &[]);
                self.a.store(plus(handles, 8 * fd), Rax);
            }
            if self.unicode {
                let console = self.bss("console", 24);
                let tmp = self.bss("tmp32", 8);
                for fd in 0..3 {
                    self.a.load(Rcx, plus(handles, 8 * fd));
                    self.a.lea(Rdx, tmp);
                    self.win_call("GetConsoleMode", &[]);
                    self.a.mov32(Rax, Rax);
                    self.a.store(plus(console, 8 * fd), Rax);
                }
            }
        }
        if self.threads && self.os == Os::Windows {
            // (after the handles: an error here can be shown)
            self.thread_main();
        }
        if self.prog.screen {
            if self.os == Os::Windows {
                // escape sequences: on (ENABLE_VIRTUAL_TERMINAL_PROCESSING)
                let handles = self.bss("handles", 24);
                let tmp = self.bss("tmp32", 8);
                let skip = self.a.label();
                self.a.load(Rcx, plus(handles, 8));
                self.a.lea(Rdx, tmp);
                self.win_call("GetConsoleMode", &[]);
                self.a.test32(Rax, Rax);
                self.a.jcc(Cc::E, skip);
                self.a.load(Rcx, plus(handles, 8));
                self.a.load32(Rdx, tmp);
                self.a.alui32(Alu::Or, Rdx, 4);
                self.win_call("SetConsoleMode", &[]);
                self.a.bind(skip);
            }
            // Ctrl+C puts colors and the cursor back too
            self.on_ctrl_c();
        }
        for st in self.gstore.clone() {
            if let Store::Dyn { p, a, .. } = st {
                self.a.lea(Rax, a.at(0));
                self.a.store(p.at(0), Rax);
            }
        }
        if self.os == Os::Windows && self.uses_rt(Rt::ArgsInit) {
            self.call_rt(Rt::ArgsInit);
        }
        self.task_start();
        let main = self.fn_labels[self.prog.main];
        self.a.call(main);
        if self.rt_labels.contains_key(&Rt::TaskSpawn) {
            // the program ends when every task it started has finished
            self.call_rt(Rt::TaskDrain);
        }
        self.a.movi(Rax, 0);
        self.exit_rax();
        entry
    }

    /// Is this runtime routine part of the program?
    /// Paired rounds (vector.rs pair_rounds) only pay where the divider sets
    /// the pace. On Intel's Skylake to Rocket Lake cores (family 6, these
    /// models) a double add takes 4 cycles, as long as a divide takes to
    /// start, so the adds set it: pair_off = 1 there, and the plain loop
    /// runs. Newer Intel cores add in 2 or 3, and AMD's divide is slower.
    fn pair_gate(&mut self) {
        const SLOW: [i32; 15] = [0x4E, 0x5E, 0x55, 0x8E, 0x9E, 0xA5, 0xA6, 0x66, 0x7D, 0x7E, 0x6A, 0x6C, 0x8C, 0x8D, 0xA7];
        let off = self.bss("pair_off", 8);
        let (done, slow) = (self.a.label(), self.a.label());
        for r in [Rax, Rbx, Rcx, Rdx] {
            self.a.push(r);
        }
        // "GenuineIntel"
        self.a.movi(Rax, 0);
        self.a.cpuid();
        self.a.alui32(Alu::Cmp, Rbx, 0x756e_6547);
        self.a.jcc(Cc::Ne, done);
        self.a.alui32(Alu::Cmp, Rcx, 0x6c65_746e);
        self.a.jcc(Cc::Ne, done);
        self.a.movi(Rax, 1);
        self.a.cpuid();
        self.a.mov(Rcx, Rax);
        self.a.shr_i(Rcx, 8);
        self.a.alui(Alu::And, Rcx, 0xF);
        self.a.alui(Alu::Cmp, Rcx, 6);
        self.a.jcc(Cc::Ne, done);
        // the model: extended model bits above the plain ones
        self.a.mov(Rcx, Rax);
        self.a.shr_i(Rcx, 4);
        self.a.alui(Alu::And, Rcx, 0xF);
        self.a.shr_i(Rax, 12);
        self.a.alui(Alu::And, Rax, 0xF0);
        self.a.alu(Alu::Or, Rcx, Rax);
        for m in SLOW {
            self.a.alui(Alu::Cmp, Rcx, m);
            self.a.jcc(Cc::E, slow);
        }
        self.a.jmp(done);
        self.a.bind(slow);
        self.a.store_imm(off, 1);
        self.a.bind(done);
        for r in [Rdx, Rcx, Rbx, Rax] {
            self.a.pop(r);
        }
    }

    pub(crate) fn uses_rt(&self, r: Rt) -> bool {
        self.rt_labels.contains_key(&r)
    }

    // ---------- scopes ----------

    fn emit_drop(&mut self, d: Cleanup) {
        match d {
            Cleanup::Temp(loc) => {
                self.a.load(Rdi, loc.at(0));
                self.call_rt(Rt::Free);
            }
            Cleanup::Var(key) => {
                let Some(&ver) = self.f.cur.get(&key) else { return };
                let ty = self.var(key).vers[ver as usize];
                if !self.owned(key, ver) || !(owns_heap(ty) || ty.is_task()) {
                    return;
                }
                let mm = self.var_base(VarRef { key, ver });
                self.a.load(Rdi, mm);
                self.drop_rdi(ty);
            }
        }
    }

    /// Lets go of the value of type `ty` whose pointer is in rdi: frees a
    /// string or list, detaches a task, waits for a thread.
    pub(crate) fn drop_rdi(&mut self, ty: Ty) {
        if ty.is_task() {
            self.call_rt(crate::threads::drop_rt(ty));
        } else if let Ty::Struct(id) = ty {
            self.call_rt(Rt::StructFree(id));
        } else if ty.is_list() {
            self.free_list_rdi(ty);
        } else {
            self.call_rt(Rt::Free);
        }
    }

    /// rdi = a list of type t: frees it and what's in it.
    pub(crate) fn free_list_rdi(&mut self, t: Ty) {
        if let Some(s) = t.struct_items() {
            self.call_rt(Rt::StructListFree(s));
        } else if let (Some(_), Ty::List(li)) = (t.list_items(), t) {
            self.call_rt(Rt::NestedFree(li));
        } else {
            self.a.movi(Rsi, (t.elem() == Ty::Str) as i64);
            self.a.movi(Rdx, 0);
            self.call_rt(Rt::ListFree);
        }
    }

    /// rax (rdx) = a value of type t that owns heap: rax (rdx) = a copy of
    /// its own.
    fn copy_rax(&mut self, t: Ty) {
        if t == Ty::Str {
            self.a.mov(Rdi, Rax);
            self.a.mov(Rsi, Rdx);
            self.call_rt(Rt::StrCopy);
        } else if let Ty::Struct(id) = t {
            self.a.mov(Rdi, Rax);
            self.call_rt(Rt::StructCopy(id));
        } else if t.is_list() {
            self.a.mov(Rdi, Rax);
            self.copy_list_rdi(t);
        }
    }

    /// rdi = a list of type t: emptied (what was in it freed).
    pub(crate) fn clear_list_rdi(&mut self, t: Ty) {
        if let Some(s) = t.struct_items() {
            self.call_rt(Rt::StructListClear(s));
        } else if let (Some(_), Ty::List(li)) = (t.list_items(), t) {
            self.call_rt(Rt::NestedClear(li));
        } else {
            self.a.movi(Rsi, (t.elem() == Ty::Str) as i64);
            self.call_rt(Rt::ListClear);
        }
    }

    /// rdi = a list of type t -> rax = a copy with its own items.
    pub(crate) fn copy_list_rdi(&mut self, t: Ty) {
        if let Some(s) = t.struct_items() {
            self.call_rt(Rt::StructListCopy(s));
        } else if let (Some(_), Ty::List(li)) = (t.list_items(), t) {
            self.call_rt(Rt::NestedCopy(li));
        } else {
            self.a.movi(Rsi, t.elem_size() as i64);
            self.a.movi(Rdx, (t.elem() == Ty::Str) as i64);
            self.call_rt(Rt::ListCopy);
        }
    }

    /// rdi = a string builder, rsi = a list of type t: adds its text.
    pub(crate) fn sb_list_rsi(&mut self, t: Ty) {
        if let (true, Ty::List(li)) = (t.is_opt(), t) {
            self.call_rt(Rt::SbOpt(li, false));
        } else if let Some(s) = t.struct_items() {
            self.call_rt(Rt::SbStructList(s));
        } else if let Some(e) = t.enum_items() {
            self.call_rt(Rt::SbEnumList(e));
        } else if let (Some(_), Ty::List(li)) = (t.list_items(), t) {
            self.call_rt(Rt::SbNested(li));
        } else {
            self.a.movi(Rdx, list_kind(t));
            self.a.movi(Rcx, t.elem_size() as i64);
            self.call_rt(Rt::SbList);
        }
    }

    /// Frees what scopes[from..] own (innermost first), without leaving them.
    fn emit_drops(&mut self, from: usize) {
        for si in (from..self.f.scopes.len()).rev() {
            let items: Vec<Cleanup> = self.f.scopes[si].iter().rev().copied().collect();
            for d in items {
                self.emit_drop(d);
            }
        }
    }

    fn block(&mut self, ss: &[Stmt]) {
        self.f.scopes.push(vec![]);
        for s in ss {
            self.stmt(s);
        }
        let top = self.f.scopes.len() - 1;
        self.emit_drops(top);
        self.f.scopes.pop();
    }

    // ---------- statements ----------

    /// Evaluates a value that is about to be stored: a borrowed string is copied.
    fn value_owned(&mut self, e: &Expr) {
        self.expr(e);
        if e.ty == Ty::Str && needs_copy(e) {
            self.a.mov(Rdi, Rax);
            self.a.mov(Rsi, Rdx);
            self.call_rt(Rt::StrCopy);
        } else if e.ty.is_list() && needs_copy(e) {
            self.a.mov(Rdi, Rax);
            self.copy_list_rdi(e.ty);
        } else if let (Ty::Struct(id), true) = (e.ty, needs_copy(e)) {
            self.a.mov(Rdi, Rax);
            self.call_rt(Rt::StructCopy(id));
        }
    }

    fn stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Decl(r, e) => {
                if matches!(self.var(r.key).kind, LocalKind::Borrowed) {
                    self.expr(e);
                } else {
                    self.value_owned(e);
                }
                let t = e.ty;
                match self.storage(*r) {
                    Store::Direct(l) => self.store_val(l.at(0), t),
                    Store::Dyn { p, a, .. } => {
                        self.store_val(a.at(0), t);
                        self.a.lea(Rax, a.at(0));
                        self.a.store(p.at(0), Rax);
                    }
                }
                self.f.cur.insert(r.key, r.ver);
                if let VarKey::Local(_) = r.key {
                    self.f.scopes.last_mut().unwrap().push(Cleanup::Var(r.key));
                }
            }
            Stmt::Replace(r, e) => {
                self.value_owned(e);
                self.replace(*r, e.ty);
            }
            Stmt::Assign(p, e, _) if crate::ir::self_append(p, e).is_some() => {
                // s += ...: added where the string is (see ir::self_append)
                let rest = crate::ir::self_append(p, e).unwrap();
                let bl = self.slot(3);
                let mm = self.place_mem(p);
                self.a.load(Rsi, mm);
                self.a.load(Rdx, plus(mm, 8));
                self.a.lea(Rdi, bl.at(0));
                self.call_rt(Rt::SbAdopt);
                self.build_into(bl, rest);
                self.a.lea(Rdi, bl.at(0));
                self.call_rt(Rt::SbFinish);
                let mm = self.place_mem(p);
                self.store_val(mm, Ty::Str);
            }
            Stmt::Assign(p, e, _) => {
                let t = self.place_ty(p);
                if t.is_task() {
                    // the task that was here keeps running on its own
                    self.expr(e);
                    self.a.push(Rax);
                    let mm = self.place_mem(p);
                    self.a.load(Rdi, mm);
                    self.call_rt(crate::threads::drop_rt(t));
                    self.a.pop(Rax);
                } else if owns_heap(t) {
                    self.value_owned(e);
                    self.a.push(Rdx);
                    self.a.push(Rax);
                    let mm = self.place_mem(p);
                    self.a.load(Rdi, mm);
                    self.drop_rdi(t);
                    self.a.pop(Rax);
                    self.a.pop(Rdx);
                } else {
                    self.expr(e);
                }
                let mm = self.place_mem(p);
                self.store_val(mm, t);
            }
            Stmt::OpAssign(p, op, e, sp) => {
                let t = self.place_ty(p);
                self.expr(e);
                self.a.push(Rax);
                let mm = self.place_mem(p);
                self.a.load(Rax, mm);
                self.a.pop(Rcx);
                self.arith(*op, t, *sp);
                let mm = self.place_mem(p);
                self.a.store(mm, Rax);
            }
            Stmt::IncDec(p, inc, sp) => {
                let t = self.place_ty(p);
                let mm = self.place_mem(p);
                self.a.load(Rax, mm);
                self.a.movi(Rcx, if t == Ty::F64 { 1f64.to_bits() as i64 } else { 1 });
                self.arith(if *inc { BinOp::Add } else { BinOp::Sub }, t, *sp);
                let mm = self.place_mem(p);
                self.a.store(mm, Rax);
            }
            Stmt::Expr(e) => {
                self.expr(e);
                if is_temp(e) {
                    self.a.mov(Rdi, Rax);
                    self.drop_rdi(e.ty);
                } else if e.ty.is_task() {
                    // started and not kept: it runs on its own
                    self.a.mov(Rdi, Rax);
                    self.call_rt(crate::threads::drop_rt(e.ty));
                }
            }
            Stmt::If(arms, els) => {
                let end = self.a.label();
                for (c, body) in arms {
                    let next = self.a.label();
                    self.cond_jump(c, next, false);
                    self.block(body);
                    self.a.jmp(end);
                    self.a.bind(next);
                }
                if let Some(b) = els {
                    self.block(b);
                }
                self.a.bind(end);
            }
            Stmt::While(c, body) => {
                let top = self.a.here();
                let brk = self.a.label();
                self.cond_jump(c, brk, false);
                let depth = self.f.scopes.len();
                self.f.loops.push(LoopCx { brk, cont: top, depth });
                self.block(body);
                self.f.loops.pop();
                self.a.jmp(top);
                self.a.bind(brk);
            }
            Stmt::For { var, ty, start, end, inclusive, body, .. } => self.for_loop(*var, *ty, start, end, *inclusive, body),
            Stmt::Switch { subject, cases, default } => self.switch(subject.as_ref(), cases, default.as_ref()),
            Stmt::Break | Stmt::Continue => {
                let l = self.f.loops.last().expect("break outside a loop");
                let (target, depth) = (if matches!(s, Stmt::Break) { l.brk } else { l.cont }, l.depth);
                self.emit_drops(depth);
                self.a.jmp(target);
            }
            Stmt::Return(e) => {
                if let Some(e) = e {
                    self.value_owned(e);
                    if e.ty != Ty::Never && e.ty != Ty::Void {
                        let rs = match self.f.ret_slot {
                            Some(l) => l,
                            None => {
                                let l = self.slot(2);
                                self.f.ret_slot = Some(l);
                                l
                            }
                        };
                        self.store_val(rs.at(0), e.ty);
                        self.emit_drops(0);
                        self.load_val(rs.at(0), e.ty);
                    } else {
                        self.emit_drops(0);
                    }
                } else {
                    self.emit_drops(0);
                }
                let exit = self.f.exit.unwrap();
                self.a.jmp(exit);
            }
            Stmt::Destroy(r, ty, _) => {
                let mm = self.var_base(*r);
                if ty.is_task() {
                    self.a.load(Rdi, mm);
                    self.call_rt(crate::threads::drop_rt(*ty));
                    let mm = self.var_base(*r);
                    self.a.store_imm(mm, 0);
                } else if ty.is_list() {
                    self.a.load(Rdi, mm);
                    self.a.movi(Rsi, (ty.elem() == Ty::Str) as i64);
                    self.a.movi(Rdx, 1);
                    self.call_rt(Rt::ListFree);
                    self.lea_empty_list(Rax);
                    let mm = self.var_base(*r);
                    self.a.store(mm, Rax);
                } else if *ty == Ty::Str {
                    self.a.load(Rdi, mm);
                    self.call_rt(Rt::WipeFree);
                    self.lea_lit(Rax, "");
                    let mm = self.var_base(*r);
                    self.a.store(mm, Rax);
                    self.a.store_imm(plus(mm, 8), 0);
                } else {
                    self.a.store_imm(mm, 0);
                }
            }
            Stmt::Print(ps) => self.print(ps, 1),
            Stmt::Assert(c, ps) => {
                let ok = self.a.label();
                self.cond_jump(c, ok, true);
                self.print(ps, 2);
                self.a.movi(Rax, 1);
                self.exit_rax();
                self.a.bind(ok);
            }
            Stmt::SetField { at: s, op, value, span } => {
                let ty = self.slot_ty(s);
                match op {
                    None => self.value_owned(value),
                    Some(_) => self.expr(value),
                }
                let v = self.slot(2);
                self.store_val(v.at(0), ty);
                let loc = self.slot_loc(s);
                let mm = self.slot_mem(loc);
                self.a.lea(Rdi, mm);
                match op {
                    None => {
                        if owns_heap(ty) {
                            self.a.push(Rdi);
                            self.a.load(Rdi, m(Rdi, 0));
                            self.drop_rdi(ty);
                            self.a.pop(Rdi);
                        }
                        self.load_val(v.at(0), ty);
                        self.store_item(m(Rdi, 0), ty);
                    }
                    Some(op) => {
                        self.a.push(Rdi);
                        self.load_item(m(Rdi, 0), ty);
                        self.a.load(Rcx, v.at(0));
                        self.arith(*op, ty, *span);
                        self.a.pop(Rdi);
                        self.store_item(m(Rdi, 0), ty);
                    }
                }
            }
            Stmt::ListAdd(s, e) => {
                let lty = self.slot_ty(s);
                self.value_owned(e);
                let v = self.slot(2);
                self.store_val(v.at(0), e.ty);
                let loc = self.slot_loc(s);
                let mm = self.slot_mem(loc);
                self.a.load(Rdi, mm);
                self.a.movi(Rsi, lty.elem_size() as i64);
                self.call_rt(Rt::ListAdd);
                let mm = self.slot_mem(loc);
                self.a.store(mm, Rax);
                self.a.mov(Rdi, Rdx);
                self.load_val(v.at(0), e.ty);
                self.store_item(m(Rdi, 0), e.ty);
            }
            Stmt::ListInsert { list, index, value, span } => {
                let lty = self.slot_ty(list);
                self.value_owned(value);
                let v = self.slot(2);
                self.store_val(v.at(0), value.ty);
                let loc = self.slot_loc(list);
                self.expr(index);
                self.a.mov(Rdx, Rax);
                let out = self.index_stub(*span, Rdx, Rdi);
                let mm = self.slot_mem(loc);
                self.a.load(Rdi, mm);
                self.a.alu_m(Alu::Cmp, Rdx, m(Rdi, crate::lists::LEN));
                self.a.jcc(Cc::A, out);
                self.a.movi(Rsi, lty.elem_size() as i64);
                self.call_rt(Rt::ListInsert);
                let mm = self.slot_mem(loc);
                self.a.store(mm, Rax);
                self.a.mov(Rdi, Rdx);
                self.load_val(v.at(0), value.ty);
                self.store_item(m(Rdi, 0), value.ty);
            }
            Stmt::ListClear(s) => {
                let lty = self.slot_ty(s);
                let loc = self.slot_loc(s);
                let mm = self.slot_mem(loc);
                self.a.load(Rdi, mm);
                self.clear_list_rdi(lty);
            }
        }
    }

    /// rdi = address of item `idx` of `list` (registers), after checking
    /// the index is inside the list. Changes rax.
    fn item_addr(&mut self, list: R, idx: R, item: Ty, sp: Span) {
        let out = self.index_stub(sp, idx, list);
        self.a.alu_m(Alu::Cmp, idx, m(list, crate::lists::LEN));
        self.a.jcc(Cc::Ae, out);
        self.item_at(list, idx, item);
    }

    /// rdi = address of item `idx` of `list`, unchecked. Changes rax.
    fn item_at(&mut self, list: R, idx: R, item: Ty) {
        match item_size(item) {
            16 => {
                self.a.mov(Rax, idx);
                self.a.shl_i(Rax, 4);
                self.a.lea(Rdi, mi(list, Rax, 1, crate::lists::ITEMS));
            }
            n => self.a.lea(Rdi, mi(list, idx, n as u8, crate::lists::ITEMS)),
        }
    }

    /// rax (+ rdx for a string) = the list item of type `item` at `mm`.
    fn load_item(&mut self, mm: Mem, item: Ty) {
        match item_size(item) {
            16 => self.load_val(mm, Ty::Str),
            8 => self.a.load(Rax, mm),
            4 if item.is_signed() => self.a.movsxd_m(Rax, mm),
            4 => self.a.load32(Rax, mm),
            2 => {
                self.a.load_u16(Rax, mm);
                if item.is_signed() {
                    self.a.movsx16(Rax, Rax);
                }
            }
            _ => self.a.load_u8(Rax, mm),
        }
    }

    /// The list item at `mm` = rax (+ rdx for a string).
    fn store_item(&mut self, mm: Mem, item: Ty) {
        match item_size(item) {
            16 => self.store_val(mm, Ty::Str),
            8 => self.a.store(mm, Rax),
            4 => self.a.store32(mm, Rax),
            2 => self.a.store16(mm, Rax),
            _ => self.a.store8(mm, Rax),
        }
    }

    fn replace(&mut self, r: VarRef, t: Ty) {
        let v = self.var(r.key);
        let prev = self.f.cur.get(&r.key).copied().unwrap_or(r.ver);
        let old_ty = v.vers[(prev as usize).min(v.vers.len() - 1)];
        match self.storage(r) {
            Store::Direct(l) => {
                self.store_val(l.at(0), t);
                if (owns_heap(old_ty) || old_ty.is_task()) && self.owned(r.key, prev) && prev != r.ver {
                    let old = self.storage(VarRef { key: r.key, ver: prev });
                    if let Store::Direct(ol) = old {
                        self.a.load(Rdi, ol.at(0));
                        self.drop_rdi(old_ty);
                    }
                }
            }
            Store::Dyn { p, a, b } => {
                // new home = the one that isn't current
                let use_a = self.a.label();
                self.a.load(R11, p.at(0));
                self.a.lea(Rcx, a.at(0));
                self.a.alu(Alu::Cmp, R11, Rcx);
                self.a.jcc(Cc::Ne, use_a);
                self.a.lea(Rcx, b.at(0));
                self.a.bind(use_a);
                self.store_val(m(Rcx, 0), t);
                self.a.store(p.at(0), Rcx);
                if owns_heap(old_ty) || old_ty.is_task() {
                    self.a.load(Rdi, m(R11, 0));
                    self.drop_rdi(old_ty);
                }
            }
        }
        self.f.cur.insert(r.key, r.ver);
    }

    fn for_loop(&mut self, var: VarRef, ty: Ty, start: &Expr, end: &Expr, inclusive: bool, body: &[Stmt]) {
        self.f.scopes.push(vec![]);
        let depth = self.f.scopes.len() - 1;
        self.f.cur.insert(var.key, 0);
        self.expr(start);
        let vm = self.var_base(var);
        self.a.store(vm, Rax);
        self.expr(end);
        let e = self.slot(1);
        self.a.store(e.at(0), Rax);
        let signed = ty.is_signed();
        let brk = self.a.label();
        let cont = self.a.label();
        let ge = if signed { Cc::Ge } else { Cc::Ae };
        let gt = if signed { Cc::G } else { Cc::A };
        let vm = self.var_base(var);
        self.a.load(Rax, vm);
        self.a.alu_m(Alu::Cmp, Rax, e.at(0));
        self.a.jcc(if inclusive { gt } else { ge }, brk);
        let top = self.a.here();
        self.f.loops.push(LoopCx { brk, cont, depth });
        for s in body {
            self.stmt(s);
        }
        self.f.loops.pop();
        self.emit_drops(depth);
        self.a.bind(cont);
        let vm = self.var_base(var);
        self.a.load(Rax, vm);
        if inclusive {
            self.a.alu_m(Alu::Cmp, Rax, e.at(0));
            self.a.jcc(ge, brk);
            self.a.inc(Rax);
            self.a.store(vm, Rax);
            self.a.jmp(top);
        } else {
            self.a.inc(Rax);
            self.a.store(vm, Rax);
            self.a.alu_m(Alu::Cmp, Rax, e.at(0));
            self.a.jcc(invert(ge), top);
        }
        self.a.bind(brk);
        self.f.scopes.pop();
    }

    fn switch(&mut self, subject: Option<&Expr>, cases: &[Case], default: Option<&Vec<Stmt>>) {
        let end = self.a.label();
        let bodies: Vec<Label> = cases.iter().map(|_| self.a.label()).collect();
        let def = default.map(|_| self.a.label());
        let miss = def.unwrap_or(end);
        self.f.scopes.push(vec![]);
        let outer = self.f.scopes.len() - 1;
        match subject {
            None => {
                for (i, c) in cases.iter().enumerate() {
                    for p in &c.pats {
                        if let Pat::Cond(e) = p {
                            self.cond_jump(e, bodies[i], true);
                        }
                    }
                }
                self.a.jmp(miss);
            }
            Some(e) => {
                let t = e.ty;
                self.expr(e);
                let sl = self.slot(t.slots());
                self.store_val(sl.at(0), t);
                if is_temp(e) {
                    self.f.scopes[outer].push(Cleanup::Temp(sl));
                }
                if t == Ty::Str {
                    for (i, c) in cases.iter().enumerate() {
                        for p in &c.pats {
                            if let Pat::Str(s) = p {
                                self.a.load(Rdi, sl.at(0));
                                self.a.load(Rsi, sl.at(1));
                                self.lea_lit(Rdx, s);
                                self.a.movi(Rcx, s.len() as i64);
                                self.call_rt(Rt::StrEq);
                                self.a.test32(Rax, Rax);
                                self.a.jcc(Cc::Ne, bodies[i]);
                            }
                        }
                    }
                    self.a.jmp(miss);
                } else {
                    self.a.load(Rax, sl.at(0));
                    if !self.jump_table(cases, &bodies, miss) {
                        for (i, c) in cases.iter().enumerate() {
                            for p in &c.pats {
                                match p {
                                    Pat::Int(x) => {
                                        self.cmp_imm(Rax, *x as i64);
                                        self.a.jcc(Cc::E, bodies[i]);
                                    }
                                    Pat::Range(lo, hi) => {
                                        self.a.mov(Rcx, Rax);
                                        self.a.movi(Rdx, *lo as i64);
                                        self.a.alu(Alu::Sub, Rcx, Rdx);
                                        self.a.movi(Rdx, (*hi - *lo) as i64);
                                        self.a.alu(Alu::Cmp, Rcx, Rdx);
                                        self.a.jcc(Cc::Be, bodies[i]);
                                    }
                                    _ => {}
                                }
                            }
                        }
                        self.a.jmp(miss);
                    }
                }
            }
        }
        for (i, c) in cases.iter().enumerate() {
            self.a.bind(bodies[i]);
            self.block(&c.body);
            if c.falls {
                let next = if i + 1 < cases.len() { bodies[i + 1] } else { def.unwrap_or(end) };
                self.a.jmp(next);
            } else {
                self.a.jmp(end);
            }
        }
        if let (Some(b), Some(l)) = (default, def) {
            self.a.bind(l);
            self.block(b);
        }
        self.a.bind(end);
        self.emit_drops(outer);
        self.f.scopes.pop();
    }

    /// Dense whole-number cases jump straight to the right body (value in rax).
    fn jump_table(&mut self, cases: &[Case], bodies: &[Label], miss: Label) -> bool {
        let mut vals: Vec<(i128, usize)> = vec![];
        for (i, c) in cases.iter().enumerate() {
            for p in &c.pats {
                match p {
                    Pat::Int(x) => vals.push((*x, i)),
                    Pat::Range(lo, hi) if hi - lo <= 256 => {
                        for x in *lo..=*hi {
                            vals.push((x, i));
                        }
                    }
                    _ => return false,
                }
            }
        }
        if vals.len() < 4 {
            return false;
        }
        let lo = vals.iter().map(|v| v.0).min().unwrap();
        let hi = vals.iter().map(|v| v.0).max().unwrap();
        let span = hi - lo;
        if span > 1024 || span > 3 * vals.len() as i128 + 8 {
            return false;
        }
        let mut map: HashMap<i128, usize> = HashMap::new();
        for (x, i) in vals {
            map.entry(x).or_insert(i);
        }
        if lo != 0 {
            self.a.movi(Rcx, lo as i64);
            self.a.alu(Alu::Sub, Rax, Rcx);
        }
        self.cmp_imm(Rax, span as i64);
        self.a.jcc(Cc::A, miss);
        let table = self.a.label();
        self.a.lea(Rcx, rip(Target::Label(table)));
        self.a.movsxd_m(Rax, mi(Rcx, Rax, 4, 0));
        self.a.alu(Alu::Add, Rax, Rcx);
        self.a.jmp_r(Rax);
        self.a.bind(table);
        for x in lo..=hi {
            let target = map.get(&x).map(|&i| bodies[i]).unwrap_or(miss);
            self.a.table_entry(target, table);
        }
        true
    }

    /// Writes the pieces to fd 1 (stdout) or 2 (stderr).
    fn print(&mut self, ps: &[Piece], fd: i64) {
        if ps.iter().all(|p| matches!(p, Piece::Text(_))) {
            let text: String = ps.iter().map(|p| if let Piece::Text(t) = p { t.as_str() } else { "" }).collect();
            self.a.movi(Rdi, fd);
            self.lea_lit(Rsi, &text);
            self.a.movi(Rdx, text.len() as i64);
            self.call_rt(Rt::Write);
            return;
        }
        let bl = self.build(ps);
        self.a.lea(Rdi, bl.at(0));
        self.call_rt(Rt::SbFinish);
        self.a.push(Rax);
        self.a.mov(Rsi, Rax);
        self.a.movi(Rdi, fd);
        self.call_rt(Rt::Write);
        self.a.pop(Rdi);
        self.call_rt(Rt::Free);
    }

    /// Appends every piece to a new string builder; returns where it lives.
    fn build(&mut self, ps: &[Piece]) -> Loc {
        let bl = self.slot(3);
        self.a.movi(Rax, 0);
        for k in 0..3 {
            self.a.store(bl.at(k), Rax);
        }
        self.build_into(bl, ps);
        bl
    }

    /// Appends the pieces to the builder at bl.
    fn build_into(&mut self, bl: Loc, ps: &[Piece]) {
        for p in ps {
            match p {
                Piece::Text(t) => {
                    if t.is_empty() {
                        continue;
                    }
                    self.a.lea(Rdi, bl.at(0));
                    self.lea_lit(Rsi, t);
                    self.a.movi(Rdx, t.len() as i64);
                    self.call_rt(Rt::SbAppend);
                }
                Piece::Val(v) => {
                    self.expr(v);
                    match v.ty {
                        Ty::Str => {
                            let temp = is_temp(v);
                            if temp {
                                self.a.push(Rax);
                            }
                            self.a.mov(Rsi, Rax);
                            self.a.lea(Rdi, bl.at(0));
                            self.call_rt(Rt::SbAppend);
                            if temp {
                                self.a.pop(Rdi);
                                self.call_rt(Rt::Free);
                            }
                        }
                        Ty::Char => {
                            self.a.mov32(Rsi, Rax);
                            self.a.lea(Rdi, bl.at(0));
                            self.call_rt(Rt::SbChar);
                        }
                        Ty::Bool => {
                            let done = self.a.label();
                            let (t, f) = (crate::he_runtime::word("true"), crate::he_runtime::word("false"));
                            self.lea_lit(Rsi, t);
                            self.a.movi(Rdx, t.len() as i64);
                            self.a.test32(Rax, Rax);
                            self.a.jcc(Cc::Ne, done);
                            self.lea_lit(Rsi, f);
                            self.a.movi(Rdx, f.len() as i64);
                            self.a.bind(done);
                            self.a.lea(Rdi, bl.at(0));
                            self.call_rt(Rt::SbAppend);
                        }
                        Ty::Addr => {
                            self.a.mov(Rsi, Rax);
                            self.a.lea(Rdi, bl.at(0));
                            self.call_rt(Rt::SbHex);
                        }
                        Ty::F64 => {
                            self.a.mov(Rsi, Rax);
                            self.a.lea(Rdi, bl.at(0));
                            self.call_rt(Rt::SbDouble);
                        }
                        Ty::Enum(id) => {
                            self.a.mov(Rsi, Rax);
                            self.a.lea(Rdi, bl.at(0));
                            self.call_rt(Rt::SbEnum(id));
                        }
                        Ty::Struct(id) => {
                            let temp = is_temp(v);
                            if temp {
                                self.a.push(Rax);
                            }
                            self.a.mov(Rsi, Rax);
                            self.a.lea(Rdi, bl.at(0));
                            self.call_rt(Rt::SbStruct(id));
                            if temp {
                                self.a.pop(Rdi);
                                self.drop_rdi(v.ty);
                            }
                        }
                        Ty::List(_) => {
                            let temp = is_temp(v);
                            if temp {
                                self.a.push(Rax);
                            }
                            self.a.mov(Rsi, Rax);
                            self.a.lea(Rdi, bl.at(0));
                            if let (true, Ty::List(li)) = (v.ty.is_opt(), v.ty) {
                                // shown alone: a string as it is
                                self.call_rt(Rt::SbOpt(li, true));
                            } else {
                                self.sb_list_rsi(v.ty);
                            }
                            if temp {
                                self.a.pop(Rdi);
                                self.drop_rdi(v.ty);
                            }
                        }
                        Ty::Void | Ty::Never => {}
                        t => {
                            self.a.mov(Rsi, Rax);
                            self.a.lea(Rdi, bl.at(0));
                            self.a.movi(Rdx, t.is_signed() as i64);
                            self.call_rt(Rt::SbInt);
                        }
                    }
                }
            }
        }

    }

    // ---------- expressions ----------

    fn cond_jump(&mut self, e: &Expr, target: Label, when: bool) {
        match &e.kind {
            EK::Bool(b) => {
                if *b == when {
                    self.a.jmp(target);
                }
            }
            EK::Unary(UnOp::Not, a) => self.cond_jump(a, target, !when),
            EK::Binary(BinOp::And, a, b) => {
                if when {
                    let skip = self.a.label();
                    self.cond_jump(a, skip, false);
                    self.cond_jump(b, target, true);
                    self.a.bind(skip);
                } else {
                    self.cond_jump(a, target, false);
                    self.cond_jump(b, target, false);
                }
            }
            EK::Binary(BinOp::Or, a, b) => {
                if when {
                    self.cond_jump(a, target, true);
                    self.cond_jump(b, target, true);
                } else {
                    let skip = self.a.label();
                    self.cond_jump(a, skip, true);
                    self.cond_jump(b, target, false);
                    self.a.bind(skip);
                }
            }
            EK::Binary(op, a, b) if op.is_compare() && a.ty != Ty::F64 => {
                self.operands(a, b);
                self.a.alu(Alu::Cmp, Rax, Rcx);
                let cc = cc_for(*op, a.ty.is_signed());
                self.a.jcc(if when { cc } else { invert(cc) }, target);
            }
            _ => {
                self.expr(e);
                self.a.test32(Rax, Rax);
                self.a.jcc(if when { Cc::Ne } else { Cc::E }, target);
            }
        }
    }

    /// rax = left, rcx = right
    fn operands(&mut self, a: &Expr, b: &Expr) {
        if let EK::Int(v) = b.kind {
            self.expr(a);
            self.a.movi(Rcx, v as i64);
            return;
        }
        self.expr(a);
        self.a.push(Rax);
        self.expr(b);
        self.a.mov(Rcx, Rax);
        self.a.pop(Rax);
    }

    /// rax = rax `op` rcx, as type `ty`, with the checks the build asks for.
    fn arith(&mut self, op: BinOp, ty: Ty, sp: Span) {
        if ty == Ty::F64 && op == BinOp::Rem {
            self.a.mov(Rdi, Rax);
            self.a.mov(Rsi, Rcx);
            self.call_rt(Rt::FMod);
            return;
        }
        if ty == Ty::F64 {
            self.a.movq_xr(X0, Rax);
            self.a.movq_xr(X1, Rcx);
            match op {
                BinOp::Add => self.a.addsd(X0, X1),
                BinOp::Sub => self.a.subsd(X0, X1),
                BinOp::Mul => self.a.mulsd(X0, X1),
                _ => self.a.divsd(X0, X1),
            }
            self.a.movq_rx(Rax, X0);
            return;
        }
        if ty == Ty::Char {
            let op = if op == BinOp::Sub { Alu::Sub } else { Alu::Add };
            self.a.alu(op, Rax, Rcx);
            let bad = self.stub(sp, "this isn't a valid char (chars go from 0 to 1114111)");
            self.a.movi(Rcx, 0x10FFFF);
            self.a.alu(Alu::Cmp, Rax, Rcx);
            self.a.jcc(Cc::A, bad);
            return;
        }
        let signed = ty.is_signed();
        let wide = ty.bits() == 64;
        let of = if self.debug { Some(self.stub(sp, &format!("the result doesn't fit in {} ({})", ty.name(), range_text(ty)))) } else { None };
        match op {
            BinOp::Add | BinOp::Sub => {
                self.a.alu(if op == BinOp::Add { Alu::Add } else { Alu::Sub }, Rax, Rcx);
                self.overflow(ty, of, if signed { Cc::O } else { Cc::B });
            }
            BinOp::Mul => {
                if !signed && wide {
                    self.a.mul(Rcx);
                    if let Some(l) = of {
                        self.a.jcc(Cc::O, l);
                    }
                } else {
                    self.a.imul(Rax, Rcx);
                    self.overflow(ty, of, Cc::O);
                }
            }
            BinOp::Div | BinOp::Rem => {
                let z = self.stub(sp, "dividing by zero");
                self.a.test(Rcx, Rcx);
                self.a.jcc(Cc::E, z);
                if signed {
                    let done = self.a.label();
                    if wide {
                        // i64 min / -1 doesn't fit and would crash the CPU instruction
                        let normal = self.a.label();
                        self.a.alui(Alu::Cmp, Rcx, -1);
                        self.a.jcc(Cc::Ne, normal);
                        if op == BinOp::Div {
                            self.a.neg(Rax);
                            if let Some(l) = of {
                                self.a.jcc(Cc::O, l);
                            }
                        } else {
                            self.a.movi(Rax, 0);
                        }
                        self.a.jmp(done);
                        self.a.bind(normal);
                    }
                    self.a.cqo();
                    self.a.idiv(Rcx);
                    if op == BinOp::Rem {
                        self.a.mov(Rax, Rdx);
                    } else if !wide {
                        self.overflow(ty, of, Cc::O);
                    }
                    self.a.bind(done);
                } else {
                    self.a.movi(Rdx, 0);
                    self.a.div(Rcx);
                    if op == BinOp::Rem {
                        self.a.mov(Rax, Rdx);
                    }
                }
            }
            BinOp::Shl => {
                self.a.shl_cl(Rax);
                self.wrap(ty);
            }
            BinOp::Shr => {
                if signed {
                    self.a.sar_cl(Rax);
                } else {
                    self.a.shr_cl(Rax);
                }
            }
            BinOp::BitAnd => self.a.alu(Alu::And, Rax, Rcx),
            BinOp::BitOr => self.a.alu(Alu::Or, Rax, Rcx),
            BinOp::BitXor => self.a.alu(Alu::Xor, Rax, Rcx),
            _ => unreachable!("not arithmetic"),
        }
    }

    /// After an add/sub/mul: report (debug) or wrap (release).
    fn overflow(&mut self, ty: Ty, of: Option<Label>, flag: Cc) {
        match of {
            Some(l) => {
                if ty.bits() == 64 {
                    self.a.jcc(flag, l);
                } else {
                    self.check_fit(ty, l);
                }
            }
            None => self.wrap(ty),
        }
    }

    fn expr(&mut self, e: &Expr) {
        match &e.kind {
            EK::Int(v) => self.a.movi(Rax, *v as i64),
            EK::Float(bits) => self.a.movi(Rax, *bits as i64),
            EK::Bool(b) => self.a.movi(Rax, *b as i64),
            EK::Str(s) => {
                self.lea_lit(Rax, s);
                self.a.movi(Rdx, s.len() as i64);
            }
            EK::Load(p) => {
                let mm = self.place_mem(p);
                self.load_val(mm, e.ty);
            }
            EK::Unary(op, a) => {
                self.expr(a);
                match op {
                    UnOp::Not => self.a.alui32(Alu::Xor, Rax, 1),
                    UnOp::BitNot => {
                        self.a.not(Rax);
                        self.wrap(e.ty);
                    }
                    UnOp::Neg if e.ty == Ty::F64 => {
                        // flip the sign bit
                        self.a.movi(Rcx, i64::MIN);
                        self.a.alu(Alu::Xor, Rax, Rcx);
                    }
                    UnOp::Neg => {
                        self.a.neg(Rax);
                        let of = if self.debug { Some(self.stub(e.span, &format!("the result doesn't fit in {} ({})", e.ty.name(), range_text(e.ty)))) } else { None };
                        self.overflow(e.ty, of, Cc::O);
                    }
                }
            }
            EK::Binary(op, a, b) => match op {
                BinOp::And | BinOp::Or => {
                    let no = self.a.label();
                    let done = self.a.label();
                    self.cond_jump(e, no, false);
                    self.a.movi(Rax, 1);
                    self.a.jmp(done);
                    self.a.bind(no);
                    self.a.movi(Rax, 0);
                    self.a.bind(done);
                }
                op if op.is_compare() && a.ty == Ty::F64 => {
                    self.operands(a, b);
                    self.fcmp(*op);
                }
                op if op.is_compare() => {
                    self.operands(a, b);
                    self.a.alu(Alu::Cmp, Rax, Rcx);
                    self.a.setcc(cc_for(*op, a.ty.is_signed()), Rax);
                    self.a.movzx8(Rax, Rax);
                }
                _ => {
                    self.operands(a, b);
                    self.arith(*op, e.ty, e.span);
                }
            },
            EK::Cast(a) => self.cast(a, e.ty, e.span),
            EK::Call(fid, args) => self.call(*fid, args),
            EK::StrLen(a) => {
                self.expr(a);
                let temp = is_temp(a);
                if temp {
                    self.a.push(Rax);
                }
                self.a.mov(Rdi, Rax);
                self.a.mov(Rsi, Rdx);
                self.call_rt(Rt::StrChars);
                if temp {
                    self.a.pop(Rdi);
                    self.a.push(Rax);
                    self.call_rt(Rt::Free);
                    self.a.pop(Rax);
                }
            }
            EK::RandRange(a, b) => {
                self.expr(a);
                let at = self.slot(1);
                self.a.store(at.at(0), Rax);
                self.expr(b);
                self.a.mov(Rsi, Rax);
                self.a.load(Rdi, at.at(0));
                let bad = self.stub(e.span, "random(a, b) needs a to be at most b");
                self.a.alu(Alu::Cmp, Rdi, Rsi);
                self.a.jcc(Cc::G, bad);
                self.call_rt(Rt::RandRange);
            }
            EK::StrAt(s, i) => {
                self.expr(s);
                let ss = self.slot(2);
                self.store_val(ss.at(0), Ty::Str);
                self.expr(i);
                self.a.mov(Rdx, Rax);
                self.a.load(Rdi, ss.at(0));
                self.a.load(Rsi, ss.at(1));
                self.call_rt(Rt::StrAt);
                if is_temp(s) {
                    self.a.push(Rax);
                    self.a.load(Rdi, ss.at(0));
                    self.call_rt(Rt::Free);
                    self.a.pop(Rax);
                }
                let bad = self.stub(e.span, "this index is outside the string");
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::S, bad);
            }
            EK::StrDecode(s, i) | EK::StrNext(s, i) => {
                self.expr(s);
                let ss = self.slot(2);
                self.store_val(ss.at(0), Ty::Str);
                self.expr(i);
                self.a.mov(Rdx, Rax);
                self.a.load(Rdi, ss.at(0));
                self.a.load(Rsi, ss.at(1));
                self.call_rt(if matches!(e.kind, EK::StrDecode(..)) { Rt::StrDecode } else { Rt::StrNext });
                if is_temp(s) {
                    self.a.push(Rax);
                    self.a.load(Rdi, ss.at(0));
                    self.call_rt(Rt::Free);
                    self.a.pop(Rax);
                }
            }
            EK::StrEq(a, b) => {
                self.expr(a);
                let sa = self.slot(2);
                self.store_val(sa.at(0), Ty::Str);
                self.expr(b);
                let sb = self.slot(2);
                self.store_val(sb.at(0), Ty::Str);
                self.a.load(Rdi, sa.at(0));
                self.a.load(Rsi, sa.at(1));
                self.a.load(Rdx, sb.at(0));
                self.a.load(Rcx, sb.at(1));
                self.call_rt(Rt::StrEq);
                if is_temp(a) || is_temp(b) {
                    self.a.push(Rax);
                    for (x, sl) in [(a, sa), (b, sb)] {
                        if is_temp(x) {
                            self.a.load(Rdi, sl.at(0));
                            self.call_rt(Rt::Free);
                        }
                    }
                    self.a.pop(Rax);
                }
            }
            EK::Concat(ps) => {
                if ps.iter().all(|p| matches!(p, Piece::Text(_))) {
                    let text: String = ps.iter().map(|p| if let Piece::Text(t) = p { t.as_str() } else { "" }).collect();
                    self.lea_lit(Rax, &text);
                    self.a.movi(Rdx, text.len() as i64);
                    return;
                }
                let bl = self.build(ps);
                self.a.lea(Rdi, bl.at(0));
                self.call_rt(Rt::SbFinish);
            }
            EK::Address(p) => {
                let mm = self.place_mem(p);
                self.a.lea(Rax, mm);
            }
            EK::Input { prompt, place, secret } => self.input(prompt, place.as_ref(), *secret),
            EK::Exit(a) => {
                self.expr(a);
                self.exit_rax();
            }
            EK::Spawn(fid, args) => self.spawn(*fid, args, false),
            EK::Thread(fid, args) => self.spawn(*fid, args, true),
            EK::Await(p) => {
                let thread = self.place_ty(p).is_thread();
                let gone = self.stub(e.span, if thread { "there's no thread here to await (it was awaited already)" } else { "there's no task here to await (it was awaited already)" });
                let mm = self.place_mem(p);
                self.a.load(Rax, mm);
                let mm = self.place_mem(p);
                self.a.store_imm(mm, 0);
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::E, gone);
                self.a.mov(Rdi, Rax);
                self.call_rt(if thread { Rt::ThreadJoin } else { Rt::TaskAwait });
            }
            EK::AwaitAll(p) => {
                // the variable is left an empty list
                let res = self.place_ty(p).task_result();
                let mm = self.place_mem(p);
                self.a.load(Rdi, mm);
                self.lea_empty_list(Rax);
                let mm = self.place_mem(p);
                self.a.store(mm, Rax);
                if res == Ty::Void {
                    self.call_rt(Rt::ThreadListDrop);
                } else {
                    self.call_rt(Rt::ThreadAwaitAll(item_size(res) as u8));
                }
            }
            EK::TaskDone(p) => {
                let thread = self.place_ty(p).is_thread();
                let mm = self.place_mem(p);
                self.a.load(Rdi, mm);
                self.call_rt(if thread { Rt::ThreadDone } else { Rt::TaskIsDone });
            }
            EK::Key(a) => {
                self.expr(a);
                self.a.mov(Rdi, Rax);
                self.call_rt(Rt::Key);
            }
            EK::Wait(a, how) => {
                self.expr(a);
                self.a.mov(Rdi, Rax);
                self.call_rt(match how {
                    WaitIn::Ns => Rt::WaitNs,
                    WaitIn::Ms => Rt::WaitMs,
                    WaitIn::MsDouble => Rt::WaitMsF,
                });
            }
            EK::Clock => self.call_rt(Rt::Clock),
            EK::ListLit(items) => {
                if items.is_empty() {
                    self.lea_empty_list(Rax);
                    return;
                }
                let size = e.ty.elem_size();
                self.a.movi(Rdi, items.len() as i64);
                self.a.movi(Rsi, size as i64);
                self.call_rt(Rt::ListNew);
                let l = self.slot(1);
                self.a.store(l.at(0), Rax);
                for (k, it) in items.iter().enumerate() {
                    self.value_owned(it);
                    self.a.load(Rcx, l.at(0));
                    let at = crate::lists::ITEMS + size * k as i32;
                    self.store_item(m(Rcx, at), it.ty);
                }
                self.a.load(Rax, l.at(0));
            }
            EK::Index(l, i) => {
                self.expr(l);
                let ls = self.slot(1);
                self.a.store(ls.at(0), Rax);
                self.expr(i);
                self.a.mov(Rdx, Rax);
                self.a.load(Rcx, ls.at(0));
                self.item_addr(Rcx, Rdx, e.ty, e.span);
                self.load_item(m(Rdi, 0), e.ty);
                if is_temp(l) {
                    if owns_heap(e.ty) {
                        // moved out: the list mustn't free it
                        self.a.movi(Rcx, 0);
                        self.a.store(m(Rdi, 0), Rcx);
                    }
                    self.a.push(Rdx);
                    self.a.push(Rax);
                    self.a.load(Rdi, ls.at(0));
                    self.drop_rdi(l.ty);
                    self.a.pop(Rax);
                    self.a.pop(Rdx);
                }
            }
            EK::OptValue(x) => {
                // item 0, or the program stops: there's none
                self.expr(x);
                let ls = self.slot(1);
                self.a.store(ls.at(0), Rax);
                let none = self.stub(e.span, "this has no value: it's none");
                self.a.alui_m(Alu::Cmp, m(Rax, crate::lists::LEN), 0);
                self.a.jcc(Cc::E, none);
                self.a.lea(Rdi, m(Rax, crate::lists::ITEMS));
                self.load_item(m(Rdi, 0), e.ty);
                if is_temp(x) {
                    if owns_heap(e.ty) {
                        // moved out: the optional mustn't free it
                        self.a.movi(Rcx, 0);
                        self.a.store(m(Rdi, 0), Rcx);
                    }
                    self.a.push(Rdx);
                    self.a.push(Rax);
                    self.a.load(Rdi, ls.at(0));
                    self.drop_rdi(x.ty);
                    self.a.pop(Rax);
                    self.a.pop(Rdx);
                }
            }
            EK::OptOr(x, d) => {
                // item 0 (its own), or d
                let (none, done) = (self.a.label(), self.a.label());
                self.expr(x);
                let ls = self.slot(1);
                self.a.store(ls.at(0), Rax);
                self.a.alui_m(Alu::Cmp, m(Rax, crate::lists::LEN), 0);
                self.a.jcc(Cc::E, none);
                self.a.lea(Rdi, m(Rax, crate::lists::ITEMS));
                self.load_item(m(Rdi, 0), e.ty);
                if owns_heap(e.ty) {
                    if is_temp(x) {
                        self.a.movi(Rcx, 0);
                        self.a.store(m(Rdi, 0), Rcx);
                    } else {
                        self.copy_rax(e.ty);
                    }
                }
                self.a.jmp(done);
                self.a.bind(none);
                self.value_owned(d);
                self.a.bind(done);
                if is_temp(x) {
                    self.a.push(Rdx);
                    self.a.push(Rax);
                    self.a.load(Rdi, ls.at(0));
                    self.drop_rdi(x.ty);
                    self.a.pop(Rax);
                    self.a.pop(Rdx);
                }
            }
            EK::StructNew(id, fields) => {
                let def = crate::ir::struct_def(*id);
                self.a.movi(Rdi, def.size as i64);
                self.call_rt(Rt::Alloc);
                let ps = self.slot(1);
                self.a.store(ps.at(0), Rax);
                for (f, e) in def.fields.iter().zip(fields) {
                    self.value_owned(e);
                    self.a.load(Rcx, ps.at(0));
                    self.store_item(m(Rcx, f.off), f.ty);
                }
                self.a.load(Rax, ps.at(0));
            }
            EK::Field(b, i) => {
                let Ty::Struct(id) = b.ty else { unreachable!() };
                let f = crate::ir::struct_def(id).fields[*i as usize].clone();
                self.expr(b);
                self.a.mov(Rdi, Rax);
                self.load_item(m(Rdi, f.off), f.ty);
                if is_temp(b) {
                    if owns_heap(f.ty) {
                        // moved out: the struct mustn't free it
                        self.a.movi(Rcx, 0);
                        self.a.store(m(Rdi, f.off), Rcx);
                    }
                    self.a.push(Rdx);
                    self.a.push(Rax);
                    self.drop_rdi(b.ty);
                    self.a.pop(Rax);
                    self.a.pop(Rdx);
                }
            }
            EK::ListLen(l) => {
                self.expr(l);
                if is_temp(l) {
                    self.a.load(Rcx, m(Rax, crate::lists::LEN));
                    self.a.push(Rcx);
                    self.a.mov(Rdi, Rax);
                    self.drop_rdi(l.ty);
                    self.a.pop(Rax);
                } else {
                    self.a.load(Rax, m(Rax, crate::lists::LEN));
                }
            }
            EK::File(op, args) => {
                self.expr(&args[0]);
                let ps = self.slot(2);
                self.store_val(ps.at(0), Ty::Str);
                let ds = self.slot(2);
                if let Some(d) = args.get(1) {
                    self.expr(d);
                    self.store_val(ds.at(0), Ty::Str);
                }
                self.load_val(ps.at(0), Ty::Str);
                self.a.mov(Rdi, Rax);
                self.a.mov(Rsi, Rdx);
                match op {
                    FileOp::Read => self.call_rt(Rt::FileRead),
                    FileOp::Exists => self.call_rt(Rt::FileExists),
                    FileOp::Delete => self.call_rt(Rt::FileDelete),
                    _ => {
                        self.a.load(Rdx, ds.at(0));
                        self.a.load(Rcx, ds.at(1));
                        self.a.movi(R8, if *op == FileOp::Append { 2 } else { 1 });
                        self.call_rt(Rt::FileWrite);
                    }
                }
                let temps: Vec<Loc> = args.iter().zip([ps, ds]).filter(|(a, _)| is_temp(a)).map(|(_, s)| s).collect();
                if !temps.is_empty() {
                    self.a.push(Rax);
                    self.a.push(Rdx);
                    for s in temps {
                        self.a.load(Rdi, s.at(0));
                        self.call_rt(Rt::Free);
                    }
                    self.a.pop(Rdx);
                    self.a.pop(Rax);
                }
                match op {
                    FileOp::Read => self.file_errors(Rdx, *op, e.span),
                    FileOp::Exists => {}
                    _ => self.file_errors(Rax, *op, e.span),
                }
            }
            EK::Parse(a) => {
                self.expr(a);
                let temp = is_temp(a);
                if temp {
                    self.a.push(Rax);
                }
                let to = e.ty;
                let bad = self.stub(e.span, &parse_msg(to));
                self.a.mov(Rdi, Rax);
                self.a.mov(Rsi, Rdx);
                self.a.movi(Rdx, to.is_signed() as i64);
                self.call_rt(if to == Ty::F64 { Rt::ParseDouble } else { Rt::ParseInt });
                if temp {
                    self.a.pop(Rdi);
                    self.a.push(Rax);
                    self.a.push(Rdx);
                    self.call_rt(Rt::Free);
                    self.a.pop(Rdx);
                    self.a.pop(Rax);
                }
                self.a.test(Rdx, Rdx);
                self.a.jcc(Cc::E, bad);
                if to.is_int() && to.bits() < 64 {
                    if to.is_signed() {
                        self.cmp_imm(Rax, to.min() as i64);
                        self.a.jcc(Cc::L, bad);
                        self.cmp_imm(Rax, to.max() as i64);
                        self.a.jcc(Cc::G, bad);
                    } else {
                        self.cmp_imm(Rax, to.max() as i64);
                        self.a.jcc(Cc::A, bad);
                    }
                }
            }
            EK::ListRemove(s, i) => {
                let lty = self.slot_ty(s);
                let loc = self.slot_loc(s);
                self.expr(i);
                let at = self.slot(1);
                self.a.store(at.at(0), Rax);
                self.a.mov(Rdx, Rax);
                let mm = self.slot_mem(loc);
                self.a.load(Rcx, mm);
                self.item_addr(Rcx, Rdx, lty.elem(), e.span);
                self.load_item(m(Rdi, 0), lty.elem());
                let item = self.slot(2);
                self.store_val(item.at(0), Ty::Str);
                let mm = self.slot_mem(loc);
                self.a.load(Rdi, mm);
                self.a.movi(Rsi, lty.elem_size() as i64);
                self.a.load(Rdx, at.at(0));
                self.call_rt(Rt::ListRemove);
                self.load_val(item.at(0), Ty::Str);
            }
            EK::Args => {
                self.rt_label(Rt::ArgsInit);
                let a = self.bss("args", 8);
                self.a.load(Rax, a);
            }
            EK::ListPop(s) => {
                let lty = self.slot_ty(s);
                let empty = self.stub(e.span, "pop() on an empty list");
                let loc = self.slot_loc(s);
                let mm = self.slot_mem(loc);
                self.a.load(Rcx, mm);
                self.a.load(Rdx, m(Rcx, crate::lists::LEN));
                self.a.test(Rdx, Rdx);
                self.a.jcc(Cc::E, empty);
                self.a.dec(Rdx);
                self.a.store(m(Rcx, crate::lists::LEN), Rdx);
                self.item_at(Rcx, Rdx, lty.elem());
                self.load_item(m(Rdi, 0), lty.elem());
            }
            EK::Method(m, args) => {
                // every value to its own slot first: working one out can call routines
                let mut slots = vec![];
                for a in args {
                    self.expr(a);
                    let sl = self.slot(a.ty.slots());
                    self.store_val(sl.at(0), a.ty);
                    slots.push(sl);
                }
                let regs = [Rdi, Rsi, Rdx, Rcx, R8, R9];
                let mut k = 0;
                for (a, sl) in args.iter().zip(&slots) {
                    for w in 0..a.ty.slots() as i32 {
                        self.a.load(regs[k], sl.at(w));
                        k += 1;
                    }
                }
                self.call_rt(m.rt());
                if args.iter().any(is_temp) {
                    self.a.push(Rdx);
                    self.a.push(Rax);
                    for (a, sl) in args.iter().zip(&slots) {
                        if is_temp(a) {
                            self.a.load(Rdi, sl.at(0));
                            self.drop_rdi(a.ty);
                        }
                    }
                    self.a.pop(Rax);
                    self.a.pop(Rdx);
                }
            }
        }
    }

    /// Starts a task or a thread: the arguments are pushed like for a
    /// call, and it gets its own copy of each string (a thread: of each
    /// string, list and struct).
    fn spawn(&mut self, fid: usize, args: &[Arg], thread: bool) {
        let mut pushed: i32 = 0;
        for a in args {
            let Arg::Val(v) = a else { unreachable!("tasks and threads have no mut parameters") };
            // a task or thread owns copies of its strings, lists and structs
            self.value_owned(v);
            match v.ty {
                Ty::Str => {
                    self.a.push(Rdx);
                    self.a.push(Rax);
                    pushed += 2;
                }
                Ty::Void | Ty::Never => {}
                _ => {
                    self.a.push(Rax);
                    pushed += 1;
                }
            }
        }
        self.spawn_call(fid, pushed as u32, thread);
        if pushed > 0 {
            self.a.alui(Alu::Add, Rsp, 8 * pushed);
        }
    }

    /// The call that starts a task (or thread), once its arguments are where
    /// a call to `fid` would have them.
    pub(crate) fn spawn_call(&mut self, fid: usize, stack_words: u32, thread: bool) {
        let l = self.fn_labels[fid];
        self.a.lea(Rax, rip(Target::Label(l)));
        self.a.movi(R11, stack_words as i64);
        if self.prog.funcs[fid].params.iter().any(|p| owns_heap(p.0)) || owns_heap(self.prog.funcs[fid].ret) {
            // a task or thread frees what it was given (and what it gave
            // back, if nobody awaits it) with a routine of its function's.
            // Without the optimizer every argument word is on the stack, so
            // there are as many stack words as words.
            let words: u32 = self.prog.funcs[fid].params.iter().map(|p| p.0.slots()).sum();
            let free = self.rt_label(Rt::ThreadFree(fid as u32, stack_words == words));
            self.a.lea(R10, rip(Target::Label(free)));
        } else {
            self.a.movi(R10, 0);
        }
        self.call_rt(if thread { Rt::ThreadStart } else { Rt::TaskSpawn });
    }

    fn cast(&mut self, a: &Expr, to: Ty, sp: Span) {
        self.expr(a);
        let from = a.ty;
        if from == to || from == Ty::Never {
            return;
        }
        if to == Ty::F64 {
            self.to_double(from);
            return;
        }
        if from == Ty::F64 {
            let bad = self.stub(sp, &format!("this value doesn't fit in {} ({})", to.name(), range_text(to)));
            self.from_double(to, bad);
            return;
        }
        let msg = format!("this value doesn't fit in {} ({})", to.name(), range_text(to));
        if to.is_int() {
            if from == Ty::Bool || (from.min() >= to.min() && from.max() <= to.max()) {
                return;
            }
            let bad = self.stub(sp, &msg);
            if (from == Ty::U64 && to.is_signed()) || (from.is_signed() && to == Ty::U64) {
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::S, bad);
            }
            if to.bits() < 64 {
                self.check_fit(to, bad);
            }
        } else if to == Ty::Char {
            let bad = self.stub(sp, &format!("this value isn't a char (chars go from 0 to {})", 0x10FFFF));
            self.a.movi(Rcx, 0x10FFFF);
            self.a.alu(Alu::Cmp, Rax, Rcx);
            self.a.jcc(Cc::A, bad);
        }
    }

    /// rax = (a cc b) for doubles in rax (a) and rcx (b); false when
    /// either is NaN, except for !=.
    fn fcmp(&mut self, op: BinOp) {
        self.a.movq_xr(X0, Rax);
        self.a.movq_xr(X1, Rcx);
        match op {
            BinOp::Gt | BinOp::Ge => self.a.ucomisd(X0, X1),
            BinOp::Lt | BinOp::Le => self.a.ucomisd(X1, X0),
            _ => self.a.ucomisd(X0, X1),
        }
        match op {
            BinOp::Gt | BinOp::Lt => self.a.setcc(Cc::A, Rax),
            BinOp::Ge | BinOp::Le => self.a.setcc(Cc::Ae, Rax),
            BinOp::Eq => {
                self.a.setcc(Cc::E, Rax);
                self.a.setcc(Cc::Np, Rcx);
                self.a.alu32(Alu::And, Rax, Rcx);
            }
            _ => {
                self.a.setcc(Cc::Ne, Rax);
                self.a.setcc(Cc::P, Rcx);
                self.a.alu32(Alu::Or, Rax, Rcx);
            }
        }
        self.a.movzx8(Rax, Rax);
    }

    /// rax = the whole number of type `from` in rax, as a double.
    fn to_double(&mut self, from: Ty) {
        if from == Ty::U64 {
            // above 2^63 cvtsi2sd sees a negative number: halve, keeping the
            // lowest bit so it still rounds right, and double again
            let (big, done) = (self.a.label(), self.a.label());
            self.a.test(Rax, Rax);
            self.a.jcc(Cc::S, big);
            self.a.cvtsi2sd(X0, Rax);
            self.a.jmp(done);
            self.a.bind(big);
            self.a.mov(Rcx, Rax);
            self.a.shr_i(Rcx, 1);
            self.a.alui32(Alu::And, Rax, 1);
            self.a.alu(Alu::Or, Rcx, Rax);
            self.a.cvtsi2sd(X0, Rcx);
            self.a.addsd(X0, X0);
            self.a.bind(done);
        } else {
            self.a.cvtsi2sd(X0, Rax);
        }
        self.a.movq_rx(Rax, X0);
    }

    /// rax = the double in rax cut toward zero to `to`, or jump to `bad`
    /// if that doesn't fit (or it's NaN).
    fn from_double(&mut self, to: Ty, bad: Label) {
        let (lo, hi) = double_range(to);
        self.a.movq_xr(X0, Rax);
        self.a.movi(Rcx, lo.to_bits() as i64);
        self.a.movq_xr(X1, Rcx);
        // below: needs x > lo (or x >= lo for int.long, whose lowest is exact)
        self.a.ucomisd(X0, X1);
        self.a.jcc(if to == Ty::I64 { Cc::B } else { Cc::Be }, bad);
        self.a.movi(Rcx, hi.to_bits() as i64);
        self.a.movq_xr(X1, Rcx);
        self.a.ucomisd(X1, X0);
        self.a.jcc(Cc::Be, bad);
        if to == Ty::U64 {
            let (small, done) = (self.a.label(), self.a.label());
            self.a.movi(Rcx, (9223372036854775808f64).to_bits() as i64);
            self.a.movq_xr(X1, Rcx);
            self.a.ucomisd(X0, X1);
            self.a.jcc(Cc::B, small);
            self.a.subsd(X0, X1);
            self.a.cvttsd2si(Rax, X0);
            self.a.movi(Rcx, i64::MIN);
            self.a.alu(Alu::Xor, Rax, Rcx);
            self.a.jmp(done);
            self.a.bind(small);
            self.a.cvttsd2si(Rax, X0);
            self.a.bind(done);
        } else {
            self.a.cvttsd2si(Rax, X0);
        }
    }

    fn call(&mut self, fid: usize, args: &[Arg]) {
        let mut pushed: i32 = 0;
        let mut temps = vec![];
        for a in args {
            match a {
                Arg::Val(v) => {
                    // a global the callee may replace goes as a copy
                    let copy = owns_heap(v.ty) && crate::effects::borrowed_global(v).is_some_and(|g| self.writes[fid].changes(g));
                    if copy {
                        self.value_owned(v);
                    } else {
                        self.expr(v);
                    }
                    let temp = copy || is_temp(v);
                    match v.ty {
                        Ty::Str => {
                            self.a.push(Rdx);
                            self.a.push(Rax);
                            pushed += 2;
                            if temp {
                                temps.push((pushed - 1, v.ty));
                            }
                        }
                        Ty::Void | Ty::Never => {}
                        _ => {
                            self.a.push(Rax);
                            pushed += 1;
                            if temp {
                                temps.push((pushed - 1, v.ty));
                            }
                        }
                    }
                }
                Arg::Ref(p, _) => {
                    let mm = self.place_mem(p);
                    self.a.lea(Rax, mm);
                    self.a.push(Rax);
                    pushed += 1;
                }
            }
        }
        self.a.call(self.fn_labels[fid]);
        if !temps.is_empty() {
            self.a.push(Rdx);
            self.a.push(Rax);
            for (t, ty) in temps {
                self.a.load(Rdi, m(Rsp, 16 + 8 * (pushed - 1 - t)));
                self.drop_rdi(ty);
            }
            self.a.pop(Rax);
            self.a.pop(Rdx);
        }
        if pushed > 0 {
            self.a.alui(Alu::Add, Rsp, 8 * pushed);
        }
    }

    /// Reads into `place` (rax = whether it did), or with no place gives
    /// back the line in rax, rdx ("" at the end of input).
    fn input(&mut self, prompt: &[Piece], place: Option<&Place>, secret: bool) {
        let ty = place.map(|p| self.place_ty(p)).unwrap_or(Ty::Str);
        let temp = !prompt.iter().all(|p| matches!(p, Piece::Text(_)));
        if temp {
            let bl = self.build(prompt);
            self.a.lea(Rdi, bl.at(0));
            self.call_rt(Rt::SbFinish);
        } else {
            let text: String = prompt.iter().map(|p| if let Piece::Text(t) = p { t.as_str() } else { "" }).collect();
            self.lea_lit(Rax, &text);
            self.a.movi(Rdx, text.len() as i64);
        }
        let ps = self.slot(1);
        self.a.store(ps.at(0), Rax);
        self.a.mov(Rdi, Rax);
        self.a.mov(Rsi, Rdx);
        self.a.movi(Rdx, secret as i64);
        let kind = match ty {
            Ty::Str => 0,
            Ty::Char => 3,
            Ty::Bool => 4,
            Ty::F64 => 5,
            t if t.is_signed() => 1,
            _ => 2,
        };
        if ty == Ty::F64 {
            // the input routine reads doubles only in programs that need it
            self.rt_label(Rt::ParseDouble);
        }
        self.a.movi(Rcx, kind);
        if ty.is_int() {
            self.a.movi(R8, ty.min() as i64);
            self.a.movi(R9, ty.max() as i64);
        }
        self.call_rt(Rt::Input);
        let res = self.slot(3);
        self.a.store(res.at(0), Rax);
        self.a.store(res.at(1), Rdx);
        self.a.store(res.at(2), Rcx);
        if temp {
            self.a.load(Rdi, ps.at(0));
            self.call_rt(Rt::Free);
        }
        let Some(place) = place else {
            self.a.load(Rax, res.at(1));
            self.a.load(Rdx, res.at(2));
            return;
        };
        let done = self.a.label();
        self.a.load(Rax, res.at(0));
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::E, done);
        if ty == Ty::Str {
            let mm = self.place_mem(place);
            self.a.load(Rdi, mm);
            self.call_rt(Rt::Free);
            self.a.load(Rax, res.at(1));
            self.a.load(Rdx, res.at(2));
            let mm = self.place_mem(place);
            self.store_val(mm, Ty::Str);
        } else {
            self.a.load(Rax, res.at(1));
            let mm = self.place_mem(place);
            self.a.store(mm, Rax);
        }
        self.a.load(Rax, res.at(0));
        self.a.bind(done);
    }
}
