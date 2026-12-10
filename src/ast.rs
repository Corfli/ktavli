// Syntax tree produced by the parser.

use crate::diag::Span;

#[derive(Clone, Debug)]
pub struct FileAst {
    pub items: Vec<Item>,
    /// Top-level statements (only run in the file you build).
    pub top: Vec<Stmt>,
}

#[derive(Clone, Debug)]
pub enum Item {
    Fn(FnDecl),
    Include { path: String, span: Span },
    Const(ConstDecl),
    Struct(StructDecl),
    Enum(EnumDecl),
}

/// `enum Dir { up, down, left, right }`
#[derive(Clone, Debug)]
pub struct EnumDecl {
    pub name: String,
    pub span: Span,
    pub members: Vec<(String, Span)>,
}

#[derive(Clone, Debug)]
pub struct StructDecl {
    pub name: String,
    pub span: Span,
    pub fields: Vec<FieldDecl>,
}

#[derive(Clone, Debug)]
pub struct FieldDecl {
    pub name: String,
    pub span: Span,
    pub ty: TypeSyn,
    pub default: Option<Expr>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Vis {
    Glob,
    Priv,
}

#[derive(Clone, Debug)]
pub struct FnDecl {
    pub name: String,
    pub name_span: Span,
    /// `fn Point.move(mut self, ...)`: a method of that struct; `self` is
    /// the first parameter
    pub recv: Option<Recv>,
    pub vis: Vis,
    /// `async fn`: calling it starts a task.
    pub is_async: bool,
    pub params: Vec<Param>,
    pub ret: Option<TypeSyn>,
    pub body: Block,
}

#[derive(Clone, Debug)]
pub struct Recv {
    pub name: String,
    pub span: Span,
    /// `mut self`: the method can change the struct's fields
    pub is_mut: bool,
}

#[derive(Clone, Debug)]
pub struct Param {
    pub name: String,
    pub span: Span,
    pub ty: TypeSyn,
    pub is_mut: bool,
    pub default: Option<Expr>,
}

#[derive(Clone, Debug)]
pub struct ConstDecl {
    pub name: String,
    pub span: Span,
    pub vis: Vis,
    pub ty: Option<TypeSyn>,
    pub value: Expr,
}

#[derive(Clone, Debug)]
pub struct TypeSyn {
    pub unsigned: bool,
    pub name: String,
    pub sub: Option<String>,
    /// `int[]`: a list of the type (1), `int[][]` a list of those (2)...
    pub lists: u8,
    /// `int?`: maybe one, or none (after the lists: `int[]?`, a list or
    /// none); `item_optional` before them: `int?[]`, a list of `int?`
    pub optional: bool,
    pub item_optional: bool,
    /// `thread int[]`: a list of threads that give back the type
    pub thread: bool,
    pub span: Span,
}

impl TypeSyn {
    pub fn text(&self) -> String {
        let mut s = String::new();
        if self.thread {
            s.push_str("thread ");
        }
        if self.unsigned {
            s.push_str("unsigned ");
        }
        s.push_str(&self.name);
        if let Some(sub) = &self.sub {
            s.push('.');
            s.push_str(sub);
        }
        if self.item_optional {
            s.push('?');
        }
        for _ in 0..self.lists {
            s.push_str("[]");
        }
        if self.optional {
            s.push('?');
        }
        s
    }
}

#[derive(Clone, Debug)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct Stmt {
    pub kind: StmtKind,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum StmtKind {
    /// `[type] name := value` or `type name`
    Decl { ty: Option<TypeSyn>, name: String, name_span: Span, value: Option<Expr> },
    /// `target = value` or `target op= value`
    Assign { target: Expr, op: Option<BinOp>, value: Expr },
    IncDec { target: Expr, inc: bool },
    Expr(Expr),
    If { arms: Vec<(Expr, Block)>, els: Option<Block> },
    While { cond: Expr, body: Block },
    For { var: String, var_span: Span, start: Expr, end: Expr, inclusive: bool, body: Block },
    /// `for x in list { }` or `for i, x in list { }`
    ForEach { index: Option<(String, Span)>, var: String, var_span: Span, list: Expr, body: Block },
    Switch { subject: Option<Expr>, cases: Vec<Case>, default: Option<Block> },
    Break,
    Continue,
    Fallthrough,
    Return(Option<Expr>),
}

#[derive(Clone, Debug)]
pub struct Case {
    pub pats: Vec<CasePat>,
    pub body: Block,
}

#[derive(Clone, Debug)]
pub enum CasePat {
    Value(Expr),
    Range(Expr, Expr),
}

#[derive(Clone, Debug)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum StrPart {
    Text(String),
    Expr(Expr, Option<crate::lexer::Fmt>),
}

#[derive(Clone, Debug)]
pub enum ExprKind {
    Int(u128),
    Float(String),
    Char(u32),
    Bool(bool),
    Str(Vec<StrPart>),
    Ident(String),
    Unary(UnOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    Call(Box<Expr>, Vec<Arg>),
    Field(Box<Expr>, String, Span),
    Await(Box<Expr>),
    /// `thread f(a, b)`: f on another core (the call)
    Thread(Box<Expr>),
    /// `unsafe sys(...)`: lets the expression use what can break the
    /// program (sys, win, memory)
    Unsafe(Box<Expr>),
    /// `[a, b, c]`
    List(Vec<Expr>),
    /// `list[i]`
    Index(Box<Expr>, Box<Expr>),
    /// `unsigned int...` written where a value was expected (used for casts)
    Type(TypeSyn),
}

#[derive(Clone, Debug)]
pub struct Arg {
    pub name: Option<(String, Span)>,
    pub value: Expr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Not,
    BitNot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Shl,
    Shr,
    BitAnd,
    BitOr,
    BitXor,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

impl BinOp {
    pub fn text(self) -> &'static str {
        match self {
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Rem => "%",
            BinOp::Shl => "<<",
            BinOp::Shr => ">>",
            BinOp::BitAnd => "&",
            BinOp::BitOr => "|",
            BinOp::BitXor => "^",
            BinOp::Eq => "==",
            BinOp::Ne => "!=",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            BinOp::And => "and",
            BinOp::Or => "or",
        }
    }
    pub fn is_compare(self) -> bool {
        matches!(self, BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge)
    }
}
