// `corfli fmt`: lays code out the one standard way. It only moves
// whitespace: indentation (4 spaces per level, from the brackets the lexer
// sees), trailing spaces and blank lines. The code is lexed again after
// formatting, and a change in the tokens is refused rather than written.

use crate::lexer::{Lexer, StrPiece, Tok, Token};

struct Open {
    /// the indent of the line that opened it, for its closing line
    base: usize,
    /// a `switch` block: `case` lines one level in, their bodies two
    switch: bool,
    brace: bool,
}

/// The formatted text, or why not: code that doesn't lex isn't touched,
/// since formatting half-broken code could move it in ways not meant.
pub fn format(text: &str) -> Result<String, &'static str> {
    let (toks, errs) = Lexer::new(text, 0, 0).run();
    if !errs.is_empty() {
        return Err("it has errors (see corfli check)");
    }
    let lines = split_lines(text);
    // which lines start inside a /* comment */ (kept exactly as written)
    let mut in_comment = vec![false; lines.len()];
    let mut line_toks: Vec<Vec<&Token>> = vec![vec![]; lines.len()];
    let mut li = 0;
    let mut gap_lo = 0;
    for t in toks.iter().filter(|t| !matches!(t.tok, Tok::Newline | Tok::Eof)) {
        let lo = t.span.lo as usize;
        mark_comments(text, gap_lo, lo, &lines, &mut in_comment);
        while li + 1 < lines.len() && lines[li + 1].0 <= lo {
            li += 1;
        }
        line_toks[li].push(t);
        gap_lo = t.span.hi as usize;
    }
    mark_comments(text, gap_lo, text.len(), &lines, &mut in_comment);

    let mut out: Vec<(String, bool)> = vec![];
    let mut stack: Vec<Open> = vec![];
    let mut prev_last: Option<&Tok> = None;
    for (i, &(lo, hi)) in lines.iter().enumerate() {
        let raw = text[lo..hi].trim_end_matches('\r');
        let line = raw.trim();
        let ts = &line_toks[i];
        if line.is_empty() && !in_comment[i] {
            out.push((String::new(), false));
            continue;
        }
        let first = ts.first().map(|t| &t.tok);
        let top = stack.last();
        let inner = top.map(|o| o.base + 1).unwrap_or(0);
        let label = |t: Option<&Tok>| matches!(t, Some(Tok::Case | Tok::Default));
        let mut indent = match (first, top) {
            (Some(Tok::RBrace | Tok::RParen | Tok::RBracket), Some(o)) if !in_comment[i] => o.base,
            (_, Some(o)) if o.switch => {
                // a comment above a case lines up with it
                let next = if ts.is_empty() { line_toks[i + 1..].iter().find(|v| !v.is_empty()).and_then(|v| v.first()).map(|t| &t.tok) } else { first };
                if label(next) { inner } else { inner + 1 }
            }
            _ => inner,
        };
        // a statement going on from the line above (`a +` then `b`)
        let in_braces = top.map(|o| o.brace).unwrap_or(true);
        let goes_on = in_braces
            && !ts.is_empty()
            && prev_last.map(|p| !p.ends_stmt() && !matches!(p, Tok::LBrace | Tok::Comma | Tok::Colon | Tok::Semi)).unwrap_or(false);
        // brackets opened here close on the line their statement started
        // at: `int b) {` after `fn f(int a,` opens the body at the fn's level
        let mut base = indent;
        let switch_line = matches!(first, Some(Tok::Switch));
        for t in ts.iter() {
            match t.tok {
                Tok::LBrace | Tok::LParen | Tok::LBracket => {
                    stack.push(Open { base, switch: switch_line && t.tok == Tok::LBrace, brace: t.tok == Tok::LBrace })
                }
                Tok::RBrace | Tok::RParen | Tok::RBracket => {
                    if let Some(o) = stack.pop() {
                        base = o.base;
                    }
                }
                _ => {}
            }
        }
        if let Some(t) = ts.last() {
            prev_last = Some(&t.tok);
        }
        if in_comment[i] {
            out.push((raw.trim_end().to_string(), true));
            continue;
        }
        if goes_on {
            indent += 1;
        }
        out.push((format!("{}{}", "    ".repeat(indent), line), false));
    }

    // blank lines: at most one in a row, none at the start or end of the
    // file, none just inside a { or just before a }
    let mut s = String::with_capacity(text.len());
    let mut pending_blank = false;
    for (line, verbatim) in out {
        if line.is_empty() && !verbatim {
            pending_blank = !s.is_empty() && !s.ends_with("{\n");
            continue;
        }
        if pending_blank && !(line.trim_start().starts_with('}') && !verbatim) {
            s.push('\n');
        }
        pending_blank = false;
        s.push_str(&line);
        s.push('\n');
    }
    let (after, errs) = Lexer::new(&s, 0, 0).run();
    if !errs.is_empty() || !same_tokens(&toks, &after) {
        return Err("formatting would change the code, so it was left alone (a corfli bug; please report it)");
    }
    Ok(s)
}

/// (start, end) of each line, without the newline
fn split_lines(text: &str) -> Vec<(usize, usize)> {
    let mut v = vec![];
    let mut lo = 0;
    for (i, b) in text.bytes().enumerate() {
        if b == b'\n' {
            v.push((lo, i));
            lo = i + 1;
        }
    }
    if lo < text.len() || v.is_empty() {
        v.push((lo, text.len()));
    }
    v
}

/// Between two tokens there's only space and comments; marks the lines
/// that begin inside a block comment in text[lo..hi].
fn mark_comments(text: &str, lo: usize, hi: usize, lines: &[(usize, usize)], in_comment: &mut [bool]) {
    let b = text.as_bytes();
    let mut i = lo;
    while i + 1 < hi {
        if b[i] == b'/' && b[i + 1] == b'/' {
            while i < hi && b[i] != b'\n' {
                i += 1;
            }
        } else if b[i] == b'/' && b[i + 1] == b'*' {
            let start = i;
            let mut nest = 0;
            while i < hi {
                if i + 1 < hi && b[i] == b'/' && b[i + 1] == b'*' {
                    nest += 1;
                    i += 2;
                } else if i + 1 < hi && b[i] == b'*' && b[i + 1] == b'/' {
                    nest -= 1;
                    i += 2;
                    if nest == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            for (n, &(l, _)) in lines.iter().enumerate() {
                if l > start && l < i {
                    in_comment[n] = true;
                }
            }
        } else {
            i += 1;
        }
    }
}

/// Token for token the same (string pieces remember where they were, so
/// those positions are left out).
fn same_tokens(a: &[Token], b: &[Token]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| match (&x.tok, &y.tok) {
            (Tok::Str(p), Tok::Str(q)) => {
                p.len() == q.len()
                    && p.iter().zip(q).all(|(m, n)| match (m, n) {
                        (StrPiece::Expr(s, _, f), StrPiece::Expr(t, _, g)) => s == t && f == g,
                        _ => m == n,
                    })
            }
            (s, t) => s == t,
        })
}

#[cfg(test)]
mod tests {
    use super::format;

    #[test]
    fn indents_blocks() {
        let src = "fn main() {\nx := 1\n  if x > 0 {\n\t\tprint(x)   \n}\n\n\n\nprint(\"{ x }\")\n}\n\n";
        let want = "fn main() {\n    x := 1\n    if x > 0 {\n        print(x)\n    }\n\n    print(\"{ x }\")\n}\n";
        assert_eq!(format(src).unwrap(), want);
        assert_eq!(format(want).unwrap(), want);
    }

    #[test]
    fn switch_cases_and_comments() {
        let src = "switch n {\ncase 1:\nprint(1)\n// two\ncase 2: print(2)\ndefault:\nif n > 2 {\nprint(n)\n}\n}\n";
        let want = "switch n {\n    case 1:\n        print(1)\n    // two\n    case 2: print(2)\n    default:\n        if n > 2 {\n            print(n)\n        }\n}\n";
        assert_eq!(format(src).unwrap(), want);
    }

    #[test]
    fn continuations_and_brackets() {
        let src = "x := 1 +\n2\nys := [\n1,\n2,\n]\nfoo(fn_a(1,\n2))\n";
        let want = "x := 1 +\n    2\nys := [\n    1,\n    2,\n]\nfoo(fn_a(1,\n    2))\n";
        assert_eq!(format(src).unwrap(), want);
    }

    #[test]
    fn params_over_lines() {
        let src = "fn f(int a,\nint b) {\nreturn a\n}\nfoo(fn_b() {\nx\n})\n";
        let want = "fn f(int a,\n    int b) {\n    return a\n}\nfoo(fn_b() {\n    x\n})\n";
        assert_eq!(format(src).unwrap(), want);
    }

    #[test]
    fn block_comments_stay() {
        let src = "fn f() {\n/* one\n      two {\n   */\n  x := 1\n}\n";
        let want = "fn f() {\n    /* one\n      two {\n   */\n    x := 1\n}\n";
        assert_eq!(format(src).unwrap(), want);
    }

    #[test]
    fn refuses_broken_code() {
        assert!(format("x := \"never closed\n").is_err());
    }
}
