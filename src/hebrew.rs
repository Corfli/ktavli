// The Hebrew front end. A .heb file is lexed like any other, then its words
// are turned into the tokens the parser already knows: `אם …` (+ line end) is `if … {`,
// `סוף` is `}`, `תדפיס` is `print`. Everything after the parser is shared.
//
// The same pass also writes down what each Hebrew word is in English, so a
// .heb file can be turned into plain English code (`ktavli convert`), and
// `to_hebrew` does the opposite.
//
// Blocks: a block opens with `אז` / `בצע` / `:` or at the end of its header's
// line, and ends at `סוף`, at the `אחרת` of its `אם`, at the next `מקרה` of
// its `בחר`, at the next function, or at the end of the file.

use crate::diag::{Diag, Span};
use crate::lexer::{Lexer, StrPiece, Tok, Token};

/// English name, Hebrew name. When an English name has more than one Hebrew
/// word, the first is the one `to_hebrew` writes; the others work too.
pub const NAMES: &[(&str, &str)] = &[
    // types
    ("int", "שלם"),
    ("byte", "בייט"),
    ("bool", "בוליאני"),
    ("char", "תו"),
    ("string", "מחרוזת"),
    ("double", "עשרוני"),
    ("float", "עשרוני_קצר"),
    ("address", "כתובת"),
    ("short", "קצר"),
    ("long", "ארוך"),
    ("thread", "תהליכון"),
    ("self", "עצמי"),
    ("none", "כלום"),
    ("unsafe", "לא_בטוח"),
    // built in
    ("print", "תדפיס"),
    ("print", "הדפס"),
    ("input", "קלוט"),
    ("input", "תקלוט"),
    ("exit", "סיים"),
    ("wait", "השהה"),
    ("clock", "שעון"),
    ("assert", "וודא"),
    ("assert", "ודא"),
    ("sqrt", "שורש"),
    ("abs", "ערך_מוחלט"),
    ("floor", "עגל_למטה"),
    ("ceil", "עגל_למעלה"),
    ("round", "עגל"),
    ("min", "מינימום"),
    ("max", "מקסימום"),
    ("sin", "סינוס"),
    ("cos", "קוסינוס"),
    ("tan", "טנגנס"),
    ("atan", "ארקטנגנס"),
    ("atan2", "ארקטנגנס2"),
    ("exp", "אקספוננט"),
    ("log", "לוג"),
    ("log2", "לוג2"),
    ("log10", "לוג10"),
    ("pow", "חזקה"),
    ("read_file", "קרא_קובץ"),
    ("write_file", "כתוב_קובץ"),
    ("append_file", "הוסף_לקובץ"),
    ("file_exists", "קובץ_קיים"),
    ("delete_file", "מחק_קובץ"),
    ("key", "מקש"),
    ("random", "אקראי"),
    ("seed", "זרע"),
    ("clear", "נקה"),
    ("cursor", "סמן"),
    ("color", "צבע"),
    ("hide_cursor", "הסתר_סמן"),
    ("show_cursor", "הצג_סמן"),
    ("cores", "ליבות"),
    ("sys", "מערכת"),
    ("memory", "זיכרון"),
    ("os", "מערכת_הפעלה"),
    ("args", "ארגומנטים"),
    ("timer", "טיימר"),
    ("term", "מסוף"),
    // methods and fields
    ("len", "אורך"),
    ("add", "הוסף"),
    ("pop", "שלוף"),
    ("insert", "הכנס"),
    ("remove", "הסר"),
    ("sort", "מיין"),
    ("sort_by", "מיין_לפי"),
    ("reverse", "הפוך"),
    ("shuffle", "ערבב"),
    ("join", "חבר"),
    ("contains", "מכיל"),
    ("find", "מצא"),
    ("slice", "חתוך"),
    ("repeat", "שכפל"),
    ("trim", "קצץ"),
    ("split", "פצל"),
    ("upper", "אותיות_גדולות"),
    ("lower", "אותיות_קטנות"),
    ("words", "מילים"),
    ("lines", "שורות"),
    ("chars", "תווים"),
    ("is_int", "הוא_שלם"),
    ("is_double", "הוא_עשרוני"),
    ("starts_with", "מתחיל_ב"),
    ("ends_with", "נגמר_ב"),
    ("replace", "החלף"),
    ("done", "הסתיים"),
    ("value", "ערך"),
    ("destroy", "השמד"),
    ("secret", "סודי"),
    ("run", "הרץ"),
    ("output", "פלט"),
    ("start", "התחל"),
    ("stop", "עצור"),
];

/// The English name of a Hebrew one (`תדפיס` → `print`).
pub fn en_name(he: &str) -> Option<&'static str> {
    NAMES.iter().find(|(_, h)| *h == he).map(|(e, _)| *e)
}

/// The Hebrew name of an English one (`print` → `תדפיס`).
pub fn he_name(en: &str) -> Option<&'static str> {
    NAMES.iter().find(|(e, _)| *e == en).map(|(_, h)| *h)
}

/// One-word Hebrew keywords. (`כל עוד`, `מקרה אחר`, `עד לפני`, `אז`, `בצע`,
/// `סוף` and `מ` need the words around them and are handled in `word`.)
fn keyword(w: &str) -> Option<Tok> {
    Some(match w {
        "פעולה" | "פונקציה" => Tok::Fn,
        "קבוע" => Tok::Const,
        "מבנה" => Tok::Struct,
        "אפשרויות" => Tok::Enum,
        "אם" => Tok::If,
        "אחרת" => Tok::Else,
        "עבור" | "לכל" => Tok::For,
        "בתוך" => Tok::In,
        "עד" => Tok::To,
        "צא" => Tok::Break,
        "המשך" => Tok::Continue,
        "החזר" => Tok::Return,
        "בחר" => Tok::Switch,
        "מקרה" => Tok::Case,
        "המשך_למקרה_הבא" => Tok::Fallthrough,
        "אמת" => Tok::True,
        "שקר" => Tok::False,
        "וגם" => Tok::And,
        "או" => Tok::Or,
        "לא" => Tok::Not,
        "משנה" => Tok::Mut,
        "חיובי" => Tok::Unsigned,
        "במקביל" => Tok::Async,
        "חכה" => Tok::Await,
        "פרטית" | "פרטי" => Tok::Priv,
        "ציבורית" | "ציבורי" => Tok::Glob,
        "מחזירה" | "מחזיר" => Tok::Arrow,
        _ => return None,
    })
}

/// The Hebrew for a keyword token (what `to_hebrew` writes).
pub fn he_keyword(t: &Tok) -> Option<&'static str> {
    Some(match t {
        Tok::Fn => "פעולה",
        Tok::Include => "כלול",
        Tok::Const => "קבוע",
        Tok::Struct => "מבנה",
        Tok::Enum => "אפשרויות",
        Tok::If => "אם",
        Tok::Else => "אחרת",
        Tok::While => "כל עוד",
        Tok::For => "עבור",
        Tok::In => "בתוך",
        Tok::To => "עד",
        Tok::Break => "צא",
        Tok::Continue => "המשך",
        Tok::Return => "החזר",
        Tok::Switch => "בחר",
        Tok::Case => "מקרה",
        Tok::Default => "מקרה אחר",
        Tok::Fallthrough => "המשך_למקרה_הבא",
        Tok::True => "אמת",
        Tok::False => "שקר",
        Tok::And => "וגם",
        Tok::Or => "או",
        Tok::Not => "לא",
        Tok::Mut => "משנה",
        Tok::Unsigned => "חיובי",
        Tok::Async => "במקביל",
        Tok::Await => "חכה",
        Tok::Priv => "פרטית",
        Tok::Glob => "ציבורית",
        Tok::Arrow => "מחזירה",
        _ => return None,
    })
}

/// Hebrew for an English word in a message: a keyword (`fn`, `while`), a
/// built-in name (`print`, `int`) or a brace. None for anything else.
pub fn he_word(en: &str) -> Option<&'static str> {
    let kw = match en {
        "fn" => Some(Tok::Fn),
        "include" => Some(Tok::Include),
        "const" => Some(Tok::Const),
        "struct" => Some(Tok::Struct),
        "enum" => Some(Tok::Enum),
        "if" => Some(Tok::If),
        "else" => Some(Tok::Else),
        "while" => Some(Tok::While),
        "for" => Some(Tok::For),
        "in" => Some(Tok::In),
        "to" => Some(Tok::To),
        "break" => Some(Tok::Break),
        "continue" => Some(Tok::Continue),
        "return" => Some(Tok::Return),
        "switch" => Some(Tok::Switch),
        "case" => Some(Tok::Case),
        "default" => Some(Tok::Default),
        "fallthrough" => Some(Tok::Fallthrough),
        "true" => Some(Tok::True),
        "false" => Some(Tok::False),
        "and" => Some(Tok::And),
        "or" => Some(Tok::Or),
        "not" => Some(Tok::Not),
        "mut" => Some(Tok::Mut),
        "unsigned" => Some(Tok::Unsigned),
        "async" => Some(Tok::Async),
        "await" => Some(Tok::Await),
        "priv" => Some(Tok::Priv),
        "glob" => Some(Tok::Glob),
        "->" => Some(Tok::Arrow),
        _ => None,
    };
    if let Some(k) = kw {
        return he_keyword(&k);
    }
    match en {
        "{" => Some("אז"),
        "}" => Some("סוף"),
        ".." => Some("עד לפני"),
        _ => he_name(en),
    }
}

/// What kind of block is open.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    If,
    Else,
    While,
    For,
    Fn,
    Struct,
    Enum,
    Switch,
    /// an English `{`
    Brace,
}

impl Kind {
    fn he(self) -> &'static str {
        match self {
            Kind::If | Kind::Else => "אם",
            Kind::While => "כל עוד",
            Kind::For => "עבור",
            Kind::Fn => "פעולה",
            Kind::Struct => "מבנה",
            Kind::Enum => "אפשרויות",
            Kind::Switch => "בחר",
            Kind::Brace => "{",
        }
    }
}

/// A change to the source text: bytes lo..hi become `text`.
#[derive(Clone, Debug)]
pub struct Edit {
    pub lo: usize,
    pub hi: usize,
    pub text: String,
}

struct Rw<'a> {
    /// the whole file's text (spans are offsets in it)
    file_text: &'a str,
    file: u32,
    inp: Vec<Token>,
    i: usize,
    out: Vec<Token>,
    edits: Vec<Edit>,
    errors: Vec<Diag>,
    stack: Vec<(Kind, Span)>,
    /// a header (`אם x`, `פעולה f()`) that's waiting for its block
    pending: Option<Kind>,
    /// in `עבור x מ-1`: 1 after `עבור`, 2 after the loop's name
    for_state: u8,
    /// false inside a string's {interpolation}: names only, no blocks
    blocks: bool,
}

/// The tokens a .heb file means, the English edits, and the mistakes found.
pub fn rewrite(file_text: &str, file: u32, toks: Vec<Token>) -> (Vec<Token>, Vec<Edit>, Vec<Diag>) {
    let mut rw = Rw::new(file_text, file, toks, true);
    rw.run();
    (rw.out, rw.edits, rw.errors)
}

/// For a string's `{interpolation}` in a .heb file: names and keywords only.
pub fn rewrite_snippet(file_text: &str, file: u32, toks: Vec<Token>) -> (Vec<Token>, Vec<Edit>, Vec<Diag>) {
    let mut rw = Rw::new(file_text, file, toks, false);
    rw.run();
    (rw.out, rw.edits, rw.errors)
}

fn tok(tok: Tok, span: Span) -> Token {
    Token { tok, span }
}

impl<'a> Rw<'a> {
    fn new(file_text: &'a str, file: u32, inp: Vec<Token>, blocks: bool) -> Rw<'a> {
        Rw { file_text, file, inp, i: 0, out: vec![], edits: vec![], errors: vec![], stack: vec![], pending: None, for_state: 0, blocks }
    }

    fn peek_tok(&self, n: usize) -> &Tok {
        let i = (self.i + n).min(self.inp.len() - 1);
        &self.inp[i].tok
    }
    fn peek_word(&self, n: usize) -> Option<&str> {
        match self.peek_tok(n) {
            Tok::Ident(s) => Some(s.as_str()),
            _ => None,
        }
    }
    fn span_at(&self, n: usize) -> Span {
        let i = (self.i + n).min(self.inp.len() - 1);
        self.inp[i].span
    }
    fn edit(&mut self, lo: u32, hi: u32, text: impl Into<String>) {
        self.edits.push(Edit { lo: lo as usize, hi: hi as usize, text: text.into() });
    }
    fn error(&mut self, sp: Span, msg: impl Into<String>) {
        self.errors.push(Diag::new(sp, msg));
    }
    fn line_of(&self, sp: Span) -> usize {
        let end = (sp.lo as usize).min(self.file_text.len());
        self.file_text.as_bytes()[..end].iter().filter(|&&c| c == b'\n').count() + 1
    }
    /// Where the line holding `at` starts, if only spaces come before `at` on it.
    fn line_start_before(&self, at: usize) -> Option<usize> {
        let b = self.file_text.as_bytes();
        let mut i = at.min(b.len());
        while i > 0 && (b[i - 1] == b' ' || b[i - 1] == b'\t') {
            i -= 1;
        }
        if i == 0 || b[i - 1] == b'\n' {
            Some(i)
        } else {
            None
        }
    }

    fn emit(&mut self, t: Tok, sp: Span) {
        if self.blocks {
            match t {
                Tok::If => self.pending = Some(Kind::If),
                Tok::While => self.pending = Some(Kind::While),
                Tok::For => self.pending = Some(Kind::For),
                Tok::Switch => self.pending = Some(Kind::Switch),
                Tok::Struct => self.pending = Some(Kind::Struct),
                Tok::Enum => self.pending = Some(Kind::Enum),
                Tok::Fn => self.pending = Some(Kind::Fn),
                Tok::Else => self.pending = Some(Kind::Else),
                _ => {}
            }
        }
        self.out.push(tok(t, sp));
    }

    fn open(&mut self, sp: Span) {
        let k = self.pending.take().unwrap_or(Kind::Brace);
        self.stack.push((k, sp));
        self.out.push(tok(Tok::LBrace, sp));
        self.for_state = 0;
    }

    /// Closes the top `n` blocks before the word at `sp` (so the English
    /// has its `}`s on a line of their own), then ends the line.
    fn auto_close(&mut self, n: usize, sp: Span) {
        if n == 0 {
            return;
        }
        for _ in 0..n {
            self.stack.pop();
            self.out.push(tok(Tok::RBrace, sp));
        }
        self.out.push(tok(Tok::Newline, sp));
        let at = sp.lo as usize;
        match self.line_start_before(at) {
            Some(ls) => self.edits.push(Edit { lo: ls, hi: ls, text: "}\n".repeat(n) }),
            None => self.edits.push(Edit { lo: at, hi: at, text: "} ".repeat(n) + "\n" }),
        }
    }

    /// How many open blocks to close so the top one is a `kind`, looking
    /// through only `through` kinds. None if there isn't one.
    fn depth_to(&self, kind: Kind, through: &[Kind]) -> Option<usize> {
        for (n, (k, _)) in self.stack.iter().rev().enumerate() {
            if *k == kind {
                return Some(n);
            }
            if !through.contains(k) {
                return None;
            }
        }
        None
    }

    /// Before a function, struct, enum or constant: whatever is still open
    /// (in Hebrew) ends here.
    fn close_for_item(&mut self, sp: Span) {
        if !self.blocks || self.stack.iter().any(|(k, _)| *k == Kind::Brace) {
            return;
        }
        let n = self.stack.len();
        self.auto_close(n, sp);
    }

    fn run(&mut self) {
        while self.i < self.inp.len() {
            let t = self.inp[self.i].clone();
            if !matches!(t.tok, Tok::Ident(_) | Tok::Comma) {
                self.for_state = 0;
            }
            // `פעולה f() מחזירה שלם?` + line end: the lexer drops a line end
            // after `?`, so the text says where the header's line ended
            if self.blocks
                && self.pending.is_some()
                && !matches!(self.pending, Some(Kind::Else))
                && !matches!(t.tok, Tok::Newline | Tok::LBrace | Tok::Colon | Tok::Eof)
            {
                if let Some(Token { tok: Tok::Question, span: q }) = self.out.last().cloned() {
                    let gap = self.file_text.get(q.hi as usize..t.span.lo as usize).unwrap_or("");
                    if gap.contains('\n') {
                        self.edit(q.hi, q.hi, " {");
                        self.open(q);
                    }
                }
            }
            match t.tok {
                Tok::Eof => {
                    if self.blocks && !self.stack.is_empty() {
                        let n = self.stack.len();
                        for _ in 0..n {
                            self.out.push(tok(Tok::RBrace, t.span));
                        }
                        self.out.push(tok(Tok::Newline, t.span));
                        self.edits.push(Edit { lo: t.span.lo as usize, hi: t.span.lo as usize, text: "\n}".repeat(n) + "\n" });
                        self.stack.clear();
                    }
                    self.out.push(t);
                    return;
                }
                Tok::Newline => {
                    self.i += 1;
                    if self.blocks && self.pending.is_some() && !matches!(self.pending, Some(Kind::Else)) {
                        // the header's line ended: its block starts here
                        let prev = self.out.last().map(|t| t.span.hi).unwrap_or(t.span.lo);
                        self.edit(prev, prev, " {");
                        self.open(t.span);
                        continue;
                    }
                    // like the lexer: no line end after a word that can't end a statement
                    if self.out.last().map_or(true, |l| !l.tok.ends_stmt()) {
                        continue;
                    }
                    self.out.push(t);
                }
                Tok::Ident(ref w) => {
                    let w = w.clone();
                    self.word(&w, t.span);
                }
                Tok::Comma => {
                    self.i += 1;
                    if self.for_state == 2 {
                        self.for_state = 1;
                    } else {
                        self.for_state = 0;
                    }
                    self.out.push(t);
                }
                Tok::LBrace => {
                    self.i += 1;
                    self.open(t.span);
                }
                Tok::RBrace => {
                    self.i += 1;
                    self.stack.pop();
                    self.out.push(t);
                }
                Tok::Colon if self.blocks && self.pending.is_some() => {
                    // `בחר x:`, `פעולה f():`
                    self.i += 1;
                    self.edit(t.span.lo, t.span.hi, " {");
                    self.open(t.span);
                }
                Tok::Include | Tok::Const | Tok::Struct | Tok::Enum | Tok::Fn | Tok::Glob | Tok::Priv | Tok::Async => {
                    self.i += 1;
                    if !(matches!(t.tok, Tok::Fn) && matches!(self.out.last(), Some(Token { tok: Tok::Glob | Tok::Priv | Tok::Async, .. }))) {
                        self.close_for_item(t.span);
                    }
                    let tk = t.tok.clone();
                    let src = self.file_text.get(t.span.lo as usize..t.span.hi as usize).unwrap_or("");
                    if !src.is_ascii() {
                        // כלול (the lexer reads it, for its path)
                        self.edit(t.span.lo, t.span.hi, crate::lexer::punct_text(&tk));
                    }
                    self.emit(tk, t.span);
                }
                Tok::Path(ref p) => {
                    self.i += 1;
                    if self.blocks && p.ends_with(".heb") {
                        // include x.heb: x.cfl in the English
                        if let Some(src) = self.file_text.get(t.span.lo as usize..t.span.hi as usize) {
                            if let Some(k) = src.rfind(".heb") {
                                let at = t.span.lo as usize + k;
                                self.edits.push(Edit { lo: at, hi: at + 4, text: ".cfl".into() });
                            }
                        }
                    }
                    self.out.push(t);
                }
                Tok::Str(ref pieces) => {
                    self.i += 1;
                    if self.blocks {
                        // names inside {interpolations}, for the English text
                        for p in pieces {
                            if let StrPiece::Expr(src, off, _) = p {
                                let (toks, _) = Lexer::new(src, self.file, *off).run();
                                let (_, e, _) = rewrite_snippet(self.file_text, self.file, toks);
                                self.edits.extend(e);
                            }
                        }
                    }
                    self.out.push(t);
                }
                _ => {
                    self.i += 1;
                    let tk = t.tok.clone();
                    self.emit(tk, t.span);
                }
            }
        }
    }

    fn word(&mut self, w: &str, sp: Span) {
        let after_dot = matches!(self.out.last(), Some(Token { tok: Tok::Dot, .. }));
        if after_dot {
            self.i += 1;
            // `גיל.או(0)`: or() is a method, not the keyword
            let en = if w == "או" { Some("or") } else { en_name(w) };
            match en {
                Some(e) => {
                    self.edit(sp.lo, sp.hi, e);
                    self.out.push(tok(Tok::Ident(e.into()), sp));
                }
                None => self.out.push(tok(Tok::Ident(w.into()), sp)),
            }
            return;
        }

        // `עבור x מ-1 עד 10`: the loop's name, then מ
        if self.for_state == 1 && keyword(w).is_none() {
            self.i += 1;
            self.for_state = 2;
            self.name(w, sp);
            return;
        }
        // מ1 (nothing between): a number glued to מ
        let glued = w.strip_prefix("מ").filter(|r| r.starts_with(|c: char| c.is_ascii_digit()));
        if self.for_state == 2 && (w == "מ" || w.starts_with("מ־") || glued.is_some()) {
            self.for_state = 0;
            self.i += 1;
            let split = w.strip_prefix("מ־").map(|r| (r, "מ־".len())).or(glued.map(|r| (r, "מ".len())));
            if let Some((rest, skip)) = split {
                // מ־1 (a real maqaf) or מ1 is one word: read what's after מ
                let off = sp.lo as usize + skip;
                self.edit(sp.lo, off as u32, "in ");
                self.out.push(tok(Tok::In, sp));
                let (mut more, _) = Lexer::new(rest, self.file, off).run();
                more.retain(|t| !matches!(t.tok, Tok::Newline | Tok::Eof));
                let at = self.i;
                self.inp.splice(at..at, more);
                return;
            }
            // מ-1: the dash right after מ is a maqaf, not a minus
            let next = self.span_at(0);
            if matches!(self.peek_tok(0), Tok::Minus) && next.lo == sp.hi {
                self.i += 1;
                self.edit(sp.lo, next.hi, "in ");
            } else {
                self.edit(sp.lo, sp.hi, "in");
            }
            self.out.push(tok(Tok::In, sp));
            return;
        }
        self.for_state = 0;

        // two-word keywords
        match (w, self.peek_word(1)) {
            ("כל", Some("עוד")) => {
                let end = self.span_at(1);
                self.i += 2;
                self.edit(sp.lo, end.hi, "while");
                self.emit(Tok::While, sp.to(end));
                return;
            }
            ("עד", Some("לפני")) => {
                let end = self.span_at(1);
                self.i += 2;
                self.edit(sp.lo, end.hi, "..");
                self.out.push(tok(Tok::DotDot, sp.to(end)));
                return;
            }
            ("מקרה", Some("אחר")) | ("ברירת", Some("מחדל")) => {
                let end = self.span_at(1);
                if self.blocks {
                    if let Some(n) = self.depth_to(Kind::Switch, &[Kind::If, Kind::Else, Kind::While, Kind::For]) {
                        self.auto_close(n, sp);
                    }
                }
                self.i += 2;
                self.edit(sp.lo, end.hi, "default");
                self.out.push(tok(Tok::Default, sp.to(end)));
                return;
            }
            _ => {}
        }

        if self.blocks {
            match w {
                "אז" | "בצע" => {
                    self.i += 1;
                    let mut hi = sp.hi;
                    if matches!(self.peek_tok(0), Tok::Colon) {
                        hi = self.span_at(0).hi;
                        self.i += 1;
                    }
                    if self.pending.is_none() {
                        let msg = if w == "אז" { "‏'אז' בא אחרי התנאי של 'אם', כמו: אם x > 3 אז:" } else { "‏'בצע' בא בסוף השורה של 'כל עוד' או 'עבור', כמו: כל עוד x < 10 בצע:" };
                        self.error(sp, msg);
                        return;
                    }
                    self.edit(sp.lo, hi, "{");
                    self.open(sp);
                    return;
                }
                "סוף" => {
                    self.i += 1;
                    let mut hi = sp.hi;
                    // `סוף אם`, `סוף פעולה`, `סוף כל עוד`: says what it closes
                    let named = match (self.peek_word(0), self.peek_word(1)) {
                        (Some("כל"), Some("עוד")) => Some(("כל עוד", 2)),
                        (Some(k @ ("אם" | "עבור" | "לכל" | "פעולה" | "מבנה" | "אפשרויות" | "בחר")), _) => Some((k, 1)),
                        _ => None,
                    };
                    let named = named
                        .filter(|(_, n)| matches!(self.peek_tok(*n), Tok::Newline | Tok::Semi | Tok::Eof | Tok::RBrace))
                        .map(|(k, n)| (k.to_string(), n));
                    let Some(&(top, opened)) = self.stack.last() else {
                        self.error(sp, "‏'סוף' בלי שום דבר פתוח לסגור");
                        return;
                    };
                    if let Some((k, n)) = named {
                        hi = self.span_at(n - 1).hi;
                        self.i += n;
                        let k = if k == "לכל" { "עבור" } else { k.as_str() };
                        if k != top.he() {
                            let line = self.line_of(opened);
                            self.error(sp, format!("‏'סוף {}' סוגר כאן את ה'{}' שנפתח בשורה {}", k, top.he(), line));
                        }
                    }
                    self.edit(sp.lo, hi, "}");
                    self.stack.pop();
                    self.out.push(tok(Tok::RBrace, sp));
                    return;
                }
                "אחרת" => {
                    self.i += 1;
                    let Some(n) = self.depth_to(Kind::If, &[Kind::Else, Kind::While, Kind::For]) else {
                        self.error(sp, "‏'אחרת' בלי 'אם' פתוח לפניו");
                        return;
                    };
                    // the inner blocks, then the if's own block
                    for _ in 0..n + 1 {
                        self.stack.pop();
                        self.out.push(tok(Tok::RBrace, sp));
                    }
                    let closes = "} ".repeat(n + 1);
                    if self.peek_word(0) == Some("אם") {
                        // אחרת אם: else if
                        self.edit(sp.lo, sp.hi, format!("{}else", closes));
                        self.emit(Tok::Else, sp);
                        return;
                    }
                    let mut hi = sp.hi;
                    if matches!(self.peek_tok(0), Tok::Colon) {
                        hi = self.span_at(0).hi;
                        self.i += 1;
                    }
                    self.edit(sp.lo, hi, format!("{}else {{", closes));
                    self.emit(Tok::Else, sp);
                    self.open(sp);
                    return;
                }
                "מקרה" => {
                    if let Some(n) = self.depth_to(Kind::Switch, &[Kind::If, Kind::Else, Kind::While, Kind::For]) {
                        self.auto_close(n, sp);
                    }
                }
                _ => {}
            }
        }

        if w == "פעולה" || w == "פונקציה" {
            // פעולה פרטית במקביל f(): priv async fn f()
            self.i += 1;
            let mut end = sp;
            let mut vis = None;
            let mut is_async = false;
            loop {
                match self.peek_word(0).and_then(keyword) {
                    Some(t @ (Tok::Priv | Tok::Glob)) => vis = Some(t),
                    Some(Tok::Async) => is_async = true,
                    _ => break,
                }
                end = self.span_at(0);
                self.i += 1;
            }
            let already = matches!(self.out.last(), Some(Token { tok: Tok::Glob | Tok::Priv | Tok::Async, .. }));
            if !already {
                self.close_for_item(sp);
            }
            let mut en = String::new();
            if let Some(v) = vis {
                en.push_str(if v == Tok::Priv { "priv " } else { "glob " });
                self.out.push(tok(v, sp));
            }
            if is_async {
                en.push_str("async ");
                self.out.push(tok(Tok::Async, sp));
            }
            en.push_str("fn");
            self.edit(sp.lo, end.hi, en);
            self.emit(Tok::Fn, sp);
            return;
        }

        if let Some(k) = keyword(w) {
            self.i += 1;
            if matches!(k, Tok::Const | Tok::Struct | Tok::Enum | Tok::Glob | Tok::Priv | Tok::Async) {
                if !matches!(self.out.last(), Some(Token { tok: Tok::Glob | Tok::Priv | Tok::Async, .. })) {
                    self.close_for_item(sp);
                }
            }
            if k == Tok::Unsigned {
                // שלם חיובי (Hebrew order) = unsigned int
                if let Some(at) = self.type_before() {
                    let lo = self.out[at].span.lo;
                    self.edit(lo, lo, "unsigned ");
                    self.edit(sp.lo, sp.hi, "");
                    self.out.insert(at, tok(Tok::Unsigned, sp));
                    return;
                }
            }
            let en = crate::lexer::punct_text(&k);
            self.edit(sp.lo, sp.hi, en);
            if k == Tok::For {
                self.emit(k, sp);
                self.for_state = 1;
                return;
            }
            self.emit(k, sp);
            return;
        }

        self.i += 1;
        self.name(w, sp);
    }

    /// A name: Hebrew built-in names become their English ones.
    fn name(&mut self, w: &str, sp: Span) {
        match en_name(w) {
            Some(e) => {
                self.edit(sp.lo, sp.hi, e);
                self.out.push(tok(Tok::Ident(e.into()), sp));
            }
            None => self.out.push(tok(Tok::Ident(w.into()), sp)),
        }
    }

    /// If the last tokens out are a type (`int`, `int.long`), where it starts.
    fn type_before(&self) -> Option<usize> {
        const TYPES: &[&str] = &["int", "byte", "char", "double", "float"];
        let n = self.out.len();
        let is_type = |t: &Tok| matches!(t, Tok::Ident(s) if TYPES.contains(&s.as_str()));
        if n >= 3 && matches!(self.out[n - 2].tok, Tok::Dot) && is_type(&self.out[n - 3].tok) {
            return Some(n - 3);
        }
        if n >= 1 && is_type(&self.out[n - 1].tok) {
            return Some(n - 1);
        }
        None
    }
}

/// Applies edits (sorted by place; ones that overlap an earlier one are dropped).
pub fn apply(text: &str, mut edits: Vec<Edit>) -> String {
    edits.sort_by_key(|e| (e.lo, e.hi));
    let mut out = String::with_capacity(text.len() + 64);
    let mut at = 0;
    for e in edits {
        if e.lo < at {
            continue;
        }
        out.push_str(&text[at..e.lo]);
        out.push_str(&e.text);
        at = e.hi;
    }
    out.push_str(&text[at..]);
    out
}

/// A .heb file's code in English (plain Corfli), tidied with the formatter
/// when it can be.
pub fn to_english(text: &str) -> Result<String, Vec<Diag>> {
    let (toks, mut errs) = Lexer::new(text, 0, 0).run();
    let (_, edits, e2) = rewrite(text, 0, toks);
    errs.extend(e2);
    if !errs.is_empty() {
        return Err(errs);
    }
    let en = apply(text, edits);
    Ok(crate::fmt::format(&en).unwrap_or(en))
}

/// English (Corfli) code in Hebrew.
pub fn to_hebrew(text: &str) -> Result<String, Vec<Diag>> {
    let (toks, errs) = Lexer::new(text, 0, 0).run();
    if !errs.is_empty() {
        return Err(errs);
    }
    let mut edits = vec![];
    he_edits(text, &toks, &mut edits);
    Ok(apply(text, edits))
}

/// Whether nothing but spaces or a comment follows `at` on its line (the
/// lexer drops line ends after `{`, so this looks at the text).
fn ends_line(text: &str, at: u32, next: Option<&Token>) -> bool {
    let hi = next.map(|t| t.span.lo as usize).unwrap_or(text.len()).min(text.len());
    let lo = (at as usize).min(hi);
    match next {
        None | Some(Token { tok: Tok::Eof, .. }) => true,
        _ => text.get(lo..hi).map_or(false, |gap| gap.contains('\n')),
    }
}

fn he_edits(text: &str, toks: &[Token], edits: &mut Vec<Edit>) {
    let mut pending: Option<Kind> = None;
    let mut ins: Vec<(usize, bool)> = vec![]; // `in` tokens: (index, a range?)
    let span = |i: usize| toks[i.min(toks.len() - 1)].span;
    fn push(edits: &mut Vec<Edit>, lo: u32, hi: u32, t: &str) {
        edits.push(Edit { lo: lo as usize, hi: hi as usize, text: t.to_string() });
    }
    let mut i = 0;
    while i < toks.len() {
        let t = &toks[i];
        let sp = t.span;
        match &t.tok {
            Tok::Glob | Tok::Priv | Tok::Async => {
                // priv async fn → פעולה פרטית במקביל
                let mut j = i;
                let mut words = String::from("פעולה");
                while matches!(toks[j].tok, Tok::Glob | Tok::Priv | Tok::Async) {
                    j += 1;
                }
                if matches!(toks[j].tok, Tok::Fn) {
                    for k in i..j {
                        words.push(' ');
                        words.push_str(he_keyword(&toks[k].tok).unwrap());
                    }
                    push(edits, sp.lo, toks[j].span.hi, &words);
                    pending = Some(Kind::Fn);
                    i = j + 1;
                    continue;
                }
                push(edits, sp.lo, sp.hi, he_keyword(&t.tok).unwrap());
            }
            Tok::For => {
                push(edits, sp.lo, sp.hi, "עבור");
                pending = Some(Kind::For);
                // find its `in`, then whether a `to` / `..` comes before the `{`
                let mut j = i + 1;
                while j < toks.len() && !matches!(toks[j].tok, Tok::In | Tok::LBrace | Tok::Newline | Tok::Eof) {
                    j += 1;
                }
                if j < toks.len() && toks[j].tok == Tok::In {
                    let mut k = j + 1;
                    let mut depth = 0;
                    let mut range = false;
                    while k < toks.len() {
                        match toks[k].tok {
                            Tok::LParen | Tok::LBracket => depth += 1,
                            Tok::RParen | Tok::RBracket => depth -= 1,
                            Tok::To | Tok::DotDot if depth == 0 => range = true,
                            Tok::LBrace | Tok::Newline | Tok::Eof if depth <= 0 => break,
                            _ => {}
                        }
                        k += 1;
                    }
                    ins.push((j, range));
                }
            }
            Tok::In => {
                let range = ins.iter().find(|(k, _)| *k == i).map(|(_, r)| *r).unwrap_or(false);
                if range {
                    // `in 1` → `מ 1` (no dash needed)
                    push(edits, sp.lo, sp.hi, "מ");
                } else {
                    push(edits, sp.lo, sp.hi, "בתוך");
                }
            }
            Tok::DotDot => {
                let prev = span(i.saturating_sub(1));
                let next = span(i + 1);
                push(edits, prev.hi, next.lo, " עד לפני ");
            }
            Tok::LBrace => {
                let k = pending.take().unwrap_or(Kind::Brace);
                let prev = span(i.saturating_sub(1));
                // the block goes on the next line: the header's line end opens it,
                // so no אז: / בצע: / : is written
                let line_end = ends_line(text, sp.hi, toks.get(i + 1));
                match k {
                    Kind::Else | Kind::Brace => {}
                    _ if line_end => push(edits, prev.hi, sp.hi, ""),
                    Kind::If => push(edits, sp.lo, sp.hi, "אז:"),
                    Kind::While | Kind::For => push(edits, sp.lo, sp.hi, "בצע:"),
                    Kind::Fn | Kind::Struct | Kind::Enum | Kind::Switch => push(edits, prev.hi, sp.hi, ":"),
                }
            }
            Tok::RBrace => {
                // `} else {` → אחרת:   `} else if` → אחרת אם
                let mut j = i + 1;
                while j < toks.len() && toks[j].tok == Tok::Newline {
                    j += 1;
                }
                if j < toks.len() && toks[j].tok == Tok::Else {
                    if toks.get(j + 1).map(|t| &t.tok) == Some(&Tok::If) {
                        push(edits, sp.lo, toks[j + 1].span.hi, "אחרת אם");
                        pending = Some(Kind::If);
                        i = j + 2;
                        continue;
                    }
                    if toks.get(j + 1).map(|t| &t.tok) == Some(&Tok::LBrace) {
                        let line_end = ends_line(text, toks[j + 1].span.hi, toks.get(j + 2));
                        push(edits, sp.lo, toks[j + 1].span.hi, if line_end { "אחרת" } else { "אחרת:" });
                        i = j + 2;
                        continue;
                    }
                }
                push(edits, sp.lo, sp.hi, "סוף");
            }
            Tok::Path(p) => {
                if p.ends_with(".cfl") {
                    let src = &text[sp.lo as usize..sp.hi as usize];
                    if let Some(at) = src.rfind(".cfl") {
                        let lo = sp.lo + at as u32;
                        push(edits, lo, lo + 4, ".heb");
                    }
                }
            }
            Tok::Ident(n) => {
                let after_dot = i > 0 && toks[i - 1].tok == Tok::Dot;
                let he = if after_dot && n == "or" { Some("או") } else { he_name(n) };
                if let Some(h) = he {
                    push(edits, sp.lo, sp.hi, h);
                }
            }
            Tok::Str(pieces) => {
                for p in pieces {
                    if let StrPiece::Expr(src, off, _) = p {
                        let (sub, errs) = Lexer::new(src, 0, *off).run();
                        if errs.is_empty() {
                            he_edits(text, &sub, edits);
                        }
                    }
                }
            }
            other => {
                if let Some(h) = he_keyword(other) {
                    match other {
                        Tok::If => pending = Some(Kind::If),
                        Tok::While => pending = Some(Kind::While),
                        Tok::Switch => pending = Some(Kind::Switch),
                        Tok::Struct => pending = Some(Kind::Struct),
                        Tok::Enum => pending = Some(Kind::Enum),
                        Tok::Fn => pending = Some(Kind::Fn),
                        _ => {}
                    }
                    push(edits, sp.lo, sp.hi, h);
                }
            }
        }
        i += 1;
    }
}
