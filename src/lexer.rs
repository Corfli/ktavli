// Turns source text into tokens. Newlines end statements (Go-style rules),
// strings carry their {interpolation} pieces, `include` reads a raw path.

use crate::diag::{Diag, Span};

#[derive(Clone, Debug, PartialEq)]
pub enum StrPiece {
    Text(String),
    /// Source of an `{expr}` and the byte offset where it starts in the
    /// file, and the format after a `:` (`{x:.2}`).
    Expr(String, usize, Option<Fmt>),
}

/// How a value in a string is laid out: `{x:<8}`, `{x:05}`, `{x:.2}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fmt {
    /// 0 the type's own (numbers right, the rest left), 1 `<` left,
    /// 2 `>` right, 3 `^` in the middle
    pub align: u8,
    /// `0`: fill with zeros (after a minus sign) instead of spaces
    pub zero: bool,
    /// at least this many letters (0: no minimum)
    pub width: u16,
    /// this many digits after the point
    pub prec: Option<u8>,
}

/// `[<>^][0][width][.decimals]`
fn parse_fmt(s: &str) -> Option<Fmt> {
    let mut b = s.as_bytes();
    let mut f = Fmt { align: 0, zero: false, width: 0, prec: None };
    if let Some(&c) = b.first() {
        f.align = match c {
            b'<' => 1,
            b'>' => 2,
            b'^' => 3,
            _ => 0,
        };
        if f.align != 0 {
            b = &b[1..];
        }
    }
    if b.first() == Some(&b'0') {
        f.zero = true;
        b = &b[1..];
    }
    let digits = |b: &[u8]| b.iter().take_while(|c| c.is_ascii_digit()).count();
    let n = digits(b);
    if n > 0 {
        f.width = std::str::from_utf8(&b[..n]).ok()?.parse().ok().filter(|&w: &u16| w <= 1000)?;
        b = &b[n..];
    }
    if b.first() == Some(&b'.') {
        let n = digits(&b[1..]);
        if n == 0 {
            return None;
        }
        f.prec = Some(std::str::from_utf8(&b[1..1 + n]).ok()?.parse().ok().filter(|&p: &u8| p <= 17)?);
        b = &b[1 + n..];
    }
    if !b.is_empty() || (f.width == 0 && f.prec.is_none()) {
        return None;
    }
    Some(f)
}

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Ident(String),
    Int(u128),
    Float(String),
    Char(u32),
    Str(Vec<StrPiece>),
    Path(String),
    // keywords
    Fn,
    Glob,
    Priv,
    Include,
    Const,
    Struct,
    Enum,
    If,
    Else,
    While,
    For,
    In,
    To,
    Break,
    Continue,
    Return,
    Switch,
    Case,
    Default,
    Fallthrough,
    True,
    False,
    And,
    Or,
    Not,
    Mut,
    Unsigned,
    Async,
    Await,
    // punctuation
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Dot,
    DotDot,
    Colon,
    /// `int?`: maybe an int, or none
    Question,
    Semi,
    Arrow,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    PlusPlus,
    MinusMinus,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    PercentEq,
    AmpEq,
    PipeEq,
    CaretEq,
    ShlEq,
    ShrEq,
    Assign,
    Declare,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    AndAnd,
    OrOr,
    Bang,
    Amp,
    Pipe,
    Caret,
    Tilde,
    Shl,
    Shr,
    Newline,
    Eof,
}

impl Tok {
    pub fn describe(&self) -> String {
        match self {
            Tok::Ident(s) => format!("`{}`", s),
            Tok::Int(_) => "a number".into(),
            Tok::Float(_) => "a number".into(),
            Tok::Char(_) => "a char".into(),
            Tok::Str(_) => "a string".into(),
            Tok::Path(_) => "a path".into(),
            Tok::Newline => "end of line".into(),
            Tok::Eof => "end of file".into(),
            t => format!("`{}`", punct_text(t)),
        }
    }

    /// Can this token end a statement? (a newline after it then counts)
    pub fn ends_stmt(&self) -> bool {
        matches!(
            self,
            Tok::Ident(_)
                | Tok::Int(_)
                | Tok::Float(_)
                | Tok::Char(_)
                | Tok::Str(_)
                | Tok::Path(_)
                | Tok::RParen
                | Tok::RBracket
                | Tok::RBrace
                | Tok::PlusPlus
                | Tok::MinusMinus
                | Tok::Return
                | Tok::Break
                | Tok::Continue
                | Tok::Fallthrough
                | Tok::True
                | Tok::False
        )
    }
}

pub fn punct_text(t: &Tok) -> &'static str {
    match t {
        Tok::Fn => "fn",
        Tok::Glob => "glob",
        Tok::Priv => "priv",
        Tok::Include => "include",
        Tok::Const => "const",
        Tok::Struct => "struct",
        Tok::Enum => "enum",
        Tok::If => "if",
        Tok::Else => "else",
        Tok::While => "while",
        Tok::For => "for",
        Tok::In => "in",
        Tok::To => "to",
        Tok::Break => "break",
        Tok::Continue => "continue",
        Tok::Return => "return",
        Tok::Switch => "switch",
        Tok::Case => "case",
        Tok::Default => "default",
        Tok::Fallthrough => "fallthrough",
        Tok::True => "true",
        Tok::False => "false",
        Tok::And => "and",
        Tok::Or => "or",
        Tok::Not => "not",
        Tok::Mut => "mut",
        Tok::Unsigned => "unsigned",
        Tok::Async => "async",
        Tok::Await => "await",
        Tok::LParen => "(",
        Tok::RParen => ")",
        Tok::LBrace => "{",
        Tok::RBrace => "}",
        Tok::LBracket => "[",
        Tok::RBracket => "]",
        Tok::Comma => ",",
        Tok::Dot => ".",
        Tok::DotDot => "..",
        Tok::Colon => ":",
        Tok::Question => "?",
        Tok::Semi => ";",
        Tok::Arrow => "->",
        Tok::Plus => "+",
        Tok::Minus => "-",
        Tok::Star => "*",
        Tok::Slash => "/",
        Tok::Percent => "%",
        Tok::PlusPlus => "++",
        Tok::MinusMinus => "--",
        Tok::PlusEq => "+=",
        Tok::MinusEq => "-=",
        Tok::StarEq => "*=",
        Tok::SlashEq => "/=",
        Tok::PercentEq => "%=",
        Tok::AmpEq => "&=",
        Tok::PipeEq => "|=",
        Tok::CaretEq => "^=",
        Tok::ShlEq => "<<=",
        Tok::ShrEq => ">>=",
        Tok::Assign => "=",
        Tok::Declare => ":=",
        Tok::EqEq => "==",
        Tok::NotEq => "!=",
        Tok::Lt => "<",
        Tok::Le => "<=",
        Tok::Gt => ">",
        Tok::Ge => ">=",
        Tok::AndAnd => "&&",
        Tok::OrOr => "||",
        Tok::Bang => "!",
        Tok::Amp => "&",
        Tok::Pipe => "|",
        Tok::Caret => "^",
        Tok::Tilde => "~",
        Tok::Shl => "<<",
        Tok::Shr => ">>",
        _ => "?",
    }
}

fn keyword(s: &str) -> Option<Tok> {
    Some(match s {
        "fn" => Tok::Fn,
        "glob" => Tok::Glob,
        "priv" => Tok::Priv,
        "include" | "כלול" => Tok::Include,
        "const" => Tok::Const,
        "struct" => Tok::Struct,
        "enum" => Tok::Enum,
        "if" => Tok::If,
        "else" => Tok::Else,
        "while" => Tok::While,
        "for" => Tok::For,
        "in" => Tok::In,
        "to" => Tok::To,
        "break" => Tok::Break,
        "continue" => Tok::Continue,
        "return" => Tok::Return,
        "switch" => Tok::Switch,
        "case" => Tok::Case,
        "default" => Tok::Default,
        "fallthrough" => Tok::Fallthrough,
        "true" => Tok::True,
        "false" => Tok::False,
        "and" => Tok::And,
        "or" => Tok::Or,
        "not" => Tok::Not,
        "mut" => Tok::Mut,
        "unsigned" => Tok::Unsigned,
        "async" => Tok::Async,
        "await" => Tok::Await,
        _ => return None,
    })
}

#[derive(Clone, Debug)]
pub struct Token {
    pub tok: Tok,
    pub span: Span,
}

pub struct Lexer<'a> {
    src: &'a [u8],
    text: &'a str,
    pos: usize,
    base: usize,
    file: u32,
    depth: i32,
    out: Vec<Token>,
    pub errors: Vec<Diag>,
}

impl<'a> Lexer<'a> {
    /// `base` is the offset of `text` inside the file (non-zero for {interpolations}).
    pub fn new(text: &'a str, file: u32, base: usize) -> Lexer<'a> {
        Lexer { src: text.as_bytes(), text, pos: 0, base, file, depth: 0, out: vec![], errors: vec![] }
    }

    fn span(&self, lo: usize, hi: usize) -> Span {
        Span::new(self.file, self.base + lo, self.base + hi)
    }

    fn err(&mut self, lo: usize, hi: usize, msg: impl Into<String>) {
        let sp = self.span(lo, hi);
        self.errors.push(Diag::new(sp, msg));
    }

    fn peek(&self) -> u8 {
        *self.src.get(self.pos).unwrap_or(&0)
    }
    fn peek_at(&self, n: usize) -> u8 {
        *self.src.get(self.pos + n).unwrap_or(&0)
    }

    fn push(&mut self, tok: Tok, lo: usize) {
        let sp = self.span(lo, self.pos);
        self.out.push(Token { tok, span: sp });
    }

    fn newline(&mut self, at: usize) {
        if self.depth > 0 {
            return;
        }
        if let Some(last) = self.out.last() {
            if last.tok.ends_stmt() {
                let sp = self.span(at, at + 1);
                self.out.push(Token { tok: Tok::Newline, span: sp });
            }
        }
    }

    pub fn run(mut self) -> (Vec<Token>, Vec<Diag>) {
        while self.pos < self.src.len() {
            let c = self.peek();
            let lo = self.pos;
            match c {
                b' ' | b'\t' | b'\r' => self.pos += 1,
                b'\n' => {
                    self.pos += 1;
                    self.newline(lo);
                }
                b'/' if self.peek_at(1) == b'/' => {
                    while self.pos < self.src.len() && self.peek() != b'\n' {
                        self.pos += 1;
                    }
                }
                b'/' if self.peek_at(1) == b'*' => self.block_comment(),
                b'"' => self.string(false),
                b'r' if self.peek_at(1) == b'"' => {
                    self.pos += 1;
                    self.string(true);
                }
                b'\'' => self.char_lit(),
                b'0'..=b'9' => self.number(),
                c if c == b'_' || c.is_ascii_alphabetic() || c >= 0x80 => self.ident(),
                _ => self.punct(),
            }
        }
        let end = self.src.len();
        if let Some(last) = self.out.last() {
            if last.tok.ends_stmt() {
                let sp = self.span(end, end);
                self.out.push(Token { tok: Tok::Newline, span: sp });
            }
        }
        let sp = self.span(end, end);
        self.out.push(Token { tok: Tok::Eof, span: sp });
        (self.out, self.errors)
    }

    fn block_comment(&mut self) {
        let lo = self.pos;
        self.pos += 2;
        let mut nest = 1;
        let mut saw_newline = false;
        while self.pos < self.src.len() && nest > 0 {
            if self.peek() == b'/' && self.peek_at(1) == b'*' {
                nest += 1;
                self.pos += 2;
            } else if self.peek() == b'*' && self.peek_at(1) == b'/' {
                nest -= 1;
                self.pos += 2;
            } else {
                if self.peek() == b'\n' {
                    saw_newline = true;
                }
                self.pos += 1;
            }
        }
        if nest > 0 {
            self.err(lo, lo + 2, "this /* comment is never closed with */");
        }
        if saw_newline {
            self.newline(lo);
        }
    }

    fn ident(&mut self) {
        let lo = self.pos;
        while self.pos < self.src.len() {
            let c = self.peek();
            if c == b'_' || c.is_ascii_alphanumeric() || c >= 0x80 {
                self.pos += 1;
            } else {
                break;
            }
        }
        let s = &self.text[lo..self.pos];
        if let Some(k) = keyword(s) {
            let is_include = k == Tok::Include;
            self.push(k, lo);
            if is_include {
                self.include_path();
            }
        } else {
            self.push(Tok::Ident(s.to_string()), lo);
        }
    }

    fn include_path(&mut self) {
        while self.peek() == b' ' || self.peek() == b'\t' {
            self.pos += 1;
        }
        let lo = self.pos;
        if self.peek() == b'"' {
            self.pos += 1;
            let start = self.pos;
            while self.pos < self.src.len() && self.peek() != b'"' && self.peek() != b'\n' {
                self.pos += 1;
            }
            let p = self.text[start..self.pos].to_string();
            if self.peek() == b'"' {
                self.pos += 1;
            } else {
                self.err(lo, self.pos, "this path's quote is never closed");
            }
            self.push(Tok::Path(p), lo);
            return;
        }
        while self.pos < self.src.len() {
            let c = self.peek();
            if c == b' ' || c == b'\t' || c == b'\r' || c == b'\n' || c == b';' {
                break;
            }
            if c == b'/' && self.peek_at(1) == b'/' {
                break;
            }
            self.pos += 1;
        }
        let p = self.text[lo..self.pos].to_string();
        if p.is_empty() {
            self.err(lo, lo + 1, "include needs a file, like: include game\\player.cfl");
        }
        self.push(Tok::Path(p), lo);
    }

    fn number(&mut self) {
        let lo = self.pos;
        let (radix, start) = if self.peek() == b'0' && matches!(self.peek_at(1), b'x' | b'X') {
            (16, lo + 2)
        } else if self.peek() == b'0' && matches!(self.peek_at(1), b'b' | b'B') {
            (2, lo + 2)
        } else if self.peek() == b'0' && matches!(self.peek_at(1), b'o' | b'O') {
            (8, lo + 2)
        } else {
            (10, lo)
        };
        self.pos = start;
        while self.pos < self.src.len() && (self.peek().is_ascii_alphanumeric() || self.peek() == b'_') {
            if radix == 10 && matches!(self.peek(), b'e' | b'E' | b'f') {
                break;
            }
            self.pos += 1;
        }
        let mut is_float = false;
        if radix == 10 {
            if self.peek() == b'.' && self.peek_at(1).is_ascii_digit() {
                is_float = true;
                self.pos += 1;
                while self.peek().is_ascii_digit() || self.peek() == b'_' {
                    self.pos += 1;
                }
            }
            if matches!(self.peek(), b'e' | b'E') && (self.peek_at(1).is_ascii_digit() || matches!(self.peek_at(1), b'+' | b'-')) {
                is_float = true;
                self.pos += 2;
                while self.peek().is_ascii_digit() {
                    self.pos += 1;
                }
            }
            if self.peek() == b'f' {
                is_float = true;
                self.pos += 1;
            }
        }
        let text = &self.text[lo..self.pos];
        if is_float {
            self.push(Tok::Float(text.to_string()), lo);
            return;
        }
        let digits: String = self.text[start..self.pos].chars().filter(|&c| c != '_').collect();
        let mut v: u128 = 0;
        let mut bad = digits.is_empty();
        let mut too_big = false;
        for ch in digits.chars() {
            match ch.to_digit(radix) {
                Some(d) => {
                    v = v * radix as u128 + d as u128;
                    if v > u64::MAX as u128 {
                        too_big = true;
                    }
                }
                None => bad = true,
            }
        }
        if bad {
            self.err(lo, self.pos, format!("`{}` is not a valid number", text));
        } else if too_big {
            self.err(lo, self.pos, format!("`{}` is too big; the largest number is 18446744073709551615", text));
            v = 0;
        }
        self.push(Tok::Int(v), lo);
    }

    /// Reads one escape after a backslash; returns the char or None on error.
    fn escape(&mut self) -> Option<char> {
        let lo = self.pos - 1;
        let c = self.peek();
        self.pos += 1;
        Some(match c {
            b'n' => '\n',
            b't' => '\t',
            b'r' => '\r',
            b'0' => '\0',
            b'\\' => '\\',
            b'"' => '"',
            b'\'' => '\'',
            b'{' => '{',
            b'}' => '}',
            b'x' => {
                let h = self.text.get(self.pos..self.pos + 2).unwrap_or("");
                match u8::from_str_radix(h, 16) {
                    Ok(b) if b < 0x80 => {
                        self.pos += 2;
                        b as char
                    }
                    _ => {
                        self.err(lo, self.pos, "\\x needs two hex digits below 80, like \\x41");
                        return None;
                    }
                }
            }
            b'u' => {
                if self.peek() != b'{' {
                    self.err(lo, self.pos, "write unicode escapes like \\u{05D0}");
                    return None;
                }
                let start = self.pos + 1;
                let mut end = start;
                while end < self.src.len() && self.src[end] != b'}' && end - start < 8 {
                    end += 1;
                }
                let hex = &self.text[start..end.min(self.text.len())];
                self.pos = (end + 1).min(self.src.len());
                match u32::from_str_radix(hex, 16).ok().and_then(char::from_u32) {
                    Some(ch) => ch,
                    None => {
                        self.err(lo, self.pos, format!("\\u{{{}}} is not a valid unicode character", hex));
                        return None;
                    }
                }
            }
            _ => {
                self.err(lo, self.pos, format!("unknown escape `\\{}`", c as char));
                return None;
            }
        })
    }

    fn string(&mut self, raw: bool) {
        let lo = if raw { self.pos - 1 } else { self.pos };
        self.pos += 1;
        let mut pieces: Vec<StrPiece> = vec![];
        let mut cur = String::new();
        loop {
            if self.pos >= self.src.len() || self.peek() == b'\n' {
                self.err(lo, self.pos, "this string is never closed with \"");
                break;
            }
            let c = self.peek();
            if c == b'"' {
                self.pos += 1;
                break;
            }
            if raw {
                let ch = self.text[self.pos..].chars().next().unwrap();
                cur.push(ch);
                self.pos += ch.len_utf8();
                continue;
            }
            match c {
                b'\\' => {
                    self.pos += 1;
                    if let Some(ch) = self.escape() {
                        cur.push(ch);
                    }
                }
                b'{' if self.peek_at(1) == b'{' => {
                    cur.push('{');
                    self.pos += 2;
                }
                b'}' if self.peek_at(1) == b'}' => {
                    cur.push('}');
                    self.pos += 2;
                }
                b'}' => {
                    self.err(self.pos, self.pos + 1, "a lone } in a string; write }} for a literal }");
                    self.pos += 1;
                }
                b'{' => {
                    let open = self.pos;
                    self.pos += 1;
                    let start = self.pos;
                    let mut depth = 1;
                    let mut colon = None;
                    // the first " inside: if the { is never closed, that's
                    // most likely where the string really ends ("{xs[i]")
                    let mut quote = None;
                    while self.pos < self.src.len() && self.peek() != b'\n' {
                        match self.peek() {
                            b':' if depth == 1 => colon = Some(self.pos),
                            b'{' => depth += 1,
                            b'}' => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            q @ (b'"' | b'\'') => {
                                // nested string or char inside the expression
                                if q == b'"' && quote.is_none() {
                                    quote = Some(self.pos);
                                }
                                self.pos += 1;
                                while self.pos < self.src.len() && self.peek() != q && self.peek() != b'\n' {
                                    if self.peek() == b'\\' {
                                        self.pos += 1;
                                    }
                                    self.pos += 1;
                                }
                                if self.peek() != q {
                                    // never closed either: stop before the line's end
                                    break;
                                }
                            }
                            _ => {}
                        }
                        self.pos += 1;
                    }
                    if self.peek() != b'}' {
                        match quote {
                            Some(q) => {
                                self.err(open, q, "this { in the string is never closed with }");
                                self.pos = q + 1;
                            }
                            None => self.err(open, self.pos, "this { in the string is never closed with }"),
                        }
                        break;
                    }
                    let (src, fmt) = match colon {
                        Some(c) => match parse_fmt(&self.text[c + 1..self.pos]) {
                            Some(f) => (self.text[start..c].to_string(), Some(f)),
                            None => {
                                self.err(c, self.pos, "this isn't a format; like: {x:.2} (2 decimals), {x:8} (8 wide), {x:<8}, {x:^8}, {x:08}");
                                (self.text[start..c].to_string(), None)
                            }
                        },
                        None => (self.text[start..self.pos].to_string(), None),
                    };
                    self.pos += 1;
                    if src.trim().is_empty() {
                        self.err(open, self.pos, "empty {} in a string; put a value inside, or write {{ for a literal {");
                        continue;
                    }
                    if !cur.is_empty() {
                        pieces.push(StrPiece::Text(std::mem::take(&mut cur)));
                    }
                    pieces.push(StrPiece::Expr(src, self.base + start, fmt));
                }
                _ => {
                    let ch = self.text[self.pos..].chars().next().unwrap();
                    cur.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
        if !cur.is_empty() || pieces.is_empty() {
            pieces.push(StrPiece::Text(cur));
        }
        self.push(Tok::Str(pieces), lo);
    }

    fn char_lit(&mut self) {
        let lo = self.pos;
        self.pos += 1;
        let ch = if self.peek() == b'\\' {
            self.pos += 1;
            self.escape()
        } else if self.peek() == b'\'' || self.peek() == b'\n' || self.pos >= self.src.len() {
            self.err(lo, self.pos + 1, "empty char; put one letter inside, like 'A'");
            None
        } else {
            let ch = self.text[self.pos..].chars().next().unwrap();
            self.pos += ch.len_utf8();
            Some(ch)
        };
        if self.peek() != b'\'' {
            // find the closing quote on this line for a better message
            let mut end = self.pos;
            while end < self.src.len() && self.src[end] != b'\'' && self.src[end] != b'\n' {
                end += 1;
            }
            if end < self.src.len() && self.src[end] == b'\'' {
                self.err(lo, end + 1, "a char holds exactly one letter; use \"double quotes\" for a string");
                self.pos = end + 1;
            } else {
                self.err(lo, self.pos, "this char is never closed with '");
            }
            self.push(Tok::Char(ch.map(|c| c as u32).unwrap_or(0)), lo);
            return;
        }
        self.pos += 1;
        self.push(Tok::Char(ch.map(|c| c as u32).unwrap_or(0)), lo);
    }

    fn punct(&mut self) {
        let lo = self.pos;
        let c = self.peek();
        let n = self.peek_at(1);
        let (tok, len) = match (c, n) {
            (b'(', _) => (Tok::LParen, 1),
            (b')', _) => (Tok::RParen, 1),
            (b'{', _) => (Tok::LBrace, 1),
            (b'}', _) => (Tok::RBrace, 1),
            (b'[', _) => (Tok::LBracket, 1),
            (b']', _) => (Tok::RBracket, 1),
            (b',', _) => (Tok::Comma, 1),
            (b'.', b'.') => (Tok::DotDot, 2),
            (b'.', _) => (Tok::Dot, 1),
            (b':', b'=') => (Tok::Declare, 2),
            (b':', _) => (Tok::Colon, 1),
            (b'?', _) => (Tok::Question, 1),
            (b';', _) => (Tok::Semi, 1),
            (b'-', b'>') => (Tok::Arrow, 2),
            (b'+', b'+') => (Tok::PlusPlus, 2),
            (b'-', b'-') => (Tok::MinusMinus, 2),
            (b'+', b'=') => (Tok::PlusEq, 2),
            (b'-', b'=') => (Tok::MinusEq, 2),
            (b'*', b'=') => (Tok::StarEq, 2),
            (b'/', b'=') => (Tok::SlashEq, 2),
            (b'%', b'=') => (Tok::PercentEq, 2),
            (b'&', b'=') => (Tok::AmpEq, 2),
            (b'|', b'=') => (Tok::PipeEq, 2),
            (b'^', b'=') => (Tok::CaretEq, 2),
            (b'<', b'<') if self.peek_at(2) == b'=' => (Tok::ShlEq, 3),
            (b'>', b'>') if self.peek_at(2) == b'=' => (Tok::ShrEq, 3),
            (b'+', _) => (Tok::Plus, 1),
            (b'-', _) => (Tok::Minus, 1),
            (b'*', _) => (Tok::Star, 1),
            (b'/', _) => (Tok::Slash, 1),
            (b'%', _) => (Tok::Percent, 1),
            (b'=', b'=') => (Tok::EqEq, 2),
            (b'=', _) => (Tok::Assign, 1),
            (b'!', b'=') => (Tok::NotEq, 2),
            (b'!', _) => (Tok::Bang, 1),
            (b'<', b'<') => (Tok::Shl, 2),
            (b'<', b'=') => (Tok::Le, 2),
            (b'<', _) => (Tok::Lt, 1),
            (b'>', b'>') => (Tok::Shr, 2),
            (b'>', b'=') => (Tok::Ge, 2),
            (b'>', _) => (Tok::Gt, 1),
            (b'&', b'&') => (Tok::AndAnd, 2),
            (b'&', _) => (Tok::Amp, 1),
            (b'|', b'|') => (Tok::OrOr, 2),
            (b'|', _) => (Tok::Pipe, 1),
            (b'^', _) => (Tok::Caret, 1),
            (b'~', _) => (Tok::Tilde, 1),
            _ => {
                let ch = self.text[self.pos..].chars().next().unwrap();
                self.pos += ch.len_utf8();
                self.err(lo, self.pos, format!("unexpected character `{}`", ch));
                return;
            }
        };
        self.pos += len;
        match tok {
            Tok::LParen | Tok::LBracket => self.depth += 1,
            Tok::RParen | Tok::RBracket => self.depth = (self.depth - 1).max(0),
            _ => {}
        }
        self.push(tok, lo);
    }
}
