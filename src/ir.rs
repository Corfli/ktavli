// Typed intermediate form: what the checker produces and codegen consumes.

use crate::ast::{BinOp, UnOp};
use crate::diag::Span;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Ty {
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
    Bool,
    Char,
    Str,
    Addr,
    Void,
    Never,
    /// A 64-bit floating-point number (IEEE double)
    F64,
    /// A running `async fn` call or thread; the number says what it gives
    /// back (see pack) and which it is.
    Task(u32),
    /// A list; the number says of what: an index into LIST_OF, then lists
    /// of structs, of enums (from ENUM_LISTS) and of lists (from
    /// NESTED_LISTS; see list_of).
    List(u16),
    /// A struct (an index into the program's struct table, see struct_def).
    /// Like a list it is one pointer to its own heap block.
    Struct(u16),
    /// An enum (see enum_def): the number of one of its values, 0 up
    Enum(u16),
}

/// An enum type: its name and its values' names.
#[derive(Clone, Debug)]
pub struct EnumDef {
    pub name: &'static str,
    /// `Name[]`
    pub list_name: &'static str,
    pub members: Vec<String>,
}

/// The enum table of the program being compiled (set by the checker; the
/// compiler's threads all read it).
static ENUMS: std::sync::RwLock<Vec<EnumDef>> = std::sync::RwLock::new(Vec::new());

pub fn set_enums(defs: Vec<EnumDef>) {
    *ENUMS.write().unwrap() = defs;
}

pub fn enum_def(id: u16) -> EnumDef {
    ENUMS.read().unwrap()[id as usize].clone()
}

/// A struct type: its fields and where they sit in its heap block.
#[derive(Clone, Debug)]
pub struct StructDef {
    pub name: &'static str,
    /// `Name[]`
    pub list_name: &'static str,
    pub fields: Vec<FieldDef>,
    /// Bytes the block takes (a multiple of 8, at least 8).
    pub size: i32,
}

#[derive(Clone, Debug)]
pub struct FieldDef {
    pub name: String,
    pub ty: Ty,
    pub off: i32,
}

/// The struct table of the program being compiled (set by the checker; the
/// compiler's threads all read it).
static STRUCTS: std::sync::RwLock<Vec<StructDef>> = std::sync::RwLock::new(Vec::new());

pub fn set_structs(defs: Vec<StructDef>) {
    *STRUCTS.write().unwrap() = defs;
}

pub fn struct_def(id: u16) -> StructDef {
    STRUCTS.read().unwrap()[id as usize].clone()
}

/// What a list can hold.
const LIST_OF: [Ty; 11] = [Ty::I16, Ty::I32, Ty::I64, Ty::U8, Ty::U16, Ty::U32, Ty::U64, Ty::Bool, Ty::Char, Ty::Str, Ty::F64];
/// Where lists of enums start among the list types.
const ENUM_LISTS: u16 = 128;
/// Where lists of lists start: their item types (and names) are kept in
/// NESTED, made as the checker meets them.
const NESTED_LISTS: u16 = 256;
/// (Also optional types, `int?`: a list of at most one, marked so.)
static NESTED: std::sync::RwLock<Vec<(Ty, &'static str, bool)>> = std::sync::RwLock::new(Vec::new());

/// A new program: no lists of lists made yet.
pub fn reset_nested() {
    NESTED.write().unwrap().clear();
}
/// string[]
pub const STR_LIST: Ty = Ty::List(9);
/// char[]
pub const CHAR_LIST: Ty = Ty::List(8);

/// Bytes a value of type `t` takes as a list item.
pub fn item_size(t: Ty) -> i32 {
    match t {
        Ty::Str => 16,
        Ty::I64 | Ty::U64 | Ty::F64 | Ty::Addr | Ty::List(_) | Ty::Struct(_) | Ty::Task(_) => 8,
        Ty::I32 | Ty::U32 | Ty::Char => 4,
        Ty::I16 | Ty::U16 => 2,
        _ => 1,
    }
}
const LIST_NAMES: [&str; 11] = [
    "int.short[]",
    "int[]",
    "int.long[]",
    "byte[]",
    "unsigned int.short[]",
    "unsigned int[]",
    "unsigned int.long[]",
    "bool[]",
    "char[]",
    "string[]",
    "double[]",
];

/// What a task gives back, packed into the low 16 bits of its number:
/// a struct (0x8000 | id), an enum (0x4000 | id), a list (0x2000 | its
/// number) or one of these (by place).
const TASK_OF: [Ty; 14] = [Ty::I16, Ty::I32, Ty::I64, Ty::U8, Ty::U16, Ty::U32, Ty::U64, Ty::Bool, Ty::Char, Ty::Str, Ty::Addr, Ty::Void, Ty::Never, Ty::F64];
/// In a task type's number: it's a thread's (thread f(...)).
const THREAD: u32 = 1 << 16;
/// With THREAD: a list of threads (`thread int[]`). Like a task it can't
/// be copied or passed on; it can only grow, and `await` gives every
/// result at once.
const THREADS: u32 = 1 << 17;

fn pack(t: Ty) -> u32 {
    match t {
        Ty::Struct(id) => 0x8000 | id as u32,
        Ty::Enum(id) => 0x4000 | id as u32,
        Ty::List(i) => 0x2000 | i as u32,
        _ => TASK_OF.iter().position(|&x| x == t).unwrap_or(12) as u32,
    }
}

fn unpack(p: u32) -> Ty {
    let p = p & 0xFFFF;
    if p & 0x8000 != 0 {
        Ty::Struct((p & 0x7FFF) as u16)
    } else if p & 0x4000 != 0 {
        Ty::Enum((p & 0x3FFF) as u16)
    } else if p & 0x2000 != 0 {
        Ty::List((p & 0x1FFF) as u16)
    } else {
        TASK_OF[p as usize]
    }
}

/// Names of task types ("task int", "thread Point", "thread string[]"),
/// made once each.
static TASK_NAMES: std::sync::RwLock<Vec<(u32, &'static str)>> = std::sync::RwLock::new(Vec::new());

impl Ty {
    /// The type of a task that gives back `t`.
    pub fn task_of(t: Ty) -> Ty {
        Ty::Task(pack(t))
    }
    /// What a task gives back (Never for other types).
    pub fn task_result(self) -> Ty {
        match self {
            Ty::Task(i) => unpack(i),
            _ => Ty::Never,
        }
    }
    pub fn is_task(self) -> bool {
        matches!(self, Ty::Task(_))
    }
    /// The handle of a thread that gives back `t` (a task type with the
    /// THREAD bit: awaited and checked like one).
    pub fn thread_of(t: Ty) -> Ty {
        Ty::Task(pack(t) | THREAD)
    }
    pub fn is_thread(self) -> bool {
        matches!(self, Ty::Task(i) if i & (THREAD | THREADS) == THREAD)
    }
    /// The type of a list of threads that give back `t`.
    pub fn threads_of(t: Ty) -> Ty {
        Ty::Task(pack(t) | THREAD | THREADS)
    }
    pub fn is_threads(self) -> bool {
        matches!(self, Ty::Task(i) if i & THREADS != 0)
    }
    fn task_name(i: u32) -> &'static str {
        if let Some(&(_, n)) = TASK_NAMES.read().unwrap().iter().find(|e| e.0 == i) {
            return n;
        }
        let what = match unpack(i) {
            Ty::Void | Ty::Never => String::new(),
            t => format!(" {}", t.name()),
        };
        let name = if i & THREADS != 0 {
            format!("thread{}[]", what)
        } else if i & THREAD != 0 {
            format!("thread{}", what)
        } else {
            format!("task{}", what)
        };
        let name: &'static str = Box::leak(name.into_boxed_str());
        TASK_NAMES.write().unwrap().push((i, name));
        name
    }
    /// The list type of `t`, if there can be one. After LIST_OF come lists
    /// of structs, List(11 + struct id), then from ENUM_LISTS lists of enums.
    pub fn list_of(t: Ty) -> Option<Ty> {
        match t {
            Ty::Struct(id) => (LIST_OF.len() + (id as usize) < ENUM_LISTS as usize).then(|| Ty::List((id as usize + LIST_OF.len()) as u16)),
            Ty::Enum(id) => ((ENUM_LISTS as usize + id as usize) < NESTED_LISTS as usize).then(|| Ty::List(ENUM_LISTS + id)),
            Ty::List(_) => Ty::nested(t, false),
            _ => LIST_OF.iter().position(|&x| x == t).map(|i| Ty::List(i as u16)),
        }
    }
    /// `t?`: maybe a t, or none. It's a list of at most one t (so it's
    /// copied, freed and compared like one), marked as optional.
    pub fn opt_of(t: Ty) -> Option<Ty> {
        if t.is_opt() || matches!(t, Ty::Void | Ty::Never | Ty::Addr) || t.is_task() {
            return None;
        }
        Ty::nested(t, true)
    }
    pub fn is_opt(self) -> bool {
        matches!(self, Ty::List(i) if i >= NESTED_LISTS && NESTED.read().unwrap()[(i - NESTED_LISTS) as usize].2)
    }
    /// The list type (from NESTED_LISTS) of item t, optional or not: its
    /// entry made once (its name made before taking the table: making it
    /// may read it).
    fn nested(t: Ty, opt: bool) -> Option<Ty> {
        if let Some(p) = NESTED.read().unwrap().iter().position(|e| e.0 == t && e.2 == opt) {
            return Some(Ty::List(NESTED_LISTS + p as u16));
        }
        let name = if opt { format!("{}?", t.name()) } else { format!("{}[]", t.name()) };
        let name: &'static str = Box::leak(name.into_boxed_str());
        let mut n = NESTED.write().unwrap();
        if let Some(p) = n.iter().position(|e| e.0 == t && e.2 == opt) {
            return Some(Ty::List(NESTED_LISTS + p as u16));
        }
        if NESTED_LISTS as usize + n.len() >= 0x2000 {
            return None;
        }
        n.push((t, name, opt));
        Some(Ty::List(NESTED_LISTS + (n.len() - 1) as u16))
    }
    /// What a list holds (Never for other types).
    pub fn elem(self) -> Ty {
        match self {
            Ty::List(i) if (i as usize) < LIST_OF.len() => LIST_OF[i as usize],
            Ty::List(i) if i >= NESTED_LISTS => NESTED.read().unwrap()[(i - NESTED_LISTS) as usize].0,
            Ty::List(i) if i >= ENUM_LISTS => Ty::Enum(i - ENUM_LISTS),
            Ty::List(i) => Ty::Struct((i as usize - LIST_OF.len()) as u16),
            Ty::Task(i) if i & THREADS != 0 => Ty::Task(i & !THREADS),
            _ => Ty::Never,
        }
    }
    /// A list of enums: which enum.
    pub fn enum_items(self) -> Option<u16> {
        match self.elem() {
            Ty::Enum(id) if self.is_list() => Some(id),
            _ => None,
        }
    }
    pub fn is_list(self) -> bool {
        matches!(self, Ty::List(_))
    }
    /// A list of lists: the lists it holds (each one its own).
    pub fn list_items(self) -> Option<Ty> {
        match self.elem() {
            t @ Ty::List(_) if self.is_list() && !self.is_opt() => Some(t),
            _ => None,
        }
    }
    /// A list of structs: each item is a struct it owns.
    pub fn struct_items(self) -> Option<u16> {
        match self.elem() {
            Ty::Struct(id) if self.is_list() => Some(id),
            _ => None,
        }
    }
    /// Bytes one item of a list takes (lists are packed: a byte[] item is
    /// one byte).
    pub fn elem_size(self) -> i32 {
        item_size(self.elem())
    }
    pub fn is_struct(self) -> bool {
        matches!(self, Ty::Struct(_))
    }
    pub fn is_enum(self) -> bool {
        matches!(self, Ty::Enum(_))
    }
    pub fn name(self) -> &'static str {
        match self {
            Ty::Struct(i) => STRUCTS.read().unwrap()[i as usize].name,
            Ty::Enum(i) => ENUMS.read().unwrap()[i as usize].name,
            Ty::Task(i) => Ty::task_name(i),
            Ty::List(i) if (i as usize) < LIST_NAMES.len() => LIST_NAMES[i as usize],
            Ty::List(i) if i >= NESTED_LISTS => NESTED.read().unwrap()[(i - NESTED_LISTS) as usize].1,
            Ty::List(i) if i >= ENUM_LISTS => ENUMS.read().unwrap()[(i - ENUM_LISTS) as usize].list_name,
            Ty::List(i) => STRUCTS.read().unwrap()[i as usize - LIST_NAMES.len()].list_name,
            Ty::I16 => "int.short",
            Ty::I32 => "int",
            Ty::I64 => "int.long",
            Ty::U8 => "byte",
            Ty::U16 => "unsigned int.short",
            Ty::U32 => "unsigned int",
            Ty::U64 => "unsigned int.long",
            Ty::Bool => "bool",
            Ty::Char => "char",
            Ty::Str => "string",
            Ty::Addr => "address",
            Ty::Void => "nothing",
            Ty::Never => "never",
            Ty::F64 => "double",
        }
    }
    pub fn is_int(self) -> bool {
        matches!(self, Ty::I16 | Ty::I32 | Ty::I64 | Ty::U8 | Ty::U16 | Ty::U32 | Ty::U64)
    }
    pub fn is_signed(self) -> bool {
        matches!(self, Ty::I16 | Ty::I32 | Ty::I64)
    }
    pub fn bits(self) -> u32 {
        match self {
            Ty::U8 | Ty::Bool | Ty::Enum(_) => 8,
            Ty::I16 | Ty::U16 => 16,
            Ty::I32 | Ty::U32 | Ty::Char => 32,
            _ => 64,
        }
    }
    pub fn min(self) -> i128 {
        if self.is_signed() {
            -(1i128 << (self.bits() - 1))
        } else {
            0
        }
    }
    pub fn max(self) -> i128 {
        if self.is_signed() {
            (1i128 << (self.bits() - 1)) - 1
        } else if self == Ty::Char {
            0x10FFFF
        } else {
            (1i128 << self.bits()) - 1
        }
    }
    /// 8-byte stack slots a value of this type takes.
    pub fn slots(self) -> u32 {
        match self {
            Ty::Str => 2,
            Ty::Void | Ty::Never => 0,
            _ => 1,
        }
    }
}

pub type FuncId = usize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VarKey {
    Local(u32),
    Global(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VarRef {
    pub key: VarKey,
    pub ver: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalKind {
    Normal,
    Param(u32),
    MutParam(u32),
    LoopVar,
    /// a `for x in list` item that borrows the list's string or struct
    /// instead of copying it: nothing in the loop changes either
    Borrowed,
}

#[derive(Clone, Debug)]
pub struct Var {
    pub name: String,
    pub decl_block: u32,
    /// Type of each version (a `:=` replacement makes a new version).
    pub vers: Vec<Ty>,
    /// Replaced from another block: its current spot is tracked at run time.
    pub dynamic: bool,
    pub kind: LocalKind,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct Func {
    pub name: String,
    pub params: Vec<(Ty, bool)>,
    pub ret: Ty,
    pub locals: Vec<Var>,
    pub body: Vec<Stmt>,
    pub span: Span,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Place {
    Var(VarRef),
    /// Through a `mut` parameter (the slot holds the caller's address).
    Deref(VarRef),
}

impl Place {
    pub fn var(&self) -> VarRef {
        match self {
            Place::Var(v) | Place::Deref(v) => *v,
        }
    }
}

/// One step from a value inward: a struct field (by index) or a list item.
#[derive(Clone, Debug)]
pub enum Step {
    Field(u16),
    Item(Box<Expr>),
}

/// Where a value that a statement changes lives: a variable, or something
/// reached from it, like `p.items` or `ps[i].name`.
#[derive(Clone, Debug)]
pub struct Slot {
    pub root: Place,
    pub path: Vec<Step>,
    /// For "this index is outside the list" on the way.
    pub span: Span,
}

impl Slot {
    /// The type of what the slot holds, given the variable's type.
    pub fn ty(&self, root_ty: Ty) -> Ty {
        let mut t = root_ty;
        for st in &self.path {
            t = match (st, t) {
                (Step::Field(i), Ty::Struct(id)) => struct_def(id).fields[*i as usize].ty,
                (Step::Item(_), t) => t.elem(),
                _ => Ty::Never,
            };
        }
        t
    }
    /// The list item indexes on the way.
    pub fn indexes(&self) -> impl Iterator<Item = &Expr> {
        self.path.iter().filter_map(|s| match s {
            Step::Item(e) => Some(&**e),
            Step::Field(_) => None,
        })
    }
}

#[derive(Clone, Debug)]
pub struct Expr {
    pub kind: EK,
    pub ty: Ty,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum Piece {
    Text(String),
    Val(Expr),
}

#[derive(Clone, Debug)]
pub enum Arg {
    Val(Expr),
    Ref(Place, Span),
}

#[derive(Clone, Debug)]
pub enum EK {
    Int(i128),
    /// a double constant, as its bits
    Float(u64),
    Bool(bool),
    Str(String),
    Load(Place),
    Unary(UnOp, Box<Expr>),
    /// Operands already have the same type (except shifts: right is u64).
    Binary(BinOp, Box<Expr>, Box<Expr>),
    /// Convert the inner value to `self.ty`.
    Cast(Box<Expr>),
    Call(FuncId, Vec<Arg>),
    StrLen(Box<Expr>),
    StrEq(Box<Expr>, Box<Expr>),
    /// `s[i]`: letter i of a string (i is an int.long)
    StrAt(Box<Expr>, Box<Expr>),
    /// `x.value` of an optional (`int?`): its value, or the program stops
    OptValue(Box<Expr>),
    /// `x.or(d)` of an optional: its value, or d when it's none
    OptOr(Box<Expr>, Box<Expr>),
    /// The letter starting at byte `at` (an int.long) of a string: how
    /// `for c in s` reads it, with StrNext, where it is
    StrDecode(Box<Expr>, Box<Expr>),
    /// The first byte after `at` (an int.long, -1 for the start) where a
    /// letter starts, or the string's length
    StrNext(Box<Expr>, Box<Expr>),
    /// `random(a, b)`: both int.long; the type is a's and b's
    RandRange(Box<Expr>, Box<Expr>),
    /// `s.upper()`, `xs.join(", ")` and friends: the value first, then
    /// the arguments; each is one runtime routine.
    Method(Meth, Vec<Expr>),
    /// Builds a new string from pieces.
    Concat(Vec<Piece>),
    Address(Place),
    /// `input(prompt, x)` reads into x and gives back a bool (false at the
    /// end of input); with no place, `input(prompt)` gives back the line
    Input { prompt: Vec<Piece>, place: Option<Place>, secret: bool },
    Exit(Box<Expr>),
    /// A file builtin; its values are strings (the path first)
    File(FileOp, Vec<Expr>),
    /// `key()` / `key(ms)`: the next key pressed (the value is the ms to
    /// wait, -1 for as long as it takes)
    Key(Box<Expr>),
    /// Calling an `async fn`: starts a task, gives its handle.
    Spawn(FuncId, Vec<Arg>),
    /// `thread f(...)`: starts f on another core, gives the thread's handle
    /// (awaited, tested with .done and dropped like a task's)
    Thread(FuncId, Vec<Arg>),
    /// `await t`: takes the handle out of the variable (leaving 0) and waits
    /// for the task's result.
    Await(Place),
    /// `await ts` for a list of threads: a list of what each gave back
    /// (the variable is left an empty list).
    AwaitAll(Place),
    /// `t.done`
    TaskDone(Place),
    /// `wait(...)`: the value is nanoseconds, milliseconds or (a double)
    /// milliseconds.
    Wait(Box<Expr>, WaitIn),
    /// `clock()`: nanoseconds since the program started.
    Clock,
    /// `[a, b, c]` (items already have the item type)
    ListLit(Vec<Expr>),
    /// `list[i]` (the index is an int.long); a string item is borrowed
    Index(Box<Expr>, Box<Expr>),
    ListLen(Box<Expr>),
    /// `Point(x: 1, y: 2)`: one value per field, in field order
    StructNew(u16, Vec<Expr>),
    /// `p.x` (the number is the field's index); a string field is borrowed
    Field(Box<Expr>, u16),
    /// `list.pop()`: takes the last item out
    ListPop(Slot),
    /// `args`: what the program was started with (a borrowed string[])
    Args,
    /// `list.remove(i)`: takes item i out
    ListRemove(Slot, Box<Expr>),
    /// `int("42")`: the number written in a string (stops the program if
    /// it isn't one, or doesn't fit `self.ty`)
    Parse(Box<Expr>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitIn {
    Ns,
    Ms,
    MsDouble,
}

/// The file builtins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileOp {
    /// `read_file(path)`: the whole file as a string
    Read,
    /// `write_file(path, text)`
    Write,
    /// `append_file(path, text)`
    Append,
    /// `file_exists(path)`
    Exists,
    /// `delete_file(path)`
    Delete,
}

impl FileOp {
    /// The word for it in error messages.
    pub fn verb(self) -> &'static str {
        match self {
            FileOp::Read | FileOp::Exists => "read",
            FileOp::Write | FileOp::Append => "write",
            FileOp::Delete => "delete",
        }
    }
}

/// String methods.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Meth {
    Upper,
    Lower,
    Trim,
    Contains,
    StartsWith,
    EndsWith,
    Find,
    Replace,
    Repeat,
    Split,
    Words,
    Lines,
    Chars,
    IsInt,
    IsDouble,
    // math (builtins, through the same routine-call path)
    Sqrt,
    Floor,
    Ceil,
    Round,
    AbsF,
    AbsI,
    MinF,
    MaxF,
    MinI,
    MaxI,
    MinU,
    MaxU,
    Sin,
    Cos,
    Tan,
    Atan,
    Atan2,
    Exp,
    Log,
    Log2,
    Log10,
    Pow,
    // list methods (not in ALL: those are looked up by the list's type)
    Join,
    FindInt,
    FindStr,
    // in-place sorts: numbers, chars and bools (item size, signed), strings
    Sort(u8, bool),
    SortS,
    SortF,
    /// comparing two strings: negative, 0 or positive (for < > <= >=)
    Cmp,
    /// `==` on two lists of this list type, two structs of this struct
    ListEq(u16),
    StructEq(u16),
    /// `.contains()` on a list of structs
    FindStruct(u16),
    /// in a list of lists (its list number)
    FindNested(u16),
    /// `s.slice(from, to)`
    Slice,
    /// `xs.slice(from, to)` for this list type
    ListSlice(u16),
    ListRepeat(u16),
    /// `xs.reverse()` for this item size
    Reverse(u8),
    /// `{x:.2}`: a double with this many decimals; `{x:8}`: a string made
    /// at least this wide (width, align 1 left 2 right 3 middle, zeros)
    FmtFixed,
    Pad,
    /// `xs.sort_by(field)` on a list of this struct, by this field
    SortBy(u16, u16),
    /// `random()`, `seed(n)`, `xs.shuffle()` (for this item size)
    RandDouble,
    Seed,
    Shuffle(u8),
    /// `term.run(cmd)`; the prelude's `term.run` keeps the output with
    /// these two
    TermRun,
    TermCapture,
    TermCode,
    /// `cores()`: how many cores the program may run on
    Cores,
    /// `sys(n, ...)`: a Linux system call
    Sys,
    /// `win("dll.Name", ...)`: a Windows function (see win_name), with how
    /// many arguments; `win_function(...)`: its address
    Win(u16, u8),
    WinFn(u16),
    /// `memory(xs)`: where a list's items are
    Memory,
}

/// The DLL functions `win()` calls, by number ("user32.CreateWindowExW").
static WIN_NAMES: std::sync::RwLock<Vec<&'static str>> = std::sync::RwLock::new(Vec::new());

/// The number of a DLL function's name (the same name, the same number).
pub fn win_id(name: &str) -> u16 {
    if let Some(i) = WIN_NAMES.read().unwrap().iter().position(|&n| n == name) {
        return i as u16;
    }
    let mut w = WIN_NAMES.write().unwrap();
    w.push(Box::leak(name.to_string().into_boxed_str()));
    (w.len() - 1) as u16
}

pub fn win_name(id: u16) -> &'static str {
    WIN_NAMES.read().unwrap()[id as usize]
}

impl Meth {
    /// (name, parameter types, result type)
    pub const ALL: [(Meth, &'static str, &'static [Ty], Ty); 16] = [
        (Meth::Upper, "upper", &[], Ty::Str),
        (Meth::Lower, "lower", &[], Ty::Str),
        (Meth::Trim, "trim", &[], Ty::Str),
        (Meth::Contains, "contains", &[Ty::Str], Ty::Bool),
        (Meth::StartsWith, "starts_with", &[Ty::Str], Ty::Bool),
        (Meth::EndsWith, "ends_with", &[Ty::Str], Ty::Bool),
        (Meth::Find, "find", &[Ty::Str], Ty::I32),
        (Meth::Replace, "replace", &[Ty::Str, Ty::Str], Ty::Str),
        (Meth::Repeat, "repeat", &[Ty::I64], Ty::Str),
        (Meth::Split, "split", &[Ty::Str], STR_LIST),
        (Meth::Words, "words", &[], STR_LIST),
        (Meth::Lines, "lines", &[], STR_LIST),
        (Meth::Chars, "chars", &[], CHAR_LIST),
        (Meth::IsInt, "is_int", &[], Ty::Bool),
        (Meth::IsDouble, "is_double", &[], Ty::Bool),
        (Meth::Slice, "slice", &[Ty::I64, Ty::I64], Ty::Str),
    ];
    /// The runtime routine that does it.
    pub fn rt(self) -> crate::codegen::Rt {
        use crate::codegen::Rt;
        match self {
            Meth::Upper => Rt::StrUpper,
            Meth::Lower => Rt::StrLower,
            Meth::Trim => Rt::StrTrim,
            Meth::Contains => Rt::StrContains,
            Meth::StartsWith => Rt::StrStarts,
            Meth::EndsWith => Rt::StrEnds,
            Meth::Find => Rt::StrFind,
            Meth::Replace => Rt::StrReplace,
            Meth::Repeat => Rt::StrRepeat,
            Meth::Split => Rt::StrSplit,
            Meth::Words => Rt::StrWords,
            Meth::Lines => Rt::StrLines,
            Meth::Chars => Rt::StrToChars,
            Meth::IsInt => Rt::StrIsInt,
            Meth::IsDouble => Rt::StrIsDouble,
            Meth::Sqrt => Rt::MSqrt,
            Meth::Floor => Rt::MFloor,
            Meth::Ceil => Rt::MCeil,
            Meth::Round => Rt::MRound,
            Meth::AbsF => Rt::MAbsF,
            Meth::AbsI => Rt::MAbsI,
            Meth::MinF => Rt::MMinF,
            Meth::MaxF => Rt::MMaxF,
            Meth::MinI => Rt::MMinI,
            Meth::MaxI => Rt::MMaxI,
            Meth::MinU => Rt::MMinU,
            Meth::MaxU => Rt::MMaxU,
            Meth::Sin => Rt::MSin,
            Meth::Cos => Rt::MCos,
            Meth::Tan => Rt::MTan,
            Meth::Atan => Rt::MAtan,
            Meth::Atan2 => Rt::MAtan2,
            Meth::Exp => Rt::MExp,
            Meth::Log => Rt::MLog,
            Meth::Log2 => Rt::MLog2,
            Meth::Log10 => Rt::MLog10,
            Meth::Pow => Rt::MPow,
            Meth::Join => Rt::ListJoin,
            Meth::FindInt => Rt::ListFindInt,
            Meth::FindStr => Rt::ListFindStr,
            Meth::Sort(size, signed) => Rt::ListSort(size, signed),
            Meth::SortS => Rt::ListSortS,
            Meth::SortF => Rt::ListSortF,
            Meth::Cmp => Rt::StrCmp,
            Meth::ListEq(i) => Rt::ListEq(i),
            Meth::StructEq(id) => Rt::StructEq(id),
            Meth::FindStruct(id) => Rt::ListFindStruct(id),
            Meth::FindNested(li) => Rt::ListFindNested(li),
            Meth::Slice => Rt::StrSlice,
            Meth::ListSlice(i) => Rt::ListSlice(i),
            Meth::ListRepeat(i) => Rt::ListRepeat(i),
            Meth::Reverse(size) => Rt::ListReverse(size),
            Meth::SortBy(id, f) => Rt::ListSortBy(id, f),
            Meth::FmtFixed => Rt::FmtFixed,
            Meth::Pad => Rt::StrPad,
            Meth::RandDouble => Rt::RandDouble,
            Meth::Seed => Rt::RandSeed,
            Meth::Shuffle(size) => Rt::ListShuffle(size),
            Meth::TermRun => Rt::TermRun,
            Meth::TermCapture => Rt::TermCapture,
            Meth::TermCode => Rt::TermCode,
            Meth::Cores => Rt::Cores,
            Meth::Sys => Rt::Sys,
            Meth::Win(id, n) => Rt::Win(id, n),
            Meth::WinFn(id) => Rt::WinFn(id),
            Meth::Memory => Rt::Memory,
        }
    }
}

#[derive(Clone, Debug)]
pub enum Pat {
    Int(i128),
    Range(i128, i128),
    Str(String),
    Cond(Expr),
}

#[derive(Clone, Debug)]
pub struct Case {
    pub pats: Vec<Pat>,
    pub body: Vec<Stmt>,
    pub falls: bool,
}

#[derive(Clone, Debug)]
pub enum Stmt {
    Decl(VarRef, Expr),
    Replace(VarRef, Expr),
    Assign(Place, Expr, Span),
    /// `+=` etc. The value has the place's type.
    OpAssign(Place, BinOp, Expr, Span),
    IncDec(Place, bool, Span),
    Expr(Expr),
    If(Vec<(Expr, Vec<Stmt>)>, Option<Vec<Stmt>>),
    While(Expr, Vec<Stmt>),
    /// `fits`: lists whose length nothing in the body can change while the
    /// loop runs from 0 (or more) to their length, so `xs[var]` is always
    /// inside and needs no check
    For { var: VarRef, ty: Ty, start: Expr, end: Expr, inclusive: bool, body: Vec<Stmt>, fits: Vec<VarKey> },
    Switch { subject: Option<Expr>, cases: Vec<Case>, default: Option<Vec<Stmt>> },
    Break,
    Continue,
    Return(Option<Expr>),
    Destroy(VarRef, Ty, Span),
    Print(Vec<Piece>),
    /// `x.f = v`, `xs[i] = v`, `p.items[0].name op= v` (the path isn't empty)
    SetField { at: Slot, op: Option<BinOp>, value: Expr, span: Span },
    /// `list.add(v)`
    ListAdd(Slot, Expr),
    /// `list.clear()`
    ListClear(Slot),
    /// `list.insert(i, v)`
    ListInsert { list: Slot, index: Expr, value: Expr, span: Span },
    /// `assert(cond, ...)`: if cond is false, write the text (the whole
    /// error, with its place) to stderr and stop with code 1
    Assert(Expr, Vec<Piece>),
}

pub struct Program {
    pub funcs: Vec<Func>,
    pub main: FuncId,
    pub globals: Vec<Var>,
    /// Every string literal is valid UTF-8 already; true if any is non-ASCII
    /// or a string can come from input (Windows console needs UTF-16 then).
    pub unicode_output: bool,
    /// clear(), cursor(), color(), hide_cursor() are used: the terminal is
    /// put back (colors, cursor) when the program ends
    pub screen: bool,
}

/// `s += ...` (and `s = s + ...`): an assignment to a string variable of its
/// own string with more added, where nothing added reads it. Gives what's
/// added: the backends append it to the string where it is (its block has
/// room to spare, or grows by doubling) instead of copying it every time.
pub fn self_append<'e>(p: &Place, e: &'e Expr) -> Option<&'e [Piece]> {
    let EK::Concat(ps) = &e.kind else { return None };
    let (Piece::Val(first), rest) = ps.split_first()? else { return None };
    let EK::Load(q) = &first.kind else { return None };
    if q != p || rest.iter().any(|x| matches!(x, Piece::Val(v) if crate::effects::mentions(v, p.var().key))) {
        return None;
    }
    Some(rest)
}
