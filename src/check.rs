// Name resolution and type checking: turns the syntax tree into typed IR.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::ast::{self, BinOp, CasePat, ExprKind, StmtKind, UnOp, Vis};
use crate::diag::{Diag, SourceFile, Span};
use crate::ir::{self, Arg, FileOp, LocalKind, Meth, Pat, Piece, Place, Ty, Var, VarKey, VarRef, EK};

pub struct Unit {
    pub files: Vec<ast::FileAst>,
    /// Resolved include targets for each file.
    pub includes: Vec<Vec<u32>>,
    pub entry: u32,
}

#[derive(Clone, Debug)]
enum CVal {
    /// Integer constant; `None` = untyped (adapts to where it's used).
    Int(i128, Option<Ty>),
    Bool(bool),
    Char(u32),
    Str(String),
    Float(f64),
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Pending,
    InProgress,
    Done,
}

struct PInfo {
    name: String,
    ty: Ty,
    is_mut: bool,
    default: Option<CVal>,
}

struct FnInfo<'a> {
    name: String,
    /// a method: `self` (its first parameter) can change the struct's fields
    self_mut: bool,
    file: u32,
    is_async: bool,
    decl: &'a ast::FnDecl,
    params: Vec<PInfo>,
    ret_decl: Option<Ty>,
    state: State,
    ret: Option<Ty>,
}

struct ConstInfo<'a> {
    file: u32,
    decl: &'a ast::ConstDecl,
    state: State,
    val: Option<CVal>,
}

struct Cx {
    file: u32,
    is_main: bool,
    name: String,
    locals: Vec<Var>,
    scopes: Vec<(u32, HashMap<String, VarKey>)>,
    cur_ver: HashMap<VarKey, u32>,
    loop_depth: u32,
    ret_decl: Option<Ty>,
    rets: Vec<(Ty, Span)>,
    top_block: u32,
    /// lists being looped over with `for x in list` (they can't change size)
    walking: Vec<VarKey>,
    /// in a `mut self` method: self, whose fields may change
    mut_self: Option<VarKey>,
    /// variables changed so far (see for_each), and whether a function
    /// was called or the code waits (then globals may change too)
    written: Vec<VarKey>,
    calls: bool,
    /// (local, version) -> the `:=` that made it without a written type,
    /// as (file, offset): such a variable can be made wider (see run)
    auto_local: HashMap<(u32, u32), (u32, u32)>,
    /// inside `unsafe ...`
    unsafe_depth: u32,
}

impl Cx {
    fn cur_block(&self) -> u32 {
        self.scopes.last().unwrap().0
    }
}

const BUILTINS: &[&str] = &["print", "input", "exit"];

/// Building for Windows? (`os` is "windows" then, else "linux")
static TARGET_WINDOWS: AtomicBool = AtomicBool::new(false);

pub fn set_target(windows: bool) {
    TARGET_WINDOWS.store(windows, Ordering::Relaxed);
}

/// The text of a string literal with nothing put in it.
fn plain_literal(e: &ast::Expr) -> Option<String> {
    let ExprKind::Str(parts) = &e.kind else { return None };
    let mut s = String::new();
    for p in parts {
        match p {
            ast::StrPart::Text(t) => s.push_str(t),
            ast::StrPart::Expr(..) => return None,
        }
    }
    Some(s)
}
/// Built in too, but the names stay free: a variable can be called `round`,
/// and a function of the program's own with one of these names wins.
const SOFT_BUILTINS: &[&str] = &[
    "wait", "clock", "assert", "sqrt", "abs", "floor", "ceil", "round", "min", "max", "sin", "cos", "tan", "atan", "atan2", "exp", "log", "log2", "log10",
    "pow", "read_file", "write_file", "append_file", "file_exists", "delete_file", "key", "random", "seed", "clear", "cursor", "color", "hide_cursor",
    "show_cursor", "cores", "sys", "win", "win_function", "memory",
];
/// The math builtins: name, how many doubles they take.
const MATH: &[(&str, usize)] = &[
    ("sqrt", 1),
    ("abs", 1),
    ("floor", 1),
    ("ceil", 1),
    ("round", 1),
    ("min", 2),
    ("max", 2),
    ("sin", 1),
    ("cos", 1),
    ("tan", 1),
    ("atan", 1),
    ("atan2", 2),
    ("exp", 1),
    ("log", 1),
    ("log2", 1),
    ("log10", 1),
    ("pow", 2),
];
/// The terminal builtins: lines of their own, they write escape sequences.
const SCREEN: &[&str] = &["clear", "cursor", "color", "hide_cursor", "show_cursor"];
/// Color names and their ANSI numbers (the background is 10 more).
const COLORS: &[(&str, u8)] = &[
    ("black", 30),
    ("red", 31),
    ("green", 32),
    ("yellow", 33),
    ("blue", 34),
    ("magenta", 35),
    ("cyan", 36),
    ("white", 37),
    ("default", 39),
    ("gray", 90),
    ("bright_red", 91),
    ("bright_green", 92),
    ("bright_yellow", 93),
    ("bright_blue", 94),
    ("bright_magenta", 95),
    ("bright_cyan", 96),
    ("bright_white", 97),
];
const LIST_METHODS: &[&str] = &["add", "pop", "clear", "insert", "remove", "sort", "sort_by", "reverse", "shuffle", "join", "contains", "find", "slice"];
const TYPE_NAMES: &[&str] = &["int", "byte", "bool", "char", "string", "double", "float", "address"];

pub struct Checker<'a> {
    unit: &'a Unit,
    srcs: &'a [SourceFile],
    pub diags: Vec<Diag>,
    fns: Vec<FnInfo<'a>>,
    glob_fns: HashMap<String, usize>,
    priv_fns: HashMap<(u32, String), usize>,
    consts: Vec<ConstInfo<'a>>,
    glob_consts: HashMap<String, usize>,
    priv_consts: HashMap<(u32, String), usize>,
    visible: Vec<Vec<bool>>,
    globals: Vec<Var>,
    global_names: HashMap<String, u32>,
    global_pre: Vec<Option<Ty>>,
    global_in_fns: Vec<bool>,
    out: Vec<Option<ir::Func>>,
    unicode: bool,
    blocks: u32,
    structs: HashMap<String, u16>,
    enums: HashMap<String, u16>,
    /// methods: (struct, name) -> the function
    methods: HashMap<(u16, String), usize>,
    screen: bool,
    /// Each struct's field defaults (None: the type's zero)
    struct_defaults: Vec<Vec<Option<FieldDefault<'a>>>>,
    /// how deep field defaults are being built (a default that needs itself)
    default_depth: u32,
    /// Number types that grow: a variable made with := and no written type
    /// takes the type of everything put in it later. `requests` are what
    /// this check found (`total := 0`, then `total += big`: total's `:=`
    /// wants int.long); `hints` are the ones from the check before.
    hints: HashMap<(u32, u32), Ty>,
    requests: HashMap<(u32, u32), Ty>,
    /// (global, version) -> its `:=`, like Cx::auto_local
    auto_global: HashMap<(u32, u32), (u32, u32)>,
    /// `timer` on its own: a global timer made when the program starts,
    /// seen from every file (when the timer prelude is in)
    timer_global: Option<u32>,
}

/// A field's default: a constant, or for a struct or list field a value
/// built from constants (`Point(1, 0)`, `[1, 2]`), made anew each time.
#[derive(Clone)]
enum FieldDefault<'a> {
    Const(CVal),
    Built(u32, &'a ast::Expr),
}

/// The type that holds every value of two whole-number types: the wider
/// one, or for signed and unsigned a signed one wider than both (int and
/// unsigned int meet in int.long); None for a 64-bit unsigned and a
/// signed number.
fn unify_ints(a: Ty, b: Ty) -> Option<Ty> {
    if !a.is_int() || !b.is_int() {
        return None;
    }
    if a.is_signed() == b.is_signed() {
        return Some(if a.bits() >= b.bits() { a } else { b });
    }
    let (s, u) = if a.is_signed() { (a, b) } else { (b, a) };
    if s.bits() > u.bits() {
        return Some(s);
    }
    [Ty::I16, Ty::I32, Ty::I64].into_iter().find(|t| t.bits() > u.bits())
}

fn fits(v: i128, t: Ty) -> bool {
    v >= t.min() && v <= t.max()
}

fn default_int(v: i128) -> Option<Ty> {
    if fits(v, Ty::I32) {
        Some(Ty::I32)
    } else if fits(v, Ty::I64) {
        Some(Ty::I64)
    } else if fits(v, Ty::U64) {
        Some(Ty::U64)
    } else {
        None
    }
}

fn range_text(t: Ty) -> String {
    format!("{} to {}", t.min(), t.max())
}

/// Can a thread give back a value of this type?
fn thread_result(t: Ty) -> bool {
    t.is_int() || t.is_list() || t.is_struct() || t.is_enum() || matches!(t, Ty::Bool | Ty::Char | Ty::Str | Ty::F64)
}

/// Can a list of threads give back values of this type (as a list of them:
/// there are no lists of lists)?
fn threads_result(t: Ty) -> bool {
    thread_result(t) && !t.is_list() && Ty::list_of(t).is_some()
}

fn printable(t: Ty) -> bool {
    t.is_int() || t.is_list() || t.is_struct() || t.is_enum() || matches!(t, Ty::Bool | Ty::Char | Ty::Str | Ty::Addr | Ty::Never | Ty::F64)
}

/// Can every value of this whole-number type become a double exactly?
fn fits_double(t: Ty) -> bool {
    t.is_int() && t.bits() <= 32
}

/// The variable a borrowed value comes from: `x`, `x[i]`, `x.f[i]`.
/// Is this the word `none` (no value)? (A variable named none would be
/// found first; this only decides how the other side is read.)
fn is_none(e: &ast::Expr) -> bool {
    matches!(&e.kind, ExprKind::Ident(n) if n == "none")
}

/// Does a function's body give back a value anywhere (`return x`)? One
/// that doesn't gives back nothing, so calls back into it while it's being
/// checked need nothing worked out.
fn gives_value(b: &ast::Block) -> bool {
    b.stmts.iter().any(|s| match &s.kind {
        StmtKind::Return(v) => v.is_some(),
        StmtKind::If { arms, els } => arms.iter().any(|(_, b)| gives_value(b)) || els.as_ref().is_some_and(gives_value),
        StmtKind::While { body, .. } | StmtKind::For { body, .. } | StmtKind::ForEach { body, .. } => gives_value(body),
        StmtKind::Switch { cases, default, .. } => cases.iter().any(|c| gives_value(&c.body)) || default.as_ref().is_some_and(gives_value),
        _ => false,
    })
}

fn borrow_root(e: &ir::Expr) -> Option<VarKey> {
    match &e.kind {
        EK::Load(p) => Some(p.var().key),
        EK::Index(l, _) | EK::Field(l, _) => borrow_root(l),
        _ => None,
    }
}

/// A number or variable, maybe with arithmetic: reading it twice is the same
/// as reading it once.
fn is_simple(e: &ir::Expr) -> bool {
    match &e.kind {
        EK::Int(_) | EK::Load(_) => true,
        EK::Cast(a) | EK::Unary(_, a) => is_simple(a),
        EK::Binary(_, a, b) => is_simple(a) && is_simple(b),
        _ => false,
    }
}

fn float_lit(text: &str) -> f64 {
    text.replace('_', "").trim_end_matches('f').parse::<f64>().unwrap_or(0.0)
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut cur = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            let c = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + c);
        }
        prev = cur;
    }
    prev[b.len()]
}

impl<'a> Checker<'a> {
    pub fn new(unit: &'a Unit, srcs: &'a [SourceFile]) -> Checker<'a> {
        let n = unit.files.len();
        let mut visible = vec![vec![false; n]; n];
        for f in 0..n {
            let mut stack = vec![f as u32];
            while let Some(g) = stack.pop() {
                if visible[f][g as usize] {
                    continue;
                }
                visible[f][g as usize] = true;
                for &h in &unit.includes[g as usize] {
                    stack.push(h);
                }
            }
        }
        Checker {
            unit,
            srcs,
            diags: vec![],
            fns: vec![],
            glob_fns: HashMap::new(),
            priv_fns: HashMap::new(),
            consts: vec![],
            glob_consts: HashMap::new(),
            priv_consts: HashMap::new(),
            visible,
            globals: vec![],
            global_names: HashMap::new(),
            global_pre: vec![],
            global_in_fns: vec![],
            out: vec![],
            unicode: false,
            blocks: 0,
            structs: HashMap::new(),
            enums: HashMap::new(),
            methods: HashMap::new(),
            screen: false,
            struct_defaults: vec![],
            default_depth: 0,
            hints: HashMap::new(),
            requests: HashMap::new(),
            auto_global: HashMap::new(),
            timer_global: None,
        }
    }

    fn err(&mut self, sp: Span, msg: impl Into<String>) {
        self.diags.push(Diag::new(sp, msg));
    }

    fn at(&self, sp: Span) -> String {
        let f = &self.srcs[sp.file as usize];
        let (l, c) = f.line_col(sp.lo as usize);
        format!("{}:{}:{}", f.display, l, c)
    }

    fn new_block(&mut self) -> u32 {
        self.blocks += 1;
        self.blocks
    }

    // ---------- program ----------

    /// Checks the program. When a variable turns out to need a wider number
    /// type than its first value has, the program is checked again with
    /// that type for it, until nothing grows.
    pub fn run(self) -> (Option<ir::Program>, Vec<Diag>) {
        let (unit, srcs) = (self.unit, self.srcs);
        let mut c = self;
        let mut hints: HashMap<(u32, u32), Ty> = HashMap::new();
        for _ in 0..8 {
            c.hints = hints.clone();
            let (prog, diags, requests) = c.run_once();
            let mut grew = false;
            for (k, t) in requests {
                let now = match hints.get(&k) {
                    Some(&h) => unify_ints(h, t).unwrap_or(h),
                    None => t,
                };
                if hints.get(&k) != Some(&now) {
                    hints.insert(k, now);
                    grew = true;
                }
            }
            if !grew {
                return (prog, diags);
            }
            c = Checker::new(unit, srcs);
        }
        c.hints = hints;
        let (prog, diags, _) = c.run_once();
        (prog, diags)
    }

    fn run_once(mut self) -> (Option<ir::Program>, Vec<Diag>, HashMap<(u32, u32), Ty>) {
        self.collect();
        // globals = top-level variables of the file you build
        let entry = self.unit.entry;
        let main_top_block = self.new_block();
        for s in &self.unit.files[entry as usize].top {
            if let StmtKind::Decl { ty, name, name_span, value } = &s.kind {
                if self.global_names.contains_key(name) {
                    continue;
                }
                let id = self.globals.len() as u32;
                let pre = match ty {
                    Some(t) => self.resolve_type_quiet(t),
                    None => {
                        let at = (entry, name_span.lo);
                        self.auto_global.insert((id, 0), at);
                        let lit = value.as_ref().and_then(|v| self.literal_type(v));
                        match (lit, self.hints.get(&at)) {
                            (Some(l), Some(&h)) => Some(unify_ints(l, h).unwrap_or(l)),
                            (l, _) => l,
                        }
                    }
                };
                self.globals.push(Var {
                    name: name.clone(),
                    decl_block: main_top_block,
                    vers: vec![],
                    dynamic: false,
                    kind: LocalKind::Normal,
                    span: *name_span,
                });
                self.global_pre.push(pre);
                self.global_in_fns.push(false);
                self.global_names.insert(name.clone(), id);
            }
        }
        if let Some(&id) = self.structs.get("timer") {
            if self.srcs.iter().any(|s| s.display == "<timer>") && !self.global_names.contains_key("timer") {
                let g = self.globals.len() as u32;
                self.globals.push(Var { name: "timer".into(), decl_block: main_top_block, vers: vec![], dynamic: false, kind: LocalKind::Normal, span: Span::default() });
                self.global_pre.push(Some(Ty::Struct(id)));
                self.global_in_fns.push(false);
                self.global_names.insert("timer".into(), g);
                self.timer_global = Some(g);
            }
        }
        for (fi, f) in self.unit.files.iter().enumerate() {
            if fi as u32 != entry {
                if let Some(s) = f.top.first() {
                    self.diags.push(
                        Diag::new(s.span, "code outside a function only runs in the file you build")
                            .note("put it inside a fn, or move it to the main file"),
                    );
                }
            }
        }
        self.out = (0..self.fns.len()).map(|_| None).collect();
        let main = self.check_main(main_top_block);
        for i in 0..self.fns.len() {
            if self.fns[i].state == State::Pending {
                self.check_fn(i);
            }
        }
        for i in 0..self.consts.len() {
            if self.consts[i].state == State::Pending {
                self.const_value(i);
            }
        }
        for (gi, g) in self.globals.iter().enumerate() {
            if self.global_in_fns[gi] && g.vers.windows(2).any(|w| w[0] != w[1]) {
                let first = g.vers[0];
                let other = g.vers.iter().find(|&&t| t != first).copied().unwrap();
                self.diags.push(
                    Diag::new(g.span, format!("`{}` changes from {} to {}, but functions use it", g.name, first.name(), other.name()))
                        .note("a variable that functions use has to keep one type"),
                );
            }
        }
        if !self.diags.is_empty() {
            return (None, self.diags, self.requests);
        }
        let mut funcs: Vec<ir::Func> = self.out.into_iter().map(|f| f.unwrap()).collect();
        let main_id = funcs.len();
        funcs.push(main);
        let mut globals = self.globals;
        for g in globals.iter_mut() {
            if g.vers.is_empty() {
                g.vers.push(Ty::I32);
            }
        }
        let prog = ir::Program { funcs, main: main_id, globals, unicode_output: self.unicode, screen: self.screen };
        let srcs = &self.srcs;
        let at = |sp: Span| {
            let f = &srcs[sp.file as usize];
            let (l, c) = f.line_col(sp.lo as usize);
            format!("{}:{}:{}", f.display, l, c)
        };
        self.diags.extend(crate::threads::check(&prog, at));
        if !self.diags.is_empty() {
            return (None, self.diags, self.requests);
        }
        (Some(prog), self.diags, self.requests)
    }

    /// The `:=` behind a variable's version, if it can grow.
    fn auto_decl(&self, cx: &Cx, place: &Place) -> Option<(u32, u32)> {
        match place {
            Place::Var(VarRef { key: VarKey::Local(l), ver }) => cx.auto_local.get(&(*l, *ver)).copied(),
            Place::Var(VarRef { key: VarKey::Global(g), ver }) => self.auto_global.get(&(*g, *ver)).copied(),
            _ => None,
        }
    }

    /// A value of type `got` is put in `place` (of type `ty`): if the place
    /// is a variable that can grow and `got` needs more room, the next
    /// check makes it wider.
    fn grow(&mut self, cx: &Cx, place: &Place, ty: Ty, got: Ty) {
        if !ty.is_int() || !got.is_int() || ty == got {
            return;
        }
        let Some(w) = unify_ints(ty, got) else { return };
        if w == ty {
            return;
        }
        if let Some(k) = self.auto_decl(cx, place) {
            let now = match self.requests.get(&k) {
                Some(&h) => unify_ints(h, w).unwrap_or(h),
                None => w,
            };
            self.requests.insert(k, now);
        }
    }

    /// The type a plain number `e` takes next to a value of type `ty`:
    /// `ty`, unless the number doesn't fit in it; then one that holds both.
    fn room_for(&mut self, cx: &Cx, e: &ast::Expr, ty: Ty) -> Ty {
        if !ty.is_int() {
            return ty;
        }
        let n = self.diags.len();
        let v = self.const_eval(Some(cx), cx.file, e);
        self.diags.truncate(n);
        match v {
            Ok(Some(CVal::Int(v, None))) if !fits(v, ty) => match default_int(v) {
                Some(t) => unify_ints(ty, t).unwrap_or(t),
                None => ty,
            },
            _ => ty,
        }
    }

    /// Struct types: names first (fields may name other structs), then
    /// fields, laid out biggest first so the block has no gaps.
    fn collect_structs(&mut self) {
        let unit = self.unit;
        let mut decls: Vec<(u32, &ast::StructDecl)> = vec![];
        for (fi, f) in unit.files.iter().enumerate() {
            for it in &f.items {
                let ast::Item::Struct(d) = it else { continue };
                if BUILTINS.contains(&d.name.as_str()) || TYPE_NAMES.contains(&d.name.as_str()) || SOFT_BUILTINS.contains(&d.name.as_str()) {
                    self.err(d.span, format!("`{}` is built into Corfli; pick another name", d.name));
                    continue;
                }
                if let Some(&prev) = self.structs.get(&d.name) {
                    let at = self.at(decls[prev as usize].1.span);
                    self.diags.push(Diag::new(d.span, format!("struct `{}` is defined twice", d.name)).note(format!("first one: {}", at)));
                    continue;
                }
                self.structs.insert(d.name.clone(), decls.len() as u16);
                decls.push((fi as u32, d));
            }
        }
        let names: Vec<&'static str> = decls.iter().map(|(_, d)| &*Box::leak(d.name.clone().into_boxed_str())).collect();
        let list_names: Vec<&'static str> = decls.iter().map(|(_, d)| &*Box::leak(format!("{}[]", d.name).into_boxed_str())).collect();
        ir::reset_nested();
        ir::set_structs(names.iter().zip(&list_names).map(|(&name, &list_name)| ir::StructDef { name, list_name, fields: vec![], size: 8 }).collect());
        let mut defs = vec![];
        for (k, (fi, d)) in decls.iter().enumerate() {
            let mut fields: Vec<ir::FieldDef> = vec![];
            let mut defaults = vec![];
            for f in &d.fields {
                if fields.iter().any(|x| x.name == f.name) {
                    self.err(f.span, format!("two fields are named `{}`", f.name));
                    continue;
                }
                if f.name == "address" || f.name == "destroy" {
                    self.err(f.span, format!("`.{}` means something for every value; pick another field name", f.name));
                    continue;
                }
                let Some(ty) = self.resolve_type(&f.ty) else { continue };
                if ty.is_task() {
                    self.err(f.ty.span, "a struct can't hold threads; keep them in a variable");
                    continue;
                }
                let default = match &f.default {
                    Some(e) if ty.is_list() || ty.is_struct() => Some(FieldDefault::Built(*fi, e)),
                    Some(e) => match self.const_eval(None, *fi, e) {
                        Ok(Some(c)) => Some(FieldDefault::Const(self.fit_const(c, ty, e.span))),
                        Ok(None) => {
                            self.err(e.span, "a default value has to be a constant, like 100 or \"hi\"");
                            None
                        }
                        Err(()) => None,
                    },
                    None => None,
                };
                fields.push(ir::FieldDef { name: f.name.clone(), ty, off: 0 });
                defaults.push(default);
            }
            let mut order: Vec<usize> = (0..fields.len()).collect();
            order.sort_by_key(|&i| -ir::item_size(fields[i].ty).min(8));
            let mut off = 0;
            for i in order {
                fields[i].off = off;
                off += ir::item_size(fields[i].ty);
            }
            defs.push(ir::StructDef { name: names[k], list_name: list_names[k], fields, size: ((off + 7) & !7).max(8) });
            self.struct_defaults.push(defaults);
        }
        // a struct can't hold itself: its value would never end
        for (start, (_, d)) in decls.iter().enumerate() {
            let mut stack = vec![start];
            let mut seen = vec![false; defs.len()];
            while let Some(s) = stack.pop() {
                for f in &defs[s].fields {
                    if let Ty::Struct(t) = f.ty {
                        if t as usize == start {
                            self.diags.push(
                                Diag::new(d.span, format!("`{}` holds itself (through `{}`)", d.name, f.name))
                                    .note("a struct value always holds its fields, so this would never end"),
                            );
                            stack.clear();
                            break;
                        }
                        if !seen[t as usize] {
                            seen[t as usize] = true;
                            stack.push(t as usize);
                        }
                    }
                }
            }
        }
        ir::set_structs(defs);
        // built defaults are checked once here (and dropped if wrong)
        for id in 0..self.struct_defaults.len() {
            for i in 0..self.struct_defaults[id].len() {
                if let Some(FieldDefault::Built(..)) = self.struct_defaults[id][i] {
                    let n = self.diags.len();
                    let sp = decls[id].1.span;
                    let _ = self.field_default(id as u16, i, sp);
                    if self.diags.len() > n {
                        self.struct_defaults[id][i] = None;
                    }
                }
            }
        }
    }

    /// Enums: names and their values, before the structs (fields may be enums).
    fn collect_enums(&mut self) {
        let unit = self.unit;
        let mut defs = vec![];
        let mut first: HashMap<String, Span> = HashMap::new();
        for f in &unit.files {
            for it in &f.items {
                let ast::Item::Enum(d) = it else { continue };
                if BUILTINS.contains(&d.name.as_str()) || TYPE_NAMES.contains(&d.name.as_str()) || SOFT_BUILTINS.contains(&d.name.as_str()) {
                    self.err(d.span, format!("`{}` is built into Corfli; pick another name", d.name));
                    continue;
                }
                if let Some(prev) = first.get(&d.name) {
                    let at = self.at(*prev);
                    self.diags.push(Diag::new(d.span, format!("`{}` is defined twice", d.name)).note(format!("first one: {}", at)));
                    continue;
                }
                first.insert(d.name.clone(), d.span);
                let mut members: Vec<String> = vec![];
                for (m, msp) in &d.members {
                    if members.contains(m) {
                        self.err(*msp, format!("{} has `{}` twice", d.name, m));
                    } else {
                        members.push(m.clone());
                    }
                }
                if members.is_empty() {
                    self.err(d.span, format!("{} needs at least one value, like: enum {} {{ a, b }}", d.name, d.name));
                }
                if members.len() > 256 {
                    self.err(d.span, "an enum can have at most 256 values");
                }
                self.enums.insert(d.name.clone(), defs.len() as u16);
                let list_name = Box::leak(format!("{}[]", d.name).into_boxed_str());
                defs.push(ir::EnumDef { name: Box::leak(d.name.clone().into_boxed_str()), list_name, members });
            }
        }
        ir::set_enums(defs);
    }

    /// `Dir.up`: the enum value, if `name` is an enum (and not a variable).
    fn enum_value(&mut self, cx: Option<&Cx>, name: &str, member: &str, msp: Span) -> Option<Result<CVal, ()>> {
        let &id = self.enums.get(name)?;
        if let Some(cx) = cx {
            if cx.scopes.iter().any(|(_, names)| names.contains_key(name)) {
                return None;
            }
        }
        let def = ir::enum_def(id);
        match def.members.iter().position(|m| m == member) {
            Some(i) => Some(Ok(CVal::Int(i as i128, Some(Ty::Enum(id))))),
            None => {
                let best = def.members.iter().map(|m| (edit_distance(m, member), m)).filter(|(d, _)| *d <= 2).min();
                let d = Diag::new(msp, format!("{} has no value `{}`", def.name, member));
                let d = match best {
                    Some((_, m)) => d.note(format!("did you mean `{}`?", m)),
                    None => d.note(format!("its values: {}", def.members.join(", "))),
                };
                self.diags.push(d);
                Some(Err(()))
            }
        }
    }

    fn collect(&mut self) {
        self.collect_enums();
        self.collect_structs();
        let unit = self.unit;
        let mut first_seen: HashMap<String, Span> = HashMap::new();
        for (fi, f) in unit.files.iter().enumerate() {
            let fi = fi as u32;
            for it in &f.items {
                match it {
                    ast::Item::Fn(d) => {
                        let method = match &d.recv {
                            Some(r) => match self.structs.get(&r.name) {
                                Some(&sid) => {
                                    let def = ir::struct_def(sid);
                                    if let Some(&prev) = self.methods.get(&(sid, d.name.clone())) {
                                        let at = self.at(self.fns[prev].decl.name_span);
                                        self.diags.push(
                                            Diag::new(d.name_span, format!("{} has two methods named `{}`", r.name, d.name)).note(format!("first one: {}", at)),
                                        );
                                        continue;
                                    }
                                    if def.fields.iter().any(|f| f.name == d.name) {
                                        self.err(d.name_span, format!("{} has a field named `{}`; pick another name for the method", r.name, d.name));
                                        continue;
                                    }
                                    Some(sid)
                                }
                                None => {
                                    self.err(r.span, format!("there's no struct named `{}`", r.name));
                                    continue;
                                }
                            },
                            None => None,
                        };
                        if method.is_none() && (BUILTINS.contains(&d.name.as_str()) || TYPE_NAMES.contains(&d.name.as_str())) {
                            self.err(d.name_span, format!("`{}` is built into Corfli; pick another name", d.name));
                            continue;
                        }
                        if method.is_none() && self.structs.contains_key(&d.name) {
                            self.err(d.name_span, format!("`{}` is a struct; pick another name for the function", d.name));
                            continue;
                        }
                        let dup = match (method, d.vis) {
                            (Some(_), _) => None,
                            (None, Vis::Glob) => self.glob_fns.get(&d.name).copied(),
                            (None, Vis::Priv) => self.priv_fns.get(&(fi, d.name.clone())).copied(),
                        };
                        if let Some(prev) = dup {
                            let at = self.at(self.fns[prev].decl.name_span);
                            self.diags.push(
                                Diag::new(d.name_span, format!("function `{}` is defined twice", d.name)).note(format!("first one: {}", at)),
                            );
                            continue;
                        }
                        let mut params = vec![];
                        let mut names = HashSet::new();
                        for p in &d.params {
                            if !names.insert(p.name.clone()) {
                                self.err(p.span, format!("two parameters are named `{}`", p.name));
                            }
                            let mut ty = self.resolve_type(&p.ty).unwrap_or(Ty::Never);
                            if ty.is_task() {
                                self.err(p.ty.span, "a function can't take threads; await them and pass what they gave back");
                                ty = Ty::Never;
                            }
                            let default = match &p.default {
                                Some(e) => {
                                    if p.is_mut {
                                        self.err(e.span, "a mut parameter can't have a default value");
                                    }
                                    match self.const_eval(None, fi, e) {
                                        Ok(Some(c)) => {
                                            let c = self.fit_const(c, ty, e.span);
                                            Some(c)
                                        }
                                        Ok(None) => {
                                            self.err(e.span, "a default value has to be a constant, like 100 or \"hi\"");
                                            None
                                        }
                                        Err(()) => None,
                                    }
                                }
                                None => None,
                            };
                            params.push(PInfo { name: p.name.clone(), ty, is_mut: p.is_mut, default });
                        }
                        let ret_decl = d.ret.as_ref().map(|t| match self.resolve_type(t) {
                            Some(ty) if ty.is_task() => {
                                self.err(t.span, "a function can't give back threads; await them and return what they gave back");
                                Ty::Never
                            }
                            ty => ty.unwrap_or(Ty::Never),
                        });
                        if d.is_async {
                            for (p, info) in d.params.iter().zip(&params) {
                                if info.is_mut {
                                    self.diags.push(
                                        Diag::new(p.span, "an async fn can't have mut parameters")
                                            .note("the task can keep running after the caller's variable is gone; return the new value instead"),
                                    );
                                }
                            }
                            let words: u32 = params.iter().map(|p| if p.is_mut { 1 } else { p.ty.slots() }).sum();
                            if words > 50 {
                                self.err(d.name_span, "an async fn can take at most 50 values (a string counts as 2)");
                            }
                        }
                        let id = self.fns.len();
                        let (name, self_mut) = match (&d.recv, method) {
                            (Some(r), Some(_)) => (format!("{}.{}", r.name, d.name), r.is_mut),
                            _ => (d.name.clone(), false),
                        };
                        if d.is_async && self_mut {
                            self.diags.push(
                                Diag::new(d.name_span, "an async method can't change its struct (mut self)")
                                    .note("the task runs on while the caller goes on: give back the new value instead"),
                            );
                        }
                        self.fns.push(FnInfo { name, self_mut, file: fi, is_async: d.is_async, decl: d, params, ret_decl, state: State::Pending, ret: None });
                        if let Some(sid) = method {
                            self.methods.insert((sid, d.name.clone()), id);
                            continue;
                        }
                        match d.vis {
                            Vis::Glob => {
                                self.glob_fns.insert(d.name.clone(), id);
                            }
                            Vis::Priv => {
                                self.priv_fns.insert((fi, d.name.clone()), id);
                            }
                        }
                        first_seen.entry(d.name.clone()).or_insert(d.name_span);
                    }
                    ast::Item::Const(c) => {
                        let dup = match c.vis {
                            Vis::Glob => self.glob_consts.get(&c.name).copied(),
                            Vis::Priv => self.priv_consts.get(&(fi, c.name.clone())).copied(),
                        };
                        if let Some(prev) = dup {
                            let at = self.at(self.consts[prev].decl.span);
                            self.diags.push(
                                Diag::new(c.span, format!("constant `{}` is defined twice", c.name)).note(format!("first one: {}", at)),
                            );
                            continue;
                        }
                        let id = self.consts.len();
                        self.consts.push(ConstInfo { file: fi, decl: c, state: State::Pending, val: None });
                        match c.vis {
                            Vis::Glob => {
                                self.glob_consts.insert(c.name.clone(), id);
                            }
                            Vis::Priv => {
                                self.priv_consts.insert((fi, c.name.clone()), id);
                            }
                        }
                    }
                    ast::Item::Include { .. } | ast::Item::Struct(_) | ast::Item::Enum(_) => {}
                }
            }
        }
        // a priv fn can't share a name with a glob fn that its file can see
        let privs: Vec<((u32, String), usize)> = self.priv_fns.iter().map(|(k, v)| (k.clone(), *v)).collect();
        for ((file, name), id) in privs {
            if let Some(&g) = self.glob_fns.get(&name) {
                if self.visible[file as usize][self.fns[g].file as usize] {
                    let at = self.at(self.fns[g].decl.name_span);
                    self.diags.push(
                        Diag::new(self.fns[id].decl.name_span, format!("function `{}` is defined twice", name))
                            .note(format!("there's also a glob `{}` at {}", name, at)),
                    );
                }
            }
        }
    }

    // ---------- lookups ----------

    fn include_hint(&self, from: u32, target: u32) -> String {
        let _ = from;
        let p = &self.srcs[target as usize].display;
        format!("add this at the top of the file: include {}", p)
    }

    fn lookup_fn(&mut self, file: u32, name: &str, sp: Span) -> Option<usize> {
        if let Some(&f) = self.priv_fns.get(&(file, name.to_string())) {
            return Some(f);
        }
        if let Some(&f) = self.glob_fns.get(name) {
            let tf = self.fns[f].file;
            if self.visible[file as usize][tf as usize] {
                return Some(f);
            }
            let hint = self.include_hint(file, tf);
            self.diags.push(Diag::new(sp, format!("`{}` is in another file that this file doesn't include", name)).note(hint));
            return None;
        }
        // a priv fn in another file?
        let other = self.priv_fns.iter().find(|((_, n), _)| n == name).map(|(_, &id)| id);
        if let Some(id) = other {
            let p = self.srcs[self.fns[id].file as usize].display.clone();
            self.err(sp, format!("`{}` is private to {}", name, p));
            return None;
        }
        let mut best: Option<(usize, String)> = None;
        for n in self.glob_fns.keys().chain(self.priv_fns.keys().filter(|(f, _)| *f == file).map(|(_, n)| n)) {
            let d = edit_distance(n, name);
            if d <= 2 && best.as_ref().map(|(bd, _)| d < *bd).unwrap_or(true) {
                best = Some((d, n.clone()));
            }
        }
        let mut d = Diag::new(sp, format!("there's no function named `{}`", name));
        if let Some((_, n)) = best {
            d = d.note(format!("did you mean `{}`?", n));
        }
        self.diags.push(d);
        None
    }

    /// Does the program define a function with this name (seen from file)?
    fn user_fn(&self, file: u32, name: &str) -> bool {
        self.priv_fns.contains_key(&(file, name.to_string())) || self.glob_fns.contains_key(name)
    }

    fn lookup_const(&self, file: u32, name: &str) -> Option<usize> {
        if let Some(&c) = self.priv_consts.get(&(file, name.to_string())) {
            return Some(c);
        }
        if let Some(&c) = self.glob_consts.get(name) {
            if self.visible[file as usize][self.consts[c].file as usize] {
                return Some(c);
            }
        }
        None
    }

    fn lookup_var(&mut self, cx: &Cx, name: &str) -> Option<VarKey> {
        for (_, names) in cx.scopes.iter().rev() {
            if let Some(&k) = names.get(name) {
                return Some(k);
            }
        }
        if !cx.is_main && self.visible[cx.file as usize][self.unit.entry as usize] {
            if let Some(&g) = self.global_names.get(name) {
                self.global_in_fns[g as usize] = true;
                return Some(VarKey::Global(g));
            }
        }
        if let Some(g) = self.timer_global.filter(|_| name == "timer" && !cx.is_main) {
            self.global_in_fns[g as usize] = true;
            return Some(VarKey::Global(g));
        }
        None
    }

    /// `x := timer`: a new timer, not a copy of the program's own.
    fn fresh_timer(&mut self, cx: &Cx, e: &ast::Expr) -> Option<ast::Expr> {
        let g = self.timer_global?;
        if !matches!(&e.kind, ExprKind::Ident(n) if n == "timer") || self.lookup_var(cx, "timer") != Some(VarKey::Global(g)) {
            return None;
        }
        Some(ast::Expr { kind: ExprKind::Call(Box::new(e.clone()), vec![]), span: e.span })
    }

    fn var(&self, cx: &Cx, k: VarKey) -> Var {
        match k {
            VarKey::Local(i) => cx.locals[i as usize].clone(),
            VarKey::Global(g) => self.globals[g as usize].clone(),
        }
    }

    fn var_mut<'b>(&'b mut self, cx: &'b mut Cx, k: VarKey) -> &'b mut Var {
        match k {
            VarKey::Local(i) => &mut cx.locals[i as usize],
            VarKey::Global(g) => &mut self.globals[g as usize],
        }
    }

    /// Current type of a variable at this point in the code.
    fn var_ty(&mut self, cx: &Cx, k: VarKey, sp: Span) -> Ty {
        let v = self.var(cx, k);
        if let Some(&ver) = cx.cur_ver.get(&k) {
            return v.vers[ver as usize];
        }
        if let Some(&t) = v.vers.first() {
            return t;
        }
        if let VarKey::Global(g) = k {
            if let Some(t) = self.global_pre[g as usize] {
                return t;
            }
            self.diags.push(
                Diag::new(sp, format!("can't tell the type of `{}` here yet", v.name))
                    .note(format!("give it a type where it's made, like: int {} := ...", v.name)),
            );
        }
        Ty::Never
    }

    fn var_ref(&mut self, cx: &Cx, k: VarKey) -> VarRef {
        let ver = cx.cur_ver.get(&k).copied().unwrap_or(0);
        VarRef { key: k, ver }
    }

    // ---------- types & constants ----------

    fn resolve_type_quiet(&self, t: &ast::TypeSyn) -> Option<Ty> {
        if t.name == "thread" && t.lists == 1 && !t.thread && !t.unsigned && t.sub.is_none() {
            // thread[]: threads that give back nothing
            return Some(Ty::threads_of(Ty::Void));
        }
        let one = self.resolve_one(t)?;
        if t.thread {
            return (t.lists == 1 && threads_result(one)).then(|| Ty::threads_of(one));
        }
        // int[][]: a list of int[]; int?[]: of int?; int[]?: a list or none
        let mut ty = one;
        if t.item_optional {
            ty = Ty::opt_of(ty)?;
        }
        for _ in 0..t.lists {
            ty = Ty::list_of(ty)?;
        }
        if t.optional {
            ty = Ty::opt_of(ty)?;
        }
        Some(ty)
    }

    fn resolve_one(&self, t: &ast::TypeSyn) -> Option<Ty> {
        if !t.unsigned && t.sub.is_none() {
            if let Some(&id) = self.structs.get(&t.name) {
                return Some(Ty::Struct(id));
            }
            if let Some(&id) = self.enums.get(&t.name) {
                return Some(Ty::Enum(id));
            }
        }
        Some(match (t.unsigned, t.name.as_str(), t.sub.as_deref()) {
            (false, "int", None) => Ty::I32,
            (false, "int", Some("short")) => Ty::I16,
            (false, "int", Some("long")) => Ty::I64,
            (true, "int", None) => Ty::U32,
            (true, "int", Some("short")) => Ty::U16,
            (true, "int", Some("long")) => Ty::U64,
            (false, "byte", None) => Ty::U8,
            (false, "bool", None) => Ty::Bool,
            (false, "char", None) => Ty::Char,
            (false, "string", None) => Ty::Str,
            (false, "double", None) => Ty::F64,
            _ => return None,
        })
    }

    fn resolve_type(&mut self, t: &ast::TypeSyn) -> Option<Ty> {
        if let Some(ty) = self.resolve_type_quiet(t) {
            return Some(ty);
        }
        if t.thread {
            let msg = match self.resolve_one(t) {
                Some(_) if t.lists == 0 => "a thread type is a list of threads, like: thread int[] parts := []".to_string(),
                Some(one) => format!("a thread can't give back {} yet", one.name()),
                None => format!("unknown type `{}`", t.text()),
            };
            self.diags.push(Diag::new(t.span, msg).note("one thread needs no type: t := thread work(...)"));
            return None;
        }
        if t.lists > 0 {
            if let Some(one) = self.resolve_one(t) {
                self.err(t.span, format!("a list can't hold {}", one.name()));
                return None;
            }
        }
        let msg = match (t.unsigned, t.name.as_str(), t.sub.as_deref()) {
            (_, "float", _) => "float (32 bits) isn't in Corfli yet; use double".to_string(),
            (_, "int", Some(s)) => format!("`int.{}` isn't a type; use int.short, int or int.long", s),
            (true, _, _) => "only int types can be unsigned".to_string(),
            _ => format!("unknown type `{}`", t.text()),
        };
        self.err(t.span, msg);
        None
    }

    /// Type of a plain literal (for globals used before their line runs).
    fn literal_type(&self, e: &ast::Expr) -> Option<Ty> {
        match &e.kind {
            ExprKind::Int(v) => default_int(*v as i128),
            ExprKind::Unary(UnOp::Neg, inner) => match inner.kind {
                ExprKind::Int(v) => default_int(-(v as i128)),
                _ => None,
            },
            ExprKind::Char(_) => Some(Ty::Char),
            ExprKind::Bool(_) => Some(Ty::Bool),
            ExprKind::Str(_) => Some(Ty::Str),
            ExprKind::Float(_) => Some(Ty::F64),
            _ => None,
        }
    }

    fn const_value(&mut self, id: usize) -> Option<CVal> {
        match self.consts[id].state {
            State::Done => return self.consts[id].val.clone(),
            State::InProgress => {
                let sp = self.consts[id].decl.span;
                self.err(sp, "this constant depends on itself");
                return None;
            }
            State::Pending => {}
        }
        self.consts[id].state = State::InProgress;
        let decl = self.consts[id].decl;
        let file = self.consts[id].file;
        let v = match self.const_eval(None, file, &decl.value) {
            Ok(Some(v)) => {
                let v = match &decl.ty {
                    Some(t) => match self.resolve_type(t) {
                        Some(ty) => self.fit_const(v, ty, decl.value.span),
                        None => v,
                    },
                    None => v,
                };
                Some(v)
            }
            Ok(None) => {
                self.err(decl.value.span, "a constant's value has to be known when compiling, like 100 or \"hi\"");
                None
            }
            Err(()) => None,
        };
        self.consts[id].state = State::Done;
        self.consts[id].val = v.clone();
        v
    }

    /// Gives a constant a concrete type (or reports that it doesn't fit).
    fn fit_const(&mut self, c: CVal, ty: Ty, sp: Span) -> CVal {
        match (&c, ty) {
            (_, Ty::Never) => c,
            (CVal::Int(v, None), t) if t.is_int() => {
                if !fits(*v, t) {
                    self.err(sp, format!("{} doesn't fit in {} ({})", v, t.name(), range_text(t)));
                }
                CVal::Int(*v, Some(t))
            }
            (CVal::Int(_, Some(from)), t) if *from == t => c,
            (CVal::Int(v, Some(from)), t) if t.is_int() && !from.is_enum() => {
                if *from != t && !fits(*v, t) {
                    self.err(sp, format!("{} doesn't fit in {} ({})", v, t.name(), range_text(t)));
                }
                CVal::Int(*v, Some(t))
            }
            (CVal::Bool(_), Ty::Bool) | (CVal::Char(_), Ty::Char) | (CVal::Str(_), Ty::Str) | (CVal::Float(_), Ty::F64) => c,
            (CVal::Int(v, _), Ty::F64) => CVal::Float(*v as f64),
            _ => {
                let got = self.cval_ty(&c);
                self.err(sp, format!("expected {}, got {}", ty.name(), got.name()));
                c
            }
        }
    }

    fn cval_ty(&self, c: &CVal) -> Ty {
        match c {
            CVal::Int(v, t) => t.or_else(|| default_int(*v)).unwrap_or(Ty::U64),
            CVal::Bool(_) => Ty::Bool,
            CVal::Char(_) => Ty::Char,
            CVal::Str(_) => Ty::Str,
            CVal::Float(_) => Ty::F64,
        }
    }

    /// Ok(Some) = constant, Ok(None) = not a constant, Err = error reported.
    fn const_eval(&mut self, cx: Option<&Cx>, file: u32, e: &ast::Expr) -> Result<Option<CVal>, ()> {
        Ok(Some(match &e.kind {
            ExprKind::Int(v) => CVal::Int(*v as i128, None),
            ExprKind::Float(t) => CVal::Float(float_lit(t)),
            ExprKind::Char(c) => CVal::Char(*c),
            ExprKind::Bool(b) => CVal::Bool(*b),
            ExprKind::Str(parts) => {
                let mut s = String::new();
                for p in parts {
                    match p {
                        ast::StrPart::Text(t) => s.push_str(t),
                        ast::StrPart::Expr(..) => return Ok(None),
                    }
                }
                CVal::Str(s)
            }
            ExprKind::Field(b, m, msp) if matches!(&b.kind, ExprKind::Ident(n) if self.enums.contains_key(n)) => {
                let ExprKind::Ident(n) = &b.kind else { unreachable!() };
                match self.enum_value(cx, n, m, *msp) {
                    Some(Ok(v)) => v,
                    Some(Err(())) => return Err(()),
                    None => return Ok(None),
                }
            }
            ExprKind::Ident(name) => {
                if let Some(cx) = cx {
                    for (_, names) in cx.scopes.iter().rev() {
                        if names.contains_key(name) {
                            return Ok(None);
                        }
                    }
                    if !cx.is_main && self.global_names.contains_key(name) && self.visible[cx.file as usize][self.unit.entry as usize] {
                        return Ok(None);
                    }
                }
                match self.lookup_const(file, name) {
                    Some(id) => match self.const_value(id) {
                        Some(v) => v,
                        None => return Err(()),
                    },
                    None => return Ok(None),
                }
            }
            ExprKind::Unary(op, inner) => {
                let v = match self.const_eval(cx, file, inner)? {
                    Some(v) => v,
                    None => return Ok(None),
                };
                match (op, v) {
                    (UnOp::Neg, CVal::Int(v, t)) => {
                        if let Some(t) = t {
                            if !t.is_signed() {
                                return Ok(None);
                            }
                        }
                        CVal::Int(-v, t)
                    }
                    (_, CVal::Int(_, Some(t))) if t.is_enum() => return Ok(None),
                    (UnOp::Not, CVal::Bool(b)) => CVal::Bool(!b),
                    (UnOp::Neg, CVal::Float(f)) => CVal::Float(-f),
                    (UnOp::BitNot, CVal::Int(v, Some(t))) => {
                        let r = if t.is_signed() { !v } else { (!v) & t.max() };
                        CVal::Int(r, Some(t))
                    }
                    _ => return Ok(None),
                }
            }
            ExprKind::Binary(op, l, r) => {
                let a = match self.const_eval(cx, file, l)? {
                    Some(v) => v,
                    None => return Ok(None),
                };
                let b = match self.const_eval(cx, file, r)? {
                    Some(v) => v,
                    None => return Ok(None),
                };
                // enums aren't numbers: what works on them is checked as code
                if matches!(a, CVal::Int(_, Some(t)) if t.is_enum()) || matches!(b, CVal::Int(_, Some(t)) if t.is_enum()) {
                    return Ok(None);
                }
                // doubles, and an untyped whole number next to one
                let fl = match (&a, &b) {
                    (CVal::Float(x), CVal::Float(y)) => Some((*x, *y)),
                    (CVal::Float(x), CVal::Int(y, None)) => Some((*x, *y as f64)),
                    (CVal::Int(x, None), CVal::Float(y)) => Some((*x as f64, *y)),
                    _ => None,
                };
                if let Some((x, y)) = fl {
                    return Ok(Some(match op {
                        BinOp::Add => CVal::Float(x + y),
                        BinOp::Sub => CVal::Float(x - y),
                        BinOp::Mul => CVal::Float(x * y),
                        BinOp::Div => CVal::Float(x / y),
                        BinOp::Rem => CVal::Float(x % y),
                        BinOp::Eq => CVal::Bool(x == y),
                        BinOp::Ne => CVal::Bool(x != y),
                        BinOp::Lt => CVal::Bool(x < y),
                        BinOp::Le => CVal::Bool(x <= y),
                        BinOp::Gt => CVal::Bool(x > y),
                        BinOp::Ge => CVal::Bool(x >= y),
                        _ => return Ok(None),
                    }));
                }
                match (a, b) {
                    (CVal::Int(x, tx), CVal::Int(y, ty)) => {
                        let t = match (tx, ty) {
                            (None, t) | (t, None) => t,
                            (Some(p), Some(q)) if p == q => Some(p),
                            _ => return Ok(None),
                        };
                        let v = match op {
                            BinOp::Add => x + y,
                            BinOp::Sub => x - y,
                            BinOp::Mul => x.checked_mul(y).unwrap_or(i128::MAX),
                            BinOp::Div | BinOp::Rem => {
                                if y == 0 {
                                    self.err(r.span, "dividing by zero");
                                    return Err(());
                                }
                                if *op == BinOp::Div {
                                    x / y
                                } else {
                                    x % y
                                }
                            }
                            BinOp::Shl => {
                                if !(0..64).contains(&y) {
                                    return Ok(None);
                                }
                                x.checked_shl(y as u32).unwrap_or(i128::MAX)
                            }
                            BinOp::Shr => {
                                if !(0..64).contains(&y) {
                                    return Ok(None);
                                }
                                x >> y
                            }
                            BinOp::BitAnd => x & y,
                            BinOp::BitOr => x | y,
                            BinOp::BitXor => x ^ y,
                            BinOp::Eq => return Ok(Some(CVal::Bool(x == y))),
                            BinOp::Ne => return Ok(Some(CVal::Bool(x != y))),
                            BinOp::Lt => return Ok(Some(CVal::Bool(x < y))),
                            BinOp::Le => return Ok(Some(CVal::Bool(x <= y))),
                            BinOp::Gt => return Ok(Some(CVal::Bool(x > y))),
                            BinOp::Ge => return Ok(Some(CVal::Bool(x >= y))),
                            BinOp::And | BinOp::Or => return Ok(None),
                        };
                        if v < -(u64::MAX as i128) || v > u64::MAX as i128 {
                            self.err(e.span, "this number is too big");
                            return Err(());
                        }
                        if let Some(t) = t {
                            if !fits(v, t) {
                                // let the runtime path report/handle wrapping
                                return Ok(None);
                            }
                        }
                        CVal::Int(v, t)
                    }
                    (CVal::Bool(x), CVal::Bool(y)) => match op {
                        BinOp::And => CVal::Bool(x && y),
                        BinOp::Or => CVal::Bool(x || y),
                        BinOp::Eq => CVal::Bool(x == y),
                        BinOp::Ne => CVal::Bool(x != y),
                        _ => return Ok(None),
                    },
                    (CVal::Char(x), CVal::Char(y)) => match op {
                        BinOp::Eq => CVal::Bool(x == y),
                        BinOp::Ne => CVal::Bool(x != y),
                        BinOp::Lt => CVal::Bool(x < y),
                        BinOp::Le => CVal::Bool(x <= y),
                        BinOp::Gt => CVal::Bool(x > y),
                        BinOp::Ge => CVal::Bool(x >= y),
                        _ => return Ok(None),
                    },
                    (CVal::Str(x), CVal::Str(y)) => match op {
                        BinOp::Add => CVal::Str(x + &y),
                        BinOp::Eq => CVal::Bool(x == y),
                        BinOp::Ne => CVal::Bool(x != y),
                        _ => return Ok(None),
                    },
                    _ => return Ok(None),
                }
            }
            _ => return Ok(None),
        }))
    }

    fn materialize(&mut self, c: CVal, want: Option<Ty>, sp: Span) -> ir::Expr {
        if let Some(o) = want.filter(|t| t.is_opt()) {
            // `int? x := 5`: the value, then made an int? that holds it
            let v = self.materialize(c, Some(o.elem()), sp);
            return self.coerce(v, o);
        }
        let (kind, ty) = match c {
            CVal::Int(v, Some(t)) => (EK::Int(v), t),
            CVal::Float(f) => (EK::Float(f.to_bits()), Ty::F64),
            CVal::Int(v, None) if want == Some(Ty::F64) => (EK::Float((v as f64).to_bits()), Ty::F64),
            CVal::Int(v, None) => {
                let t = match want {
                    Some(w) if w.is_int() => {
                        if !fits(v, w) {
                            self.err(sp, format!("{} doesn't fit in {} ({})", v, w.name(), range_text(w)));
                        }
                        w
                    }
                    _ => match default_int(v) {
                        Some(t) => t,
                        None => {
                            self.err(sp, format!("{} is too small; the smallest number is {}", v, i64::MIN));
                            Ty::Never
                        }
                    },
                };
                (EK::Int(v), t)
            }
            CVal::Bool(b) => (EK::Bool(b), Ty::Bool),
            CVal::Char(c) => (EK::Int(c as i128), Ty::Char),
            CVal::Str(s) => {
                if !s.is_ascii() {
                    self.unicode = true;
                }
                (EK::Str(s), Ty::Str)
            }
        };
        ir::Expr { kind, ty, span: sp }
    }

    fn is_untyped(&mut self, cx: &Cx, e: &ast::Expr) -> bool {
        let n = self.diags.len();
        let r = matches!(self.const_eval(Some(cx), cx.file, e), Ok(Some(CVal::Int(_, None))));
        self.diags.truncate(n);
        r
    }

    /// Implicitly converts `e` to `to` when that's safe, or reports an error.
    fn coerce(&mut self, e: ir::Expr, to: Ty) -> ir::Expr {
        let from = e.ty;
        if from == to || from == Ty::Never || to == Ty::Never {
            return e;
        }
        if to.is_opt() && !from.is_opt() {
            // a value where an optional goes: one that holds it
            let span = e.span;
            let inner = self.coerce(e, to.elem());
            return ir::Expr { kind: EK::ListLit(vec![inner]), ty: to, span };
        }
        if to == Ty::F64 && fits_double(from) {
            let span = e.span;
            return ir::Expr { kind: EK::Cast(Box::new(e)), ty: to, span };
        }
        if from.is_int() && to.is_int() {
            let ok = (from.is_signed() == to.is_signed() && from.bits() <= to.bits()) || (!from.is_signed() && to.is_signed() && from.bits() < to.bits());
            if ok {
                let span = e.span;
                return ir::Expr { kind: EK::Cast(Box::new(e)), ty: to, span };
            }
            if let EK::Int(v) = e.kind {
                self.err(e.span, format!("{} doesn't fit in {} ({})", v, to.name(), range_text(to)));
                return ir::Expr { ty: to, ..e };
            }
            let d = Diag::new(e.span, format!("expected {}, got {}", to.name(), from.name()))
                .label(format!("this is {}", from.name()))
                .note(format!("convert it if it fits: {}(...)", to.name()));
            self.diags.push(d);
            return ir::Expr { ty: to, ..e };
        }
        let d = Diag::new(e.span, format!("expected {}, got {}", to.name(), from.name())).label(format!("this is {}", from.name()));
        let d = if to == Ty::Str && printable(from) { d.note("put it in a string like this: \"{x}\"") } else { d };
        let d = if from.is_task() && !to.is_task() { d.note("to get what the task gives back, use await") } else { d };
        let d = if to.is_thread() && !from.is_task() { d.note("add a thread: .add(thread work(...))") } else { d };
        self.diags.push(d);
        ir::Expr { ty: to, ..e }
    }

    fn zero(&mut self, ty: Ty, sp: Span) -> ir::Expr {
        let kind = match ty {
            Ty::Struct(id) => {
                let n = ir::struct_def(id).fields.len();
                EK::StructNew(id, (0..n).map(|i| self.field_default(id, i, sp)).collect())
            }
            Ty::Bool => EK::Bool(false),
            Ty::Str => EK::Str(String::new()),
            Ty::List(_) => EK::ListLit(vec![]),
            t if t.is_threads() => EK::ListLit(vec![]),
            Ty::F64 => EK::Float(0),
            _ => EK::Int(0),
        };
        ir::Expr { kind, ty, span: sp }
    }

    // ---------- functions ----------

    fn fn_ret(&mut self, id: usize, sp: Span) -> Ty {
        if let Some(t) = self.fns[id].ret_decl {
            return t;
        }
        match self.fns[id].state {
            State::Done => self.fns[id].ret.unwrap_or(Ty::Never),
            State::InProgress if !gives_value(&self.fns[id].decl.body) => Ty::Void,
            State::InProgress => {
                let name = self.fns[id].name.clone();
                self.diags.push(
                    Diag::new(sp, format!("`{}` calls itself (maybe through another function), so Corfli can't work out what it gives back", name))
                        .note(format!("write its return type: fn {}(...) -> int", name)),
                );
                Ty::Never
            }
            State::Pending => {
                self.check_fn(id);
                self.fns[id].ret.unwrap_or(Ty::Never)
            }
        }
    }

    fn check_main(&mut self, top: u32) -> ir::Func {
        let entry = self.unit.entry;
        let mut cx = Cx {
            file: entry,
            is_main: true,
            name: "main".into(),
            locals: vec![],
            scopes: vec![(top, HashMap::new())],
            cur_ver: HashMap::new(),
            loop_depth: 0,
            ret_decl: Some(Ty::Void),
            rets: vec![],
            top_block: top,
            walking: vec![],
            mut_self: None,
            written: vec![],
            unsafe_depth: 0,
            calls: false,
            auto_local: HashMap::new(),
        };
        let mut body = vec![];
        if let Some(g) = self.timer_global {
            // the program's own timer, before anything else runs
            let id = self.structs["timer"];
            let v = self.struct_new(&mut cx, id, &[], Span::default());
            self.globals[g as usize].vers.push(Ty::Struct(id));
            cx.scopes.last_mut().unwrap().1.insert("timer".into(), VarKey::Global(g));
            cx.cur_ver.insert(VarKey::Global(g), 0);
            body.push(ir::Stmt::Decl(VarRef { key: VarKey::Global(g), ver: 0 }, v));
        }
        let stmts = &self.unit.files[entry as usize].top;
        self.stmts(&mut cx, stmts, &mut body);
        let span = stmts.first().map(|s| s.span).unwrap_or_default();
        ir::Func { name: "main".into(), params: vec![], ret: Ty::Void, locals: cx.locals, body, span }
    }

    fn check_fn(&mut self, id: usize) {
        self.fns[id].state = State::InProgress;
        let decl = self.fns[id].decl;
        let file = self.fns[id].file;
        let top = self.new_block();
        let mut cx = Cx {
            file,
            is_main: false,
            name: self.fns[id].name.clone(),
            locals: vec![],
            scopes: vec![(top, HashMap::new())],
            cur_ver: HashMap::new(),
            loop_depth: 0,
            ret_decl: self.fns[id].ret_decl,
            rets: vec![],
            top_block: top,
            walking: vec![],
            mut_self: None,
            written: vec![],
            unsafe_depth: 0,
            calls: false,
            auto_local: HashMap::new(),
        };
        let mut params = vec![];
        for (i, p) in self.fns[id].params.iter().enumerate() {
            let lid = cx.locals.len() as u32;
            cx.locals.push(Var {
                name: p.name.clone(),
                decl_block: top,
                vers: vec![p.ty],
                dynamic: false,
                kind: if p.is_mut { LocalKind::MutParam(i as u32) } else { LocalKind::Param(i as u32) },
                span: decl.params[i].span,
            });
            cx.scopes[0].1.insert(p.name.clone(), VarKey::Local(lid));
            params.push((p.ty, p.is_mut));
        }
        if self.fns[id].self_mut {
            cx.mut_self = Some(VarKey::Local(0));
        }
        let mut body = vec![];
        self.stmts(&mut cx, &decl.body.stmts, &mut body);
        let ret = match cx.ret_decl {
            Some(t) => t,
            None => self.infer_ret(&mut cx, &mut body),
        };
        if ret != Ty::Void && ret != Ty::Never && !diverges(&body) {
            let close = Span { file: decl.body.span.file, lo: decl.body.span.hi.saturating_sub(1), hi: decl.body.span.hi };
            self.diags.push(
                Diag::new(close, format!("`{}` has to give back {} here", decl.name, ret.name()))
                    .label("the end of the function is reached without a return")
                    .note("add a return at the end"),
            );
        }
        self.fns[id].ret = Some(ret);
        self.fns[id].state = State::Done;
        self.out[id] = Some(ir::Func { name: decl.name.clone(), params, ret, locals: cx.locals, body, span: decl.name_span });
    }

    fn infer_ret(&mut self, cx: &mut Cx, body: &mut Vec<ir::Stmt>) -> Ty {
        let rets = std::mem::take(&mut cx.rets);
        if rets.is_empty() {
            return Ty::Void;
        }
        let mut common = rets[0].0;
        for &(t, sp) in &rets[1..] {
            if t == common || t == Ty::Never {
                continue;
            }
            if common == Ty::Never {
                common = t;
                continue;
            }
            if t == Ty::Void || common == Ty::Void {
                self.err(sp, "some returns give back a value and some don't");
                return Ty::Never;
            }
            if let Some(w) = unify_ints(t, common) {
                common = w;
                continue;
            }
            self.diags.push(
                Diag::new(sp, format!("this returns {}, but an earlier return gives back {}", t.name(), common.name()))
                    .note("write the return type to decide: fn name(...) -> type"),
            );
            return Ty::Never;
        }
        if common.is_int() {
            patch_returns(body, common);
        }
        common
    }

    // ---------- statements ----------

    fn push_scope(&mut self, cx: &mut Cx) -> u32 {
        let b = self.new_block();
        cx.scopes.push((b, HashMap::new()));
        b
    }

    fn block(&mut self, cx: &mut Cx, b: &ast::Block) -> Vec<ir::Stmt> {
        self.push_scope(cx);
        let mut out = vec![];
        self.stmts(cx, &b.stmts, &mut out);
        cx.scopes.pop();
        out
    }

    fn stmts(&mut self, cx: &mut Cx, stmts: &[ast::Stmt], out: &mut Vec<ir::Stmt>) {
        let mut dead = false;
        for s in stmts {
            if dead {
                // checked, but never run: after an `if` known while
                // compiling that always returns (if os == "windows" { ... })
                let mut gone = vec![];
                self.stmt(cx, s, &mut gone);
                continue;
            }
            self.stmt(cx, s, out);
            if out.last().is_some_and(known_and_returns) {
                dead = true;
            }
        }
    }

    fn check_name(&mut self, name: &str, sp: Span) -> bool {
        if TYPE_NAMES.contains(&name) {
            self.err(sp, format!("`{}` is a type name; pick another name", name));
            return false;
        }
        if BUILTINS.contains(&name) {
            self.err(sp, format!("`{}` is built into Corfli; pick another name", name));
            return false;
        }
        true
    }

    fn stmt(&mut self, cx: &mut Cx, s: &ast::Stmt, out: &mut Vec<ir::Stmt>) {
        match &s.kind {
            StmtKind::Decl { ty, name, name_span, value } => self.decl(cx, ty.as_ref(), name, *name_span, value.as_ref(), s.span, out),
            StmtKind::Assign { target, op, value } if matches!(target.kind, ExprKind::Index(..) | ExprKind::Field(..)) => {
                self.set_slot(cx, target, *op, Some(value), s.span, out);
            }
            StmtKind::IncDec { target, inc } if matches!(target.kind, ExprKind::Index(..) | ExprKind::Field(..)) => {
                self.set_slot(cx, target, Some(if *inc { BinOp::Add } else { BinOp::Sub }), None, s.span, out);
            }
            StmtKind::Assign { target, op, value } => {
                let fresh = if op.is_none() { self.fresh_timer(cx, value) } else { None };
                let value = fresh.as_ref().unwrap_or(value);
                let Some((place, pty)) = self.place(cx, target) else { return };
                match op {
                    None => {
                        let want = self.room_for(cx, value, pty);
                        let v = self.expr(cx, value, Some(want));
                        self.grow(cx, &place, pty, v.ty);
                        let v = self.coerce(v, pty);
                        out.push(ir::Stmt::Assign(place, v, s.span));
                    }
                    Some(op) => {
                        if pty == Ty::Str && *op == BinOp::Add {
                            let v = self.expr(cx, value, Some(Ty::Str));
                            let v = self.coerce(v, Ty::Str);
                            let cur = ir::Expr { kind: EK::Load(place), ty: Ty::Str, span: target.span };
                            let cat = ir::Expr { kind: EK::Concat(vec![Piece::Val(cur), Piece::Val(v)]), ty: Ty::Str, span: s.span };
                            out.push(ir::Stmt::Assign(place, cat, s.span));
                        } else if pty.is_int() || (pty == Ty::F64 && matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem)) {
                            let want = self.room_for(cx, value, pty);
                            let v = self.expr(cx, value, Some(want));
                            self.grow(cx, &place, pty, v.ty);
                            let v = self.coerce(v, pty);
                            out.push(ir::Stmt::OpAssign(place, *op, v, s.span));
                        } else if pty == Ty::Char && matches!(op, BinOp::Add | BinOp::Sub) {
                            let v = self.expr(cx, value, Some(Ty::I64));
                            let v = if v.ty.is_int() {
                                let t = if v.ty.is_signed() { Ty::I64 } else { Ty::U64 };
                                self.coerce(v, t)
                            } else {
                                self.coerce(v, Ty::I64)
                            };
                            out.push(ir::Stmt::OpAssign(place, *op, v, s.span));
                        } else if pty != Ty::Never {
                            self.err(s.span, format!("can't use {}= on {}", op.text(), pty.name()));
                        }
                    }
                }
            }
            StmtKind::IncDec { target, inc } => {
                let Some((place, pty)) = self.place(cx, target) else { return };
                if pty.is_int() || pty == Ty::Char || pty == Ty::F64 || pty == Ty::Never {
                    out.push(ir::Stmt::IncDec(place, *inc, s.span));
                } else {
                    self.err(s.span, format!("{} only works on numbers and chars, not {}", if *inc { "++" } else { "--" }, pty.name()));
                }
            }
            StmtKind::Expr(e) => self.expr_stmt(cx, e, out),
            StmtKind::If { arms, els } => {
                let mut ir_arms = vec![];
                for (c, b) in arms {
                    let cond = self.cond(cx, c);
                    let body = self.block(cx, b);
                    ir_arms.push((cond, body));
                }
                let mut els = els.as_ref().map(|b| self.block(cx, b));
                // arms known while compiling (if os == "windows") are left
                // out, or kept alone: the program never has the other code
                ir_arms.retain(|(c, _)| !matches!(c.kind, EK::Bool(false)));
                if let Some(k) = ir_arms.iter().position(|(c, _)| matches!(c.kind, EK::Bool(true))) {
                    els = Some(ir_arms.remove(k).1);
                    ir_arms.truncate(k);
                }
                if ir_arms.is_empty() {
                    if let Some(b) = els {
                        // (a block of its own, so its variables stay inside)
                        let t = ir::Expr { kind: EK::Bool(true), ty: Ty::Bool, span: s.span };
                        out.push(ir::Stmt::If(vec![(t, b)], None));
                    }
                } else {
                    out.push(ir::Stmt::If(ir_arms, els));
                }
            }
            StmtKind::While { cond, body } => {
                let c = self.cond(cx, cond);
                cx.loop_depth += 1;
                let b = self.block(cx, body);
                cx.loop_depth -= 1;
                out.push(ir::Stmt::While(c, b));
            }
            StmtKind::For { var, var_span, start, end, inclusive, body } => {
                let (a, b) = self.operands(cx, start, end, None);
                let ty = match (a.ty, b.ty) {
                    (Ty::Never, _) | (_, Ty::Never) => Ty::Never,
                    (x, y) if x == y && (x.is_int() || x == Ty::Char) => x,
                    (x, y) if x.is_int() && y.is_int() => match self.unify(x, y) {
                        Some(t) => t,
                        None => {
                            self.err(s.span, format!("the loop goes from {} to {}; use one type", x.name(), y.name()));
                            Ty::Never
                        }
                    },
                    (x, y) => {
                        self.err(start.span.to(end.span), format!("a for loop counts numbers or chars, not {} to {}", x.name(), y.name()));
                        Ty::Never
                    }
                };
                let a = self.coerce(a, ty);
                let b = self.coerce(b, ty);
                if !self.check_name(var, *var_span) {
                    return;
                }
                cx.loop_depth += 1;
                let blk = self.push_scope(cx);
                let lid = cx.locals.len() as u32;
                cx.locals.push(Var { name: var.clone(), decl_block: blk, vers: vec![ty], dynamic: false, kind: LocalKind::LoopVar, span: *var_span });
                cx.scopes.last_mut().unwrap().1.insert(var.clone(), VarKey::Local(lid));
                let mut stmts = vec![];
                for st in &body.stmts {
                    self.stmt(cx, st, &mut stmts);
                }
                cx.scopes.pop();
                cx.loop_depth -= 1;
                let fits = self.fits_lists(cx, &a, &b, *inclusive, &stmts);
                out.push(ir::Stmt::For { var: VarRef { key: VarKey::Local(lid), ver: 0 }, ty, start: a, end: b, inclusive: *inclusive, body: stmts, fits });
            }
            StmtKind::Switch { subject, cases, default } => self.switch(cx, subject.as_ref(), cases, default.as_ref(), s.span, out),
            StmtKind::ForEach { index, var, var_span, list, body } => self.for_each(cx, index.as_ref(), var, *var_span, list, body, out),
            StmtKind::Break | StmtKind::Continue => {
                if cx.loop_depth == 0 {
                    let w = if matches!(s.kind, StmtKind::Break) { "break" } else { "continue" };
                    self.err(s.span, format!("{} only works inside a loop", w));
                } else if matches!(s.kind, StmtKind::Break) {
                    out.push(ir::Stmt::Break);
                } else {
                    out.push(ir::Stmt::Continue);
                }
            }
            StmtKind::Fallthrough => {
                self.err(s.span, "fallthrough has to be the last line of a case");
            }
            StmtKind::Return(e) => {
                if cx.is_main {
                    if let Some(e) = e {
                        self.diags.push(Diag::new(e.span, "code outside functions can't return a value").note("to end the program with a code, use exit(code)"));
                    }
                    out.push(ir::Stmt::Return(None));
                    return;
                }
                match cx.ret_decl {
                    Some(Ty::Void) => {
                        if let Some(e) = e {
                            self.diags.push(
                                Diag::new(e.span, format!("`{}` doesn't give anything back", cx.name)).note("add a return type to its fn line, like: -> int"),
                            );
                        }
                        out.push(ir::Stmt::Return(None));
                    }
                    Some(rt) => match e {
                        Some(e) => {
                            let v = self.expr(cx, e, Some(rt));
                            let v = self.coerce(v, rt);
                            out.push(ir::Stmt::Return(Some(v)));
                        }
                        None => {
                            self.err(s.span, format!("`{}` has to give back {}", cx.name, rt.name()));
                        }
                    },
                    None => match e {
                        Some(e) => {
                            let want = cx.rets.iter().find(|(t, _)| t.is_int()).map(|(t, _)| *t);
                            let want = want.map(|t| self.room_for(cx, e, t));
                            let mut v = self.expr(cx, e, want);
                            if v.ty == Ty::Void {
                                self.err(e.span, "this gives back nothing");
                            }
                            if v.ty.is_task() {
                                let what = if v.ty.is_thread() { "thread" } else { "task" };
                                self.diags.push(
                                    Diag::new(e.span, format!("a function can't give back a {}", what)).note("await it and return the result: return await ..."),
                                );
                                v.ty = Ty::Never;
                            }
                            cx.rets.push((v.ty, e.span));
                            out.push(ir::Stmt::Return(Some(v)));
                        }
                        None => {
                            cx.rets.push((Ty::Void, s.span));
                            out.push(ir::Stmt::Return(None));
                        }
                    },
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn decl(&mut self, cx: &mut Cx, ty: Option<&ast::TypeSyn>, name: &str, nsp: Span, value: Option<&ast::Expr>, sp: Span, out: &mut Vec<ir::Stmt>) {
        if !self.check_name(name, nsp) {
            return;
        }
        let fresh = value.and_then(|e| self.fresh_timer(cx, e));
        let value = fresh.as_ref().or(value);
        let explicit = match ty {
            Some(t) => match self.resolve_type(t) {
                Some(t) => Some(t),
                None => Some(Ty::Never),
            },
            None => None,
        };
        let existing = self.lookup_var(cx, name);
        // brand-new top-level variables are globals
        let existing = match existing {
            Some(k) => Some(k),
            None => None,
        };
        if let Some(key) = existing {
            let v = self.var(cx, key);
            if let LocalKind::MutParam(_) = v.kind {
                self.diags.push(
                    Diag::new(nsp, format!("`{}` belongs to the caller (it's a mut parameter)", name)).note(format!("change it with `{} = ...` instead", name)),
                );
                return;
            }
            if v.kind == LocalKind::LoopVar {
                self.diags.push(
                    Diag::new(nsp, format!("`{}` is the loop counter; := can't replace it", name)).note("use a different name for the new variable"),
                );
                return;
            }
            let cur = self.var_ty(cx, key, nsp);
            let same_block = match key {
                VarKey::Local(_) => v.decl_block == cx.cur_block(),
                VarKey::Global(_) => cx.is_main && cx.cur_block() == cx.top_block,
            };
            let at = (cx.file, nsp.lo);
            let want = match (explicit, value) {
                (Some(t), _) => Some(t),
                (None, Some(e)) => Some(self.room_for(cx, e, cur)),
                (None, None) => Some(cur),
            };
            let val = match value {
                Some(e) => self.expr(cx, e, want),
                None => self.zero(explicit.unwrap_or(cur), sp),
            };
            let new_ty = match explicit {
                Some(t) => t,
                None => {
                    let mut t = val.ty;
                    if let Some(&h) = self.hints.get(&at) {
                        t = unify_ints(t, h).unwrap_or(t);
                    }
                    // a narrower number keeps the variable's type
                    if unify_ints(cur, t) == Some(cur) {
                        t = cur;
                    }
                    t
                }
            };
            if explicit.is_none() && new_ty != cur && !same_block {
                // `x := 0` outside, `x := big` in a loop: the outer one grows
                let cur_place = Place::Var(self.var_ref(cx, key));
                self.grow(cx, &cur_place, cur, new_ty);
            }
            if new_ty == Ty::Void {
                self.err(value.map(|e| e.span).unwrap_or(sp), "this gives back nothing to store");
                return;
            }
            let val = self.coerce(val, new_ty);
            if new_ty != cur && cur != Ty::Never && new_ty != Ty::Never && !same_block {
                let where_ = if !cx.is_main && matches!(key, VarKey::Global(_)) { "inside a function" } else { "inside an if, loop or switch" };
                self.diags.push(
                    Diag::new(sp, format!("`{}` is {} outside, but this makes it {}", name, cur.name(), new_ty.name()))
                        .note(format!("{} a := replacement has to keep the type, or nobody knows what `{}` is afterwards", where_, name))
                        .note("use a different name for the new variable"),
                );
                return;
            }
            let is_global = matches!(key, VarKey::Global(_));
            let var = self.var_mut(cx, key);
            if !same_block || is_global {
                var.dynamic = true;
            }
            var.vers.push(new_ty);
            let ver = (var.vers.len() - 1) as u32;
            if explicit.is_none() {
                match key {
                    VarKey::Local(l) => {
                        cx.auto_local.insert((l, ver), at);
                    }
                    VarKey::Global(g) => {
                        self.auto_global.insert((g, ver), at);
                    }
                }
            }
            cx.cur_ver.insert(key, ver);
            cx.written.push(key);
            out.push(ir::Stmt::Replace(VarRef { key, ver }, val));
            return;
        }
        let val = match value {
            Some(e) => self.expr(cx, e, explicit),
            None => self.zero(explicit.unwrap_or(Ty::Never), sp),
        };
        let at = (cx.file, nsp.lo);
        let mut ty = explicit.unwrap_or(val.ty);
        if explicit.is_none() {
            if let Some(&h) = self.hints.get(&at) {
                ty = unify_ints(ty, h).unwrap_or(ty);
            }
        }
        if ty == Ty::Void {
            self.err(value.map(|e| e.span).unwrap_or(sp), "this gives back nothing to store");
            return;
        }
        let val = self.coerce(val, ty);
        let key = if cx.is_main && cx.cur_block() == cx.top_block && self.global_names.contains_key(name) {
            let g = self.global_names[name];
            self.globals[g as usize].vers.push(ty);
            if explicit.is_none() {
                let ver = self.globals[g as usize].vers.len() as u32 - 1;
                self.auto_global.insert((g, ver), at);
            }
            VarKey::Global(g)
        } else {
            let lid = cx.locals.len() as u32;
            let blk = cx.cur_block();
            cx.locals.push(Var { name: name.to_string(), decl_block: blk, vers: vec![ty], dynamic: false, kind: LocalKind::Normal, span: nsp });
            if explicit.is_none() {
                cx.auto_local.insert((lid, 0), at);
            }
            VarKey::Local(lid)
        };
        cx.scopes.last_mut().unwrap().1.insert(name.to_string(), key);
        cx.cur_ver.insert(key, 0);
        out.push(ir::Stmt::Decl(VarRef { key, ver: 0 }, val));
    }

    /// A variable used as an assignment target.
    /// A variable that is about to be changed.
    fn place(&mut self, cx: &mut Cx, target: &ast::Expr) -> Option<(Place, Ty)> {
        self.place_for(cx, target, true)
    }

    fn place_for(&mut self, cx: &mut Cx, target: &ast::Expr, write: bool) -> Option<(Place, Ty)> {
        let ExprKind::Ident(name) = &target.kind else {
            self.err(target.span, "only a variable can be changed here");
            return None;
        };
        let Some(key) = self.lookup_var(cx, name) else {
            if self.lookup_const(cx.file, name).is_some() {
                self.err(target.span, format!("`{}` is a constant; it can't change", name));
            } else {
                self.diags.push(
                    Diag::new(target.span, format!("`{}` doesn't exist yet", name)).label(format!("make it first with: {} := ...", name)),
                );
            }
            return None;
        };
        let ty = self.var_ty(cx, key, target.span);
        let r = self.var_ref(cx, key);
        let v = self.var(cx, key);
        if write && matches!(v.kind, LocalKind::Param(_)) && r.ver == 0 && name == "self" && cx.name.contains('.') {
            let d = if cx.mut_self == Some(key) {
                Diag::new(target.span, "a method can change self's fields, not replace self").note("change them one by one: self.x = ...")
            } else {
                Diag::new(target.span, "self can't change in this method").note(format!("to let it change its fields, write mut self: fn {}(mut self, ...)", cx.name))
            };
            self.diags.push(d);
            return None;
        }
        if write && matches!(v.kind, LocalKind::Param(_)) && r.ver == 0 {
            self.diags.push(
                Diag::new(target.span, format!("`{}` is a read-only parameter", name))
                    .note(format!("to change the caller's variable, write mut before its type: mut {} {}", ty.name(), name))
                    .note(format!("to get a copy you can change, use: {} := {}", name, name)),
            );
            return None;
        }
        let place = if let LocalKind::MutParam(_) = v.kind { Place::Deref(r) } else { Place::Var(r) };
        if write {
            cx.written.push(key);
        }
        Some((place, ty))
    }

    fn cond(&mut self, cx: &mut Cx, e: &ast::Expr) -> ir::Expr {
        let c = self.expr(cx, e, Some(Ty::Bool));
        if c.ty != Ty::Bool && c.ty != Ty::Never {
            let d = Diag::new(c.span, format!("a condition has to be true or false, but this is {}", c.ty.name()));
            let d = if c.ty.is_int() { d.note("compare it, like: x != 0") } else { d };
            let d = if c.ty.is_task() { d.note("to get what the task gives back, use await") } else { d };
            self.diags.push(d);
        }
        c
    }

    fn expr_stmt(&mut self, cx: &mut Cx, e: &ast::Expr, out: &mut Vec<ir::Stmt>) {
        if let ExprKind::Unsafe(inner) = &e.kind {
            cx.unsafe_depth += 1;
            self.expr_stmt(cx, inner, out);
            cx.unsafe_depth -= 1;
            return;
        }
        if let ExprKind::Thread(_) = &e.kind {
            // the handle goes away at once, and that waits for the thread
            let v = self.expr(cx, e, None);
            if v.ty != Ty::Never {
                self.diags.push(
                    Diag::new(e.span, "this thread would be waited for right away")
                        .note("keep it, do other work, then await it: t := thread ... / x := await t"),
                );
            }
            return;
        }
        if let ExprKind::Await(_) = &e.kind {
            let v = self.expr(cx, e, None);
            out.push(ir::Stmt::Expr(v));
            return;
        }
        if let ExprKind::Call(callee, args) = &e.kind {
            if let ExprKind::Ident(n) = &callee.kind {
                if n == "print" {
                    let pieces = self.print_args(cx, args);
                    out.push(ir::Stmt::Print(pieces));
                    return;
                }
                if n == "assert" && !self.user_fn(cx.file, n) {
                    self.assert_stmt(cx, args, e.span, out);
                    return;
                }
                if SCREEN.contains(&n.as_str()) && !self.user_fn(cx.file, n) {
                    self.screen_stmt(cx, n, args, e.span, out);
                    return;
                }
            }
            if let ExprKind::Field(base, m, _) = &callee.kind {
                if let Some(fid) = self.method_of(cx, base, m) {
                    let v = self.method_call(cx, base, fid, args, e.span);
                    out.push(ir::Stmt::Expr(v));
                    return;
                }
                if m == "clear" && self.term_ns(cx, base) {
                    self.screen_stmt(cx, "clear", args, e.span, out);
                    return;
                }
                if m == "add" || m == "clear" || m == "insert" || m == "sort" || m == "sort_by" || m == "reverse" || m == "shuffle" {
                    self.list_stmt(cx, base, m, args, e.span, out);
                    return;
                }
                if m == "destroy" {
                    self.destroy(cx, base, args, e.span, out);
                    return;
                }
            }
            let v = self.expr(cx, e, None);
            out.push(ir::Stmt::Expr(v));
            return;
        }
        let _ = self.expr(cx, e, None);
        self.diags.push(Diag::new(e.span, "this line does nothing").note("to keep a value, store it: x := ..."));
    }

    fn destroy(&mut self, cx: &mut Cx, base: &ast::Expr, args: &[ast::Arg], sp: Span, out: &mut Vec<ir::Stmt>) {
        if !args.is_empty() {
            self.err(sp, "destroy() takes nothing inside the ( )");
        }
        let ExprKind::Ident(name) = &base.kind else {
            self.err(base.span, "only a variable can be destroyed");
            return;
        };
        let Some(key) = self.lookup_var(cx, name) else {
            self.err(base.span, format!("`{}` doesn't exist", name));
            return;
        };
        let v = self.var(cx, key);
        match v.kind {
            LocalKind::MutParam(_) | LocalKind::Param(_) => {
                self.diags.push(
                    Diag::new(base.span, format!("`{}` belongs to the caller; a function can't destroy it", name))
                        .note("destroy it in the code that made it"),
                );
                return;
            }
            LocalKind::LoopVar => {
                self.err(base.span, format!("`{}` is the loop counter; it can't be destroyed", name));
                return;
            }
            LocalKind::Normal | LocalKind::Borrowed => {}
        }
        if matches!(key, VarKey::Global(_)) && !cx.is_main {
            self.diags.push(Diag::new(base.span, format!("`{}` is shared with the top-level code; destroy it there, not inside a function", name)));
            return;
        }
        let ty = self.var_ty(cx, key, base.span);
        if ty.is_struct() || ty.struct_items().is_some() {
            self.diags.push(Diag::new(base.span, format!("{} can't be destroyed yet", ty.name())).note("destroy the fields that hold secrets instead"));
            return;
        }
        let r = self.var_ref(cx, key);
        cx.written.push(key);
        out.push(ir::Stmt::Destroy(r, ty, sp));
    }

    fn assert_stmt(&mut self, cx: &mut Cx, args: &[ast::Arg], sp: Span, out: &mut Vec<ir::Stmt>) {
        if args.is_empty() || args.len() > 2 || args.iter().any(|a| a.name.is_some()) {
            self.diags.push(
                Diag::new(sp, "assert takes a condition, and maybe a message").note("like: assert(hp >= 0, \"hp is {hp}\")"),
            );
            return;
        }
        let c = self.cond(cx, &args[0].value);
        let mut pieces = vec![Piece::Text(crate::he_runtime::word("error: assertion failed").into())];
        if let Some(m) = args.get(1) {
            pieces.push(Piece::Text(": ".into()));
            self.str_pieces(cx, &m.value, &mut pieces);
        }
        let f = &self.srcs[sp.file as usize];
        let (line, col) = f.line_col(sp.lo as usize);
        pieces.push(Piece::Text(format!("\n  --> {}:{}:{}\n", f.display, line, col)));
        out.push(ir::Stmt::Assert(c, merge_text(pieces)));
    }

    fn print_args(&mut self, cx: &mut Cx, args: &[ast::Arg]) -> Vec<Piece> {
        let mut pieces = vec![];
        for (i, a) in args.iter().enumerate() {
            if let Some((_, sp)) = &a.name {
                self.err(*sp, "print doesn't take named values");
            }
            if i > 0 {
                pieces.push(Piece::Text(" ".into()));
            }
            self.str_pieces(cx, &a.value, &mut pieces);
        }
        pieces.push(Piece::Text("\n".into()));
        merge_text(pieces)
    }

    /// Adds the pieces that print a value (strings are split into text + values).
    fn str_pieces(&mut self, cx: &mut Cx, e: &ast::Expr, pieces: &mut Vec<Piece>) {
        if let ExprKind::Str(parts) = &e.kind {
            for p in parts {
                match p {
                    ast::StrPart::Text(t) => {
                        if !t.is_ascii() {
                            self.unicode = true;
                        }
                        pieces.push(Piece::Text(t.clone()));
                    }
                    ast::StrPart::Expr(x, fmt) => {
                        let p = self.interp(cx, x, *fmt);
                        pieces.push(p);
                    }
                }
            }
            return;
        }
        let v = self.expr(cx, e, None);
        self.check_printable(&v);
        if let EK::Str(s) = &v.kind {
            pieces.push(Piece::Text(s.clone()));
        } else {
            pieces.push(Piece::Val(v));
        }
    }

    /// `{x}` or `{x:format}` in a string.
    fn interp(&mut self, cx: &mut Cx, x: &ast::Expr, fmt: Option<crate::lexer::Fmt>) -> Piece {
        let v = self.expr(cx, x, None);
        self.check_printable(&v);
        let Some(f) = fmt else { return Piece::Val(v) };
        if v.ty == Ty::Never || v.ty == Ty::Void {
            return Piece::Val(v);
        }
        let sp = v.span;
        let int = |n: i128| ir::Expr { kind: EK::Int(n), ty: Ty::I64, span: sp };
        let number = v.ty.is_int() || v.ty == Ty::F64;
        let mut s = match f.prec {
            Some(p) => {
                if !number {
                    self.err(sp, format!("decimals (.{}) work on numbers, not {}", p, v.ty.name()));
                    return Piece::Val(v);
                }
                let d = if v.ty == Ty::F64 { v } else { ir::Expr { kind: EK::Cast(Box::new(v)), ty: Ty::F64, span: sp } };
                ir::Expr { kind: EK::Method(Meth::FmtFixed, vec![d, int(p as i128)]), ty: Ty::Str, span: sp }
            }
            None => ir::Expr { kind: EK::Concat(vec![Piece::Val(v)]), ty: Ty::Str, span: sp },
        };
        if f.width > 0 {
            let align = if f.align == 0 { if number { 2 } else { 1 } } else { f.align };
            let args = vec![s, int(f.width as i128), int(align as i128), int(f.zero as i128)];
            s = ir::Expr { kind: EK::Method(Meth::Pad, args), ty: Ty::Str, span: sp };
        }
        Piece::Val(s)
    }

    fn check_printable(&mut self, v: &ir::Expr) {
        if v.ty == Ty::Void {
            self.err(v.span, "this gives back nothing to show");
        } else if v.ty.is_task() {
            let what = if v.ty.is_thread() { "thread" } else { "task" };
            self.diags.push(Diag::new(v.span, format!("{} can't be shown as text", v.ty.name())).note(format!("to show what the {} gives back, use await", what)));
        } else if !printable(v.ty) {
            self.err(v.span, format!("{} can't be shown as text", v.ty.name()));
        }
    }

    fn switch(&mut self, cx: &mut Cx, subject: Option<&ast::Expr>, cases: &[ast::Case], default: Option<&ast::Block>, sp: Span, out: &mut Vec<ir::Stmt>) {
        let subj = subject.map(|e| self.expr(cx, e, None));
        let sty = subj.as_ref().map(|e| e.ty);
        if let Some(t) = sty {
            if !(t.is_int() || t.is_enum() || matches!(t, Ty::Char | Ty::Str | Ty::Bool | Ty::Never)) {
                self.err(subject.unwrap().span, format!("switch works on numbers, chars, strings and enums, not {}", t.name()));
            }
        }
        let mut seen_ranges: Vec<(i128, i128, Span)> = vec![];
        let mut seen_strs: HashMap<String, Span> = HashMap::new();
        let mut ir_cases = vec![];
        let n = cases.len();
        for (ci, c) in cases.iter().enumerate() {
            let mut pats = vec![];
            for p in &c.pats {
                match (p, sty) {
                    (CasePat::Value(pe), None) => {
                        let cond = self.cond(cx, pe);
                        pats.push(Pat::Cond(cond));
                    }
                    (CasePat::Range(a, _), None) => {
                        self.err(a.span, "a switch without a value needs conditions in its cases, like: case hp < 30:");
                    }
                    (CasePat::Value(pe), Some(t)) => {
                        if let Some(v) = self.case_const(cx, pe, t) {
                            match v {
                                CaseVal::Int(x) => {
                                    if let Some(prev) = seen_ranges.iter().find(|(a, b, _)| x >= *a && x <= *b) {
                                        let at = self.at(prev.2);
                                        self.diags.push(Diag::new(pe.span, "this case is already handled").note(format!("by the case at {}", at)));
                                    }
                                    seen_ranges.push((x, x, pe.span));
                                    pats.push(Pat::Int(x));
                                }
                                CaseVal::Str(s) => {
                                    if let Some(prev) = seen_strs.get(&s) {
                                        let at = self.at(*prev);
                                        self.diags.push(Diag::new(pe.span, "this case is already handled").note(format!("by the case at {}", at)));
                                    }
                                    seen_strs.insert(s.clone(), pe.span);
                                    if !s.is_ascii() {
                                        self.unicode = true;
                                    }
                                    pats.push(Pat::Str(s));
                                }
                            }
                        }
                    }
                    (CasePat::Range(a, b), Some(t)) => {
                        if !(t.is_int() || t == Ty::Char) {
                            self.err(a.span.to(b.span), format!("ranges only work for numbers and chars, not {}", t.name()));
                            continue;
                        }
                        let x = self.case_const(cx, a, t);
                        let y = self.case_const(cx, b, t);
                        if let (Some(CaseVal::Int(x)), Some(CaseVal::Int(y))) = (x, y) {
                            if x > y {
                                self.err(a.span.to(b.span), format!("this range is backwards; write {} to {}", y, x));
                                continue;
                            }
                            if let Some(prev) = seen_ranges.iter().find(|(p, q, _)| x <= *q && *p <= y) {
                                let at = self.at(prev.2);
                                self.diags.push(Diag::new(a.span.to(b.span), "part of this range is already handled").note(format!("by the case at {}", at)));
                            }
                            seen_ranges.push((x, y, a.span.to(b.span)));
                            pats.push(Pat::Range(x, y));
                        }
                    }
                }
            }
            let mut stmts = c.body.stmts.as_slice();
            let mut falls = false;
            if let Some(last) = stmts.last() {
                if matches!(last.kind, StmtKind::Fallthrough) {
                    falls = true;
                    if ci + 1 == n && default.is_none() {
                        self.err(last.span, "there's no case after this one to fall into");
                    }
                    stmts = &stmts[..stmts.len() - 1];
                }
            }
            self.push_scope(cx);
            let mut body = vec![];
            for st in stmts {
                self.stmt(cx, st, &mut body);
            }
            cx.scopes.pop();
            ir_cases.push(ir::Case { pats, body, falls });
        }
        let default = default.map(|b| {
            if let Some(last) = b.stmts.last() {
                if matches!(last.kind, StmtKind::Fallthrough) {
                    self.err(last.span, "default is last; there's nothing to fall into");
                }
            }
            self.block(cx, b)
        });
        if ir_cases.is_empty() && default.is_none() {
            self.err(sp, "this switch has no cases");
        }
        out.push(ir::Stmt::Switch { subject: subj, cases: ir_cases, default });
    }

    fn case_const(&mut self, cx: &mut Cx, e: &ast::Expr, t: Ty) -> Option<CaseVal> {
        match self.const_eval(Some(cx), cx.file, e) {
            Ok(Some(c)) => {
                let v = self.materialize(c, Some(t), e.span);
                if v.ty != t && v.ty != Ty::Never && t != Ty::Never {
                    let ok = v.ty.is_int() && t.is_int();
                    if !ok {
                        self.err(e.span, format!("this case is {}, but the switch checks {}", v.ty.name(), t.name()));
                        return None;
                    }
                }
                match v.kind {
                    EK::Int(x) => {
                        if t.is_int() && !fits(x, t) {
                            self.err(e.span, format!("{} can never be {} ({})", x, t.name(), range_text(t)));
                            return None;
                        }
                        Some(CaseVal::Int(x))
                    }
                    EK::Bool(b) => Some(CaseVal::Int(b as i128)),
                    EK::Str(s) => Some(CaseVal::Str(s)),
                    _ => None,
                }
            }
            Ok(None) => {
                self.diags.push(
                    Diag::new(e.span, "a case needs a fixed value, like 1, 'q' or \"quit\"")
                        .note("to check conditions, use a switch without a value: switch { case x > 5: ... }"),
                );
                None
            }
            Err(()) => None,
        }
    }

    // ---------- expressions ----------

    fn unify(&self, a: Ty, b: Ty) -> Option<Ty> {
        if a == b {
            return Some(a);
        }
        if (a == Ty::F64 && fits_double(b)) || (b == Ty::F64 && fits_double(a)) {
            return Some(Ty::F64);
        }
        if a.is_int() && b.is_int() {
            if a.is_signed() == b.is_signed() {
                return Some(if a.bits() >= b.bits() { a } else { b });
            }
            return unify_ints(a, b);
        }
        None
    }

    fn operands(&mut self, cx: &mut Cx, l: &ast::Expr, r: &ast::Expr, want: Option<Ty>) -> (ir::Expr, ir::Expr) {
        let lu = self.is_untyped(cx, l);
        let ru = self.is_untyped(cx, r);
        // a plain number takes the other side's type, or a wider one when
        // it doesn't fit (`n < 5000000000`, `1 to 200000000000`)
        if lu && !ru {
            let re = self.expr(cx, r, want);
            let w = self.room_for(cx, l, re.ty);
            let le = self.expr(cx, l, Some(w));
            (le, re)
        } else {
            let le = self.expr(cx, l, want);
            // (next to an optional, a plain value is one of its items; none
            // takes the optional's type)
            let lt = if le.ty.is_opt() && !is_none(r) { le.ty.elem() } else { le.ty };
            let w = self.room_for(cx, r, lt);
            let re = self.expr(cx, r, Some(w));
            (le, re)
        }
    }

    fn expr(&mut self, cx: &mut Cx, e: &ast::Expr, want: Option<Ty>) -> ir::Expr {
        // where an optional goes, anything but none is read as its value
        // (and made an optional where it's put: see coerce)
        let want = match want {
            Some(t) if t.is_opt() && !is_none(e) => Some(t.elem()),
            w => w,
        };
        match self.const_eval(Some(cx), cx.file, e) {
            Ok(Some(c)) => return self.materialize(c, want, e.span),
            Ok(None) => {}
            Err(()) => return ir::Expr { kind: EK::Int(0), ty: Ty::Never, span: e.span },
        }
        let sp = e.span;
        let bad = |ty: Ty| ir::Expr { kind: EK::Int(0), ty, span: sp };
        match &e.kind {
            ExprKind::Float(t) => ir::Expr { kind: EK::Float(float_lit(t).to_bits()), ty: Ty::F64, span: sp },
            ExprKind::Ident(name) if name == "none" && self.lookup_var(cx, name).is_none() => {
                // no value: an optional that holds nothing
                match want {
                    Some(t) if t.is_opt() => ir::Expr { kind: EK::ListLit(vec![]), ty: t, span: sp },
                    _ => {
                        self.diags.push(
                            Diag::new(sp, "`none` needs to know what it's none of")
                                .note("give it a place with a type, like: int? age := none"),
                        );
                        bad(Ty::Never)
                    }
                }
            }
            ExprKind::Ident(name) => {
                if let Some(key) = self.lookup_var(cx, name) {
                    let ty = self.var_ty(cx, key, sp);
                    if ty.is_threads() {
                        self.diags.push(
                            Diag::new(sp, format!("`{}` is a list of threads; await {} gives what they gave back, as a list", name, name))
                                .note("a list of threads can't be copied or passed on; it can .add(thread ...), .len and be awaited"),
                        );
                        return bad(Ty::Never);
                    }
                    if ty.is_task() {
                        let what = if ty.is_thread() { "thread" } else { "task" };
                        self.diags.push(
                            Diag::new(sp, format!("`{}` is a {}; what it gives back comes from await", name, what))
                                .note(format!("use: await {}", name))
                                .note(format!("a {} can't be copied or passed on; each one is awaited once", what)),
                        );
                        return bad(Ty::Never);
                    }
                    let r = self.var_ref(cx, key);
                    let v = self.var(cx, key);
                    let place = if let LocalKind::MutParam(_) = v.kind { Place::Deref(r) } else { Place::Var(r) };
                    return ir::Expr { kind: EK::Load(place), ty, span: sp };
                }
                if name == "args" {
                    return ir::Expr { kind: EK::Args, ty: ir::STR_LIST, span: sp };
                }
                // the system the program is built for, known while compiling
                if name == "os" {
                    let os = if TARGET_WINDOWS.load(Ordering::Relaxed) { "windows" } else { "linux" };
                    return ir::Expr { kind: EK::Str(os.into()), ty: Ty::Str, span: sp };
                }
                // `t := term`: a terminal of its own, with nothing in it yet
                if name == "term" {
                    if let Some(&id) = self.structs.get("term") {
                        return self.struct_new(cx, id, &[], sp);
                    }
                }
                if TYPE_NAMES.contains(&name.as_str()) {
                    self.err(sp, format!("`{}` is a type, not a value", name));
                } else if self.glob_fns.contains_key(name) || self.priv_fns.contains_key(&(cx.file, name.clone())) {
                    self.err(sp, format!("`{}` is a function; call it with {}(...)", name, name));
                } else if cx.is_main && self.global_names.contains_key(name) {
                    self.err(sp, format!("`{}` is used before the line that makes it", name));
                } else {
                    let mut best: Option<(usize, String)> = None;
                    let mut cands: Vec<String> = vec![];
                    for (_, names) in &cx.scopes {
                        cands.extend(names.keys().cloned());
                    }
                    if !cx.is_main {
                        cands.extend(self.global_names.keys().cloned());
                    }
                    for n in cands {
                        let d = edit_distance(&n, name);
                        if d <= 2 && best.as_ref().map(|(bd, _)| d < *bd).unwrap_or(true) {
                            best = Some((d, n));
                        }
                    }
                    let mut d = Diag::new(sp, format!("`{}` doesn't exist", name));
                    if let Some((_, n)) = best {
                        d = d.note(format!("did you mean `{}`?", n));
                    }
                    self.diags.push(d);
                }
                bad(Ty::Never)
            }
            ExprKind::Str(parts) => {
                let mut pieces = vec![];
                for p in parts {
                    match p {
                        ast::StrPart::Text(t) => {
                            if !t.is_ascii() {
                                self.unicode = true;
                            }
                            pieces.push(Piece::Text(t.clone()));
                        }
                        ast::StrPart::Expr(x, fmt) => {
                            let p = self.interp(cx, x, *fmt);
                            pieces.push(p);
                        }
                    }
                }
                ir::Expr { kind: EK::Concat(pieces), ty: Ty::Str, span: sp }
            }
            ExprKind::Unary(op, inner) => {
                let v = self.expr(cx, inner, if *op == UnOp::Not { Some(Ty::Bool) } else { want });
                let ok = match op {
                    UnOp::Neg => v.ty.is_signed() || v.ty == Ty::F64,
                    UnOp::BitNot => v.ty.is_int(),
                    UnOp::Not => v.ty == Ty::Bool,
                };
                if !ok && v.ty != Ty::Never {
                    let msg = match op {
                        UnOp::Neg if v.ty.is_int() => format!("{} can't be negative", v.ty.name()),
                        UnOp::Neg => format!("can't make {} negative", v.ty.name()),
                        UnOp::BitNot => format!("~ works on whole numbers, not {}", v.ty.name()),
                        UnOp::Not => format!("not works on true/false, not {}", v.ty.name()),
                    };
                    self.err(sp, msg);
                    return bad(Ty::Never);
                }
                let ty = v.ty;
                ir::Expr { kind: EK::Unary(*op, Box::new(v)), ty, span: sp }
            }
            ExprKind::Binary(op, l, r) => self.binary(cx, *op, l, r, want, sp),
            ExprKind::Call(callee, args) => self.call(cx, callee, args, want, sp),
            ExprKind::Await(inner) => self.await_expr(cx, inner, sp),
            ExprKind::Thread(call) => self.thread_expr(cx, call, sp),
            ExprKind::Unsafe(inner) => {
                cx.unsafe_depth += 1;
                let v = self.expr(cx, inner, want);
                cx.unsafe_depth -= 1;
                v
            }
            ExprKind::List(items) => self.list_lit(cx, items, want, sp),
            ExprKind::Index(base, idx) => {
                let l = self.expr(cx, base, None);
                if l.ty == Ty::Never {
                    return bad(Ty::Never);
                }
                if l.ty == Ty::Str {
                    // a letter, counted like .len counts them
                    let Some(i) = self.index_value(cx, idx) else { return bad(Ty::Never) };
                    return ir::Expr { kind: EK::StrAt(Box::new(l), Box::new(i)), ty: Ty::Char, span: sp };
                }
                if l.ty.is_opt() {
                    self.opt_misuse(l.ty, base.span);
                    return bad(Ty::Never);
                }
                if !l.ty.is_list() {
                    self.err(base.span, format!("only lists and strings can be indexed with [ ], not {}", l.ty.name()));
                    return bad(Ty::Never);
                }
                let Some(i) = self.index_value(cx, idx) else { return bad(Ty::Never) };
                let ty = l.ty.elem();
                ir::Expr { kind: EK::Index(Box::new(l), Box::new(i)), ty, span: sp }
            }
            ExprKind::Field(base, name, nsp) => {
                match name.as_str() {
                    "address" => {
                        let Some((place, _)) = self.place_read(cx, base) else { return bad(Ty::Never) };
                        return ir::Expr { kind: EK::Address(place), ty: Ty::Addr, span: sp };
                    }
                    "destroy" => {
                        self.err(sp, "call it as its own line: x.destroy()");
                        return bad(Ty::Never);
                    }
                    "short" | "long" if matches!(&base.kind, ExprKind::Ident(n) if n == "int") => {
                        self.err(sp, "that's a type; to convert, call it: int.long(x)");
                        return bad(Ty::Never);
                    }
                    "done" | "len" => {
                        if let ExprKind::Ident(n) = &base.kind {
                            if let Some(key) = self.lookup_var(cx, n) {
                                let ty = self.var_ty(cx, key, base.span);
                                let r = self.var_ref(cx, key);
                                if ty.is_threads() && name == "len" {
                                    let l = ir::Expr { kind: EK::Load(Place::Var(r)), ty, span: base.span };
                                    return ir::Expr { kind: EK::ListLen(Box::new(l)), ty: Ty::I32, span: sp };
                                }
                                if ty.is_threads() {
                                    self.diags.push(Diag::new(*nsp, ".done works on one thread, not a list of them").note(format!("await {} waits for them all", n)));
                                    return bad(Ty::Never);
                                }
                                if ty.is_task() && name == "done" {
                                    return ir::Expr { kind: EK::TaskDone(Place::Var(r)), ty: Ty::Bool, span: sp };
                                }
                            }
                        }
                    }
                    _ => {}
                }
                let b = self.expr(cx, base, None);
                if let Ty::Struct(id) = b.ty {
                    return self.field_of(b, id, name, *nsp, sp);
                }
                if b.ty.is_opt() {
                    if name == "value" {
                        let ty = b.ty.elem();
                        return ir::Expr { kind: EK::OptValue(Box::new(b)), ty, span: sp };
                    }
                    self.opt_misuse(b.ty, *nsp);
                    return bad(Ty::Never);
                }
                if b.ty == Ty::Never {
                    return bad(Ty::Never);
                }
                match name.as_str() {
                    "len" if b.ty.is_list() => ir::Expr { kind: EK::ListLen(Box::new(b)), ty: Ty::I32, span: sp },
                    "len" if b.ty == Ty::Str => ir::Expr { kind: EK::StrLen(Box::new(b)), ty: Ty::I32, span: sp },
                    "len" => {
                        self.err(*nsp, format!(".len works on strings and lists, not {}", b.ty.name()));
                        bad(Ty::Never)
                    }
                    "done" if matches!(base.kind, ExprKind::Ident(_)) => {
                        self.err(*nsp, format!(".done works on tasks, not {}", b.ty.name()));
                        bad(Ty::Never)
                    }
                    "done" => {
                        self.diags.push(
                            Diag::new(*nsp, ".done works on a task stored in a variable").note("store it first: t := load(...), then check t.done"),
                        );
                        bad(Ty::Never)
                    }
                    _ => {
                        let d = Diag::new(*nsp, format!("unknown property `.{}`", name));
                        let d = if Meth::ALL.iter().any(|m| m.1 == name) { d.note(format!("it's a method: call it with .{}()", name)) } else { d };
                        self.diags.push(d);
                        bad(Ty::Never)
                    }
                }
            }
            ExprKind::Type(_) => {
                self.err(sp, "a type isn't a value; to convert, call it: unsigned int(x)");
                bad(Ty::Never)
            }
            ExprKind::Int(_) | ExprKind::Char(_) | ExprKind::Bool(_) => unreachable!("constants fold above"),
        }
    }

    /// Field `name` of the struct value `b`.
    fn field_of(&mut self, b: ir::Expr, id: u16, name: &str, nsp: Span, sp: Span) -> ir::Expr {
        let def = ir::struct_def(id);
        if let Some(i) = def.fields.iter().position(|f| f.name == name) {
            return ir::Expr { kind: EK::Field(Box::new(b), i as u16), ty: def.fields[i].ty, span: sp };
        }
        let mut d = Diag::new(nsp, format!("{} has no field `{}`", def.name, name));
        let best = def.fields.iter().map(|f| (edit_distance(&f.name, name), &f.name)).filter(|(d, _)| *d <= 2).min();
        if let Some((_, n)) = best {
            d = d.note(format!("did you mean `{}`?", n));
        } else if !def.fields.is_empty() {
            let names: Vec<&str> = def.fields.iter().map(|f| f.name.as_str()).collect();
            d = d.note(format!("its fields: {}", names.join(", ")));
        }
        self.diags.push(d);
        ir::Expr { kind: EK::Int(0), ty: Ty::Never, span: sp }
    }

    /// What a statement changes: `x`, `p.items`, `ps[i].name`, ... -> where
    /// it is, its type, and an expression that reads it.
    fn slot_of(&mut self, cx: &mut Cx, target: &ast::Expr) -> Option<(ir::Slot, Ty, ir::Expr)> {
        enum AstStep<'e> {
            Field(&'e str, Span),
            Item(&'e ast::Expr),
        }
        let mut steps = vec![];
        let mut root = target;
        loop {
            match &root.kind {
                ExprKind::Field(b, n, nsp) => {
                    steps.push(AstStep::Field(n, *nsp));
                    root = b;
                }
                ExprKind::Index(b, i) => {
                    steps.push(AstStep::Item(i));
                    root = b;
                }
                _ => break,
            }
        }
        steps.reverse();
        match &root.kind {
            ExprKind::Ident(n) if n == "args" && self.lookup_var(cx, n).is_none() => {
                self.diags.push(Diag::new(root.span, "args can't be changed").note("copy it first: a := args"));
                return None;
            }
            ExprKind::Ident(_) => {}
            _ => {
                let v = self.expr(cx, root, None);
                if v.ty != Ty::Never {
                    self.diags.push(Diag::new(root.span, "only something kept in a variable can be changed").note("store it first: x := ..., then change x"));
                }
                return None;
            }
        }
        // a mut self method changes self's fields where they are
        let is_mut_self = match &root.kind {
            ExprKind::Ident(n) => cx.mut_self.is_some() && self.lookup_var(cx, n) == cx.mut_self,
            _ => false,
        };
        let (place, mut ty) = self.place_for(cx, root, !is_mut_self)?;
        cx.written.push(place.var().key);
        let mut cur = ir::Expr { kind: EK::Load(place), ty, span: root.span };
        let mut path = vec![];
        for st in steps {
            match st {
                AstStep::Field(n, nsp) => {
                    let Ty::Struct(id) = ty else {
                        if ty != Ty::Never {
                            self.err(nsp, format!("{} has no fields", ty.name()));
                        }
                        return None;
                    };
                    cur = self.field_of(cur, id, n, nsp, nsp);
                    let EK::Field(_, i) = &cur.kind else { return None };
                    path.push(ir::Step::Field(*i));
                }
                AstStep::Item(ie) => {
                    if ty == Ty::Str {
                        self.diags.push(
                            Diag::new(target.span, "a string's letters can't be changed one by one")
                                .note("make a new string: s := s.slice(0, i) + \"x\" + s.slice(i + 1, s.len)"),
                        );
                        return None;
                    }
                    if !ty.is_list() {
                        if ty != Ty::Never {
                            self.err(ie.span, format!("only lists can be indexed with [ ], not {}", ty.name()));
                        }
                        return None;
                    }
                    let i = self.index_value(cx, ie)?;
                    cur = ir::Expr { kind: EK::Index(Box::new(cur), Box::new(i.clone())), ty: ty.elem(), span: ie.span };
                    path.push(ir::Step::Item(Box::new(i)));
                }
            }
            ty = cur.ty;
        }
        Some((ir::Slot { root: place, path, span: target.span }, ty, cur))
    }

    /// `p.a.b = v`, `xs[i] op= v`, `ps[i].hp++`: changes a field or a list item.
    #[allow(clippy::too_many_arguments)]
    fn set_slot(&mut self, cx: &mut Cx, target: &ast::Expr, op: Option<BinOp>, value: Option<&ast::Expr>, sp: Span, out: &mut Vec<ir::Stmt>) {
        let Some((at, ty, cur)) = self.slot_of(cx, target) else { return };
        let value = match (op, value) {
            (None, Some(v)) => {
                let v = self.expr(cx, v, Some(ty));
                self.coerce(v, ty)
            }
            (Some(BinOp::Add), Some(v)) if ty == Ty::Str => {
                // the indexes are used twice, to read and to write
                if at.indexes().any(|i| !is_simple(i)) {
                    self.diags.push(Diag::new(target.span, "+= on a string in a list needs a simple index").note("store the index first: i := ..., then names[i] += ..."));
                    return;
                }
                let v = self.expr(cx, v, Some(Ty::Str));
                let v = self.coerce(v, Ty::Str);
                let cat = ir::Expr { kind: EK::Concat(vec![Piece::Val(cur), Piece::Val(v)]), ty: Ty::Str, span: sp };
                out.push(ir::Stmt::SetField { at, op: None, value: cat, span: sp });
                return;
            }
            (Some(o), v) if ty.is_int() || (ty == Ty::F64 && matches!(o, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem)) => match v {
                Some(e) => {
                    let v = self.expr(cx, e, Some(ty));
                    self.coerce(v, ty)
                }
                None if ty == Ty::F64 => ir::Expr { kind: EK::Float(1f64.to_bits()), ty, span: sp },
                None => ir::Expr { kind: EK::Int(1), ty, span: sp },
            },
            (Some(o), v) => {
                if ty != Ty::Never {
                    let what = if v.is_none() { if o == BinOp::Add { "++".to_string() } else { "--".to_string() } } else { format!("{}=", o.text()) };
                    self.err(sp, format!("{} works on numbers, not {}", what, ty.name()));
                }
                return;
            }
            (None, None) => return,
        };
        out.push(ir::Stmt::SetField { at, op, value, span: sp });
    }

    /// `Point(1, 2)`, `Player(name: "noa")`: fields left out get their default.
    fn struct_new(&mut self, cx: &mut Cx, id: u16, args: &[ast::Arg], sp: Span) -> ir::Expr {
        let def = ir::struct_def(id);
        let n = def.fields.len();
        let mut slots: Vec<Option<&ast::Arg>> = vec![None; n];
        let mut named_seen = false;
        let mut pos = 0;
        for a in args {
            match &a.name {
                None => {
                    if named_seen {
                        self.err(a.value.span, "put plain values before named ones");
                        continue;
                    }
                    if pos >= n {
                        self.err(a.value.span, format!("{} has {} field{}", def.name, n, if n == 1 { "" } else { "s" }));
                        continue;
                    }
                    slots[pos] = Some(a);
                    pos += 1;
                }
                Some((name, nsp)) => {
                    named_seen = true;
                    match def.fields.iter().position(|f| &f.name == name) {
                        Some(i) => {
                            if slots[i].is_some() {
                                self.err(*nsp, format!("`{}` is given twice", name));
                            }
                            slots[i] = Some(a);
                        }
                        None => {
                            let probe = ir::Expr { kind: EK::Int(0), ty: Ty::Struct(id), span: sp };
                            let _ = self.field_of(probe, id, name, *nsp, *nsp);
                        }
                    }
                }
            }
        }
        let mut vals = vec![];
        for (i, slot) in slots.iter().enumerate() {
            let fty = def.fields[i].ty;
            vals.push(match slot {
                Some(a) => {
                    let v = self.expr(cx, &a.value, Some(fty));
                    self.coerce(v, fty)
                }
                None => self.field_default(id, i, sp),
            });
        }
        ir::Expr { kind: EK::StructNew(id, vals), ty: Ty::Struct(id), span: sp }
    }

    fn field_default(&mut self, id: u16, i: usize, sp: Span) -> ir::Expr {
        let fty = ir::struct_def(id).fields[i].ty;
        match self.struct_defaults[id as usize][i].clone() {
            Some(FieldDefault::Const(c)) => {
                let v = self.materialize(c, Some(fty), sp);
                self.coerce(v, fty)
            }
            Some(FieldDefault::Built(file, e)) => {
                if self.default_depth > 16 {
                    self.err(e.span, "this default needs itself to be made, so it never ends");
                    return ir::Expr { kind: EK::Int(0), ty: Ty::Never, span: e.span };
                }
                self.default_depth += 1;
                let v = self.built_value(file, e, fty);
                self.default_depth -= 1;
                v
            }
            None => self.zero(fty, sp),
        }
    }

    /// A struct or list made of constants, for a field's default:
    /// `Point(1, 0)`, `[1, 2]`, `Line(Point(0, 0), Point(2, 2))`.
    fn built_value(&mut self, file: u32, e: &ast::Expr, ty: Ty) -> ir::Expr {
        let sp = e.span;
        let bad = ir::Expr { kind: EK::Int(0), ty: Ty::Never, span: sp };
        match (&e.kind, ty) {
            (ExprKind::Call(callee, args), Ty::Struct(id)) if matches!(&callee.kind, ExprKind::Ident(n) if self.structs.get(n) == Some(&id)) => {
                let def = ir::struct_def(id);
                let mut slots: Vec<Option<&ast::Expr>> = vec![None; def.fields.len()];
                for (k, a) in args.iter().enumerate() {
                    let at = match &a.name {
                        Some((n, nsp)) => match def.fields.iter().position(|f| &f.name == n) {
                            Some(i) => i,
                            None => {
                                self.err(*nsp, format!("{} has no field `{}`", def.name, n));
                                return bad;
                            }
                        },
                        None if k < slots.len() => k,
                        None => {
                            self.err(a.value.span, format!("{} has {} fields", def.name, def.fields.len()));
                            return bad;
                        }
                    };
                    slots[at] = Some(&a.value);
                }
                let mut vals = vec![];
                for (i, slot) in slots.into_iter().enumerate() {
                    let fty = def.fields[i].ty;
                    vals.push(match slot {
                        Some(a) => self.built_value(file, a, fty),
                        None => self.field_default(id, i, sp),
                    });
                }
                ir::Expr { kind: EK::StructNew(id, vals), ty, span: sp }
            }
            (ExprKind::List(items), Ty::List(_)) => {
                let item = ty.elem();
                let vals = items.iter().map(|x| self.built_value(file, x, item)).collect();
                ir::Expr { kind: EK::ListLit(vals), ty, span: sp }
            }
            _ if !ty.is_struct() && !ty.is_list() => match self.const_eval(None, file, e) {
                Ok(Some(c)) => {
                    let c = self.fit_const(c, ty, sp);
                    let v = self.materialize(c, Some(ty), sp);
                    self.coerce(v, ty)
                }
                Ok(None) => {
                    self.err(sp, "a default value has to be made of constants, like 100, \"hi\" or Point(1, 0)");
                    bad
                }
                Err(()) => bad,
            },
            _ => {
                self.diags.push(
                    Diag::new(sp, format!("a default for a {} field is made like {}", ty.name(), if ty.is_list() { "[1, 2] (constants only)" } else { "Point(1, 0) (constants only)" })),
                );
                bad
            }
        }
    }

    fn place_read(&mut self, cx: &mut Cx, base: &ast::Expr) -> Option<(Place, Ty)> {
        if let ExprKind::Ident(_) = &base.kind {
            return self.place_for(cx, base, false);
        }
        self.err(base.span, ".address works on variables");
        None
    }

    fn binary(&mut self, cx: &mut Cx, op: BinOp, l: &ast::Expr, r: &ast::Expr, want: Option<Ty>, sp: Span) -> ir::Expr {
        let bad = ir::Expr { kind: EK::Int(0), ty: Ty::Never, span: sp };
        if matches!(op, BinOp::And | BinOp::Or) {
            let a = self.cond(cx, l);
            let b = self.cond(cx, r);
            return ir::Expr { kind: EK::Binary(op, Box::new(a), Box::new(b)), ty: Ty::Bool, span: sp };
        }
        if matches!(op, BinOp::Shl | BinOp::Shr) {
            let a = self.expr(cx, l, want);
            let b = self.expr(cx, r, None);
            if a.ty == Ty::Never || b.ty == Ty::Never {
                return bad;
            }
            if !a.ty.is_int() || !b.ty.is_int() {
                self.err(sp, format!("{} works on whole numbers", op.text()));
                return bad;
            }
            let bt = if b.ty.is_signed() { Ty::I64 } else { Ty::U64 };
            let b = self.coerce(b, bt);
            let ty = a.ty;
            return ir::Expr { kind: EK::Binary(op, Box::new(a), Box::new(b)), ty, span: sp };
        }
        let arith_want = if op.is_compare() { None } else { want.filter(|t| t.is_int()) };
        let (a, b) = self.operands(cx, l, r, arith_want);
        if a.ty == Ty::Never || b.ty == Ty::Never {
            return bad;
        }
        let (at, bt) = (a.ty, b.ty);
        if at.is_list() || bt.is_list() || at.is_struct() || bt.is_struct() {
            let t = if at.is_list() || at.is_struct() { at } else { bt };
            if !matches!(op, BinOp::Eq | BinOp::Ne) {
                self.err(sp, format!("can't use {} on {}", op.text(), t.name()));
                return bad;
            }
            // an optional and none: holds nothing or not
            if matches!(op, BinOp::Eq | BinOp::Ne) && (is_none(l) || is_none(r)) && (at.is_opt() || bt.is_opt()) {
                let x = if is_none(l) { b } else { a };
                let len = ir::Expr { kind: EK::ListLen(Box::new(x)), ty: Ty::I32, span: sp };
                let zero = ir::Expr { kind: EK::Int(0), ty: Ty::I32, span: sp };
                return ir::Expr { kind: EK::Binary(op, Box::new(len), Box::new(zero)), ty: Ty::Bool, span: sp };
            }
            // an optional and a value: holds that value
            let (a, b, at, bt) = if at.is_opt() && !bt.is_opt() {
                let b = self.coerce(b, at);
                (a, b, at, at)
            } else if bt.is_opt() && !at.is_opt() {
                let a = self.coerce(a, bt);
                (a, b, bt, bt)
            } else {
                (a, b, at, bt)
            };
            if at != bt {
                self.err(sp, format!("can't compare {} with {}", at.name(), bt.name()));
                return bad;
            }
            // same items in the same order / the same fields
            let how = match at {
                Ty::List(i) => Meth::ListEq(i),
                Ty::Struct(id) => Meth::StructEq(id),
                _ => unreachable!(),
            };
            let eq = ir::Expr { kind: EK::Method(how, vec![a, b]), ty: Ty::Bool, span: sp };
            if op == BinOp::Ne {
                return ir::Expr { kind: EK::Unary(UnOp::Not, Box::new(eq)), ty: Ty::Bool, span: sp };
            }
            return eq;
        }
        if at.is_enum() || bt.is_enum() {
            let t = if at.is_enum() { at } else { bt };
            if !matches!(op, BinOp::Eq | BinOp::Ne) {
                self.err(sp, format!("can't use {} on {}", op.text(), t.name()));
                return bad;
            }
            if at != bt {
                self.err(sp, format!("can't compare {} with {}", at.name(), bt.name()));
                return bad;
            }
            return ir::Expr { kind: EK::Binary(op, Box::new(a), Box::new(b)), ty: Ty::Bool, span: sp };
        }
        if at.is_task() || bt.is_task() {
            let t = if at.is_task() { at } else { bt };
            self.diags.push(Diag::new(sp, format!("can't use {} on {}", op.text(), t.name())).note("to get what a task gives back, use await"));
            return bad;
        }
        // strings
        if at == Ty::Str && bt == Ty::Str {
            return match op {
                BinOp::Add => {
                    let mut pieces = vec![];
                    for x in [a, b] {
                        match x.kind {
                            EK::Concat(p) => pieces.extend(p),
                            EK::Str(s) => pieces.push(Piece::Text(s)),
                            _ => pieces.push(Piece::Val(x)),
                        }
                    }
                    ir::Expr { kind: EK::Concat(merge_text(pieces)), ty: Ty::Str, span: sp }
                }
                BinOp::Eq | BinOp::Ne => {
                    // two strings known while compiling (like os == "windows")
                    if let (EK::Str(x), EK::Str(y)) = (&a.kind, &b.kind) {
                        return ir::Expr { kind: EK::Bool((x == y) == (op == BinOp::Eq)), ty: Ty::Bool, span: sp };
                    }
                    let eq = ir::Expr { kind: EK::StrEq(Box::new(a), Box::new(b)), ty: Ty::Bool, span: sp };
                    if op == BinOp::Ne {
                        ir::Expr { kind: EK::Unary(UnOp::Not, Box::new(eq)), ty: Ty::Bool, span: sp }
                    } else {
                        eq
                    }
                }
                BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                    // by bytes, which for UTF-8 is the order of the letters' numbers
                    let c = ir::Expr { kind: EK::Method(Meth::Cmp, vec![a, b]), ty: Ty::I64, span: sp };
                    let zero = ir::Expr { kind: EK::Int(0), ty: Ty::I64, span: sp };
                    ir::Expr { kind: EK::Binary(op, Box::new(c), Box::new(zero)), ty: Ty::Bool, span: sp }
                }
                _ => {
                    self.err(sp, format!("can't use {} on strings (yet)", op.text()));
                    bad
                }
            };
        }
        if at == Ty::Str || bt == Ty::Str {
            let other = if at == Ty::Str { bt } else { at };
            let d = Diag::new(sp, format!("can't use {} on string and {}", op.text(), other.name()));
            let d = if op == BinOp::Add && printable(other) { d.note("put the value inside the string instead: \"score: {x}\"") } else { d };
            self.diags.push(d);
            return bad;
        }
        // chars
        if at == Ty::Char || bt == Ty::Char {
            if op.is_compare() && at == bt {
                return ir::Expr { kind: EK::Binary(op, Box::new(a), Box::new(b)), ty: Ty::Bool, span: sp };
            }
            if at == Ty::Char && bt == Ty::Char && op == BinOp::Sub {
                return ir::Expr { kind: EK::Binary(op, Box::new(a), Box::new(b)), ty: Ty::I32, span: sp };
            }
            if matches!(op, BinOp::Add | BinOp::Sub) && at == Ty::Char && bt.is_int() {
                let t = if bt.is_signed() { Ty::I64 } else { Ty::U64 };
                let b = self.coerce(b, t);
                return ir::Expr { kind: EK::Binary(op, Box::new(a), Box::new(b)), ty: Ty::Char, span: sp };
            }
            if op == BinOp::Add && bt == Ty::Char && at.is_int() {
                let t = if at.is_signed() { Ty::I64 } else { Ty::U64 };
                let a = self.coerce(a, t);
                return ir::Expr { kind: EK::Binary(op, Box::new(b), Box::new(a)), ty: Ty::Char, span: sp };
            }
            self.err(sp, format!("can't use {} on {} and {}", op.text(), at.name(), bt.name()));
            return bad;
        }
        if at == Ty::Bool || bt == Ty::Bool || at == Ty::Addr || bt == Ty::Addr {
            if at == bt && matches!(op, BinOp::Eq | BinOp::Ne) {
                return ir::Expr { kind: EK::Binary(op, Box::new(a), Box::new(b)), ty: Ty::Bool, span: sp };
            }
            self.err(sp, format!("can't use {} on {} and {}", op.text(), at.name(), bt.name()));
            return bad;
        }
        // whole numbers
        let Some(t) = self.unify(at, bt) else {
            let to = if at == Ty::F64 || bt == Ty::F64 {
                "double"
            } else if at.is_signed() {
                at.name()
            } else {
                bt.name()
            };
            self.diags.push(Diag::new(sp, format!("can't mix {} and {}", at.name(), bt.name())).note(format!("convert one side, like: {}(x)", to)));
            return bad;
        };
        if t == Ty::F64 && !op.is_compare() && !matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem) {
            self.err(sp, format!("can't use {} on double", op.text()));
            return bad;
        }
        let a = self.coerce(a, t);
        let b = self.coerce(b, t);
        let ty = if op.is_compare() { Ty::Bool } else { t };
        ir::Expr { kind: EK::Binary(op, Box::new(a), Box::new(b)), ty, span: sp }
    }

    fn cast_target(&self, callee: &ast::Expr) -> Option<Option<Ty>> {
        let syn = match &callee.kind {
            ExprKind::Ident(n) if TYPE_NAMES.contains(&n.as_str()) => ast::TypeSyn { unsigned: false, name: n.clone(), sub: None, lists: 0, optional: false, item_optional: false, thread: false, span: callee.span },
            ExprKind::Field(b, sub, _) => match &b.kind {
                ExprKind::Ident(n) if n == "int" => ast::TypeSyn { unsigned: false, name: n.clone(), sub: Some(sub.clone()), lists: 0, optional: false, item_optional: false, thread: false, span: callee.span },
                _ => return None,
            },
            ExprKind::Type(t) => t.clone(),
            _ => return None,
        };
        Some(self.resolve_type_quiet(&syn))
    }

    fn call(&mut self, cx: &mut Cx, callee: &ast::Expr, args: &[ast::Arg], want: Option<Ty>, sp: Span) -> ir::Expr {
        let bad = ir::Expr { kind: EK::Int(0), ty: Ty::Never, span: sp };
        if let ExprKind::Field(base, m, _) = &callee.kind {
            if let Some(fid) = self.method_of(cx, base, m) {
                return self.method_call(cx, base, fid, args, sp);
            }
        }
        if let Some(target) = self.cast_target(callee) {
            let Some(to) = target else {
                self.err(callee.span, "double and float arrive in phase 2 of Corfli");
                return bad;
            };
            return self.cast(cx, to, args, sp);
        }
        match &callee.kind {
            ExprKind::Ident(n) if self.structs.contains_key(n) => {
                let id = self.structs[n];
                self.struct_new(cx, id, args, sp)
            }
            ExprKind::Ident(n) if n == "print" => {
                self.diags.push(Diag::new(sp, "print doesn't give back a value").note("use it as its own line"));
                bad
            }
            ExprKind::Ident(n) if n == "input" => self.input(cx, args, false, sp),
            ExprKind::Field(b, m, _) if m == "run" && self.term_ns(cx, b) => self.term_run(cx, args, sp, Meth::TermRun),
            ExprKind::Field(b, m, _) if m == "clear" && self.term_ns(cx, b) => {
                self.diags.push(Diag::new(sp, "term.clear() doesn't give back a value").note("use it as its own line"));
                bad
            }
            // for the prelude's term.run (see TERM_PRELUDE in main.rs)
            ExprKind::Ident(n) if n == "__term_capture" => self.term_run(cx, args, sp, Meth::TermCapture),
            ExprKind::Ident(n) if n == "__term_code" => ir::Expr { kind: EK::Method(Meth::TermCode, vec![]), ty: Ty::I32, span: sp },
            ExprKind::Ident(n) if SOFT_BUILTINS.contains(&n.as_str()) && self.user_fn(cx.file, n) => {
                let fid = self.lookup_fn(cx.file, n, callee.span).unwrap();
                self.user_call(cx, fid, args, sp, false)
            }
            ExprKind::Ident(n) if MATH.iter().any(|m| m.0 == n) => self.math(cx, n, args, sp),
            ExprKind::Ident(n) if n == "assert" => {
                self.diags.push(Diag::new(sp, "assert doesn't give back a value").note("use it as its own line"));
                bad
            }
            ExprKind::Ident(n) if n == "wait" => self.wait(cx, args, sp),
            ExprKind::Ident(n) if n == "key" => self.key_call(cx, args, sp),
            ExprKind::Ident(n) if SCREEN.contains(&n.as_str()) => {
                self.diags.push(Diag::new(sp, format!("{}() doesn't give back a value", n)).note("use it as its own line"));
                bad
            }
            ExprKind::Ident(n) if n == "random" || n == "seed" => self.random_call(cx, n, args, sp),
            ExprKind::Ident(n) if matches!(n.as_str(), "read_file" | "write_file" | "append_file" | "file_exists" | "delete_file") => self.file_call(cx, n, args, sp),
            ExprKind::Ident(n) if n == "clock" => {
                if !args.is_empty() {
                    self.err(sp, "clock() takes nothing inside the ( )");
                }
                ir::Expr { kind: EK::Clock, ty: Ty::I64, span: sp }
            }
            ExprKind::Ident(n) if matches!(n.as_str(), "sys" | "win" | "win_function" | "memory") => self.system_call(cx, n, args, sp),
            ExprKind::Ident(n) if n == "cores" => {
                if !args.is_empty() {
                    self.err(sp, "cores() takes nothing inside the ( )");
                }
                ir::Expr { kind: EK::Method(Meth::Cores, vec![]), ty: Ty::I32, span: sp }
            }
            ExprKind::Ident(n) if n == "exit" => {
                if args.len() != 1 || args[0].name.is_some() {
                    self.err(sp, "exit takes one number: exit(0)");
                    return bad;
                }
                let v = self.expr(cx, &args[0].value, Some(Ty::I32));
                if !v.ty.is_int() && v.ty != Ty::Never {
                    self.err(v.span, format!("the exit code has to be a number, not {}", v.ty.name()));
                }
                ir::Expr { kind: EK::Exit(Box::new(v)), ty: Ty::Never, span: sp }
            }
            ExprKind::Field(b, m, _) if m == "secret" && matches!(&b.kind, ExprKind::Ident(n) if n == "input") => self.input(cx, args, true, sp),
            ExprKind::Field(_, m, _) if m == "destroy" => {
                self.err(sp, "destroy() is its own line, not part of an expression");
                bad
            }
            ExprKind::Field(base, m, _) if m == "pop" => {
                if !args.is_empty() {
                    self.err(sp, ".pop() takes nothing inside the ( )");
                }
                let Some((place, ty, _)) = self.list_place(cx, base, "pop") else { return bad };
                ir::Expr { kind: EK::ListPop(place), ty: ty.elem(), span: sp }
            }
            ExprKind::Field(base, m, _) if m == "remove" => {
                if args.len() != 1 || args[0].name.is_some() {
                    self.diags.push(Diag::new(sp, ".remove() takes the index of the item").note("like: names.remove(0)"));
                    return bad;
                }
                let Some((place, ty, _)) = self.list_place(cx, base, "remove") else { return bad };
                let Some(i) = self.index_value(cx, &args[0].value) else { return bad };
                ir::Expr { kind: EK::ListRemove(place, Box::new(i)), ty: ty.elem(), span: sp }
            }
            ExprKind::Field(_, m, _) if m == "add" || m == "clear" || m == "insert" || m == "sort" || m == "sort_by" || m == "reverse" || m == "shuffle" => {
                self.diags.push(Diag::new(sp, format!(".{}() doesn't give back a value", m)).note("use it as its own line"));
                bad
            }
            ExprKind::Field(base, m, msp) => self.method(cx, base, m, *msp, args, want, sp),
            ExprKind::Ident(name) => {
                let Some(fid) = self.lookup_fn(cx.file, name, callee.span) else {
                    for a in args {
                        let _ = self.expr(cx, &a.value, None);
                    }
                    return bad;
                };
                self.user_call(cx, fid, args, sp, false)
            }
            _ => {
                self.err(callee.span, "this can't be called");
                bad
            }
        }
    }

    /// sqrt, abs, floor, ceil, round, min, max.
    fn math(&mut self, cx: &mut Cx, name: &str, args: &[ast::Arg], sp: Span) -> ir::Expr {
        let bad = ir::Expr { kind: EK::Int(0), ty: Ty::Never, span: sp };
        let two = MATH.iter().any(|m| m.0 == name && m.1 == 2);
        if args.len() != if two { 2 } else { 1 } || args.iter().any(|a| a.name.is_some()) {
            let like = match name {
                "pow" => "pow(x, y)".to_string(),
                "atan2" => "atan2(y, x)".to_string(),
                _ if two => format!("{}(a, b)", name),
                _ => format!("{}(x)", name),
            };
            self.diags.push(Diag::new(sp, format!("{} takes {}", name, if two { "two values" } else { "one value" })).note(format!("like: {}", like)));
            return bad;
        }
        let call = |m: Meth, args: Vec<ir::Expr>, ty: Ty| ir::Expr { kind: EK::Method(m, args), ty, span: sp };
        if name == "pow" || name == "atan2" {
            let mut vals = vec![];
            for a in args {
                let v = self.expr(cx, &a.value, Some(Ty::F64));
                if v.ty == Ty::Never {
                    return bad;
                }
                if v.ty != Ty::F64 && !fits_double(v.ty) {
                    self.err(a.value.span, format!("{} works on doubles, not {}", name, v.ty.name()));
                    return bad;
                }
                vals.push(self.coerce(v, Ty::F64));
            }
            return call(if name == "pow" { Meth::Pow } else { Meth::Atan2 }, vals, Ty::F64);
        }
        if two {
            let (a, b) = self.operands(cx, &args[0].value, &args[1].value, None);
            if a.ty == Ty::Never || b.ty == Ty::Never {
                return bad;
            }
            let Some(t) = self.unify(a.ty, b.ty).filter(|t| t.is_int() || *t == Ty::F64 || *t == Ty::Char) else {
                self.err(sp, format!("{} works on two numbers, not {} and {}", name, a.ty.name(), b.ty.name()));
                return bad;
            };
            let a = self.coerce(a, t);
            let b = self.coerce(b, t);
            let m = match (name, t) {
                ("min", Ty::F64) => Meth::MinF,
                ("max", Ty::F64) => Meth::MaxF,
                ("min", t) if t.is_signed() => Meth::MinI,
                ("max", t) if t.is_signed() => Meth::MaxI,
                ("min", _) => Meth::MinU,
                _ => Meth::MaxU,
            };
            return call(m, vec![a, b], t);
        }
        let v = self.expr(cx, &args[0].value, Some(Ty::F64));
        if v.ty == Ty::Never {
            return bad;
        }
        if name == "abs" && v.ty.is_int() {
            if !v.ty.is_signed() {
                return v;
            }
            // int.long's lowest has no positive twin: the conversion back stops on it
            let t = v.ty;
            let wide = self.coerce(v, Ty::I64);
            let a = call(Meth::AbsI, vec![wide], Ty::I64);
            return if t == Ty::I64 { a } else { ir::Expr { kind: EK::Cast(Box::new(a)), ty: t, span: sp } };
        }
        if v.ty != Ty::F64 && !fits_double(v.ty) {
            let d = Diag::new(args[0].value.span, format!("{} works on doubles, not {}", name, v.ty.name()));
            let d = if v.ty.is_int() { d.note("convert it first: double(x)") } else { d };
            self.diags.push(d);
            return bad;
        }
        let v = self.coerce(v, Ty::F64);
        let m = match name {
            "sqrt" => Meth::Sqrt,
            "floor" => Meth::Floor,
            "ceil" => Meth::Ceil,
            "round" => Meth::Round,
            "sin" => Meth::Sin,
            "cos" => Meth::Cos,
            "tan" => Meth::Tan,
            "atan" => Meth::Atan,
            "exp" => Meth::Exp,
            "log" => Meth::Log,
            "log2" => Meth::Log2,
            "log10" => Meth::Log10,
            _ => Meth::AbsF,
        };
        call(m, vec![v], Ty::F64)
    }

    /// An index: any whole number, as an int.long.
    fn index_value(&mut self, cx: &mut Cx, idx: &ast::Expr) -> Option<ir::Expr> {
        let i = self.expr(cx, idx, Some(Ty::I64));
        if i.ty == Ty::Never {
            return None;
        }
        if !i.ty.is_int() {
            self.err(idx.span, format!("an index has to be a whole number, not {}", i.ty.name()));
            return None;
        }
        Some(if i.ty == Ty::U64 {
            let span = i.span;
            ir::Expr { kind: EK::Cast(Box::new(i)), ty: Ty::I64, span }
        } else {
            self.coerce(i, Ty::I64)
        })
    }

    fn list_lit(&mut self, cx: &mut Cx, items: &[ast::Expr], want: Option<Ty>, sp: Span) -> ir::Expr {
        let bad = ir::Expr { kind: EK::Int(0), ty: Ty::Never, span: sp };
        let want_item = want.filter(|t| t.is_list()).map(|t| t.elem());
        let mut vals = vec![];
        let mut ty: Option<Ty> = want_item;
        for it in items {
            let w = match (want_item, ty) {
                (None, Some(t)) => Some(self.room_for(cx, it, t)),
                (w, t) => t.or(w),
            };
            let v = self.expr(cx, it, w);
            if v.ty == Ty::Void {
                self.err(v.span, "this gives back nothing to put in a list");
                return bad;
            }
            if v.ty != Ty::Never && want_item.is_none() {
                ty = Some(match ty {
                    None => v.ty,
                    Some(t) => self.unify(t, v.ty).unwrap_or(t),
                });
            }
            vals.push(v);
        }
        if let Some(t) = want.filter(|t| t.is_threads()) {
            if vals.is_empty() {
                return ir::Expr { kind: EK::ListLit(vec![]), ty: t, span: sp };
            }
        }
        let Some(item) = ty else {
            self.diags.push(
                Diag::new(sp, "can't tell what this empty list holds").note("write its type where it's made, like: int[] scores := []"),
            );
            return bad;
        };
        if item.is_thread() {
            // [thread f(1), thread f(2)]
            if let Some(v) = vals.iter().find(|v| v.ty != item) {
                self.err(v.span, format!("expected {}, got {}", item.name(), v.ty.name()));
                return bad;
            }
            let res = item.task_result();
            if res != Ty::Void && !threads_result(res) {
                self.diags.push(Diag::new(sp, format!("a list of threads can't give back {} (there are no lists of lists)", res.name())).note("keep each thread in a variable of its own"));
                return bad;
            }
            return ir::Expr { kind: EK::ListLit(vals), ty: Ty::threads_of(item.task_result()), span: sp };
        }
        let Some(lty) = Ty::list_of(item) else {
            if item != Ty::Never {
                self.err(sp, format!("a list can't hold {}", item.name()));
            }
            return bad;
        };
        let vals = vals.into_iter().map(|v| self.coerce(v, item)).collect();
        ir::Expr { kind: EK::ListLit(vals), ty: lty, span: sp }
    }

    /// The list a method changes: a variable, or one in a struct field.
    fn list_place(&mut self, cx: &mut Cx, base: &ast::Expr, what: &str) -> Option<(ir::Slot, Ty, ir::Expr)> {
        if !matches!(base.kind, ExprKind::Ident(_) | ExprKind::Field(..) | ExprKind::Index(..)) {
            let v = self.expr(cx, base, None);
            if v.ty != Ty::Never {
                self.err(base.span, format!(".{}() changes a list, so it needs a list variable", what));
            }
            return None;
        }
        let (slot, ty, cur) = self.slot_of(cx, base)?;
        if ty == Ty::Never {
            return None;
        }
        if ty.is_opt() {
            self.opt_misuse(ty, base.span);
            return None;
        }
        if ty.is_threads() && what == "add" && slot.path.is_empty() {
            return Some((slot, ty, cur));
        }
        if ty.is_threads() {
            self.diags.push(Diag::new(base.span, format!(".{}() doesn't work on a list of threads", what)).note("it can .add(thread ...), .len and be awaited"));
            return None;
        }
        if !ty.is_list() {
            let d = Diag::new(base.span, format!(".{}() works on lists, not {}", what, ty.name()));
            self.diags.push(d);
            return None;
        }
        if what != "sort" && slot.path.is_empty() && cx.walking.contains(&slot.root.var().key) {
            self.diags.push(
                Diag::new(base.span, format!("can't .{}() while a for loop goes through this list", what))
                    .note("the loop would miss items or run past the end; collect the changes in another list"),
            );
            return None;
        }
        Some((slot, ty, cur))
    }

        fn list_stmt(&mut self, cx: &mut Cx, base: &ast::Expr, m: &str, args: &[ast::Arg], sp: Span, out: &mut Vec<ir::Stmt>) {
        let Some((place, ty, cur)) = self.list_place(cx, base, m) else {
            for a in args {
                let _ = self.expr(cx, &a.value, None);
            }
            return;
        };
        if m == "clear" {
            if !args.is_empty() {
                self.err(sp, ".clear() takes nothing inside the ( )");
            }
            out.push(ir::Stmt::ListClear(place));
            return;
        }
        if m == "sort_by" {
            let Ty::Struct(id) = ty.elem() else {
                let d = Diag::new(sp, format!(".sort_by() sorts lists of structs, not {}", ty.name()));
                self.diags.push(if ty.is_list() { d.note("for this list, use .sort()") } else { d });
                return;
            };
            let def = ir::struct_def(id);
            let field = match args {
                [a] if a.name.is_none() => match &a.value.kind {
                    ExprKind::Ident(n) => Some((n.clone(), a.value.span)),
                    _ => None,
                },
                _ => None,
            };
            let Some((name, fsp)) = field else {
                self.diags.push(Diag::new(sp, ".sort_by() takes the name of a field").note(format!("like: .sort_by({})", def.fields.first().map(|f| f.name.as_str()).unwrap_or("x"))));
                return;
            };
            let probe = ir::Expr { kind: EK::Int(0), ty: Ty::Struct(id), span: fsp };
            let f = self.field_of(probe, id, &name, fsp, fsp);
            let EK::Field(_, fi) = f.kind else { return };
            if f.ty.is_struct() || f.ty.is_list() {
                self.err(fsp, format!("can't sort by `{}`: it's {}", name, f.ty.name()));
                return;
            }
            out.push(ir::Stmt::Expr(ir::Expr { kind: EK::Method(Meth::SortBy(id, fi), vec![cur]), ty: Ty::Void, span: sp }));
            return;
        }
        if m == "reverse" || m == "shuffle" {
            if !args.is_empty() {
                self.err(sp, format!(".{}() takes nothing inside the ( )", m));
            }
            let size = ty.elem_size() as u8;
            let how = if m == "reverse" { Meth::Reverse(size) } else { Meth::Shuffle(size) };
            out.push(ir::Stmt::Expr(ir::Expr { kind: EK::Method(how, vec![cur]), ty: Ty::Void, span: sp }));
            return;
        }
        if m == "sort" {
            if !args.is_empty() {
                self.err(sp, ".sort() takes nothing inside the ( )");
            }
            // sorts the list's block where it is
            let item = ty.elem();
            if let Ty::Struct(id) = item {
                let def = ir::struct_def(id);
                let f = def.fields.first().map(|f| f.name.clone()).unwrap_or_else(|| "x".into());
                self.diags.push(Diag::new(sp, format!("{} sorts by one of its fields", ty.name())).note(format!("like: .sort_by({})", f)));
                return;
            }
            if item.is_list() {
                self.diags.push(
                    Diag::new(sp, format!("{} can't be sorted: which list comes first isn't clear", ty.name()))
                        .note("sort the lists in it, or keep structs in it and sort_by a field"),
                );
                return;
            }
            let how = match item {
                Ty::Str => Meth::SortS,
                Ty::F64 => Meth::SortF,
                _ => Meth::Sort(ty.elem_size() as u8, item.is_signed()),
            };
            out.push(ir::Stmt::Expr(ir::Expr { kind: EK::Method(how, vec![cur]), ty: Ty::Void, span: sp }));
            return;
        }
        if m == "insert" {
            if args.len() != 2 || args.iter().any(|a| a.name.is_some()) {
                self.diags.push(Diag::new(sp, ".insert() takes where and what").note("like: names.insert(0, \"first\")"));
                return;
            }
            let Some(i) = self.index_value(cx, &args[0].value) else { return };
            let v = self.expr(cx, &args[1].value, Some(ty.elem()));
            let v = self.coerce(v, ty.elem());
            out.push(ir::Stmt::ListInsert { list: place, index: i, value: v, span: sp });
            return;
        }
        if args.len() != 1 || args[0].name.is_some() {
            self.diags.push(Diag::new(sp, ".add() takes one value").note("like: scores.add(10)"));
            return;
        }
        let v = self.expr(cx, &args[0].value, Some(ty.elem()));
        let v = self.coerce(v, ty.elem());
        out.push(ir::Stmt::ListAdd(place, v));
    }

    /// `for x in list { body }` becomes a counting loop over the list's
    /// items, with `x` made fresh each round.
    #[allow(clippy::too_many_arguments)]
    fn for_each(&mut self, cx: &mut Cx, index: Option<&(String, Span)>, var: &str, var_span: Span, list: &ast::Expr, body: &ast::Block, out: &mut Vec<ir::Stmt>) {
        let lv = self.expr(cx, list, None);
        if lv.ty == Ty::Never {
            return;
        }
        if lv.ty == Ty::Str {
            self.for_letters(cx, index, var, var_span, lv, body, out);
            return;
        }
        if lv.ty.is_opt() {
            self.opt_misuse(lv.ty, list.span);
            return;
        }
        if !lv.ty.is_list() {
            let d = Diag::new(list.span, format!("a for loop goes through a list, a string's letters or numbers, not {}", lv.ty.name()));
            let d = if lv.ty.is_int() { d.note(format!("to count up to it: for {} in 0..{}", var, "n")) } else { d };
            self.diags.push(d);
            return;
        }
        if !self.check_name(var, var_span) {
            return;
        }
        if let Some((n, sp)) = index {
            if !self.check_name(n, *sp) {
                return;
            }
            if n == var {
                self.err(*sp, "the index and the item need different names");
                return;
            }
        }
        let lty = lv.ty;
        let span = lv.span;
        let blk = cx.cur_block();
        // a list variable is read in place; anything else is kept first
        // a list that's another variable's field (p.kids) gets a hidden
        // variable: a copy, or after the body, if nothing changes p, a borrow
        let mut hidden = None;
        let (src, walked) = match lv.kind {
            EK::Load(p) => (ir::Expr { kind: EK::Load(p), ty: lty, span }, Some(p.var().key)),
            _ => {
                let lid = cx.locals.len() as u32;
                hidden = Some((lid, borrow_root(&lv)));
                cx.locals.push(Var { name: "#list".into(), decl_block: blk, vers: vec![lty], dynamic: false, kind: LocalKind::Normal, span });
                let r = VarRef { key: VarKey::Local(lid), ver: 0 };
                cx.cur_ver.insert(r.key, 0);
                out.push(ir::Stmt::Decl(r, lv));
                (ir::Expr { kind: EK::Load(Place::Var(r)), ty: lty, span }, None)
            }
        };
        cx.loop_depth += 1;
        let inner = self.push_scope(cx);
        // the counter is the index, named if the loop names it
        let cid = cx.locals.len() as u32;
        let (cname, csp) = match index {
            Some((n, sp)) => (n.clone(), *sp),
            None => ("#i".to_string(), var_span),
        };
        cx.locals.push(Var { name: cname.clone(), decl_block: inner, vers: vec![Ty::I32], dynamic: false, kind: LocalKind::LoopVar, span: csp });
        let counter = VarRef { key: VarKey::Local(cid), ver: 0 };
        cx.cur_ver.insert(counter.key, 0);
        if index.is_some() {
            cx.scopes.last_mut().unwrap().1.insert(cname, counter.key);
        }
        let xid = cx.locals.len() as u32;
        cx.locals.push(Var { name: var.to_string(), decl_block: inner, vers: vec![lty.elem()], dynamic: false, kind: LocalKind::Normal, span: var_span });
        let x = VarRef { key: VarKey::Local(xid), ver: 0 };
        cx.scopes.last_mut().unwrap().1.insert(var.to_string(), x.key);
        cx.cur_ver.insert(x.key, 0);
        let at = ir::Expr { kind: EK::Load(Place::Var(counter)), ty: Ty::I32, span };
        let item = ir::Expr { kind: EK::Index(Box::new(src.clone()), Box::new(at)), ty: lty.elem(), span };
        let mut stmts = vec![ir::Stmt::Decl(x, item)];
        if let Some(k) = walked {
            cx.walking.push(k);
        }
        let outer_written = std::mem::take(&mut cx.written);
        let outer_calls = std::mem::replace(&mut cx.calls, false);
        for st in &body.stmts {
            self.stmt(cx, st, &mut stmts);
        }
        if walked.is_some() {
            cx.walking.pop();
        }
        // the item can borrow the list's string or struct instead of a copy
        // if nothing in the loop could change the item or the list: not
        // directly, and for a list others can reach (a global, a mut
        // parameter) not through a call or a wait either
        let written = std::mem::replace(&mut cx.written, outer_written);
        let calls = cx.calls;
        cx.calls |= outer_calls;
        cx.written.extend(written.iter().copied());
        let shared = walked.is_some_and(|k| matches!(k, VarKey::Global(_)) || matches!(self.var(cx, k).kind, LocalKind::MutParam(_)));
        let heap_item = matches!(lty.elem(), Ty::Str | Ty::Struct(_) | Ty::List(_));
        if heap_item && !written.contains(&x.key) && walked.is_none_or(|k| !written.contains(&k)) && !(shared && calls) {
            cx.locals[xid as usize].kind = LocalKind::Borrowed;
        }
        if let Some((lid, Some(root))) = hidden {
            let shared_root = matches!(root, VarKey::Global(_)) || matches!(self.var(cx, root).kind, LocalKind::MutParam(_));
            if !written.contains(&root) && !(shared_root && calls) {
                cx.locals[lid as usize].kind = LocalKind::Borrowed;
            }
        }
        cx.scopes.pop();
        cx.loop_depth -= 1;
        let zero = ir::Expr { kind: EK::Int(0), ty: Ty::I32, span };
        let end = ir::Expr { kind: EK::ListLen(Box::new(src)), ty: Ty::I32, span };
        let fits = self.fits_lists(cx, &zero, &end, false, &stmts);
        out.push(ir::Stmt::For { var: counter, ty: Ty::I32, start: zero, end, inclusive: false, body: stmts, fits });
    }

    /// `for c in s`: the string's letters, read where they are (a byte
    /// offset steps through it, no list of letters is made). The string is
    /// kept in a hidden variable: a borrow of s if nothing in the loop could
    /// change s, else a copy, so changing s inside the loop is fine.
    #[allow(clippy::too_many_arguments)]
    fn for_letters(&mut self, cx: &mut Cx, index: Option<&(String, Span)>, var: &str, var_span: Span, s: ir::Expr, body: &ast::Block, out: &mut Vec<ir::Stmt>) {
        if !self.check_name(var, var_span) {
            return;
        }
        if let Some((n, sp)) = index {
            if !self.check_name(n, *sp) {
                return;
            }
            if n == var {
                self.err(*sp, "the index and the item need different names");
                return;
            }
        }
        let span = s.span;
        let blk = cx.cur_block();
        let root = borrow_root(&s);
        let hidden = |cx: &mut Cx, name: &str, ty: Ty, value: ir::Expr, out: &mut Vec<ir::Stmt>| {
            let id = cx.locals.len() as u32;
            cx.locals.push(Var { name: name.into(), decl_block: blk, vers: vec![ty], dynamic: false, kind: LocalKind::Normal, span });
            let r = VarRef { key: VarKey::Local(id), ver: 0 };
            cx.cur_ver.insert(r.key, 0);
            out.push(ir::Stmt::Decl(r, value));
            (id, r)
        };
        let (sid, sr) = hidden(cx, "#str", Ty::Str, s, out);
        let src = ir::Expr { kind: EK::Load(Place::Var(sr)), ty: Ty::Str, span };
        let start = ir::Expr { kind: EK::Int(-1), ty: Ty::I64, span };
        let first = ir::Expr { kind: EK::StrNext(Box::new(src.clone()), Box::new(start)), ty: Ty::I64, span };
        let (_, at) = hidden(cx, "#at", Ty::I64, first, out);
        let at_now = ir::Expr { kind: EK::Load(Place::Var(at)), ty: Ty::I64, span };
        cx.loop_depth += 1;
        let inner = self.push_scope(cx);
        // the counter is the letter's index, named if the loop names it
        let cid = cx.locals.len() as u32;
        let (cname, csp) = match index {
            Some((n, sp)) => (n.clone(), *sp),
            None => ("#i".to_string(), var_span),
        };
        cx.locals.push(Var { name: cname.clone(), decl_block: inner, vers: vec![Ty::I32], dynamic: false, kind: LocalKind::LoopVar, span: csp });
        let counter = VarRef { key: VarKey::Local(cid), ver: 0 };
        cx.cur_ver.insert(counter.key, 0);
        if index.is_some() {
            cx.scopes.last_mut().unwrap().1.insert(cname, counter.key);
        }
        let xid = cx.locals.len() as u32;
        cx.locals.push(Var { name: var.to_string(), decl_block: inner, vers: vec![Ty::Char], dynamic: false, kind: LocalKind::Normal, span: var_span });
        let x = VarRef { key: VarKey::Local(xid), ver: 0 };
        cx.scopes.last_mut().unwrap().1.insert(var.to_string(), x.key);
        cx.cur_ver.insert(x.key, 0);
        // the letter, then the offset moved past it (first, so `continue`
        // can't skip it)
        let letter = ir::Expr { kind: EK::StrDecode(Box::new(src.clone()), Box::new(at_now.clone())), ty: Ty::Char, span };
        let next = ir::Expr { kind: EK::StrNext(Box::new(src.clone()), Box::new(at_now)), ty: Ty::I64, span };
        let mut stmts = vec![ir::Stmt::Decl(x, letter), ir::Stmt::Assign(Place::Var(at), next, span)];
        let outer_written = std::mem::take(&mut cx.written);
        let outer_calls = std::mem::replace(&mut cx.calls, false);
        for st in &body.stmts {
            self.stmt(cx, st, &mut stmts);
        }
        let written = std::mem::replace(&mut cx.written, outer_written);
        let calls = cx.calls;
        cx.calls |= outer_calls;
        cx.written.extend(written.iter().copied());
        if let Some(root) = root {
            let shared = matches!(root, VarKey::Global(_)) || matches!(self.var(cx, root).kind, LocalKind::MutParam(_));
            if !written.contains(&root) && !(shared && calls) {
                cx.locals[sid as usize].kind = LocalKind::Borrowed;
            }
        }
        cx.scopes.pop();
        cx.loop_depth -= 1;
        let zero = ir::Expr { kind: EK::Int(0), ty: Ty::I32, span };
        let end = ir::Expr { kind: EK::StrLen(Box::new(src)), ty: Ty::I32, span };
        out.push(ir::Stmt::For { var: counter, ty: Ty::I32, start: zero, end, inclusive: false, body: stmts, fits: vec![] });
    }

    /// `for i in 0..xs.len` whose body can't change how long xs is: xs[i]
    /// is always inside the list, so the optimizer leaves out that check.
    fn fits_lists(&self, cx: &Cx, start: &ir::Expr, end: &ir::Expr, inclusive: bool, body: &[ir::Stmt]) -> Vec<VarKey> {
        let from_zero_up = |e: &ir::Expr| match &e.kind {
            EK::Int(v) => *v >= 0,
            EK::Cast(x) => matches!(x.kind, EK::Int(v) if v >= 0),
            _ => false,
        };
        if inclusive || !from_zero_up(start) {
            return vec![];
        }
        let end = match &end.kind {
            EK::Cast(x) => x,
            _ => end,
        };
        let EK::ListLen(l) = &end.kind else { return vec![] };
        let EK::Load(p) = &l.kind else { return vec![] };
        let key = p.var().key;
        let shared = matches!(key, VarKey::Global(_)) || matches!(p, Place::Deref(_)) || matches!(self.var(cx, key).kind, LocalKind::MutParam(_));
        if crate::effects::resizes(body, key, shared) {
            return vec![];
        }
        vec![key]
    }

    /// join, contains, find, slice and repeat (the methods that only read
    /// the list).
    fn list_method(&mut self, cx: &mut Cx, recv: ir::Expr, name: &str, nsp: Span, args: &[ast::Arg], sp: Span) -> ir::Expr {
        let bad = ir::Expr { kind: EK::Int(0), ty: Ty::Never, span: sp };
        let item = recv.ty.elem();
        match name {
            "join" | "contains" | "find" | "slice" | "repeat" => {}
            _ => {
                let d = if Meth::ALL.iter().any(|m| m.1 == name) {
                    Diag::new(nsp, format!(".{}() works on strings, not {}", name, recv.ty.name()))
                } else {
                    Diag::new(sp, format!(".{}() changes the list, so it's its own line", name)).note(format!("like: xs.{}(...)", name))
                };
                self.diags.push(d);
                return bad;
            }
        }
        if name == "slice" {
            if args.len() != 2 || args.iter().any(|a| a.name.is_some()) {
                self.diags.push(Diag::new(sp, ".slice() takes where to start and where to stop").note("like: xs.slice(1, 3)"));
                return bad;
            }
            let Some(from) = self.index_value(cx, &args[0].value) else { return bad };
            let Some(to) = self.index_value(cx, &args[1].value) else { return bad };
            let Ty::List(li) = recv.ty else { unreachable!() };
            let ty = recv.ty;
            return ir::Expr { kind: EK::Method(Meth::ListSlice(li), vec![recv, from, to]), ty, span: sp };
        }
        if name == "repeat" {
            if args.len() != 1 || args[0].name.is_some() {
                self.diags.push(Diag::new(sp, ".repeat() takes how many times").note("like: [0].repeat(100)"));
                return bad;
            }
            let n = self.expr(cx, &args[0].value, Some(Ty::I64));
            if !n.ty.is_int() {
                if n.ty != Ty::Never {
                    self.err(n.span, format!(".repeat() takes a whole number, not {}", n.ty.name()));
                }
                return bad;
            }
            let n = ir::Expr { kind: EK::Cast(Box::new(n.clone())), ty: Ty::I64, span: n.span };
            let Ty::List(li) = recv.ty else { unreachable!() };
            let ty = recv.ty;
            return ir::Expr { kind: EK::Method(Meth::ListRepeat(li), vec![recv, n]), ty, span: sp };
        }
        if args.len() != 1 || args[0].name.is_some() {
            let example = if name == "join" { "words.join(\" \")" } else { "scores.contains(100)" };
            self.diags.push(Diag::new(sp, format!(".{}() takes one value", name)).note(format!("like: {}", example)));
            return bad;
        }
        if name == "join" {
            if item != Ty::Str {
                let note = if item.is_list() { "join each list in it first, like: rows[0].join(\" \")" } else { "put the numbers in strings first: \"{x}\"" };
                self.diags.push(Diag::new(nsp, format!(".join() works on string[], not {}", recv.ty.name())).note(note));
                return bad;
            }
            let sep = self.expr(cx, &args[0].value, Some(Ty::Str));
            let sep = self.coerce(sep, Ty::Str);
            return ir::Expr { kind: EK::Method(Meth::Join, vec![recv, sep]), ty: Ty::Str, span: sp };
        }
        // .find(x): where x first is, or -1; .contains(x): it's there
        let v = self.expr(cx, &args[0].value, Some(item));
        let v = self.coerce(v, item);
        let found = if let Ty::Struct(id) = item {
            ir::Expr { kind: EK::Method(Meth::FindStruct(id), vec![recv, v]), ty: Ty::I32, span: sp }
        } else if item == Ty::Str {
            ir::Expr { kind: EK::Method(Meth::FindStr, vec![recv, v]), ty: Ty::I32, span: sp }
        } else if let (true, Ty::List(li)) = (item.is_list(), recv.ty) {
            ir::Expr { kind: EK::Method(Meth::FindNested(li), vec![recv, v]), ty: Ty::I32, span: sp }
        } else {
            let size = ir::Expr { kind: EK::Int(ir::item_size(item) as i128), ty: Ty::I64, span: sp };
            ir::Expr { kind: EK::Method(Meth::FindInt, vec![recv, v, size]), ty: Ty::I32, span: sp }
        };
        if name == "find" {
            return found;
        }
        let zero = ir::Expr { kind: EK::Int(0), ty: Ty::I32, span: sp };
        ir::Expr { kind: EK::Binary(BinOp::Ge, Box::new(found), Box::new(zero)), ty: Ty::Bool, span: sp }
    }

    /// An optional (`int?`) used like a list, or with a field it hasn't.
    fn opt_misuse(&mut self, t: Ty, sp: Span) {
        self.diags.push(
            Diag::new(sp, format!("this is {}: maybe a value, maybe none", t.name()))
                .note("use .value (the value; it stops the program if there's none), .or(another) or compare it with none"),
        );
    }

    /// `value.name(args)`: string methods, and the list methods that only read.
    fn method(&mut self, cx: &mut Cx, base: &ast::Expr, name: &str, nsp: Span, args: &[ast::Arg], want: Option<Ty>, sp: Span) -> ir::Expr {
        let bad = ir::Expr { kind: EK::Int(0), ty: Ty::Never, span: sp };
        if name == "or" {
            // `age.or(0)`: the value, or this when it's none
            let recv = self.expr(cx, base, None);
            if recv.ty == Ty::Never {
                return bad;
            }
            if !recv.ty.is_opt() {
                self.diags.push(Diag::new(nsp, format!(".or() is for optional values (like int?), not {}", recv.ty.name())));
                return bad;
            }
            let item = recv.ty.elem();
            if args.len() != 1 || args[0].name.is_some() {
                self.diags.push(Diag::new(sp, ".or() takes the value to use when there's none").note("like: age.or(0)"));
                return bad;
            }
            let d = self.expr(cx, &args[0].value, Some(item));
            let d = self.coerce(d, item);
            return ir::Expr { kind: EK::OptOr(Box::new(recv), Box::new(d)), ty: item, span: sp };
        }
        let names: Vec<&str> = Meth::ALL.iter().map(|m| m.1).collect();
        if !names.contains(&name) && !LIST_METHODS.contains(&name) {
            // what it's called on decides what to suggest
            let ty = self.peek_ty(cx, base);
            let mut d = Diag::new(nsp, format!("there's no method `.{}()`", name));
            let (own, known): (Vec<&str>, String) = match ty {
                Some(Ty::Struct(id)) => {
                    let def = ir::struct_def(id);
                    d = Diag::new(nsp, format!("{} has no method `.{}()`", def.name, name));
                    let mut own: Vec<&str> = self.methods.keys().filter(|k| k.0 == id).map(|k| k.1.as_str()).collect();
                    own.sort_unstable();
                    let known = if own.is_empty() {
                        format!("{} has no methods; `fn {}.{}(self)` would make one", def.name, def.name, name)
                    } else if own.len() <= 12 {
                        format!("{} has: {}", def.name, own.join(", "))
                    } else {
                        format!("{} has {} methods, made with `fn {}.name(...)`", def.name, own.len(), def.name)
                    };
                    (own, known)
                }
                Some(t) if t == Ty::Str => (names.clone(), format!("strings have: {}", names.join(", "))),
                Some(t) if t.is_list() => (LIST_METHODS.to_vec(), format!("lists have: {}", LIST_METHODS.join(", "))),
                _ => (names.iter().chain(LIST_METHODS).copied().collect(), format!("strings have: {}; lists have: {}", names.join(", "), LIST_METHODS.join(", "))),
            };
            match own.iter().map(|n| (edit_distance(n, name), *n)).min() {
                Some((dist, n)) if dist <= 2 => d = d.note(format!("did you mean `.{}()`?", n)),
                _ => d = d.note(known),
            }
            self.diags.push(d);
            return bad;
        }
        // `byte[] xs := [0].repeat(n)`: the list's type reaches the literal
        let recv_want = match (&base.kind, want) {
            (ExprKind::List(_), Some(t)) if t.is_list() && matches!(name, "repeat" | "slice") => Some(t),
            _ => None,
        };
        let recv = self.expr(cx, base, recv_want);
        if recv.ty == Ty::Never {
            return bad;
        }
        if recv.ty.is_opt() {
            self.opt_misuse(recv.ty, nsp);
            return bad;
        }
        if recv.ty.is_list() {
            return self.list_method(cx, recv, name, nsp, args, sp);
        }
        let Some(&(m, _, params, ret)) = Meth::ALL.iter().find(|m| m.1 == name) else {
            self.err(nsp, format!(".{}() works on lists, not {}", name, recv.ty.name()));
            return bad;
        };
        if recv.ty != Ty::Str {
            self.err(nsp, format!(".{}() works on strings, not {}", name, recv.ty.name()));
            return bad;
        }
        if args.len() != params.len() || args.iter().any(|a| a.name.is_some()) {
            let example = match m {
                Meth::Replace => "s.replace(\"old\", \"new\")",
                Meth::Repeat => "s.repeat(3)",
                Meth::Contains => "s.contains(\"x\")",
                Meth::StartsWith => "s.starts_with(\"x\")",
                Meth::EndsWith => "s.ends_with(\"x\")",
                Meth::Find => "s.find(\"x\")",
                Meth::Slice => "s.slice(0, 3)",
                _ => "",
            };
            let what = match params.len() {
                0 => "nothing inside the ( )".to_string(),
                1 => "one value".to_string(),
                n => format!("{} values", n),
            };
            let d = Diag::new(sp, format!(".{}() takes {}", name, what));
            let d = if example.is_empty() { d } else { d.note(format!("like: {}", example)) };
            self.diags.push(d);
            return bad;
        }
        let mut out = vec![recv];
        for (a, &p) in args.iter().zip(params) {
            let v = self.expr(cx, &a.value, Some(p));
            let v = if v.ty == Ty::U64 && p == Ty::I64 {
                let span = v.span;
                ir::Expr { kind: EK::Cast(Box::new(v)), ty: Ty::I64, span }
            } else {
                self.coerce(v, p)
            };
            out.push(v);
        }
        ir::Expr { kind: EK::Method(m, out), ty: ret, span: sp }
    }

    fn cast(&mut self, cx: &mut Cx, to: Ty, args: &[ast::Arg], sp: Span) -> ir::Expr {
        let bad = ir::Expr { kind: EK::Int(0), ty: Ty::Never, span: sp };
        if args.len() != 1 || args[0].name.is_some() {
            self.err(sp, format!("{}(...) takes one value", to.name()));
            return bad;
        }
        let v = self.expr(cx, &args[0].value, Some(to));
        let from = v.ty;
        if from == Ty::Never {
            return bad;
        }
        if from == to {
            return v;
        }
        if from == Ty::Str && (to.is_int() || to == Ty::F64) {
            return ir::Expr { kind: EK::Parse(Box::new(v)), ty: to, span: sp };
        }
        let ok = match to {
            t if t.is_int() => from.is_int() || from == Ty::Char || from == Ty::Bool || from == Ty::F64 || from.is_enum(),
            Ty::F64 => from.is_int(),
            Ty::Char => from.is_int(),
            Ty::Str => printable(from),
            _ => false,
        };
        if !ok {
            let d = Diag::new(sp, format!("can't turn {} into {}", from.name(), to.name()));
            self.diags.push(d);
            return bad;
        }
        if to == Ty::Str {
            return ir::Expr { kind: EK::Concat(vec![Piece::Val(v)]), ty: Ty::Str, span: sp };
        }
        ir::Expr { kind: EK::Cast(Box::new(v)), ty: to, span: sp }
    }

    fn input(&mut self, cx: &mut Cx, args: &[ast::Arg], secret: bool, sp: Span) -> ir::Expr {
        let bad = ir::Expr { kind: EK::Int(0), ty: Ty::Never, span: sp };
        let name = if secret { "input.secret" } else { "input" };
        for a in args {
            if let Some((_, nsp)) = &a.name {
                self.err(*nsp, format!("{} doesn't take named values", name));
                return bad;
            }
        }
        // input(x) reads into x; input("prompt") and input() give back
        // the line
        let is_place = match args {
            [t] => match &t.value.kind {
                ExprKind::Ident(n) => {
                    let is_const = self.glob_consts.contains_key(n) || self.priv_consts.contains_key(&(cx.file, n.clone()));
                    self.lookup_var(cx, n).is_some() || !is_const
                }
                ExprKind::Field(..) | ExprKind::Index(..) => true,
                _ => false,
            },
            _ => false,
        };
        let (prompt, target) = match args {
            [] => (None, None),
            [t] if is_place => (None, Some(&t.value)),
            [p] => (Some(&p.value), None),
            [p, t] => (Some(&p.value), Some(&t.value)),
            _ => {
                self.diags.push(
                    Diag::new(sp, format!("{} takes a prompt and a variable", name))
                        .note(format!("like: {}(\"Your name: \", name)", name))
                        .note(format!("or for the line itself: name := {}(\"Your name: \")", name)),
                );
                return bad;
            }
        };
        let mut pieces = vec![];
        if let Some(p) = prompt {
            self.str_pieces(cx, p, &mut pieces);
        }
        let pieces = merge_text(pieces);
        let Some(target) = target else {
            self.unicode = true;
            return ir::Expr { kind: EK::Input { prompt: pieces, place: None, secret }, ty: Ty::Str, span: sp };
        };
        let Some((place, ty)) = self.place(cx, target) else { return bad };
        if !(ty.is_int() || matches!(ty, Ty::Char | Ty::Bool | Ty::Str | Ty::F64 | Ty::Never)) {
            self.err(target.span, format!("{} can't read into {}", name, ty.name()));
            return bad;
        }
        if ty == Ty::Str {
            self.unicode = true;
        }
        ir::Expr { kind: EK::Input { prompt: pieces, place: Some(place), secret }, ty: Ty::Bool, span: sp }
    }

    /// A call to a Corfli function. Calling an async fn starts a task,
    /// unless `direct` (it's awaited right away, so it's just called).
    /// The method `name` of `base`, if base is a struct that has one (its
    /// type is worked out without checking it, so it isn't checked twice).
    fn method_of(&mut self, cx: &Cx, base: &ast::Expr, name: &str) -> Option<usize> {
        if self.methods.is_empty() {
            return None;
        }
        let Some(Ty::Struct(id)) = self.peek_ty(cx, base) else { return None };
        self.methods.get(&(id, name.to_string())).copied()
    }

    /// The type of a variable, a field or item of one, or a struct being
    /// made, without checking anything; None if it isn't that simple.
    fn peek_ty(&mut self, cx: &Cx, e: &ast::Expr) -> Option<Ty> {
        match &e.kind {
            ExprKind::Ident(n) => {
                let k = self.lookup_var(cx, n)?;
                let v = self.var(cx, k);
                if let Some(&ver) = cx.cur_ver.get(&k) {
                    return v.vers.get(ver as usize).copied();
                }
                match k {
                    VarKey::Global(g) => v.vers.first().copied().or(self.global_pre[g as usize]),
                    VarKey::Local(_) => v.vers.first().copied(),
                }
            }
            ExprKind::Field(b, f, _) => match self.peek_ty(cx, b)? {
                Ty::Struct(id) => ir::struct_def(id).fields.iter().find(|x| &x.name == f).map(|x| x.ty),
                _ => None,
            },
            ExprKind::Index(b, _) => self.peek_ty(cx, b).filter(|t| t.is_list()).map(|t| t.elem()),
            ExprKind::Call(c, _) => match &c.kind {
                ExprKind::Ident(n) => self.structs.get(n).map(|&id| Ty::Struct(id)),
                _ => None,
            },
            _ => None,
        }
    }

    /// `p.len2()`, `ps[0].move(1, 2)`: a method gets its struct as self; a
    /// `mut self` one changes it where it is, so that has to be a variable
    /// (or something in one) that can change.
    fn method_call(&mut self, cx: &mut Cx, base: &ast::Expr, fid: usize, args: &[ast::Arg], sp: Span) -> ir::Expr {
        let recv = if self.fns[fid].self_mut {
            let Some((slot, _, cur)) = self.slot_of(cx, base) else { return ir::Expr { kind: EK::Int(0), ty: Ty::Never, span: sp } };
            (cur, Some((slot.root.var().key, base.span)))
        } else {
            (self.expr(cx, base, None), None)
        };
        self.user_call_with(cx, fid, args, sp, false, Some(recv))
    }

    fn user_call(&mut self, cx: &mut Cx, fid: usize, args: &[ast::Arg], sp: Span, direct: bool) -> ir::Expr {
        self.user_call_with(cx, fid, args, sp, direct, None)
    }

    /// A call; `recv` is a method's self (already worked out) and the
    /// variable it changes, for a `mut self` one.
    #[allow(clippy::type_complexity)]
    fn user_call_with(&mut self, cx: &mut Cx, fid: usize, args: &[ast::Arg], sp: Span, direct: bool, recv: Option<(ir::Expr, Option<(VarKey, Span)>)>) -> ir::Expr {
        cx.calls = true;
        let fname = self.fns[fid].name.clone();
        let np = self.fns[fid].params.len();
        let first = recv.is_some() as usize;
        let mut slots: Vec<Option<&ast::Arg>> = vec![None; np];
        let mut named_seen = false;
        let mut pos = first;
        for a in args {
            match &a.name {
                None => {
                    if named_seen {
                        self.err(a.value.span, "put plain values before named ones");
                        continue;
                    }
                    if pos >= np {
                        let n = np - first;
                        self.err(a.value.span, format!("`{}` takes {} value{}", fname, n, if n == 1 { "" } else { "s" }));
                        continue;
                    }
                    slots[pos] = Some(a);
                    pos += 1;
                }
                Some((n, nsp)) => {
                    named_seen = true;
                    match self.fns[fid].params.iter().position(|p| &p.name == n).filter(|&i| i >= first) {
                        Some(i) => {
                            if slots[i].is_some() {
                                self.err(*nsp, format!("`{}` is given twice", n));
                            }
                            slots[i] = Some(a);
                        }
                        None => {
                            self.err(*nsp, format!("`{}` has no parameter named `{}`", fname, n));
                        }
                    }
                }
            }
        }
        let mut out = vec![];
        let mut refs: Vec<(VarKey, Span)> = vec![];
        let mut changed_self = None;
        if let Some((v, changes)) = recv {
            out.push(Arg::Val(v));
            refs.extend(changes);
            changed_self = changes.map(|c| c.0);
        }
        for i in first..np {
            let (pty, is_mut, default, pname) = {
                let p = &self.fns[fid].params[i];
                (p.ty, p.is_mut, p.default.clone(), p.name.clone())
            };
            match slots[i] {
                Some(a) => {
                    if is_mut {
                        let Some((place, ty)) = self.place(cx, &a.value) else { continue };
                        if ty != pty && ty != Ty::Never && pty != Ty::Never {
                            self.err(a.value.span, format!("`{}` needs a {} variable here (it can change it), but this is {}", pname, pty.name(), ty.name()));
                        }
                        let k = place.var().key;
                        if let Some((_, prev)) = refs.iter().find(|(pk, _)| *pk == k) {
                            let at = self.at(*prev);
                            self.diags.push(Diag::new(a.value.span, "the same variable is passed twice to mut parameters").note(format!("first at {}", at)));
                        }
                        refs.push((k, a.value.span));
                        out.push(Arg::Ref(place, a.value.span));
                    } else {
                        let v = self.expr(cx, &a.value, Some(pty));
                        let v = self.coerce(v, pty);
                        out.push(Arg::Val(v));
                    }
                }
                None => match default {
                    Some(c) => {
                        let v = self.materialize(c, Some(pty), sp);
                        let v = self.coerce(v, pty);
                        out.push(Arg::Val(v));
                    }
                    None => {
                        self.diags.push(Diag::new(sp, format!("`{}` needs a value for `{}`", fname, pname)));
                    }
                },
            }
        }
        // a mut parameter can replace what another one borrows from it
        for a in out.iter().skip(first) {
            let Arg::Val(v) = a else { continue };
            if !matches!(v.ty, Ty::Str | Ty::List(_) | Ty::Struct(_)) {
                continue;
            }
            if let Some(&(k, ref_sp)) = borrow_root(v).and_then(|k| refs.iter().find(|(rk, _)| *rk == k)) {
                let name = self.var(cx, k).name;
                let at = self.at(ref_sp);
                let d = if changed_self == Some(k) {
                    Diag::new(v.span, format!("`{}` changes `{}` (mut self), so it could change this while it uses it", fname, name))
                } else {
                    Diag::new(v.span, format!("`{}` goes to a mut parameter of `{}` too, which could change it while this uses it", name, fname))
                        .note(format!("given to the mut parameter at {}", at))
                };
                // the argument as written (`self.clip`, not just `self`)
                let f = &self.srcs[v.span.file as usize];
                let written = f.text.get(v.span.lo as usize..v.span.hi as usize).filter(|t| !t.contains('\n')).unwrap_or(&name).to_string();
                self.diags.push(d.note(format!("pass a copy instead: copy := {} on the line before, then copy here", written)));
            }
        }
        let ret = self.fn_ret(fid, sp);
        if self.fns[fid].is_async && !direct {
            return ir::Expr { kind: EK::Spawn(fid, out), ty: Ty::task_of(ret), span: sp };
        }
        ir::Expr { kind: EK::Call(fid, out), ty: ret, span: sp }
    }

    /// `sys(...)`, `win(...)`, `win_function(...)`, `memory(xs)`: only
    /// inside `unsafe`, since a wrong number in them can break the program
    /// (see system.rs).
    fn system_call(&mut self, cx: &mut Cx, name: &str, args: &[ast::Arg], sp: Span) -> ir::Expr {
        let bad = ir::Expr { kind: EK::Int(0), ty: Ty::Never, span: sp };
        if cx.unsafe_depth == 0 {
            self.diags.push(
                Diag::new(sp, format!("{}() works on the computer directly, so a mistake in it can break the program", name))
                    .note(format!("write it as: unsafe {}(...)", name)),
            );
            return bad;
        }
        if let Some(a) = args.iter().find(|a| a.name.is_some()) {
            self.err(a.value.span, format!("{}() takes its values in order, without names", name));
            return bad;
        }
        let long = |me: &mut Self, cx: &mut Cx, e: &ast::Expr| -> ir::Expr {
            let v = me.expr(cx, e, Some(Ty::I64));
            if !v.ty.is_int() && v.ty != Ty::Bool && v.ty != Ty::Never {
                me.err(e.span, format!("{}() takes whole numbers (and addresses from memory()), not {}", name, v.ty.name()));
            }
            ir::Expr { kind: EK::Cast(Box::new(v)), ty: Ty::I64, span: e.span }
        };
        match name {
            "sys" => {
                if args.is_empty() || args.len() > 6 {
                    self.err(sp, "sys() takes the call's number and up to 5 values");
                    return bad;
                }
                let vals = args.iter().map(|a| long(self, cx, &a.value)).collect();
                ir::Expr { kind: EK::Method(Meth::Sys, vals), ty: Ty::I64, span: sp }
            }
            "win" | "win_function" => {
                let Some(f) = args.first().and_then(|a| plain_literal(&a.value)) else {
                    self.diags.push(Diag::new(sp, format!("{}() starts with the function's name, written out", name)).note("like: \"user32.MessageBeep\" (kernel32's need no DLL name)"));
                    return bad;
                };
                if f.is_empty() || f.contains(' ') || f.matches('.').count() > 1 {
                    self.err(args[0].value.span, format!("`{}` isn't a function's name; write \"dll.Name\", like \"user32.MessageBeep\"", f));
                    return bad;
                }
                let id = ir::win_id(&f);
                if name == "win_function" {
                    if args.len() != 1 {
                        self.err(sp, "win_function() takes just the function's name");
                    }
                    return ir::Expr { kind: EK::Method(Meth::WinFn(id), vec![]), ty: Ty::I64, span: sp };
                }
                if args.len() > 13 {
                    self.err(sp, "win() can pass up to 12 values");
                    return bad;
                }
                let vals: Vec<ir::Expr> = args[1..].iter().map(|a| long(self, cx, &a.value)).collect();
                let n = vals.len() as u8;
                ir::Expr { kind: EK::Method(Meth::Win(id, n), vals), ty: Ty::I64, span: sp }
            }
            _ => {
                if args.len() != 1 {
                    self.err(sp, "memory() takes one list");
                    return bad;
                }
                let v = self.expr(cx, &args[0].value, None);
                if !v.ty.is_list() {
                    if v.ty != Ty::Never {
                        self.err(args[0].value.span, format!("memory() takes a list, not {}", v.ty.name()));
                    }
                    return bad;
                }
                ir::Expr { kind: EK::Method(Meth::Memory, vec![v]), ty: Ty::I64, span: sp }
            }
        }
    }

    /// `thread f(a, b)`: f runs on another core from now on; the value is
    /// the thread's handle (`await t` gives back what f returns). What f may
    /// do there (no globals, no input...) is checked after, in threads.rs.
    fn thread_expr(&mut self, cx: &mut Cx, call: &ast::Expr, sp: Span) -> ir::Expr {
        cx.calls = true;
        let bad = ir::Expr { kind: EK::Int(0), ty: Ty::Never, span: sp };
        let ExprKind::Call(callee, args) = &call.kind else {
            self.diags.push(Diag::new(sp, "thread starts a function").note("like: t := thread work(1, 100)"));
            return bad;
        };
        let ExprKind::Ident(name) = &callee.kind else {
            self.diags.push(Diag::new(callee.span, "thread starts a function by its name").note("a method can't run on a thread of its own yet"));
            return bad;
        };
        if !self.user_fn(cx.file, name) && (BUILTINS.contains(&name.as_str()) || SOFT_BUILTINS.contains(&name.as_str())) {
            self.diags.push(Diag::new(callee.span, format!("`{}` is built in; thread starts a function of the program's own", name)).note(format!("put the call in a fn, and start that: fn job(...) {{ {}(...) }}", name)));
            return bad;
        }
        let Some(fid) = self.lookup_fn(cx.file, name, callee.span) else { return bad };
        if self.fns[fid].is_async {
            self.diags.push(Diag::new(callee.span, format!("`{}` is an async fn; thread starts a plain fn", name)).note("an async fn runs as a task already (on the program's own core)"));
            return bad;
        }
        let mut ok = true;
        let params: Vec<(Ty, bool, Span)> = self.fns[fid].params.iter().zip(&self.fns[fid].decl.params).map(|(p, d)| (p.ty, p.is_mut, d.span)).collect();
        // (strings, lists and structs are copied for the thread)
        if let Some(&(_, _, psp)) = params.iter().find(|p| p.1) {
            self.diags.push(
                Diag::new(callee.span, format!("`{}` can't run on a thread: it has a mut parameter (the thread can't change the caller's variables)", name))
                    .note(format!("the parameter: {}", self.at(psp))),
            );
            ok = false;
        }
        let words: u32 = params.iter().map(|p| p.0.slots()).sum();
        if words > 50 {
            self.err(callee.span, "a thread's function can take at most 50 values (a string counts as 2)");
            ok = false;
        }
        let call = self.user_call(cx, fid, args, sp, true);
        let ret = call.ty;
        if ret != Ty::Void && ret != Ty::Never && !thread_result(ret) {
            let what = if ret.is_list() {
                "a list"
            } else if ret.is_struct() {
                "a struct"
            } else {
                ret.name()
            };
            self.err(sp, format!("a thread can't give back {} yet", what));
            ok = false;
        }
        match call.kind {
            EK::Call(f, out) if ok => ir::Expr { kind: EK::Thread(f, out), ty: Ty::thread_of(ret), span: sp },
            _ => bad,
        }
    }

    fn await_expr(&mut self, cx: &mut Cx, inner: &ast::Expr, sp: Span) -> ir::Expr {
        cx.calls = true;
        let bad = ir::Expr { kind: EK::Int(0), ty: Ty::Never, span: sp };
        if let ExprKind::Call(callee, _) = &inner.kind {
            if let ExprKind::Ident(n) = &callee.kind {
                if SOFT_BUILTINS.contains(&n.as_str()) && !self.user_fn(cx.file, n) {
                    let d = if n == "wait" {
                        Diag::new(sp, "wait doesn't need await").note("write just: wait(...)")
                    } else {
                        Diag::new(sp, format!("{} isn't an async fn, so there's nothing to await", n)).note(format!("call it without await: {}(...)", n))
                    };
                    self.diags.push(d);
                    return bad;
                }
            }
        }
        match &inner.kind {
            ExprKind::Call(callee, args) if matches!(&callee.kind, ExprKind::Ident(n) if !BUILTINS.contains(&n.as_str()) && !TYPE_NAMES.contains(&n.as_str())) => {
                let ExprKind::Ident(name) = &callee.kind else { unreachable!() };
                let Some(fid) = self.lookup_fn(cx.file, name, callee.span) else {
                    for a in args {
                        let _ = self.expr(cx, &a.value, None);
                    }
                    return bad;
                };
                if !self.fns[fid].is_async {
                    self.diags.push(
                        Diag::new(sp, format!("`{}` isn't an async fn, so there's nothing to await", name)).note(format!("call it without await: {}(...)", name)),
                    );
                    return bad;
                }
                // awaited right away: no task needed, it's a plain call
                self.user_call(cx, fid, args, sp, true)
            }
            ExprKind::Ident(name) if self.lookup_var(cx, name).is_some() => {
                let key = self.lookup_var(cx, name).unwrap();
                let ty = self.var_ty(cx, key, inner.span);
                if !ty.is_task() {
                    if ty != Ty::Never {
                        self.diags.push(
                            Diag::new(inner.span, format!("await needs a task, but `{}` is {}", name, ty.name()))
                                .note("a task comes from calling an async fn: t := load(...)"),
                        );
                    }
                    return bad;
                }
                let r = self.var_ref(cx, key);
                if ty.is_threads() {
                    // every result, in the order they were added
                    let res = ty.task_result();
                    let lty = if res == Ty::Void { Ty::Void } else { Ty::list_of(res).unwrap_or(Ty::Never) };
                    return ir::Expr { kind: EK::AwaitAll(Place::Var(r)), ty: lty, span: sp };
                }
                ir::Expr { kind: EK::Await(Place::Var(r)), ty: ty.task_result(), span: sp }
            }
            _ => {
                if let ExprKind::Call(callee, _) = &inner.kind {
                    if matches!(&callee.kind, ExprKind::Ident(n) if n == "wait") {
                        self.diags.push(Diag::new(sp, "wait doesn't need await").note("write just: wait(...)"));
                        return bad;
                    }
                }
                let v = self.expr(cx, inner, None);
                if v.ty.is_thread() {
                    self.diags.push(
                        Diag::new(sp, "a thread awaited right away is just a slower call")
                            .note("keep it, do other work, then await it: t := thread ... / x := await t"),
                    );
                } else if v.ty != Ty::Never {
                    self.diags.push(
                        Diag::new(inner.span, format!("await needs a task, but this is {}", v.ty.name()))
                            .note("a task comes from calling an async fn: t := load(...)"),
                    );
                }
                bad
            }
        }
    }

    /// `wait(ms)`: a fixed number (fractions too) becomes nanoseconds now;
    /// a whole number or a double works out the time when the program runs.
    /// `random()` (a double from 0 up to 1), `random(a, b)` (a whole number
    /// from a to b), `seed(n)`.
    fn random_call(&mut self, cx: &mut Cx, name: &str, args: &[ast::Arg], sp: Span) -> ir::Expr {
        let bad = ir::Expr { kind: EK::Int(0), ty: Ty::Never, span: sp };
        if args.iter().any(|a| a.name.is_some()) {
            self.err(sp, format!("{}() takes plain values", name));
            return bad;
        }
        // as an int.long, from any other whole number
        let long = |c: &mut Self, v: ir::Expr| {
            if v.ty == Ty::U64 {
                c.err(v.span, "use int.long here (unsigned int.long can be too big)");
            }
            if v.ty == Ty::I64 || !v.ty.is_int() {
                v
            } else {
                let span = v.span;
                ir::Expr { kind: EK::Cast(Box::new(v)), ty: Ty::I64, span }
            }
        };
        if name == "seed" {
            if args.len() != 1 {
                self.diags.push(Diag::new(sp, "seed() takes one whole number").note("like: seed(42)"));
                return bad;
            }
            let v = self.expr(cx, &args[0].value, Some(Ty::I64));
            if !v.ty.is_int() && v.ty != Ty::Never {
                self.err(v.span, format!("seed() takes a whole number, not {}", v.ty.name()));
                return bad;
            }
            let v = long(self, v);
            return ir::Expr { kind: EK::Method(Meth::Seed, vec![v]), ty: Ty::Void, span: sp };
        }
        match args.len() {
            0 => ir::Expr { kind: EK::Method(Meth::RandDouble, vec![]), ty: Ty::F64, span: sp },
            2 => {
                let (a, b) = self.operands(cx, &args[0].value, &args[1].value, None);
                if a.ty == Ty::Never || b.ty == Ty::Never {
                    return bad;
                }
                if !a.ty.is_int() || !b.ty.is_int() {
                    let t = if a.ty.is_int() { b.ty } else { a.ty };
                    self.diags.push(
                        Diag::new(sp, format!("random(a, b) gives whole numbers, so a and b are whole numbers, not {}", t.name()))
                            .note("for a double between a and b: a + random() * (b - a)"),
                    );
                    return bad;
                }
                let Some(ty) = self.unify(a.ty, b.ty) else {
                    self.err(sp, format!("random(a, b) needs a and b of one type, not {} and {}", a.ty.name(), b.ty.name()));
                    return bad;
                };
                let (a, b) = (long(self, a), long(self, b));
                ir::Expr { kind: EK::RandRange(Box::new(a), Box::new(b)), ty, span: sp }
            }
            _ => {
                self.diags.push(Diag::new(sp, "random() takes nothing, or the lowest and highest number").note("like: random() or random(1, 6)"));
                bad
            }
        }
    }

    /// clear(), cursor(x, y), color(fg[, bg]), hide_cursor(), show_cursor():
    /// each prints its escape sequence.
    /// `term` in `term.run(...)`, `term.clear()`: the terminal itself
    /// (unless there's a variable with that name).
    fn term_ns(&mut self, cx: &Cx, b: &ast::Expr) -> bool {
        matches!(&b.kind, ExprKind::Ident(n) if n == "term") && self.lookup_var(cx, "term").is_none()
    }

    /// `term.run(cmd)` (the exit code), or the prelude's capture.
    fn term_run(&mut self, cx: &mut Cx, args: &[ast::Arg], sp: Span, m: Meth) -> ir::Expr {
        let ty = if m == Meth::TermCapture { Ty::Str } else { Ty::I32 };
        if args.len() != 1 || args[0].name.is_some() {
            self.diags.push(Diag::new(sp, "run takes the command to run, as a string").note("like: term.run(\"ls -l\")"));
            return ir::Expr { kind: EK::Int(0), ty: Ty::Never, span: sp };
        }
        let v = self.expr(cx, &args[0].value, Some(Ty::Str));
        if v.ty != Ty::Str && v.ty != Ty::Never {
            self.err(v.span, format!("the command has to be a string, not {}", v.ty.name()));
        }
        if m == Meth::TermCapture {
            // what a command prints can be any text
            self.unicode = true;
        }
        ir::Expr { kind: EK::Method(m, vec![v]), ty, span: sp }
    }

    fn screen_stmt(&mut self, cx: &mut Cx, name: &str, args: &[ast::Arg], sp: Span, out: &mut Vec<ir::Stmt>) {
        self.screen = true;
        let text = |s: String| Piece::Text(s);
        let pieces = match name {
            "clear" | "hide_cursor" | "show_cursor" => {
                if !args.is_empty() {
                    self.err(sp, format!("{}() takes nothing inside the ( )", name));
                }
                let seq = match name {
                    "clear" => "\x1b[2J\x1b[H",
                    "hide_cursor" => "\x1b[?25l",
                    _ => "\x1b[?25h",
                };
                vec![text(seq.into())]
            }
            "cursor" => {
                if args.len() != 2 || args.iter().any(|a| a.name.is_some()) {
                    self.diags.push(Diag::new(sp, "cursor() takes the column and the row, from 0").note("like: cursor(0, 0) for the top left"));
                    return;
                }
                // the terminal counts from 1
                let mut at = vec![];
                for a in args {
                    let v = self.expr(cx, &a.value, Some(Ty::I64));
                    if !v.ty.is_int() && v.ty != Ty::Never {
                        self.err(v.span, format!("cursor() takes whole numbers, not {}", v.ty.name()));
                        return;
                    }
                    let v = if v.ty == Ty::U64 || v.ty == Ty::Never { v } else { self.coerce(v, Ty::I64) };
                    let span = v.span;
                    let one = ir::Expr { kind: EK::Int(1), ty: v.ty, span };
                    let ty = v.ty;
                    at.push(ir::Expr { kind: EK::Binary(BinOp::Add, Box::new(v), Box::new(one)), ty, span });
                }
                let x = at.remove(0);
                vec![text("\x1b[".into()), Piece::Val(at.remove(0)), text(";".into()), Piece::Val(x), text("H".into())]
            }
            _ => {
                if args.is_empty() || args.len() > 2 || args.iter().any(|a| a.name.is_some()) {
                    self.diags.push(Diag::new(sp, "color() takes a color, or a color and a background").note("like: color(\"red\") or color(\"white\", \"blue\")"));
                    return;
                }
                let mut codes = vec![];
                for (k, a) in args.iter().enumerate() {
                    let name = match self.const_eval(Some(cx), cx.file, &a.value) {
                        Ok(Some(CVal::Str(s))) => s,
                        Ok(_) => {
                            self.diags.push(Diag::new(a.value.span, "color() takes the color's name as it's written, like color(\"red\")"));
                            return;
                        }
                        Err(()) => return,
                    };
                    if name == "reset" && k == 0 && args.len() == 1 {
                        codes.push(0);
                        continue;
                    }
                    match COLORS.iter().find(|c| c.0 == name) {
                        Some(&(_, c)) => codes.push(c + if k == 1 { 10 } else { 0 }),
                        None => {
                            let names: Vec<&str> = COLORS.iter().map(|c| c.0).collect();
                            let best = names.iter().map(|n| (edit_distance(n, &name), *n)).filter(|(d, _)| *d <= 2).min();
                            let d = Diag::new(a.value.span, format!("there's no color named \"{}\"", name));
                            let d = match best {
                                Some((_, n)) => d.note(format!("did you mean \"{}\"?", n)),
                                None => d.note(format!("the colors: {}, and \"reset\" for all back to normal", names.join(", "))),
                            };
                            self.diags.push(d);
                            return;
                        }
                    }
                }
                let codes: Vec<String> = codes.iter().map(|c| c.to_string()).collect();
                vec![text(format!("\x1b[{}m", codes.join(";")))]
            }
        };
        out.push(ir::Stmt::Print(pieces));
    }

    /// `key()`: the next key pressed; `key(ms)`: waits at most that long.
    fn key_call(&mut self, cx: &mut Cx, args: &[ast::Arg], sp: Span) -> ir::Expr {
        cx.calls = true;
        let bad = ir::Expr { kind: EK::Int(0), ty: Ty::Never, span: sp };
        if args.len() > 1 || args.iter().any(|a| a.name.is_some()) {
            self.diags.push(Diag::new(sp, "key() takes nothing, or how many milliseconds to wait").note("like: key() or key(100)"));
            return bad;
        }
        let ms = match args.first() {
            None => ir::Expr { kind: EK::Int(-1), ty: Ty::I64, span: sp },
            Some(a) => {
                let v = self.expr(cx, &a.value, Some(Ty::I64));
                if !v.ty.is_int() && v.ty != Ty::Never {
                    self.err(v.span, format!("key() waits whole milliseconds, not {}", v.ty.name()));
                    return bad;
                }
                if v.ty == Ty::U64 {
                    let span = v.span;
                    ir::Expr { kind: EK::Cast(Box::new(v)), ty: Ty::I64, span }
                } else {
                    self.coerce(v, Ty::I64)
                }
            }
        };
        // a key can be any letter
        self.unicode = true;
        ir::Expr { kind: EK::Key(Box::new(ms)), ty: Ty::Str, span: sp }
    }

    /// read_file, write_file, append_file, file_exists.
    fn file_call(&mut self, cx: &mut Cx, name: &str, args: &[ast::Arg], sp: Span) -> ir::Expr {
        let (op, ret, like) = match name {
            "read_file" => (FileOp::Read, Ty::Str, "read_file(\"notes.txt\")"),
            "file_exists" => (FileOp::Exists, Ty::Bool, "file_exists(\"notes.txt\")"),
            "delete_file" => (FileOp::Delete, Ty::Void, "delete_file(\"old.txt\")"),
            "write_file" => (FileOp::Write, Ty::Void, "write_file(\"notes.txt\", text)"),
            _ => (FileOp::Append, Ty::Void, "append_file(\"log.txt\", line + \"\\n\")"),
        };
        let n = if matches!(op, FileOp::Write | FileOp::Append) { 2 } else { 1 };
        if args.len() != n || args.iter().any(|a| a.name.is_some()) {
            let what = if n == 1 { "the file's path" } else { "the file's path and the text" };
            self.diags.push(Diag::new(sp, format!("{} takes {}", name, what)).note(format!("like: {}", like)));
            return ir::Expr { kind: EK::Int(0), ty: Ty::Never, span: sp };
        }
        let vals = args
            .iter()
            .map(|a| {
                let v = self.expr(cx, &a.value, Some(Ty::Str));
                self.coerce(v, Ty::Str)
            })
            .collect();
        if op == FileOp::Read {
            // text from outside can be anything
            self.unicode = true;
        }
        ir::Expr { kind: EK::File(op, vals), ty: ret, span: sp }
    }

    fn wait(&mut self, cx: &mut Cx, args: &[ast::Arg], sp: Span) -> ir::Expr {
        cx.calls = true;
        let bad = ir::Expr { kind: EK::Int(0), ty: Ty::Never, span: sp };
        if args.len() != 1 || args[0].name.is_some() {
            self.diags.push(Diag::new(sp, "wait takes the time in milliseconds").note("like: wait(100) or wait(0.5)"));
            return bad;
        }
        let a = &args[0].value;
        let ns_expr = |ns: i128| ir::Expr { kind: EK::Int(ns), ty: Ty::I64, span: a.span };
        let done = |v: ir::Expr, how: ir::WaitIn| ir::Expr { kind: EK::Wait(Box::new(v), how), ty: Ty::Void, span: sp };
        match self.const_eval(Some(cx), cx.file, a) {
            Ok(Some(CVal::Int(v, _))) => {
                let ns = v.max(0).saturating_mul(1_000_000).min(i64::MAX as i128);
                return done(ns_expr(ns), ir::WaitIn::Ns);
            }
            Ok(Some(CVal::Float(ms))) => {
                let ns = (ms * 1e6).round();
                let ns = if ns.is_nan() || ns <= 0.0 { 0 } else if ns >= i64::MAX as f64 { i64::MAX as i128 } else { ns as i128 };
                return done(ns_expr(ns), ir::WaitIn::Ns);
            }
            Err(()) => return bad,
            _ => {}
        }
        let v = self.expr(cx, a, Some(Ty::I64));
        if v.ty == Ty::Never {
            return bad;
        }
        if v.ty == Ty::F64 {
            return done(v, ir::WaitIn::MsDouble);
        }
        if !v.ty.is_int() {
            self.diags.push(Diag::new(a.span, format!("wait takes milliseconds as a number, not {}", v.ty.name())).note("like: wait(100)"));
            return bad;
        }
        let v = if v.ty == Ty::U64 {
            let span = v.span;
            ir::Expr { kind: EK::Cast(Box::new(v)), ty: Ty::I64, span }
        } else {
            self.coerce(v, Ty::I64)
        };
        done(v, ir::WaitIn::Ms)
    }

}


enum CaseVal {
    Int(i128),
    Str(String),
}

pub fn merge_text(pieces: Vec<Piece>) -> Vec<Piece> {
    let mut out: Vec<Piece> = vec![];
    for p in pieces {
        match (out.last_mut(), p) {
            (Some(Piece::Text(a)), Piece::Text(b)) => a.push_str(&b),
            (_, Piece::Text(b)) if b.is_empty() => {}
            (_, p) => out.push(p),
        }
    }
    out
}

fn patch_returns(stmts: &mut [ir::Stmt], ty: Ty) {
    for s in stmts {
        match s {
            ir::Stmt::Return(Some(e)) if e.ty != ty && e.ty.is_int() => {
                let span = e.span;
                let inner = std::mem::replace(e, ir::Expr { kind: EK::Int(0), ty, span });
                *e = ir::Expr { kind: EK::Cast(Box::new(inner)), ty, span };
            }
            ir::Stmt::If(arms, els) => {
                for (_, b) in arms {
                    patch_returns(b, ty);
                }
                if let Some(b) = els {
                    patch_returns(b, ty);
                }
            }
            ir::Stmt::While(_, b) => patch_returns(b, ty),
            ir::Stmt::For { body, .. } => patch_returns(body, ty),
            ir::Stmt::Switch { cases, default, .. } => {
                for c in cases {
                    patch_returns(&mut c.body, ty);
                }
                if let Some(b) = default {
                    patch_returns(b, ty);
                }
            }
            _ => {}
        }
    }
}

/// Does control never reach the end of these statements?
pub fn diverges(stmts: &[ir::Stmt]) -> bool {
    stmts.iter().any(stmt_diverges)
}

/// An `if` kept alone because its condition was true while compiling, that
/// never gets past its end.
fn known_and_returns(s: &ir::Stmt) -> bool {
    matches!(s, ir::Stmt::If(arms, None) if arms.len() == 1 && matches!(arms[0].0.kind, EK::Bool(true)) && diverges(&arms[0].1))
}

fn stmt_diverges(s: &ir::Stmt) -> bool {
    if known_and_returns(s) {
        return true;
    }
    match s {
        ir::Stmt::Return(_) | ir::Stmt::Break | ir::Stmt::Continue => true,
        ir::Stmt::Expr(e) => e.ty == Ty::Never,
        ir::Stmt::If(arms, Some(els)) => arms.iter().all(|(_, b)| diverges(b)) && diverges(els),
        ir::Stmt::While(c, body) => matches!(c.kind, EK::Bool(true)) && !has_break(body),
        ir::Stmt::Switch { cases, default: Some(d), .. } => cases.iter().all(|c| c.falls || diverges(&c.body)) && diverges(d),
        _ => false,
    }
}

fn has_break(stmts: &[ir::Stmt]) -> bool {
    stmts.iter().any(|s| match s {
        ir::Stmt::Break => true,
        ir::Stmt::If(arms, els) => arms.iter().any(|(_, b)| has_break(b)) || els.as_ref().map(|b| has_break(b)).unwrap_or(false),
        ir::Stmt::Switch { cases, default, .. } => cases.iter().any(|c| has_break(&c.body)) || default.as_ref().map(|b| has_break(b)).unwrap_or(false),
        _ => false,
    })
}
