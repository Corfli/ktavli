// corfli: the build tool. `corfli build` makes a release build; add -d for
// a debug build. Everything (compiler, assembler, linker) is in this binary.

mod ast;
mod check;
mod codegen;
mod diag;
mod doubles;
mod effects;
mod elf;
mod files;
mod keys;
mod emit;
mod flow;
mod fmt;
mod hebrew;
mod he_msgs;
mod he_runtime;
mod ir;
mod lexer;
mod lir;
mod lists;
mod lower;
mod modules;
mod obf;
mod opt;
mod par;
mod parser;
mod prune;
mod random;
mod pe;
mod regalloc;
mod runtime;
mod strings;
mod structs;
mod system;
mod tasks;
mod term;
mod threads;
mod toml;
mod vector;
mod x86;

use std::collections::HashMap;
use std::fs;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process;
use std::time::Instant;

use codegen::Os;
use diag::{Diag, SourceFile, Style};

const VERSION: &str = env!("CARGO_PKG_VERSION");

const USAGE: &str = "\
Usage: hebrewlang <command> [options] [file]

Commands:
  new <name>    Create a new project
  build         Build the program
  run           Build and run the program
  check         Check for errors without building
  test          Build and run the programs in tests/
  fmt           Lay out the code the standard way
  convert <f>   Turn English code (.cfl) into Hebrew (.heb), or back
  fix           Repair hebrewlang.toml, or make one
  clean         Remove the out folder

Options:
  -d, --debug       Debug build
  -w, --windows     Build a Windows .exe
  -l, --linux       Build a Linux executable
  -o, --out <path>  Output file (convert: - prints it)
      --check       fmt, fix: say what would change, change nothing
  -h, --help        Print help
  -V, --version     Print version
";

/// `hebrewlang --help`: everything, including what USAGE leaves out.
const HELP: &str = "\
The compiler for hebrewlang, a programming language written in Hebrew

Usage: hebrewlang <command> [options] [file] [-- args]

Commands:
  new <name>    Create a new project in the folder <name>
  build         Build the program
  run           Build and run the program
  check         Check for errors without building
  test          Build and run the programs in tests/
  fmt           Lay out the code the standard way
  convert <f>   x.cfl (English, Corfli) -> x.heb (Hebrew), or x.heb -> x.cfl
  fix           Repair hebrewlang.toml, or make one
  clean         Remove the out folder
  help          Print this help

Without a file, hebrewlang works on the project it's in: it looks for
hebrewlang.toml here and in the folders above, and starts at src/main.heb.
Name a .heb file to work on just that. test and fmt also take a folder.

Options:
  -d, --debug          Debug build: builds faster, stops on overflow
                       (goes to out/debug/)
  -w, --windows        Build a Windows .exe (the default on Windows)
  -l, --linux          Build a Linux executable (the default on Linux)
  -t, --target <os>    Build for linux or windows (same as -l and -w)
  -o, --out <path>     Write the program here instead of out/
                       (convert: the converted file; - prints it)
  -j, --jobs <n>       Build on n threads (default: every core)
      --check          fmt, fix: say what would change, change nothing
  -h, --help           Print this help
  -V, --version        Print the version
  -- <args>            run: pass everything after -- to the program

Examples:
  hebrewlang new shalom            make a project (then cd shalom)
  hebrewlang run                   build and run it
  hebrewlang run game.heb -- 3     run one file and give it the argument 3
  hebrewlang build -w              build out/shalom.exe for Windows
  hebrewlang convert snake.cfl     write snake.heb, the same program in Hebrew
";

fn print_help() -> ! {
    print!("hebrewlang {}\n{}", VERSION, HELP);
    process::exit(0);
}

struct Args {
    cmd: String,
    debug: bool,
    no_opt: bool,
    check: bool,
    os: Os,
    /// Obfuscation level (`-b<1..6>`); 0 = off.
    obf: u8,
    file: Option<PathBuf>,
    out: Option<PathBuf>,
    name: Option<String>,
    rest: Vec<String>,
}

struct Style2 {
    st: Style,
}

impl Style2 {
    fn green(&self, s: &str) -> String {
        self.st.paint("1;32", s)
    }
    fn red(&self, s: &str) -> String {
        self.st.paint("1;31", s)
    }
}

fn host() -> Os {
    if cfg!(windows) {
        Os::Windows
    } else {
        Os::Linux
    }
}

fn fail(msg: &str) -> ! {
    let st = Style2 { st: Style { color: std::io::stderr().is_terminal() } };
    eprintln!("{}: {}", st.red("error"), msg);
    process::exit(1);
}

/// Parses an obfuscation level (1-6), or stops with an error.
fn obf_level(s: &str) -> u8 {
    match s.parse::<u8>() {
        Ok(n) if (1..=6).contains(&n) => n,
        _ => fail(&format!("obfuscation level must be 1 to 6, not `{}` (1 = fastest, 6 = strongest)", s)),
    }
}

fn parse_args() -> Args {
    let mut it = std::env::args().skip(1).peekable();
    let mut a = Args { cmd: String::new(), debug: false, no_opt: false, check: false, os: host(), obf: 0, file: None, out: None, name: None, rest: vec![] };
    while let Some(x) = it.next() {
        match x.as_str() {
            "--" => {
                a.rest = it.by_ref().collect();
                break;
            }
            "-h" | "--help" => print_help(),
            "-V" | "--version" => {
                println!("hebrewlang {}", VERSION);
                process::exit(0);
            }
            "-d" | "--debug" => a.debug = true,
            // release build with the simple backend (for comparing backends)
            "--no-opt" => a.no_opt = true,
            "--check" => a.check = true,
            "-w" | "--windows" => a.os = Os::Windows,
            "-l" | "--linux" => a.os = Os::Linux,
            "-t" | "--target" => {
                let v = it.next().unwrap_or_else(|| fail("-t needs a target: linux or windows"));
                a.os = match v.to_ascii_lowercase().as_str() {
                    "linux" => Os::Linux,
                    "windows" | "win" => Os::Windows,
                    _ => fail(&format!("unknown target `{}`; use linux or windows", v)),
                };
            }
            "-o" | "--out" => {
                let v = it.next().unwrap_or_else(|| fail("-o needs a path"));
                a.out = Some(PathBuf::from(v));
            }
            "-j" | "--jobs" => {
                let v = it.next().unwrap_or_else(|| fail("-j needs a number of threads"));
                let n = v.parse::<usize>().ok().filter(|&n| n > 0).unwrap_or_else(|| fail(&format!("-j needs a number of threads, not `{}`", v)));
                par::set_jobs(n);
            }
            // obfuscate the output: -b (level 3), -b6, or -b 6 (see obf.rs)
            "-b" | "--obfuscate" => {
                a.obf = match it.peek() {
                    Some(v) if !v.is_empty() && v.bytes().all(|c| c.is_ascii_digit()) => {
                        let v = it.next().unwrap();
                        obf_level(&v)
                    }
                    _ => 3,
                };
            }
            s if s.starts_with("-b") => a.obf = obf_level(&s[2..]),
            s if s.starts_with("--obfuscate=") => a.obf = obf_level(&s["--obfuscate=".len()..]),
            s if s.starts_with('-') => fail(&format!("unknown option `{}` (see hebrewlang --help)", s)),
            s if a.cmd.is_empty() => a.cmd = s.to_string(),
            s if a.cmd == "new" && a.name.is_none() => a.name = Some(s.to_string()),
            s if a.file.is_none() => a.file = Some(PathBuf::from(s)),
            s => fail(&format!("unexpected `{}` (see hebrewlang --help)", s)),
        }
    }
    a
}

fn main() {
    let a = parse_args();
    check::set_target(a.os == Os::Windows);
    match a.cmd.as_str() {
        "" => print!("{}", USAGE),
        "help" => print_help(),
        "new" => cmd_new(&a),
        "build" => {
            build(&a);
        }
        "run" => cmd_run(&a),
        "check" => cmd_check(&a),
        "clean" => cmd_clean(&a),
        "test" => cmd_test(&a),
        "fmt" => cmd_fmt(&a),
        "fix" => cmd_fix(&a),
        "convert" => cmd_convert(&a),
        c => fail(&format!("unknown command `{}` (see hebrewlang --help)", c)),
    }
}

// ---------- projects ----------

struct Project {
    name: String,
    root: PathBuf,
    entry: PathBuf,
    out_dir: PathBuf,
}

fn project(a: &Args) -> Project {
    if let Some(f) = &a.file {
        if !f.is_file() {
            fail(&format!("can't find {}", f.display()));
        }
        let root = f.parent().map(|p| if p.as_os_str().is_empty() { Path::new(".") } else { p }).unwrap_or(Path::new(".")).to_path_buf();
        let name = f.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "main".into());
        let out_dir = root.join("out");
        return Project { name, root, entry: f.clone(), out_dir };
    }
    let mut dir = std::env::current_dir().unwrap_or_else(|_| fail("can't read the current folder"));
    loop {
        let toml = dir.join("hebrewlang.toml");
        if toml.is_file() {
            let text = fs::read_to_string(&toml).unwrap_or_else(|e| fail(&format!("can't read {}: {}", toml.display(), e)));
            let keys = toml::project(&text);
            let name = keys.get("name").filter(|n| !n.is_empty()).cloned().unwrap_or_else(|| dir.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "main".into()));
            let entry = match keys.get("main") {
                Some(m) => dir.join(m.replace('\\', "/")),
                None => dir.join("src").join("main.heb"),
            };
            if !entry.is_file() {
                fail(&format!("this project has no {}\n  set main = \"file.heb\" in hebrewlang.toml to start somewhere else (hebrewlang fix can look for it)", entry.display()));
            }
            return Project { name, out_dir: dir.join("out"), entry, root: dir };
        }
        if !dir.pop() {
            fail("there's no hebrewlang.toml in this folder or any folder above it\n  make a project with: hebrewlang new <name>\n  or name a file: hebrewlang run shalom.heb");
        }
    }
}

fn cmd_new(a: &Args) {
    let name = a.name.clone().unwrap_or_else(|| fail("give the project a name: hebrewlang new shalom"));
    if name.is_empty() || !name.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-') {
        fail("a project name can have letters, digits, - and _");
    }
    let dir = PathBuf::from(&name);
    if dir.exists() {
        fail(&format!("{} already exists", dir.display()));
    }
    let write = |p: PathBuf, s: &str| fs::write(&p, s).unwrap_or_else(|e| fail(&format!("can't write {}: {}", p.display(), e)));
    fs::create_dir_all(dir.join("src")).unwrap_or_else(|e| fail(&format!("can't make {}: {}", dir.display(), e)));
    write(dir.join("hebrewlang.toml"), &format!("[project]\nname = \"{}\"\nversion = \"0.1.0\"\n", name));
    write(dir.join("src").join("main.heb"), "תדפיס(\"שלום, עולם\")\n");
    write(dir.join(".gitignore"), "out/\n");
    let st = Style2 { st: Style { color: std::io::stderr().is_terminal() } };
    eprintln!("  {} {}/  (hebrewlang.toml, src/main.heb)", st.green("created"), name);
}

/// `convert x.cfl` writes x.heb (English to Hebrew), `convert x.heb` writes
/// x.cfl; `-o -` prints it instead.
fn cmd_convert(a: &Args) {
    let f = a.file.clone().unwrap_or_else(|| fail("name a file to convert: hebrewlang convert game.cfl (or game.heb)"));
    let to_he = match f.extension().and_then(|e| e.to_str()) {
        Some("cfl") => true,
        Some("heb") => false,
        _ => fail("convert takes an English .cfl file or a Hebrew .heb file"),
    };
    let text = fs::read_to_string(&f).unwrap_or_else(|e| fail(&format!("can't read {}: {}", f.display(), e)));
    let res = if to_he { hebrew::to_hebrew(&text) } else { hebrew::to_english(&text) };
    let conv = match res {
        Ok(t) => t,
        Err(diags) => {
            report(&diags, &[SourceFile::new(f.display().to_string(), text)]);
            process::exit(1);
        }
    };
    let out = a.out.clone().unwrap_or_else(|| f.with_extension(if to_he { "heb" } else { "cfl" }));
    if out.as_os_str() == "-" {
        print!("{}", conv);
        return;
    }
    if out.exists() {
        fail(&format!("{} already exists; pick another name with -o", out.display()));
    }
    fs::write(&out, conv).unwrap_or_else(|e| fail(&format!("can't write {}: {}", out.display(), e)));
    let st = Style2 { st: Style { color: std::io::stderr().is_terminal() } };
    eprintln!("  {} {} -> {}", st.green("converted"), f.display(), out.display());
}

fn cmd_clean(a: &Args) {
    if a.file.is_some() {
        fail("clean works on projects; delete the out/ folder next to your file instead");
    }
    let p = project(a);
    if p.out_dir.exists() {
        fs::remove_dir_all(&p.out_dir).unwrap_or_else(|e| fail(&format!("can't delete {}: {}", p.out_dir.display(), e)));
    }
    let st = Style2 { st: Style { color: std::io::stderr().is_terminal() } };
    eprintln!("  {} {}", st.green("cleaned"), p.out_dir.display());
}

/// A file laid out the standard way: a .heb one goes through English and
/// back (so `אז:` and `סוף` come out the standard way too).
fn format_any(f: &Path, text: &str) -> Result<String, &'static str> {
    if f.extension().map(|e| e == "heb").unwrap_or(false) {
        let en = hebrew::to_english(text).map_err(|_| "it has mistakes; hebrewlang check shows them")?;
        let en = fmt::format(&en)?;
        hebrew::to_hebrew(&en).map_err(|_| "it has mistakes; hebrewlang check shows them")
    } else {
        fmt::format(text)
    }
}

fn cmd_fmt(a: &Args) {
    let (root, files) = match &a.file {
        Some(f) if f.is_file() => (f.parent().unwrap_or(Path::new(".")).to_path_buf(), vec![f.clone()]),
        Some(f) if f.is_dir() => (f.clone(), cfl_files(f)),
        Some(f) => fail(&format!("can't find {}", f.display())),
        None => {
            let p = project(a);
            let files = cfl_files(&p.root);
            (p.root, files)
        }
    };
    let st = Style2 { st: Style { color: std::io::stderr().is_terminal() } };
    let (mut changed, mut bad) = (0, 0);
    for f in &files {
        let name = display_path(f, &root);
        let text = fs::read_to_string(f).unwrap_or_else(|e| fail(&format!("can't read {}: {}", f.display(), e)));
        match format_any(f, &text) {
            Ok(s) if s == text => {}
            Ok(s) => {
                changed += 1;
                if a.check {
                    eprintln!("  {} {}", st.red("unformatted"), name);
                } else {
                    fs::write(f, s).unwrap_or_else(|e| fail(&format!("can't write {}: {}", f.display(), e)));
                    eprintln!("  {} {}", st.green("formatted"), name);
                }
            }
            Err(why) => {
                bad += 1;
                eprintln!("  {} {}: {}", st.red("skipped"), name, why);
            }
        }
    }
    let n = files.len();
    let files_word = if n == 1 { "file" } else { "files" };
    let skipped = if bad > 0 { format!(", {} skipped", bad) } else { String::new() };
    if changed == 0 {
        eprintln!("  {} {} {}, all formatted{}", st.green("checked"), n, files_word, skipped);
    } else if a.check {
        eprintln!("  {} of {} {} need formatting{} (run hebrewlang fmt)", changed, n, files_word, skipped);
    } else {
        eprintln!("  formatted {} of {} {}{}", changed, n, files_word, skipped);
    }
    if bad > 0 || (a.check && changed > 0) {
        process::exit(1);
    }
}

/// `corfli fix`: corfli.toml as it should be. Finds the project's folder
/// like the other commands; without one it's the current folder, and the
/// file is made there.
fn cmd_fix(a: &Args) {
    let start = match &a.file {
        Some(f) if f.is_dir() => f.clone(),
        Some(f) => fail(&format!("hebrewlang fix works on a project's folder, not {}", f.display())),
        None => std::env::current_dir().unwrap_or_else(|_| fail("can't read the current folder")),
    };
    let mut root = start.clone();
    while !root.join("hebrewlang.toml").is_file() {
        if !root.pop() {
            root = start.clone();
            break;
        }
    }
    let path = root.join("hebrewlang.toml");
    let has_code = |d: &Path| fs::read_dir(d).map(|rd| rd.flatten().any(|e| is_source(&e.path()))).unwrap_or(false);
    if !path.is_file() && !has_code(&root) && !has_code(&root.join("src")) {
        fail(&format!("there's no hebrewlang.toml and no .heb files in {}\n  make a project with: hebrewlang new <name>", root.display()));
    }
    let old = if path.is_file() { Some(fs::read_to_string(&path).unwrap_or_else(|e| fail(&format!("can't read {}: {}", path.display(), e)))) } else { None };
    // (tests aren't where a program starts)
    let files: Vec<PathBuf> = cfl_files(&root).into_iter().filter(|f| !f.strip_prefix(&root).map(|r| r.starts_with("tests")).unwrap_or(false)).collect();
    let (text, notes) = toml::fix(old.as_deref(), &root, &files);
    let st = Style2 { st: Style { color: std::io::stderr().is_terminal() } };
    let shown = display_path(&path, &std::env::current_dir().unwrap_or_default());
    let changed = old.as_deref() != Some(text.as_str());
    if !changed {
        eprintln!("  {} {}: nothing to fix", st.green("checked"), shown);
    } else if a.check {
        eprintln!("  {} {} needs fixing (run hebrewlang fix):", st.red("broken"), shown);
    } else {
        fs::write(&path, &text).unwrap_or_else(|e| fail(&format!("can't write {}: {}", path.display(), e)));
        eprintln!("  {} {}", st.green(if old.is_some() { "fixed" } else { "wrote" }), shown);
    }
    for n in &notes {
        eprintln!("      {}", n);
    }
    if a.check && changed {
        process::exit(1);
    }
}

/// A program's file: Hebrew .heb, or English .cfl.
fn is_source(p: &Path) -> bool {
    p.extension().map(|x| x == "heb" || x == "cfl").unwrap_or(false)
}

/// Every .heb (and .cfl) file in a folder and the folders in it, but not
/// out/ or hidden folders.
fn cfl_files(dir: &Path) -> Vec<PathBuf> {
    let mut v = vec![];
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        let Ok(rd) = fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name();
            let name = name.to_string_lossy();
            if p.is_dir() {
                if !name.starts_with('.') && name != "out" {
                    todo.push(p);
                }
            } else if is_source(&p) {
                v.push(p);
            }
        }
    }
    v.sort();
    v
}

// ---------- compiling ----------

fn display_path(p: &Path, root: &Path) -> String {
    let rel = p.strip_prefix(root).unwrap_or(p);
    rel.to_string_lossy().into_owned()
}

struct Loaded {
    srcs: Vec<SourceFile>,
    unit: check::Unit,
    diags: Vec<Diag>,
}

/// Reads the entry file and everything it includes.
fn load(entry: &Path, root: &Path) -> Loaded {
    let root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut srcs: Vec<SourceFile> = vec![];
    let mut asts = vec![];
    let mut includes: Vec<Vec<u32>> = vec![];
    let mut ids: HashMap<PathBuf, u32> = HashMap::new();
    let mut diags = vec![];
    let first = fs::canonicalize(entry).unwrap_or_else(|e| fail(&format!("can't read {}: {}", entry.display(), e)));
    let mut queue = vec![first.clone()];
    ids.insert(first, 0);
    let mut i = 0;
    while i < queue.len() {
        // the files found so far are read and parsed at once, on all cores;
        // their includes are then taken in order, so ids come out as before
        let batch: Vec<(usize, PathBuf)> = (i..queue.len()).map(|k| (k, queue[k].clone())).collect();
        let parsed = par::map(batch, |(k, path)| {
            let mut bad = None;
            let text = match fs::read(&path) {
                Ok(b) => String::from_utf8(b).unwrap_or_else(|e| {
                    bad = Some(Diag::plain(format!("{} isn't valid UTF-8 text", display_path(&path, &root))));
                    String::from_utf8_lossy(e.as_bytes()).into_owned()
                }),
                Err(e) => fail(&format!("can't read {}: {}", path.display(), e)),
            };
            let heb = path.extension().map(|e| e == "heb").unwrap_or(false);
            let (ast, errs) = parser::parse_file_as(&text, k as u32, heb);
            (path, text, ast, errs, bad)
        });
        for (path, text, ast, mut errs, bad) in parsed {
            let fid = i as u32;
            diags.extend(bad);
            srcs.push(SourceFile::new(display_path(&path, &root), text));
            diags.append(&mut errs);
            let mut inc = vec![];
            let dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();
            for it in &ast.items {
                if let ast::Item::Include { path: p, span } = it {
                    let found = modules::resolve(&dir, p);
                    match found.as_ref().map(fs::canonicalize) {
                        Ok(Ok(c)) if c.is_file() => {
                            let id = match ids.get(&c) {
                                Some(&id) => id,
                                None => {
                                    let id = queue.len() as u32;
                                    ids.insert(c.clone(), id);
                                    queue.push(c);
                                    id
                                }
                            };
                            if id != fid && !inc.contains(&id) {
                                inc.push(id);
                            }
                        }
                        _ => {
                            let full = found.unwrap_or_else(|f| f);
                            let looked = format!("looked for {}", full.display());
                            diags.push(Diag::new(*span, format!("can't find {}", p)).note(looked));
                        }
                    }
                }
            }
            asts.push(ast);
            includes.push(inc);
            i += 1;
        }
    }
    // `term` and `timer` come from a few lines of Corfli each, there for
    // every file (unless the program has its own)
    for (word, he, prelude) in [("term", "מסוף", TERM_PRELUDE), ("timer", "טיימר", TIMER_PRELUDE)] {
        let own = asts.iter().any(|a| {
            a.items.iter().any(|it| match it {
                ast::Item::Struct(s) => s.name == word,
                ast::Item::Fn(f) => f.name == word && f.recv.is_none(),
                ast::Item::Enum(e) => e.name == word,
                _ => false,
            })
        });
        if own || !srcs.iter().any(|s| has_word(&s.text, word) || s.text.contains(he)) {
            continue;
        }
        let fid = srcs.len() as u32;
        let (ast, errs) = parser::parse_file(prelude, fid);
        diags.extend(errs);
        let name = format!("<{}>", word);
        srcs.push(SourceFile::new(name, prelude.into()));
        asts.push(ast);
        for inc in includes.iter_mut() {
            inc.push(fid);
        }
        includes.push(vec![]);
    }
    Loaded { srcs, unit: check::Unit { files: asts, includes, entry: 0 }, diags }
}

/// `t := term` is a terminal of its own: `t.run(cmd)` keeps what the
/// command prints in `t.output`, where no other term sees it.
const TERM_PRELUDE: &str = "\
struct term {
    string output
}

fn term.run(mut self, string command) -> int {
    self.output += __term_capture(command)
    return __term_code()
}

fn term.clear(mut self) {
    self.output = \"\"
}
";

/// `t := timer` is a stopwatch of its own; `timer` alone is one for the
/// whole program (a global the checker adds, see Checker::timer_global).
/// stop() works out how long it ran since start(), from clock().
const TIMER_PRELUDE: &str = "\
struct timer {
    int.long ns
    double us
    double ms
    double s
    string output
    int.long started
    bool running
}

fn timer.start(mut self) {
    self.running = true
    self.started = clock()
}

fn timer.stop(mut self) {
    now := clock()
    if self.running {
        self.ns = now - self.started
        self.running = false
    }
    self.us = double(self.ns) / 1000.0
    self.ms = double(self.ns) / 1000000.0
    self.s = double(self.ns) / 1000000000.0
    self.output = __timer_text(self.ns)
}

fn __timer_text(int.long ns) -> string {
    if ns < 1000 {
        return \"{ns} ns\"
    }
    if ns < 1000000 {
        return \"{double(ns) / 1000.0:.3} µs\"
    }
    if ns < 1000000000 {
        return \"{double(ns) / 1000000.0:.3} ms\"
    }
    return \"{double(ns) / 1000000000.0:.3} s\"
}
";

/// `word` in `text`, not as part of a longer name.
fn has_word(text: &str, word: &str) -> bool {
    let b = text.as_bytes();
    let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    text.match_indices(word).any(|(i, _)| (i == 0 || !ident(b[i - 1])) && b.get(i + word.len()).map(|&c| !ident(c)).unwrap_or(true))
}

fn report(diags: &[Diag], srcs: &[SourceFile]) {
    let st = Style { color: std::io::stderr().is_terminal() };
    // a mistake in a .heb file is told in Hebrew (and one with no place, when
    // the program starts in a .heb file)
    let heb = |d: &Diag| {
        let f = match d.span {
            Some(sp) => srcs.get(sp.file as usize),
            None => srcs.first(),
        };
        f.map(|f| f.display.ends_with(".heb")).unwrap_or(false)
    };
    for d in diags {
        if heb(d) {
            eprint!("{}", diag::render_he(d, srcs, &st));
        } else {
            eprint!("{}", diag::render(d, srcs, &st));
        }
        eprintln!();
    }
}

/// Front end: returns the checked program or prints the errors and stops.
/// CORFLI_TIME=1: how long each stage of a build took, on stderr.
pub(crate) fn stage(name: &str) {
    use std::sync::Mutex;
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    if std::env::var_os("CORFLI_TIME").is_none() {
        return;
    }
    let mut last = LAST.lock().unwrap();
    let now = Instant::now();
    if let Some(t) = *last {
        eprintln!("  {:>8.1} ms  {}", (now - t).as_secs_f64() * 1000.0, name);
    }
    *last = Some(now);
}

fn front(p: &Project) -> (ir::Program, Vec<SourceFile>) {
    match compile(p) {
        Ok(r) => r,
        Err(()) => process::exit(1),
    }
}

/// Front end: the checked program, or Err after printing the errors.
fn compile(p: &Project) -> Result<(ir::Program, Vec<SourceFile>), ()> {
    stage("start");
    let l = load(&p.entry, &p.root);
    he_runtime::set(p.entry.extension().map(|e| e == "heb").unwrap_or(false));
    stage("read and parse");
    let mut diags = l.diags;
    let mut prog = None;
    if diags.is_empty() {
        let (pr, mut d) = check::Checker::new(&l.unit, &l.srcs).run();
        stage("check");
        diags.append(&mut d);
        if let Some(mut pr) = pr {
            for f in &pr.funcs {
                diags.extend(flow::check(f, &pr.globals, &l.srcs));
            }
            stage("flow");
            prune::enum_cases(&mut pr);
            prog = Some(pr);
        }
    }
    if !diags.is_empty() {
        report(&diags, &l.srcs);
        let st = Style2 { st: Style { color: std::io::stderr().is_terminal() } };
        let n = diags.len();
        if p.entry.extension().map(|e| e == "heb").unwrap_or(false) {
            let errs = if n == 1 { "שגיאה אחת".to_string() } else { format!("{} שגיאות", n) };
            eprintln!("\u{200f}{}: אי אפשר לקמפל את {} ({})", st.red("שגיאה"), p.name, errs);
        } else {
            eprintln!("{}: couldn't compile {} ({} error{})", st.red("error"), p.name, n, if n == 1 { "" } else { "s" });
        }
        return Err(());
    }
    Ok((prog.unwrap(), l.srcs))
}

/// Makes the executable for a checked program; gives back its size.
fn write_exe(prog: &ir::Program, srcs: &[SourceFile], a: &Args, out: &Path) -> usize {
    let mut img = codegen::generate(prog, srcs, &codegen::Opts { os: a.os, debug: a.debug, optimize: !a.debug && !a.no_opt, obf: a.obf });
    let bytes = match a.os {
        Os::Linux => elf::write(&mut img),
        Os::Windows => pe::write(&mut img),
    };
    stage("runtime and file");
    if let Some(parent) = out.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).unwrap_or_else(|e| fail(&format!("can't make {}: {}", parent.display(), e)));
        }
    }
    let _ = fs::remove_file(out);
    fs::write(out, &bytes).unwrap_or_else(|e| fail(&format!("can't write {}: {}", out.display(), e)));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(out, fs::Permissions::from_mode(0o755));
    }
    bytes.len()
}

fn build(a: &Args) -> PathBuf {
    let t0 = Instant::now();
    let p = project(a);
    let st = Style2 { st: Style { color: std::io::stderr().is_terminal() } };
    let mode = if a.debug { "debug" } else { "release" };
    let target = if a.os == host() { String::new() } else { format!(", {}", a.os.name()) };
    eprintln!("  {} {} ({}{})", st.green("compiling"), p.name, mode, target);
    let (prog, srcs) = front(&p);
    let out = match &a.out {
        // a Windows program named without an extension gets .exe, or
        // Windows won't run it by that name
        Some(o) if a.os == Os::Windows && o.extension().is_none() => o.with_extension("exe"),
        Some(o) => o.clone(),
        None => {
            let dir = if a.debug { p.out_dir.join("debug") } else { p.out_dir.clone() };
            let file = if a.os == Os::Windows { format!("{}.exe", p.name) } else { p.name.clone() };
            dir.join(file)
        }
    };
    let size = write_exe(&prog, &srcs, a, &out);
    let shown = out.strip_prefix(std::env::current_dir().unwrap_or_default()).unwrap_or(&out).display().to_string();
    eprintln!("   {} {}  {} bytes  ({:.2}s)", st.green("->"), shown, size, t0.elapsed().as_secs_f64());
    out
}

// ---------- tests ----------

/// The test programs: a file, every .heb in a folder, or the project's tests/.
fn test_files(a: &Args) -> (PathBuf, Vec<PathBuf>) {
    let dir = match &a.file {
        Some(f) if f.is_file() => return (f.parent().unwrap_or(Path::new(".")).to_path_buf(), vec![f.clone()]),
        Some(f) if f.is_dir() => f.clone(),
        Some(f) => fail(&format!("can't find {}", f.display())),
        None => {
            let mut dir = std::env::current_dir().unwrap_or_else(|_| fail("can't read the current folder"));
            loop {
                if dir.join("hebrewlang.toml").is_file() {
                    break dir.join("tests");
                }
                if !dir.pop() {
                    fail("there's no hebrewlang.toml here or above; name a test file or folder: hebrewlang test tests/");
                }
            }
        }
    };
    let mut files = vec![];
    if let Ok(rd) = fs::read_dir(&dir) {
        for e in rd.flatten() {
            let p = e.path();
            if is_source(&p) {
                files.push(p);
            } else if p.is_dir() && p.join("main.heb").is_file() {
                files.push(p.join("main.heb"));
            } else if p.is_dir() && p.join("main.cfl").is_file() {
                files.push(p.join("main.cfl"));
            }
        }
    }
    files.sort();
    (dir, files)
}

/// `corfli test`: builds and runs each test program. A test passes when it
/// ends with code 0 and, if there's a NAME.out next to it, prints exactly
/// that. NAME.in, if there is one, is its input.
fn cmd_test(a: &Args) {
    if a.os != host() {
        fail(&format!("tests run on this computer; build a {} program with `hebrewlang build {}` instead", a.os.name(), if a.os == Os::Windows { "-w" } else { "-l" }));
    }
    let st = Style2 { st: Style { color: std::io::stderr().is_terminal() } };
    let (dir, files) = test_files(a);
    if files.is_empty() {
        fail(&format!(
            "no tests in {}\n  a test is a .heb program there; it passes when it ends without an error\n  (use assert(...) to check things)",
            dir.display()
        ));
    }
    // a project's test programs go to out/tests, others next to them in out/
    let out_dir = match dir.parent() {
        Some(p) if p.join("hebrewlang.toml").is_file() && dir.file_name().map(|n| n == "tests").unwrap_or(false) => p.join("out").join("tests"),
        _ => dir.join("out"),
    };
    let t0 = Instant::now();
    eprintln!("  {} {} program{} in {}", st.green("testing"), files.len(), if files.len() == 1 { "" } else { "s" }, dir.display());
    let (mut passed, mut failed) = (0, 0);
    for f in &files {
        let is_main = f.file_name().map(|n| n == "main.heb" || n == "main.cfl").unwrap_or(false);
        let base = if is_main { f.parent().unwrap().to_path_buf() } else { f.with_extension("") };
        let name = base.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let root = f.parent().unwrap_or(Path::new(".")).to_path_buf();
        let p = Project { name: name.clone(), out_dir: out_dir.clone(), entry: f.clone(), root };
        let exe = out_dir.join(if a.os == Os::Windows { format!("{}.exe", name) } else { name.clone() });
        let problem = match compile(&p) {
            Err(()) => Some(String::from("it doesn't compile (see above)")),
            Ok((prog, srcs)) => {
                write_exe(&prog, &srcs, a, &exe);
                let input = fs::read(base.with_extension("in")).unwrap_or_default();
                match process::Command::new(&exe).stdin(process::Stdio::piped()).stdout(process::Stdio::piped()).stderr(process::Stdio::piped()).spawn() {
                    Err(e) => Some(format!("couldn't start it: {}", e)),
                    Ok(mut child) => {
                        use std::io::Write;
                        let _ = child.stdin.take().unwrap().write_all(&input);
                        let r = child.wait_with_output().unwrap_or_else(|e| fail(&format!("couldn't run {}: {}", name, e)));
                        let out = String::from_utf8_lossy(&r.stdout);
                        let err = String::from_utf8_lossy(&r.stderr);
                        let want = fs::read_to_string(base.with_extension("out")).ok();
                        if !r.status.success() {
                            let code = r.status.code().map(|c| format!("code {}", c)).unwrap_or_else(|| "a signal".into());
                            Some(format!("it ended with {}\n{}", code, err.trim_end()))
                        } else if let Some(w) = want.filter(|w| *w != out) {
                            let line = w.lines().zip(out.lines()).position(|(x, y)| x != y).unwrap_or(w.lines().count().min(out.lines().count()));
                            Some(format!(
                                "its output differs from {}.out at line {}\n  want: {}\n  got:  {}",
                                name,
                                line + 1,
                                w.lines().nth(line).unwrap_or("(nothing)"),
                                out.lines().nth(line).unwrap_or("(nothing)")
                            ))
                        } else {
                            None
                        }
                    }
                }
            }
        };
        match problem {
            None => {
                passed += 1;
                eprintln!("    {}      {}", st.green("ok"), name);
            }
            Some(why) => {
                failed += 1;
                eprintln!("    {}  {}", st.red("FAILED"), name);
                for l in why.lines() {
                    eprintln!("            {}", l);
                }
            }
        }
    }
    let secs = t0.elapsed().as_secs_f64();
    if failed > 0 {
        eprintln!("  {} {} of {} ({:.2}s)", st.red("failed"), failed, passed + failed, secs);
        process::exit(1);
    }
    eprintln!("  {} all {} ({:.2}s)", st.green("passed"), passed, secs);
}

fn cmd_run(a: &Args) {
    if a.os != host() {
        fail(&format!("a {} program can't run on this computer; build it with `hebrewlang build {}` and copy it over", a.os.name(), if a.os == Os::Windows { "-w" } else { "-l" }));
    }
    let out = build(a);
    let exe = if out.is_absolute() || out.components().count() > 1 { out.clone() } else { Path::new(".").join(&out) };
    match process::Command::new(&exe).args(&a.rest).status() {
        Ok(s) => {
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                if let Some(sig) = s.signal() {
                    process::exit(128 + sig);
                }
            }
            process::exit(s.code().unwrap_or(1));
        }
        Err(e) => fail(&format!("couldn't start {}: {}", exe.display(), e)),
    }
}

fn cmd_check(a: &Args) {
    let p = project(a);
    let _ = front(&p);
    let st = Style2 { st: Style { color: std::io::stderr().is_terminal() } };
    eprintln!("  {} {}: no errors", st.green("checked"), p.name);
}
