// Recursive-descent parser. Keeps going after errors so one mistake
// doesn't hide the rest (and so the LSP can work on broken code later).

use crate::ast::*;
use crate::diag::{Diag, Span};
use crate::lexer::{Lexer, StrPiece, Tok, Token};

pub struct Parser {
    toks: Vec<Token>,
    pos: usize,
    file: u32,
    /// a .heb file: {interpolations} are Hebrew too
    hebrew: bool,
    pub errors: Vec<Diag>,
}

type R<T> = Result<T, ()>;

pub fn parse_file(text: &str, file: u32) -> (FileAst, Vec<Diag>) {
    parse_file_as(text, file, false)
}

/// `hebrew`: a .heb file, read through the Hebrew front end first.
pub fn parse_file_as(text: &str, file: u32, hebrew: bool) -> (FileAst, Vec<Diag>) {
    let (mut toks, mut errors) = Lexer::new(text, file, 0).run();
    if hebrew {
        let (t, _, e) = crate::hebrew::rewrite(text, file, toks);
        toks = t;
        errors.extend(e);
    }
    let mut p = Parser { toks, pos: 0, file, hebrew, errors: vec![] };
    let ast = p.file();
    errors.append(&mut p.errors);
    (ast, errors)
}

impl Parser {
    fn peek(&self) -> &Tok {
        &self.toks[self.pos].tok
    }
    fn peek_n(&self, n: usize) -> &Tok {
        let i = (self.pos + n).min(self.toks.len() - 1);
        &self.toks[i].tok
    }
    fn span(&self) -> Span {
        self.toks[self.pos].span
    }
    fn prev_span(&self) -> Span {
        if self.pos == 0 {
            self.toks[0].span
        } else {
            self.toks[self.pos - 1].span
        }
    }
    fn bump(&mut self) -> Token {
        let t = self.toks[self.pos].clone();
        if self.pos < self.toks.len() - 1 {
            self.pos += 1;
        }
        t
    }
    fn at(&self, t: &Tok) -> bool {
        self.peek() == t
    }
    fn eat(&mut self, t: &Tok) -> bool {
        if self.at(t) {
            self.bump();
            true
        } else {
            false
        }
    }
    fn error(&mut self, span: Span, msg: impl Into<String>) {
        self.errors.push(Diag::new(span, msg));
    }
    fn unexpected(&mut self, what: &str) {
        let sp = self.span();
        let got = self.peek().describe();
        let mut d = Diag::new(sp, format!("expected {}, found {}", what, got)).label(format!("expected {}", what));
        // a keyword where a name could go: `to := 0`, `int to`
        let word = got.trim_matches('`');
        if got.starts_with('`') && !matches!(self.peek(), Tok::Ident(_)) && word.chars().all(|c| c.is_ascii_lowercase()) && (what.contains("value") || what.contains("name")) {
            d = d.note(format!("`{}` is one of Corfli's own words, so it can't be a name: pick another", word));
        }
        self.errors.push(d);
    }
    fn expect(&mut self, t: Tok, what: &str) -> R<Span> {
        if self.at(&t) {
            Ok(self.bump().span)
        } else {
            self.unexpected(what);
            Err(())
        }
    }
    fn ident(&mut self, what: &str) -> R<(String, Span)> {
        if let Tok::Ident(s) = self.peek().clone() {
            let sp = self.bump().span;
            Ok((s, sp))
        } else {
            self.unexpected(what);
            Err(())
        }
    }
    fn is_term(&self) -> bool {
        matches!(self.peek(), Tok::Newline | Tok::Semi | Tok::Eof)
    }
    fn skip_terms(&mut self) {
        while matches!(self.peek(), Tok::Newline | Tok::Semi) {
            self.bump();
        }
    }
    /// Skip to the end of the current statement (does not eat a closing `}`).
    fn recover(&mut self) {
        let mut depth = 0;
        loop {
            match self.peek() {
                Tok::Eof => return,
                Tok::Newline | Tok::Semi if depth == 0 => return,
                Tok::LBrace => depth += 1,
                Tok::RBrace => {
                    if depth == 0 {
                        return;
                    }
                    depth -= 1;
                }
                _ => {}
            }
            self.bump();
        }
    }
    /// After a statement: require end of line, `;` or a closing `}`.
    fn end_stmt(&mut self) {
        match self.peek() {
            Tok::Newline | Tok::Semi | Tok::Eof | Tok::RBrace => {}
            _ => {
                let sp = self.span();
                let got = self.peek().describe();
                self.errors.push(
                    Diag::new(sp, format!("expected end of line, found {}", got))
                        .label("put this on a new line, or separate with ;"),
                );
                self.recover();
            }
        }
    }

    fn file(&mut self) -> FileAst {
        let mut items = vec![];
        let mut top = vec![];
        loop {
            self.skip_terms();
            match self.peek() {
                Tok::Eof => break,
                Tok::Fn | Tok::Async | Tok::Glob | Tok::Priv | Tok::Const | Tok::Include | Tok::Struct | Tok::Enum => match self.item() {
                    Ok(it) => {
                        items.push(it);
                        self.end_stmt();
                    }
                    Err(()) => self.recover(),
                },
                Tok::RBrace => {
                    let sp = self.bump().span;
                    self.error(sp, "this } has no matching {");
                }
                _ => match self.stmt() {
                    Ok(s) => {
                        top.push(s);
                        self.end_stmt();
                    }
                    Err(()) => self.recover(),
                },
            }
        }
        FileAst { items, top }
    }

    fn item(&mut self) -> R<Item> {
        if self.at(&Tok::Include) {
            let kw = self.bump().span;
            if let Tok::Path(p) = self.peek().clone() {
                let sp = self.bump().span;
                return Ok(Item::Include { path: p, span: kw.to(sp) });
            }
            self.unexpected("a file to include");
            return Err(());
        }
        let start = self.span();
        let vis = match self.peek() {
            Tok::Glob => {
                self.bump();
                Vis::Glob
            }
            Tok::Priv => {
                self.bump();
                Vis::Priv
            }
            _ => Vis::Glob,
        };
        if self.at(&Tok::Struct) {
            if vis == Vis::Priv {
                self.error(start, "a struct can be used in every file; leave out priv");
            }
            return self.struct_decl();
        }
        if self.at(&Tok::Enum) {
            if vis == Vis::Priv {
                self.error(start, "an enum can be used in every file; leave out priv");
            }
            self.bump();
            let (name, span) = self.ident("a name for the enum")?;
            self.expect(Tok::LBrace, "`{`")?;
            let mut members = vec![];
            loop {
                self.skip_terms();
                if self.eat(&Tok::RBrace) {
                    break;
                }
                members.push(self.ident("a name for one of the enum's values")?);
                // one per line, or with commas
                if self.eat(&Tok::Comma) || matches!(self.peek(), Tok::Newline | Tok::Semi) {
                    continue;
                }
                self.expect(Tok::RBrace, "`,` or `}`")?;
                break;
            }
            return Ok(Item::Enum(EnumDecl { name, span, members }));
        }
        if self.at(&Tok::Const) {
            self.bump();
            let ty = if self.typed_decl_ahead() { Some(self.type_syn()?) } else { None };
            let (name, nsp) = self.ident("a name for the constant")?;
            if self.at(&Tok::Assign) {
                let sp = self.span();
                self.error(sp, "use := to give a constant its value");
                self.bump();
            } else {
                self.expect(Tok::Declare, "`:=`")?;
            }
            let value = self.expr()?;
            return Ok(Item::Const(ConstDecl { name, span: nsp, vis, ty, value }));
        }
        let is_async = self.eat(&Tok::Async);
        self.expect(Tok::Fn, "`fn`")?;
        let (mut name, mut name_span) = self.ident("a function name")?;
        let mut recv = None;
        if self.eat(&Tok::Dot) {
            // fn Point.move(self, ...)
            let (m, msp) = self.ident("the method's name after the struct's, like: fn Point.move")?;
            recv = Some(Recv { name: std::mem::replace(&mut name, m), span: name_span, is_mut: false });
            name_span = msp;
        }
        self.expect(Tok::LParen, "`(`")?;
        let mut params = vec![];
        let mut closed = false;
        if let Some(r) = &mut recv {
            r.is_mut = self.eat(&Tok::Mut);
            let sp = self.span();
            if !matches!(self.peek(), Tok::Ident(s) if s == "self") {
                self.error(sp, "a method's first parameter is self (or mut self)");
                return Err(());
            }
            self.bump();
            let ty = TypeSyn { unsigned: false, name: r.name.clone(), sub: None, lists: 0, optional: false, item_optional: false, thread: false, span: r.span };
            params.push(Param { name: "self".into(), span: sp, ty, is_mut: false, default: None });
            if !self.eat(&Tok::Comma) {
                self.expect(Tok::RParen, "`,` or `)`")?;
                closed = true;
            }
        }
        while !closed {
            if self.eat(&Tok::RParen) {
                break;
            }
            let is_mut = self.eat(&Tok::Mut);
            let ty = self.type_syn()?;
            let (pname, psp) = self.ident("a parameter name after its type, like: int count")?;
            let default = if self.eat(&Tok::Declare) {
                Some(self.expr()?)
            } else if self.at(&Tok::Assign) {
                let sp = self.span();
                self.error(sp, "use := for a default value, like: int hp := 100");
                self.bump();
                Some(self.expr()?)
            } else {
                None
            };
            params.push(Param { name: pname, span: psp, ty, is_mut, default });
            if !self.eat(&Tok::Comma) {
                self.expect(Tok::RParen, "`,` or `)`")?;
                break;
            }
        }
        let ret = if self.eat(&Tok::Arrow) { Some(self.type_syn()?) } else { None };
        let body = self.block()?;
        Ok(Item::Fn(FnDecl { name, name_span, recv, vis, is_async, params, ret, body }))
    }

    /// `struct Name { type field [:= default] ... }`
    fn struct_decl(&mut self) -> R<Item> {
        self.bump();
        let (name, span) = self.ident("a name for the struct")?;
        self.expect(Tok::LBrace, "`{`")?;
        let mut fields = vec![];
        loop {
            self.skip_terms();
            match self.peek() {
                Tok::RBrace => {
                    self.bump();
                    break;
                }
                Tok::Eof => {
                    self.error(span, "this struct is never closed with }");
                    return Err(());
                }
                _ => {}
            }
            let ty = self.type_syn()?;
            let (fname, fsp) = self.ident("a field name after its type, like: int hp")?;
            let default = if self.eat(&Tok::Declare) {
                Some(self.expr()?)
            } else if self.at(&Tok::Assign) {
                let sp = self.span();
                self.error(sp, "use := for a default value, like: int hp := 100");
                self.bump();
                Some(self.expr()?)
            } else {
                None
            };
            fields.push(FieldDecl { name: fname, span: fsp, ty, default });
            if !self.eat(&Tok::Comma) {
                self.end_stmt();
            }
        }
        Ok(Item::Struct(StructDecl { name, span, fields }))
    }

    fn type_syn(&mut self) -> R<TypeSyn> {
        let start = self.span();
        // `thread int[]`: a list of threads
        let thread = matches!(self.peek(), Tok::Ident(w) if w == "thread") && matches!(self.peek_n(1), Tok::Ident(_) | Tok::Unsigned);
        if thread {
            self.bump();
        }
        let unsigned = self.eat(&Tok::Unsigned);
        let (name, sp) = self.ident("a type, like int or string")?;
        let mut end = sp;
        let sub = if self.at(&Tok::Dot) {
            if let Tok::Ident(s) = self.peek_n(1).clone() {
                self.bump();
                end = self.bump().span;
                Some(s)
            } else {
                None
            }
        } else {
            None
        };
        // int?[]: a list of int?; int[]?: a list, or none
        let item_optional = self.at(&Tok::Question) && matches!(self.peek_n(1), Tok::LBracket) && matches!(self.peek_n(2), Tok::RBracket);
        if item_optional {
            self.bump();
        }
        let mut lists = 0;
        while self.at(&Tok::LBracket) && matches!(self.peek_n(1), Tok::RBracket) {
            self.bump();
            end = self.bump().span;
            lists += 1;
        }
        let optional = self.at(&Tok::Question);
        if optional {
            end = self.bump().span;
        }
        Ok(TypeSyn { unsigned, name, sub, lists, optional, item_optional, thread, span: start.to(end) })
    }

    /// From token k: `[]` pairs and `?` (some), then a name? (`int[] x`,
    /// `int? x`, `int?[] x`, `int[]? x`)
    fn name_after_lists(&self, mut k: usize) -> bool {
        let mut marks = 0;
        loop {
            if matches!(self.peek_n(k), Tok::LBracket) && matches!(self.peek_n(k + 1), Tok::RBracket) {
                k += 2;
            } else if matches!(self.peek_n(k), Tok::Question) {
                k += 1;
            } else {
                break;
            }
            marks += 1;
        }
        marks > 0 && matches!(self.peek_n(k), Tok::Ident(_))
    }

    /// Is a `type name` declaration starting here?
    fn typed_decl_ahead(&self) -> bool {
        match self.peek() {
            Tok::Unsigned => true,
            Tok::Ident(t) => match self.peek_n(1) {
                // `thread f(...)` starts a thread, `unsafe f(...)` is a call
                Tok::Ident(_) => !((t == "thread" || t == "unsafe") && matches!(self.peek_n(2), Tok::LParen)),
                Tok::LBracket | Tok::Question => self.name_after_lists(1),
                Tok::Dot => matches!(self.peek_n(2), Tok::Ident(_)) && (matches!(self.peek_n(3), Tok::Ident(_)) || self.name_after_lists(3)),
                _ => false,
            },
            _ => false,
        }
    }

    fn block(&mut self) -> R<Block> {
        let open = self.span();
        if !self.at(&Tok::LBrace) {
            self.unexpected("`{`");
            return Err(());
        }
        self.bump();
        let mut stmts = vec![];
        loop {
            self.skip_terms();
            match self.peek() {
                Tok::RBrace => {
                    let close = self.bump().span;
                    return Ok(Block { stmts, span: open.to(close) });
                }
                Tok::Eof => {
                    self.error(open, "this { is never closed with }");
                    return Err(());
                }
                _ => match self.stmt() {
                    Ok(s) => {
                        stmts.push(s);
                        self.end_stmt();
                    }
                    Err(()) => self.recover(),
                },
            }
        }
    }

    fn stmt(&mut self) -> R<Stmt> {
        let start = self.span();
        let kind = match self.peek().clone() {
            Tok::If => return self.if_stmt(),
            Tok::While => {
                self.bump();
                let cond = self.expr()?;
                let body = self.block()?;
                StmtKind::While { cond, body }
            }
            Tok::For => {
                self.bump();
                let (mut var, mut var_span) = self.ident("a name for the loop counter")?;
                let mut index = None;
                if self.eat(&Tok::Comma) {
                    index = Some((var, var_span));
                    (var, var_span) = self.ident("a name for the item, like: for i, x in list")?;
                }
                self.expect(Tok::In, "`in`")?;
                let s = self.expr()?;
                if self.at(&Tok::LBrace) {
                    let body = self.block()?;
                    return Ok(Stmt { span: start.to(self.prev_span()), kind: StmtKind::ForEach { index, var, var_span, list: s, body } });
                }
                if let Some((_, isp)) = index {
                    self.error(isp, "`for i, x in` goes through a list; to count, use: for i in 0..n");
                    return Err(());
                }
                let inclusive = if self.eat(&Tok::DotDot) {
                    false
                } else if self.eat(&Tok::To) {
                    true
                } else {
                    self.unexpected("`..` or `to`, like: for i in 0..10, or a list: for x in names");
                    return Err(());
                };
                let e = self.expr()?;
                let body = self.block()?;
                StmtKind::For { var, var_span, start: s, end: e, inclusive, body }
            }
            Tok::Switch => return self.switch_stmt(),
            Tok::Break => {
                self.bump();
                StmtKind::Break
            }
            Tok::Continue => {
                self.bump();
                StmtKind::Continue
            }
            Tok::Fallthrough => {
                self.bump();
                StmtKind::Fallthrough
            }
            Tok::Return => {
                self.bump();
                if self.is_term() || self.at(&Tok::RBrace) {
                    StmtKind::Return(None)
                } else {
                    StmtKind::Return(Some(self.expr()?))
                }
            }
            Tok::Fn | Tok::Glob | Tok::Priv | Tok::Const | Tok::Include => {
                let sp = self.span();
                self.error(sp, "functions, constants and includes go at the top level of a file, not inside other code");
                return Err(());
            }
            Tok::Else => {
                let sp = self.span();
                self.error(sp, "this else has no if before it");
                return Err(());
            }
            Tok::Case | Tok::Default => {
                let sp = self.span();
                self.error(sp, "case and default only go inside a switch { }");
                return Err(());
            }
            _ if self.typed_decl_ahead() => {
                let ty = self.type_syn()?;
                let (name, name_span) = self.ident("a variable name")?;
                let value = if self.eat(&Tok::Declare) {
                    Some(self.expr()?)
                } else if self.at(&Tok::Assign) {
                    let sp = self.span();
                    self.errors.push(Diag::new(sp, "use := to make a new variable").label("`=` only changes a variable that already exists"));
                    self.bump();
                    Some(self.expr()?)
                } else {
                    None
                };
                StmtKind::Decl { ty: Some(ty), name, name_span, value }
            }
            Tok::Ident(name) if *self.peek_n(1) == Tok::Declare => {
                let name_span = self.bump().span;
                self.bump();
                let value = self.expr()?;
                StmtKind::Decl { ty: None, name, name_span, value: Some(value) }
            }
            _ => {
                let e = self.expr()?;
                let op = match self.peek() {
                    Tok::Assign => Some(None),
                    Tok::PlusEq => Some(Some(BinOp::Add)),
                    Tok::MinusEq => Some(Some(BinOp::Sub)),
                    Tok::StarEq => Some(Some(BinOp::Mul)),
                    Tok::SlashEq => Some(Some(BinOp::Div)),
                    Tok::PercentEq => Some(Some(BinOp::Rem)),
                    Tok::AmpEq => Some(Some(BinOp::BitAnd)),
                    Tok::PipeEq => Some(Some(BinOp::BitOr)),
                    Tok::CaretEq => Some(Some(BinOp::BitXor)),
                    Tok::ShlEq => Some(Some(BinOp::Shl)),
                    Tok::ShrEq => Some(Some(BinOp::Shr)),
                    _ => None,
                };
                if let Some(op) = op {
                    self.bump();
                    let value = self.expr()?;
                    StmtKind::Assign { target: e, op, value }
                } else if self.at(&Tok::PlusPlus) || self.at(&Tok::MinusMinus) {
                    let inc = self.at(&Tok::PlusPlus);
                    self.bump();
                    StmtKind::IncDec { target: e, inc }
                } else if self.at(&Tok::Declare) {
                    let sp = self.span();
                    self.error(sp, "only a plain name can go before :=");
                    return Err(());
                } else {
                    StmtKind::Expr(e)
                }
            }
        };
        Ok(Stmt { kind, span: start.to(self.prev_span()) })
    }

    fn if_stmt(&mut self) -> R<Stmt> {
        let start = self.bump().span;
        let mut arms = vec![];
        let cond = self.expr()?;
        let body = self.block()?;
        arms.push((cond, body));
        let mut els = None;
        loop {
            let save = self.pos;
            while self.at(&Tok::Newline) {
                self.bump();
            }
            if !self.at(&Tok::Else) {
                self.pos = save;
                break;
            }
            self.bump();
            if self.eat(&Tok::If) {
                let c = self.expr()?;
                let b = self.block()?;
                arms.push((c, b));
            } else {
                els = Some(self.block()?);
                break;
            }
        }
        Ok(Stmt { kind: StmtKind::If { arms, els }, span: start.to(self.prev_span()) })
    }

    fn switch_stmt(&mut self) -> R<Stmt> {
        let start = self.bump().span;
        let subject = if self.at(&Tok::LBrace) { None } else { Some(self.expr()?) };
        self.expect(Tok::LBrace, "`{`")?;
        let mut cases = vec![];
        let mut default: Option<Block> = None;
        loop {
            self.skip_terms();
            match self.peek() {
                Tok::RBrace => {
                    self.bump();
                    break;
                }
                Tok::Eof => {
                    self.error(start, "this switch is never closed with }");
                    return Err(());
                }
                Tok::Case => {
                    let csp = self.bump().span;
                    let mut pats = vec![];
                    loop {
                        let a = self.expr()?;
                        if self.eat(&Tok::To) {
                            let b = self.expr()?;
                            pats.push(CasePat::Range(a, b));
                        } else {
                            pats.push(CasePat::Value(a));
                        }
                        if !self.eat(&Tok::Comma) {
                            break;
                        }
                    }
                    if !self.at(&Tok::Colon) {
                        self.unexpected("`:` after the case");
                        return Err(());
                    }
                    self.bump();
                    let body = self.case_body()?;
                    if default.is_some() {
                        self.error(csp, "put default last, after every case");
                    }
                    cases.push(Case { pats, body });
                }
                Tok::Default => {
                    let dsp = self.bump().span;
                    if !self.at(&Tok::Colon) {
                        self.unexpected("`:` after default");
                        return Err(());
                    }
                    self.bump();
                    let body = self.case_body()?;
                    if default.is_some() {
                        self.error(dsp, "this switch already has a default");
                    }
                    default = Some(body);
                }
                _ => {
                    self.unexpected("`case`, `default` or `}`");
                    self.recover();
                    if self.at(&Tok::RBrace) {
                        self.bump();
                        break;
                    }
                }
            }
        }
        Ok(Stmt { kind: StmtKind::Switch { subject, cases, default }, span: start.to(self.prev_span()) })
    }

    fn case_body(&mut self) -> R<Block> {
        let start = self.span();
        let mut stmts = vec![];
        loop {
            self.skip_terms();
            if matches!(self.peek(), Tok::Case | Tok::Default | Tok::RBrace | Tok::Eof) {
                break;
            }
            match self.stmt() {
                Ok(s) => {
                    stmts.push(s);
                    self.end_stmt();
                }
                Err(()) => self.recover(),
            }
        }
        Ok(Block { stmts, span: start.to(self.prev_span()) })
    }

    // ---- expressions ----

    pub fn expr(&mut self) -> R<Expr> {
        self.or_expr()
    }

    fn bin(&self, op: BinOp, l: Expr, r: Expr) -> Expr {
        let span = l.span.to(r.span);
        Expr { kind: ExprKind::Binary(op, Box::new(l), Box::new(r)), span }
    }

    fn or_expr(&mut self) -> R<Expr> {
        let mut l = self.and_expr()?;
        while matches!(self.peek(), Tok::Or | Tok::OrOr) {
            self.bump();
            let r = self.and_expr()?;
            l = self.bin(BinOp::Or, l, r);
        }
        Ok(l)
    }

    fn and_expr(&mut self) -> R<Expr> {
        let mut l = self.not_expr()?;
        while matches!(self.peek(), Tok::And | Tok::AndAnd) {
            self.bump();
            let r = self.not_expr()?;
            l = self.bin(BinOp::And, l, r);
        }
        Ok(l)
    }

    fn not_expr(&mut self) -> R<Expr> {
        if self.at(&Tok::Not) {
            let sp = self.bump().span;
            let e = self.not_expr()?;
            let span = sp.to(e.span);
            return Ok(Expr { kind: ExprKind::Unary(UnOp::Not, Box::new(e)), span });
        }
        self.cmp_expr()
    }

    fn cmp_op(&self) -> Option<BinOp> {
        Some(match self.peek() {
            Tok::EqEq => BinOp::Eq,
            Tok::NotEq => BinOp::Ne,
            Tok::Lt => BinOp::Lt,
            Tok::Le => BinOp::Le,
            Tok::Gt => BinOp::Gt,
            Tok::Ge => BinOp::Ge,
            _ => return None,
        })
    }

    fn cmp_expr(&mut self) -> R<Expr> {
        let l = self.bitor()?;
        if let Some(op) = self.cmp_op() {
            self.bump();
            let r = self.bitor()?;
            if self.cmp_op().is_some() {
                let sp = self.span();
                self.error(sp, "comparisons can't be chained; write: a < b and b < c");
                return Err(());
            }
            return Ok(self.bin(op, l, r));
        }
        Ok(l)
    }

    fn bitor(&mut self) -> R<Expr> {
        let mut l = self.bitxor()?;
        while self.at(&Tok::Pipe) {
            self.bump();
            let r = self.bitxor()?;
            l = self.bin(BinOp::BitOr, l, r);
        }
        Ok(l)
    }

    fn bitxor(&mut self) -> R<Expr> {
        let mut l = self.bitand()?;
        while self.at(&Tok::Caret) {
            self.bump();
            let r = self.bitand()?;
            l = self.bin(BinOp::BitXor, l, r);
        }
        Ok(l)
    }

    fn bitand(&mut self) -> R<Expr> {
        let mut l = self.shift()?;
        while self.at(&Tok::Amp) {
            self.bump();
            let r = self.shift()?;
            l = self.bin(BinOp::BitAnd, l, r);
        }
        Ok(l)
    }

    fn shift(&mut self) -> R<Expr> {
        let mut l = self.add()?;
        loop {
            let op = match self.peek() {
                Tok::Shl => BinOp::Shl,
                Tok::Shr => BinOp::Shr,
                _ => break,
            };
            self.bump();
            let r = self.add()?;
            l = self.bin(op, l, r);
        }
        Ok(l)
    }

    fn add(&mut self) -> R<Expr> {
        let mut l = self.mul()?;
        loop {
            let op = match self.peek() {
                Tok::Plus => BinOp::Add,
                Tok::Minus => BinOp::Sub,
                _ => break,
            };
            self.bump();
            let r = self.mul()?;
            l = self.bin(op, l, r);
        }
        Ok(l)
    }

    fn mul(&mut self) -> R<Expr> {
        let mut l = self.unary()?;
        loop {
            let op = match self.peek() {
                Tok::Star => BinOp::Mul,
                Tok::Slash => BinOp::Div,
                Tok::Percent => BinOp::Rem,
                _ => break,
            };
            self.bump();
            let r = self.unary()?;
            l = self.bin(op, l, r);
        }
        Ok(l)
    }

    fn unary(&mut self) -> R<Expr> {
        // `thread f(...)`: `thread` is a word like any other elsewhere
        if matches!(self.peek(), Tok::Ident(w) if w == "unsafe") && matches!(self.peek_n(1), Tok::Ident(_)) {
            let sp = self.bump().span;
            let e = self.unary()?;
            let span = sp.to(e.span);
            return Ok(Expr { kind: ExprKind::Unsafe(Box::new(e)), span });
        }
        if matches!(self.peek(), Tok::Ident(w) if w == "thread") && matches!(self.peek_n(1), Tok::Ident(_)) && matches!(self.peek_n(2), Tok::LParen) {
            let sp = self.bump().span;
            let e = self.postfix()?;
            let span = sp.to(e.span);
            return Ok(Expr { kind: ExprKind::Thread(Box::new(e)), span });
        }
        if self.at(&Tok::Await) {
            let sp = self.bump().span;
            let e = self.unary()?;
            let span = sp.to(e.span);
            return Ok(Expr { kind: ExprKind::Await(Box::new(e)), span });
        }
        let op = match self.peek() {
            Tok::Minus => UnOp::Neg,
            Tok::Tilde => UnOp::BitNot,
            Tok::Bang => UnOp::Not,
            _ => return self.postfix(),
        };
        let sp = self.bump().span;
        let e = self.unary()?;
        let span = sp.to(e.span);
        Ok(Expr { kind: ExprKind::Unary(op, Box::new(e)), span })
    }

    fn postfix(&mut self) -> R<Expr> {
        let mut e = self.primary()?;
        loop {
            match self.peek() {
                Tok::LParen => {
                    self.bump();
                    let mut args = vec![];
                    loop {
                        if self.eat(&Tok::RParen) {
                            break;
                        }
                        let name = if let (Tok::Ident(n), Tok::Assign) = (self.peek().clone(), self.peek_n(1).clone()) {
                            let sp = self.bump().span;
                            self.bump();
                            Some((n, sp))
                        } else {
                            None
                        };
                        let value = self.expr()?;
                        args.push(Arg { name, value });
                        if !self.eat(&Tok::Comma) {
                            self.expect(Tok::RParen, "`,` or `)`")?;
                            break;
                        }
                    }
                    let span = e.span.to(self.prev_span());
                    e = Expr { kind: ExprKind::Call(Box::new(e), args), span };
                }
                Tok::Dot => {
                    self.bump();
                    // `age.or(0)`: or is a word of its own, but not after a dot
                    let (name, nsp) = if self.at(&Tok::Or) { ("or".to_string(), self.bump().span) } else { self.ident("a name after `.`")? };
                    let span = e.span.to(nsp);
                    e = Expr { kind: ExprKind::Field(Box::new(e), name, nsp), span };
                }
                Tok::LBracket => {
                    self.bump();
                    let i = self.expr()?;
                    self.expect(Tok::RBracket, "`]`")?;
                    let span = e.span.to(self.prev_span());
                    e = Expr { kind: ExprKind::Index(Box::new(e), Box::new(i)), span };
                }
                _ => break,
            }
        }
        Ok(e)
    }

    fn primary(&mut self) -> R<Expr> {
        let sp = self.span();
        let kind = match self.peek().clone() {
            Tok::Int(v) => {
                self.bump();
                ExprKind::Int(v)
            }
            Tok::Float(s) => {
                self.bump();
                ExprKind::Float(s)
            }
            Tok::Char(c) => {
                self.bump();
                ExprKind::Char(c)
            }
            Tok::True => {
                self.bump();
                ExprKind::Bool(true)
            }
            Tok::False => {
                self.bump();
                ExprKind::Bool(false)
            }
            Tok::Str(pieces) => {
                self.bump();
                let mut parts = vec![];
                for p in pieces {
                    match p {
                        StrPiece::Text(t) => parts.push(StrPart::Text(t)),
                        StrPiece::Expr(src, off, fmt) => {
                            if let Some(e) = self.sub_expr(&src, off) {
                                parts.push(StrPart::Expr(e, fmt));
                            }
                        }
                    }
                }
                ExprKind::Str(parts)
            }
            Tok::Ident(name) => {
                self.bump();
                ExprKind::Ident(name)
            }
            Tok::Unsigned => {
                let t = self.type_syn()?;
                return Ok(Expr { span: t.span, kind: ExprKind::Type(t) });
            }
            Tok::LParen => {
                self.bump();
                let e = self.expr()?;
                self.expect(Tok::RParen, "`)`")?;
                return Ok(Expr { kind: e.kind, span: sp.to(self.prev_span()) });
            }
            Tok::LBracket => {
                self.bump();
                let mut items = vec![];
                while !self.eat(&Tok::RBracket) {
                    items.push(self.expr()?);
                    if !self.eat(&Tok::Comma) {
                        self.expect(Tok::RBracket, "`,` or `]`")?;
                        break;
                    }
                }
                return Ok(Expr { kind: ExprKind::List(items), span: sp.to(self.prev_span()) });
            }
            _ => {
                self.unexpected("a value");
                return Err(());
            }
        };
        Ok(Expr { kind, span: sp })
    }

    /// Parses the `{expr}` inside a string.
    fn sub_expr(&mut self, src: &str, off: usize) -> Option<Expr> {
        let (mut toks, errs) = Lexer::new(src, self.file, off).run();
        self.errors.extend(errs);
        if self.hebrew {
            let (t, _, e) = crate::hebrew::rewrite_snippet("", self.file, toks);
            toks = t;
            self.errors.extend(e);
        }
        let mut p = Parser { toks, pos: 0, file: self.file, hebrew: self.hebrew, errors: vec![] };
        let e = p.expr().ok();
        while p.at(&Tok::Newline) {
            p.bump();
        }
        if e.is_some() && !p.at(&Tok::Eof) {
            let sp = p.span();
            let got = p.peek().describe();
            p.errors.push(Diag::new(sp, format!("unexpected {} inside {{ }} in a string", got)));
        }
        self.errors.append(&mut p.errors);
        e
    }
}
