// hebrewlang.toml: what's in [project], and `hebrewlang fix`, which repairs the
// file (or writes one) and reads the includes to find where the program
// starts. Nothing but hebrewlang.toml is ever changed.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::lexer::{Lexer, Tok};

/// The keys hebrewlang reads, in the order `fix` writes them.
const KNOWN: &[&str] = &["name", "version", "main"];

/// [project]'s keys and their values, without quotes. Keys written
/// before any [table] count as [project]'s too.
pub fn project(text: &str) -> HashMap<String, String> {
    let mut m = HashMap::new();
    let mut table: Option<String> = None;
    for line in text.lines() {
        match parse_line(line) {
            Line::Header(t, _) => table = Some(t),
            Line::Key { key, value, .. } if table.as_deref().unwrap_or("project") == "project" => {
                m.entry(key).or_insert(value);
            }
            _ => {}
        }
    }
    m
}

enum Line {
    /// empty, or only a comment
    Blank,
    /// `[name]`, and whether its ] was there
    Header(String, bool),
    Key { key: String, value: String, equals: bool, quoted: bool, comment: String },
    /// not TOML at all
    Bad,
}

fn parse_line(raw: &str) -> Line {
    let t = raw.trim();
    if t.is_empty() || t.starts_with('#') {
        return Line::Blank;
    }
    if let Some(rest) = t.strip_prefix('[') {
        let rest = rest.split('#').next().unwrap_or("");
        return match rest.find(']') {
            Some(i) => Line::Header(rest[..i].trim().to_string(), true),
            None => Line::Header(rest.trim().to_string(), false),
        };
    }
    let Some(sep) = t.find(['=', ':']) else { return Line::Bad };
    let key = t[..sep].trim().trim_matches('"');
    if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.') {
        return Line::Bad;
    }
    let rest = t[sep + 1..].trim();
    let (value, quoted, after) = match rest.chars().next() {
        Some(q @ ('"' | '\'')) => {
            let body = &rest[1..];
            let mut v = String::new();
            let mut end = None;
            let mut it = body.char_indices();
            while let Some((i, c)) = it.next() {
                if c == q {
                    end = Some(i + 1);
                    break;
                }
                if c == '\\' && q == '"' {
                    if let Some((_, e)) = it.next() {
                        v.push(match e {
                            'n' => '\n',
                            't' => '\t',
                            e => e,
                        });
                    }
                    continue;
                }
                v.push(c);
            }
            match end {
                Some(e) => (v, q == '"', body[e..].trim()),
                // never closed: everything up to a comment is the value
                None => (v.split('#').next().unwrap_or("").trim().to_string(), false, ""),
            }
        }
        _ => {
            let (v, after) = match rest.find('#') {
                Some(i) => (&rest[..i], &rest[i..]),
                None => (rest, ""),
            };
            (v.trim().to_string(), false, after)
        }
    };
    let comment = if after.starts_with('#') { after.to_string() } else { String::new() };
    Line::Key { key: key.to_string(), value, equals: t.as_bytes()[sep] == b'=', quoted, comment }
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// A name like `hebrewlang new` makes: letters, digits, - and _.
fn clean_name(s: &str) -> String {
    let mut out = String::new();
    for c in s.trim().chars() {
        if c.is_alphanumeric() || c == '-' || c == '_' {
            out.push(c);
        } else if (c == ' ' || c == '.') && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_string()
}

/// `1.2.3` (and `1.2.3-beta`); `1` and `1.2` get their zeros, a `v` in
/// front goes.
fn clean_version(s: &str) -> Option<String> {
    let s = s.trim().trim_start_matches(['v', 'V']);
    let (s, suffix) = s.split_at(s.find(['-', '+']).unwrap_or(s.len()));
    let parts: Vec<&str> = s.split('.').collect();
    if parts.is_empty() || parts.len() > 3 || !parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    let mut v: Vec<String> = parts.iter().map(|p| p.trim_start_matches('0').to_string()).map(|p| if p.is_empty() { "0".into() } else { p }).collect();
    while v.len() < 3 {
        v.push("0".into());
    }
    Some(v.join(".") + suffix)
}

/// What the includes say: the files no other file includes (where a
/// program can start), and the includes that point at nothing.
fn start_files(root: &Path, files: &[PathBuf]) -> (Vec<String>, Vec<String>) {
    let canon = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let rel = |p: &Path| p.strip_prefix(root).unwrap_or(p).to_string_lossy().replace('\\', "/");
    let mut included: HashSet<PathBuf> = HashSet::new();
    let mut missing = vec![];
    for f in files {
        let Ok(text) = fs::read_to_string(f) else { continue };
        let (toks, _) = Lexer::new(&text, 0, 0).run();
        for w in toks.windows(2) {
            if let (Tok::Include, Tok::Path(p)) = (&w[0].tok, &w[1].tok) {
                match crate::modules::resolve(f.parent().unwrap_or(Path::new(".")), p) {
                    Ok(full) => {
                        included.insert(canon(&full));
                    }
                    Err(_) => missing.push(format!("{} includes {}, which isn't there", rel(f), p)),
                }
            }
        }
    }
    let starts = files.iter().filter(|f| !included.contains(&canon(f))).map(|f| rel(f)).collect();
    (starts, missing)
}

/// The fixed hebrewlang.toml for the project in `root`, and what was done
/// (or would be) to get there. `old` is the file as it is, if there is
/// one; `files` are the project's .heb files.
pub fn fix(old: Option<&str>, root: &Path, files: &[PathBuf]) -> (String, Vec<String>) {
    let mut notes = vec![];
    // the lines before any table, then each table with its lines; a known
    // [project] key is kept as Err(key) and written at the end
    let mut pre: Vec<Result<String, String>> = vec![];
    let mut tables: Vec<(String, String, Vec<Result<String, String>>)> = vec![];
    let has_project = old.unwrap_or("").lines().any(|l| matches!(parse_line(l), Line::Header(n, _) if n == "project"));
    let mut values: HashMap<String, (String, String)> = HashMap::new();
    let mut cur: Option<usize> = None;
    for raw in old.unwrap_or("").lines() {
        let in_project = cur.map(|i| tables[i].0 == "project").unwrap_or(true);
        let line = match parse_line(raw) {
            Line::Blank => Ok(raw.trim_end().to_string()),
            Line::Header(name, closed) => {
                let header = if closed { raw.trim().to_string() } else { format!("[{}]", name) };
                if !closed {
                    notes.push(format!("closed [{}] with its ]", name));
                }
                if name == "project" && tables.iter().any(|t| t.0 == "project") {
                    notes.push("joined the two [project] tables into one".into());
                    cur = tables.iter().position(|t| t.0 == "project");
                } else {
                    if name == "dependencies" {
                        notes.push("hebrewlang doesn't use [dependencies] yet (there are no packages to import); left as it is".into());
                    }
                    tables.push((name, header, vec![]));
                    cur = Some(tables.len() - 1);
                }
                continue;
            }
            Line::Key { key, value, equals, quoted, comment } if in_project && KNOWN.contains(&key.as_str()) => {
                if values.contains_key(&key) {
                    notes.push(format!("took out a second `{}` (the first one counts)", key));
                    continue;
                }
                if !equals {
                    notes.push(format!("wrote `{} =` for `{}:`", key, key));
                } else if !quoted {
                    notes.push(format!("put {}'s value in double quotes", key));
                }
                if cur.is_none() && has_project {
                    notes.push(format!("moved `{}` into [project]", key));
                }
                values.insert(key.clone(), (value, comment));
                Err(key)
            }
            Line::Key { key, .. } => {
                if in_project {
                    notes.push(format!("hebrewlang doesn't use `{}`; left as it is", key));
                }
                Ok(raw.trim_end().to_string())
            }
            Line::Bad => {
                notes.push(format!("this line isn't TOML, so it's a comment now: {}", raw.trim()));
                Ok(format!("# {}", raw.trim()))
            }
        };
        match cur {
            Some(i) => tables[i].2.push(line),
            None => pre.push(line),
        }
    }
    // keys written before any table go into [project]
    let mut moved: Vec<Result<String, String>> = vec![];
    pre.retain(|l| match l {
        Err(_) => {
            moved.push(l.clone());
            false
        }
        Ok(_) => true,
    });
    if !tables.iter().any(|t| t.0 == "project") {
        if old.is_some() {
            notes.push("added the [project] table".into());
        }
        tables.insert(0, ("project".into(), "[project]".into(), vec![]));
    }
    let pi = tables.iter().position(|t| t.0 == "project").unwrap();
    for (n, l) in moved.into_iter().enumerate() {
        tables[pi].2.insert(n, l);
    }

    // the values themselves
    let folder = root.canonicalize().ok().and_then(|p| p.file_name().map(|s| s.to_string_lossy().into_owned())).unwrap_or_default();
    let add = |key: &str, value: String, why: String, values: &mut HashMap<String, (String, String)>, notes: &mut Vec<String>| {
        notes.push(format!("{} = {}  ({})", key, quote(&value), why));
        let comment = values.get(key).map(|v| v.1.clone()).unwrap_or_default();
        values.insert(key.into(), (value, comment));
    };
    let name = values.get("name").map(|v| v.0.clone()).unwrap_or_default();
    let clean = clean_name(&name);
    if name.is_empty() {
        let n = clean_name(&folder);
        add("name", if n.is_empty() { "main".into() } else { n }, "the folder's name".into(), &mut values, &mut notes);
    } else if clean != name {
        add("name", if clean.is_empty() { "main".into() } else { clean }, format!("a name has letters, digits, - and _; it was {}", quote(&name)), &mut values, &mut notes);
    }
    match values.get("version").map(|v| v.0.clone()) {
        None => add("version", "0.1.0".into(), "every project starts there".into(), &mut values, &mut notes),
        Some(v) => match clean_version(&v) {
            Some(c) if c == v => {}
            Some(c) => add("version", c, format!("it was {}", quote(&v)), &mut values, &mut notes),
            None => add("version", "0.1.0".into(), format!("{} isn't like 1.2.3", quote(&v)), &mut values, &mut notes),
        },
    }
    let (starts, missing) = start_files(root, files);
    let main = values.get("main").map(|v| v.0.replace('\\', "/"));
    let main_ok = match &main {
        Some(m) => root.join(m).is_file(),
        None => root.join("src").join("main.heb").is_file(),
    };
    if !main_ok {
        let what = match &main {
            Some(m) => format!("{} isn't there", m),
            None => "there's no src/main.heb".to_string(),
        };
        let pick = if starts.len() == 1 { Some(starts[0].clone()) } else { starts.iter().find(|s| s.ends_with("main.heb")).cloned() };
        match pick {
            Some(p) => add("main", p, format!("{}; this is the file the program starts in: no other file includes it", what), &mut values, &mut notes),
            None if starts.is_empty() && files.is_empty() => notes.push(format!("{}, and there are no .heb files here yet", what)),
            None if starts.is_empty() => notes.push(format!("{}, and every file is included by another one, so there's no start to pick", what)),
            None => notes.push(format!("{}; the program could start in {}: set main = \"...\" to the right one", what, starts.join(", "))),
        }
    }
    for m in missing {
        notes.push(m);
    }

    // write it out: the keys where they were, missing ones after the
    // last key of [project]
    let render = |k: &str, values: &HashMap<String, (String, String)>| {
        let (v, c) = &values[k];
        if c.is_empty() { format!("{} = {}", k, quote(v)) } else { format!("{} = {} {}", k, quote(v), c) }
    };
    let placed: Vec<String> = tables[pi].2.iter().filter_map(|l| l.as_ref().err().cloned()).collect();
    let at = tables[pi].2.iter().rposition(|l| l.is_err() || l.as_ref().map(|s| !s.trim().is_empty() && !s.trim_start().starts_with('#')).unwrap_or(false)).map(|i| i + 1).unwrap_or(0);
    let extra: Vec<Result<String, String>> = KNOWN.iter().filter(|k| values.contains_key(**k) && !placed.contains(&k.to_string())).map(|k| Err(k.to_string())).collect();
    let tail = tables[pi].2.split_off(at);
    tables[pi].2.extend(extra);
    tables[pi].2.extend(tail);

    let mut out = String::new();
    let line = |l: &Result<String, String>| match l {
        Ok(s) => s.clone(),
        Err(k) => render(k, &values),
    };
    for l in &pre {
        out.push_str(&line(l));
        out.push('\n');
    }
    for (_, header, lines) in &tables {
        if !out.is_empty() && !out.ends_with("\n\n") {
            out.push('\n');
        }
        out.push_str(header);
        out.push('\n');
        for l in lines {
            out.push_str(&line(l));
            out.push('\n');
        }
    }
    while out.ends_with("\n\n") {
        out.pop();
    }
    let out = out.trim_start_matches('\n').to_string();
    (out, notes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str, files: &[(&str, &str)]) -> (PathBuf, Vec<PathBuf>) {
        let d = std::env::temp_dir().join(format!("hebrewlang-toml-{}-{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join(name)).unwrap();
        let d = d.join(name);
        let mut v = vec![];
        for (p, text) in files {
            let f = d.join(p);
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(&f, text).unwrap();
            v.push(f);
        }
        (d, v)
    }

    #[test]
    fn writes_a_missing_file() {
        let (d, f) = dir("hello", &[("src/main.heb", "print(1)\n")]);
        let (out, _) = fix(None, &d, &f);
        assert_eq!(out, "[project]\nname = \"hello\"\nversion = \"0.1.0\"\n");
        assert_eq!(fix(Some(&out), &d, &f), (out.clone(), vec![]));
    }

    #[test]
    fn repairs_what_is_there() {
        let (d, f) = dir("game", &[("src/main.heb", "print(1)\n")]);
        let old = "# my game\nname: space game\n[project\nversion = 1.2 # soon\nname = \"other\"\nauthor = \"noa\"\nthis is not toml\n\n[[tools]]\nx = 1\n";
        let (out, notes) = fix(Some(old), &d, &f);
        assert_eq!(out, "# my game\n\n[project]\nname = \"space-game\"\nversion = \"1.2.0\" # soon\nauthor = \"noa\"\n# this is not toml\n\n[[tools]]\nx = 1\n");
        assert!(notes.len() >= 6, "{:?}", notes);
        assert_eq!(fix(Some(&out), &d, &f).0, out);
    }

    #[test]
    fn versions() {
        assert_eq!(clean_version("1").as_deref(), Some("1.0.0"));
        assert_eq!(clean_version("v2.01").as_deref(), Some("2.1.0"));
        assert_eq!(clean_version("1.2.3-beta.1").as_deref(), Some("1.2.3-beta.1"));
        assert_eq!(clean_version("soon"), None);
    }

    #[test]
    fn finds_where_the_program_starts() {
        let (d, f) = dir("tool", &[("game.heb", "include lib\\util.heb\nprint(twice(2))\n"), ("lib/util.heb", "fn twice(int n) { return n * 2 }\n")]);
        let (out, notes) = fix(Some("[project]\nname = \"tool\"\nversion = \"0.1.0\"\n"), &d, &f);
        assert_eq!(out, "[project]\nname = \"tool\"\nversion = \"0.1.0\"\nmain = \"game.heb\"\n");
        assert!(notes[0].contains("no other file includes it"), "{:?}", notes);
        assert_eq!(project(&out)["main"], "game.heb");
    }

    #[test]
    fn reports_missing_includes_and_several_starts() {
        let (d, f) = dir("two", &[("a.heb", "include gone.heb\n"), ("b.heb", "print(2)\n")]);
        let (_, notes) = fix(None, &d, &f);
        assert!(notes.iter().any(|n| n.contains("a.heb, b.heb")), "{:?}", notes);
        assert!(notes.iter().any(|n| n == "a.heb includes gone.heb, which isn't there"), "{:?}", notes);
    }
}
