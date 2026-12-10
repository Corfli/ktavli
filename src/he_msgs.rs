// Hebrew error messages for .heb files.
//
// The compiler after the front end is shared, so its diagnostics come out in
// English (`crate::diag::Diag`). `translate` turns one such text -- a Diag's
// `msg`, `label` or one of its `notes` -- into Hebrew; `crate::diag::render_he`
// lays a whole Diag out right-to-left.
//
// How it works: every English message template is listed here. A template made
// with `format!` becomes a pattern with `{}` holes. `translate` finds the most
// specific pattern that matches, then fills each hole with `hebrewize` of the
// text that landed there. `hebrewize` turns every English word the front end
// knows (`crate::hebrew::he_word`: keywords like `while`, built-ins like
// `print`, type names like `int`, and `{`/`}`) into Hebrew and leaves the
// user's own names alone. No pattern -> `hebrewize(en)`. Text that is already
// Hebrew (the front end's own errors, which start with a RLM) comes back as is.

use crate::hebrew::he_word;
use std::sync::OnceLock;

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Every English word in `s` that the front end knows becomes Hebrew; numbers,
/// punctuation, the user's own names and any Hebrew stay as they are. Type text
/// comes out right: `int[]` -> `שלם[]`, `int?` -> `שלם?`, `int.long` ->
/// `שלם.ארוך`. `unsigned int` reads as `שלם חיובי` (the adjective last).
pub fn hebrewize(s: &str) -> String {
    // "a list of int" -> "רשימה של שלם": the wrapper words aren't names the
    // front end knows, so they are turned here before the words are read.
    let s = s.replace("a list of ", "רשימה של ");
    let ch: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < ch.len() {
        let c = ch[i];
        if is_word_char(c) {
            let start = i;
            while i < ch.len() && is_word_char(ch[i]) {
                i += 1;
            }
            let word: String = ch[start..i].iter().collect();
            if word == "unsigned" {
                // "unsigned int.short[]" -> "שלם.קצר[] חיובי"
                if i < ch.len() && ch[i] == ' ' {
                    let ts = i + 1;
                    let mut k = ts;
                    while k < ch.len() && (is_word_char(ch[k]) || matches!(ch[k], '.' | '[' | ']' | '?')) {
                        k += 1;
                    }
                    if k > ts {
                        let typ: String = ch[ts..k].iter().collect();
                        out.push_str(&hebrewize(&typ));
                        out.push_str(" חיובי");
                        i = k;
                        continue;
                    }
                }
                out.push_str("חיובי");
                continue;
            }
            match he_word(&word) {
                Some(h) => out.push_str(h),
                None => out.push_str(&word),
            }
        } else if c == '-' && i + 1 < ch.len() && ch[i + 1] == '>' && boundary(&ch, i, 2) {
            out.push_str(he_word("->").unwrap_or("->"));
            i += 2;
        } else if c == '.' && i + 1 < ch.len() && ch[i + 1] == '.' && boundary(&ch, i, 2) {
            out.push_str(he_word("..").unwrap_or(".."));
            i += 2;
        } else if c == '{' && ch.get(i + 1).map_or(true, |&n| !is_word_char(n)) {
            out.push_str(he_word("{").unwrap_or("{"));
            i += 1;
        } else if c == '}' && (i == 0 || !is_word_char(ch[i - 1])) {
            out.push_str(he_word("}").unwrap_or("}"));
            i += 1;
        } else {
            out.push(c);
            i += 1;
        }
    }
    out
}

/// True when a `len`-char token at `i` is not glued to a word on either side
/// (so `0..9` keeps its `..`, but a lone `` `..` `` token is translated).
fn boundary(ch: &[char], i: usize, len: usize) -> bool {
    let before = i == 0 || !is_word_char(ch[i - 1]);
    let after = ch.get(i + len).map_or(true, |&n| !is_word_char(n));
    before && after
}

/// The Hebrew of one English diagnostic text.
pub fn translate(en: &str) -> String {
    // the front end's own errors are already Hebrew (they open with a RLM)
    if en.starts_with('\u{200f}') {
        return en.to_string();
    }
    if let Some(he) = exact(en) {
        return he.to_string();
    }
    if let Some(r) = expected(en) {
        return r;
    }
    for &i in order() {
        let (pat, he) = TABLE[i];
        if let Some(caps) = match_pat(pat, en) {
            return fill(he, &caps);
        }
    }
    hebrewize(en)
}

/// Messages that hold a literal `{}` (so the matcher can't read them as a hole).
fn exact(en: &str) -> Option<&'static str> {
    match en {
        "empty {} in a string; put a value inside, or write { for a literal {" => {
            Some("`{}` ריק במחרוזת; שימו ערך בפנים, או כתבו `{` בשביל `{` רגיל")
        }
        _ => None,
    }
}

/// `expected X, found Y` (and the `expected X` label): the pieces are English
/// phrases, not names, so they get their own small dictionary.
fn expected(en: &str) -> Option<String> {
    let rest = en.strip_prefix("expected ")?;
    if let Some(idx) = rest.find(", found ") {
        let what = &rest[..idx];
        let got = &rest[idx + ", found ".len()..];
        return Some(format!("ציפיתי ל{}, נמצא {}", phrase(what), phrase(got)));
    }
    phrase_known(rest).map(|w| format!("ציפיתי ל{}", w))
}

fn phrase(w: &str) -> String {
    phrase_known(w).map(|s| s.to_string()).unwrap_or_else(|| hebrewize(w))
}

/// The `what` a parser error expected, and the prose `describe()` names a token
/// by (`a number`, `end of line`, ...).
fn phrase_known(w: &str) -> Option<&'static str> {
    Some(match w {
        "`(`" => "`(`",
        "`)`" => "`)`",
        "`,` or `)`" => "`,` או `)`",
        "`,` or `]`" => "`,` או `]`",
        "`,` or `}`" => "`,` או `סוף`",
        "`..` or `to`, like: for i in 0..10, or a list: for x in names" => {
            "`עד לפני` או `עד`, כמו: עבור i מ-0 עד לפני 10, או רשימה: עבור x בתוך שמות"
        }
        "`:=`" => "`:=`",
        "`:` after default" => "`:` אחרי `מקרה אחר`",
        "`:` after the case" => "`:` אחרי `מקרה`",
        "`]`" => "`]`",
        "`case`, `default` or `}`" => "`מקרה`, `מקרה אחר` או `סוף`",
        "`fn`" => "`פעולה`",
        "`in`" => "`בתוך`",
        "`{`" => "פתיחת בלוק (אז: / בצע: / :)",
        "a field name after its type, like: int hp" => "שם שדה אחרי הסוג שלו, כמו: שלם חיים",
        "a file to include" => "קובץ לכלול",
        "a function name" => "שם של פעולה",
        "a name after `.`" => "שם אחרי `.`",
        "a name for one of the enum's values" => "שם לאחת האפשרויות",
        "a name for the constant" => "שם לקבוע",
        "a name for the enum" => "שם לאפשרויות",
        "a name for the item, like: for i, x in list" => "שם לפריט, כמו: עבור i, x בתוך רשימה",
        "a name for the loop counter" => "שם למונה הלולאה",
        "a name for the struct" => "שם למבנה",
        "a parameter name after its type, like: int count" => "שם פרמטר אחרי הסוג שלו, כמו: שלם מונה",
        "a type, like int or string" => "סוג, כמו שלם או מחרוזת",
        "a value" => "ערך",
        "a variable name" => "שם של משתנה",
        "the method's name after the struct's, like: fn Point.move" => "שם הפעולה אחרי שם המבנה, כמו: פעולה Point.move",
        "a number" => "מספר",
        "a char" => "תו",
        "a string" => "מחרוזת",
        "a path" => "נתיב",
        "end of line" => "סוף שורה",
        "end of file" => "סוף קובץ",
        _ => return None,
    })
}

/// Table indices, most specific (most literal text) first.
fn order() -> &'static [usize] {
    static ORDER: OnceLock<Vec<usize>> = OnceLock::new();
    ORDER.get_or_init(|| {
        let mut idx: Vec<usize> = (0..TABLE.len()).collect();
        idx.sort_by(|&a, &b| {
            let la = TABLE[a].0.replace("{}", "").chars().count();
            let lb = TABLE[b].0.replace("{}", "").chars().count();
            lb.cmp(&la).then(holes(TABLE[a].0).cmp(&holes(TABLE[b].0)))
        });
        idx
    })
}

fn holes(pat: &str) -> usize {
    pat.matches("{}").count()
}

/// Matches `pat` (literals with `{}` holes) against the whole of `input`.
/// Middle holes take the shortest text that lets the next literal match; a
/// trailing hole or the gap before a trailing literal takes the rest.
fn match_pat(pat: &str, input: &str) -> Option<Vec<String>> {
    let parts: Vec<&str> = pat.split("{}").collect();
    if parts.len() == 1 {
        return if input == pat { Some(vec![]) } else { None };
    }
    if !input.starts_with(parts[0]) {
        return None;
    }
    let mut caps = vec![];
    let mut pos = parts[0].len();
    for k in 1..parts.len() {
        let lit = parts[k];
        if k == parts.len() - 1 {
            if lit.is_empty() {
                caps.push(input[pos..].to_string());
            } else {
                if !input[pos..].ends_with(lit) {
                    return None;
                }
                let end = input.len() - lit.len();
                if end < pos {
                    return None;
                }
                caps.push(input[pos..end].to_string());
            }
        } else {
            match input[pos..].find(lit) {
                Some(rel) => {
                    caps.push(input[pos..pos + rel].to_string());
                    pos += rel + lit.len();
                }
                None => return None,
            }
        }
    }
    Some(caps)
}

/// Fills a Hebrew template: `{}` takes the next hole, `{N}` the Nth; anything
/// else between braces (a `{x}` in an example) is kept as is. Each filled hole
/// goes through `hebrewize`.
fn fill(t: &str, caps: &[String]) -> String {
    let ch: Vec<char> = t.chars().collect();
    let mut out = String::with_capacity(t.len());
    let mut i = 0;
    let mut next = 0;
    while i < ch.len() {
        if ch[i] == '{' {
            if let Some(off) = ch[i + 1..].iter().position(|&c| c == '}') {
                let inside: String = ch[i + 1..i + 1 + off].iter().collect();
                let idx = if inside.is_empty() {
                    let n = next;
                    next += 1;
                    Some(n)
                } else {
                    inside.parse::<usize>().ok()
                };
                match idx {
                    Some(n) => {
                        if let Some(c) = caps.get(n) {
                            out.push_str(&hebrewize(c));
                        }
                        i += 1 + off + 1;
                        continue;
                    }
                    None => {
                        // not a hole (e.g. `{x}` in an example): keep it
                        out.extend(&ch[i..i + 1 + off + 1]);
                        i += 1 + off + 1;
                        continue;
                    }
                }
            }
        }
        out.push(ch[i]);
        i += 1;
    }
    out
}

/// Every English message template, with its Hebrew. `{}` is a hole.
#[rustfmt::skip]
const TABLE: &[(&str, &str)] = &[
    // ---------- lexer.rs ----------
    ("this /* comment is never closed with */", "ההערה /* הזו לא נסגרת עם */"),
    ("this path's quote is never closed", "המרכאות של הנתיב הזה לא נסגרות"),
    ("include needs a file, like: include game\\player.cfl", "כלול צריך קובץ, כמו: כלול game\\player.heb"),
    ("`{}` is not a valid number", "`{}` הוא לא מספר תקין"),
    ("`{}` is too big; the largest number is 18446744073709551615", "`{}` גדול מדי; המספר הגדול ביותר הוא 18446744073709551615"),
    ("\\x needs two hex digits below 80, like \\x41", "\\x צריך שתי ספרות הקסדצימליות מתחת ל-80, כמו \\x41"),
    ("write unicode escapes like \\u{05D0}", "כתבו תווי יוניקוד כך: \\u{05D0}"),
    ("\\u{{}} is not a valid unicode character", "{} הוא לא קוד תו יוניקוד תקין"),
    ("unknown escape `\\{}`", "רצף בריחה לא מוכר `\\{}`"),
    ("this string is never closed with \"", "המחרוזת הזו לא נסגרת עם \""),
    ("a lone } in a string; write }} for a literal }", "`}` בודד במחרוזת; כתבו `}}` בשביל `}` רגיל"),
    ("this { in the string is never closed with }", "ה-`{` במחרוזת לא נסגר עם `}`"),
    ("this isn't a format; like: {x:.2} (2 decimals), {x:8} (8 wide), {x:<8}, {x:^8}, {x:08}", "זה לא פורמט; כמו: {x:.2} (2 ספרות אחרי הנקודה), {x:8} (רוחב 8), {x:<8}, {x:^8}, {x:08}"),
    ("empty char; put one letter inside, like 'A'", "תו ריק; שימו אות אחת בפנים, כמו 'A'"),
    ("a char holds exactly one letter; use \"double quotes\" for a string", "תו מחזיק בדיוק אות אחת; השתמשו ב\"מרכאות כפולות\" בשביל מחרוזת"),
    ("this char is never closed with '", "התו הזה לא נסגר עם '"),
    ("unexpected character `{}`", "תו לא צפוי `{}`"),

    // ---------- parser.rs ----------
    ("`{}` is one of Corfli's own words, so it can't be a name: pick another", "`{}` היא מילה שמורה של hebrewlang, אז אי אפשר להשתמש בה כשם: בחרו אחרת"),
    ("put this on a new line, or separate with ;", "שימו את זה בשורה חדשה, או הפרידו עם ;"),
    ("this } has no matching {", "ל-סוף הזה אין בלוק פתוח תואם"),
    ("a struct can be used in every file; leave out priv", "מבנה אפשר להשתמש בו בכל קובץ; השמיטו פרטית"),
    ("an enum can be used in every file; leave out priv", "אפשרויות אפשר להשתמש בהן בכל קובץ; השמיטו פרטית"),
    ("use := to give a constant its value", "השתמשו ב-:= כדי לתת לקבוע את הערך שלו"),
    ("a method's first parameter is self (or mut self)", "הפרמטר הראשון של פעולת מבנה הוא עצמי (או משנה עצמי)"),
    ("use := for a default value, like: int hp := 100", "השתמשו ב-:= לברירת מחדל, כמו: שלם חיים := 100"),
    ("this struct is never closed with }", "חסר סוף למבנה הזה"),
    ("this { is never closed with }", "חסר סוף לבלוק הזה"),
    ("`for i, x in` goes through a list; to count, use: for i in 0..n", "`עבור i, x בתוך` עובר על רשימה; כדי לספור, השתמשו: עבור i מ-0 עד לפני n"),
    ("functions, constants and includes go at the top level of a file, not inside other code", "פעולות, קבועים וכלילות נמצאים ברמה העליונה של הקובץ, לא בתוך קוד אחר"),
    ("this else has no if before it", "ל-אחרת הזה אין אם לפניו"),
    ("case and default only go inside a switch { }", "מקרה ומקרה אחר נמצאים רק בתוך בחר"),
    ("use := to make a new variable", "השתמשו ב-:= כדי ליצור משתנה חדש"),
    ("`=` only changes a variable that already exists", "`=` רק משנה משתנה שכבר קיים"),
    ("only a plain name can go before :=", "רק שם פשוט יכול לבוא לפני :="),
    ("this switch is never closed with }", "חסר סוף לבחר הזה"),
    ("put default last, after every case", "שימו מקרה אחר אחרון, אחרי כל המקרים"),
    ("this switch already has a default", "לבחר הזה כבר יש מקרה אחר"),
    ("comparisons can't be chained; write: a < b and b < c", "אי אפשר לשרשר השוואות; כתבו: a < b וגם b < c"),
    ("unexpected {} inside { } in a string", "{} לא צפוי בתוך { } במחרוזת"),

    // ---------- threads.rs ----------
    ("{} can't run on a thread: it uses `{}`, a variable of the whole program", "{} לא יכול לרוץ על תהליכון: הוא משתמש ב-`{}`, משתנה של כל התוכנית"),
    ("{} can't run on a thread: it reads input", "{} לא יכול לרוץ על תהליכון: הוא קורא קלט"),
    ("{} can't run on a thread: it reads keys", "{} לא יכול לרוץ על תהליכון: הוא קורא מקשים"),
    ("{} can't run on a thread: it starts a task", "{} לא יכול לרוץ על תהליכון: הוא מתחיל משימה"),
    ("{} can't run on a thread: it uses args", "{} לא יכול לרוץ על תהליכון: הוא משתמש ב-args"),
    ("{} can't run on a thread: it runs a command", "{} לא יכול לרוץ על תהליכון: הוא מריץ פקודה"),
    ("{} can't run on a thread: {}", "{} לא יכול לרוץ על תהליכון: {}"),
    ("there: {}", "שם: {}"),
    ("a thread only gets what it's given: pass the value in, and give results back with return", "תהליכון מקבל רק את מה שנותנים לו: העבירו את הערך פנימה, והחזירו תוצאות עם החזר"),
    ("read it before starting the thread, and pass it in", "קראו אותו לפני שמתחילים את התהליכון, והעבירו אותו פנימה"),
    ("pass in what it needs from args", "העבירו פנימה את מה שהוא צריך מ-args"),
    ("not in threads yet", "עדיין לא נתמך בתהליכונים"),

    // ---------- flow.rs ----------
    ("`{}` was destroyed on line {}", "`{}` הושמד בשורה {}"),
    ("it doesn't exist anymore", "הוא כבר לא קיים"),
    ("make a new one with {} := ...", "צרו חדש עם {} := ..."),
    ("`{}` might be destroyed here (line {})", "`{}` אולי מושמד כאן (שורה {})"),
    ("destroyed on some paths", "מושמד בחלק מהמסלולים"),
    ("make a new one with {} := ... before using it", "צרו חדש עם {} := ... לפני השימוש בו"),
    ("`{}` was already awaited on line {}", "`{}` כבר חיכו לו בשורה {}"),
    ("a task gives its result once", "משימה נותנת את התוצאה שלה פעם אחת"),
    ("keep the result in a variable: x := await t", "שמרו את התוצאה במשתנה: x := חכה t"),
    ("`{}` might be awaited already here (line {})", "`{}` אולי כבר חיכו לו כאן (שורה {})"),
    ("awaited on some paths", "חיכו לו בחלק מהמסלולים"),
    ("`{}` is already awaited (line {})", "`{}` כבר חיכו לו (שורה {})"),
    ("`{}` is already destroyed (line {})", "`{}` כבר הושמד (שורה {})"),
    ("`{}` might already be awaited (line {})", "`{}` אולי כבר חיכו לו (שורה {})"),
    ("`{}` might already be destroyed (line {})", "`{}` אולי כבר הושמד (שורה {})"),

    // ---------- main.rs / modules.rs ----------
    ("{} isn't valid UTF-8 text", "{} הוא לא טקסט UTF-8 תקין"),
    ("can't find {}", "לא מוצא את {}"),
    ("looked in the modules/ folder of {} and of the folders above it", "חיפשתי בתיקיית modules/ של {} ובתיקיות שמעליה"),
    ("looked for {}", "חיפשתי את {}"),
    ("add it to the project: corfli add {}", "הוסיפו אותו לפרויקט: hebrewlang add {}"),
    ("there's no module named {} here (corfli add lists the ones that come with corfli)", "אין מודול בשם {} כאן (hebrewlang add מציג את אלה שמגיעים עם hebrewlang)"),

    // ---------- check.rs: items, structs, enums, functions ----------
    ("code outside a function only runs in the file you build", "קוד מחוץ לפעולה רץ רק בקובץ שאתם בונים"),
    ("put it inside a fn, or move it to the main file", "שימו אותו בתוך פעולה, או העבירו אותו לקובץ הראשי"),
    ("`{}` changes from {} to {}, but functions use it", "`{}` משתנה מ{} ל{}, אבל פעולות משתמשות בו"),
    ("a variable that functions use has to keep one type", "משתנה שפעולות משתמשות בו חייב לשמור על סוג אחד"),
    ("`{}` is built into Corfli; pick another name", "`{}` מובנה ב-hebrewlang; בחרו שם אחר"),
    ("struct `{}` is defined twice", "המבנה `{}` מוגדר פעמיים"),
    ("first one: {}", "הראשון: {}"),
    ("two fields are named `{}`", "שני שדות נקראים `{}`"),
    ("`.{}` means something for every value; pick another field name", "`.{}` משמעותי לכל ערך; בחרו שם אחר לשדה"),
    ("a struct can't hold threads; keep them in a variable", "מבנה לא יכול להחזיק תהליכונים; שמרו אותם במשתנה"),
    ("a default value has to be a constant, like 100 or \"hi\"", "ברירת מחדל חייבת להיות קבוע, כמו 100 או \"שלום\""),
    ("`{}` holds itself (through `{}`)", "`{}` מחזיק את עצמו (דרך `{}`)"),
    ("a struct value always holds its fields, so this would never end", "ערך של מבנה תמיד מחזיק את השדות שלו, אז זה לא ייגמר לעולם"),
    ("`{}` is defined twice", "`{}` מוגדר פעמיים"),
    ("{} has `{}` twice", "{} מכיל `{}` פעמיים"),
    ("{} needs at least one value, like: enum {} { a, b }", "{} צריך לפחות אפשרות אחת, כמו: אפשרויות {}: a, b סוף"),
    ("an enum can have at most 256 values", "אפשרויות יכול להכיל עד 256 ערכים"),
    ("{} has no value `{}`", "ל{} אין ערך `{}`"),
    ("did you mean `{}`?", "התכוונתם ל`{}`?"),
    ("its values: {}", "הערכים שלו: {}"),
    ("{} has two methods named `{}`", "ל{} יש שתי פעולות בשם `{}`"),
    ("{} has a field named `{}`; pick another name for the method", "ל{} יש שדה בשם `{}`; בחרו שם אחר לפעולה"),
    ("there's no struct named `{}`", "אין מבנה בשם `{}`"),
    ("`{}` is a struct; pick another name for the function", "`{}` הוא מבנה; בחרו שם אחר לפעולה"),
    ("function `{}` is defined twice", "הפעולה `{}` מוגדרת פעמיים"),
    ("two parameters are named `{}`", "שני פרמטרים נקראים `{}`"),
    ("a function can't take threads; await them and pass what they gave back", "פעולה לא יכולה לקבל תהליכונים; חכו להם והעבירו את מה שהם החזירו"),
    ("a mut parameter can't have a default value", "פרמטר משנה לא יכול לקבל ברירת מחדל"),
    ("a function can't give back threads; await them and return what they gave back", "פעולה לא יכולה להחזיר תהליכונים; חכו להם והחזירו את מה שהם החזירו"),
    ("an async fn can't have mut parameters", "פעולה במקביל לא יכולה לקבל פרמטרים משנה"),
    ("the task can keep running after the caller's variable is gone; return the new value instead", "המשימה יכולה להמשיך לרוץ אחרי שהמשתנה של הקורא נעלם; החזירו את הערך החדש במקום"),
    ("an async fn can take at most 50 values (a string counts as 2)", "פעולה במקביל יכולה לקבל עד 50 ערכים (מחרוזת נספרת כ-2)"),
    ("an async method can't change its struct (mut self)", "פעולת מבנה במקביל לא יכולה לשנות את המבנה שלה (משנה עצמי)"),
    ("the task runs on while the caller goes on: give back the new value instead", "המשימה ממשיכה לרוץ בזמן שהקורא ממשיך: החזירו את הערך החדש במקום"),
    ("constant `{}` is defined twice", "הקבוע `{}` מוגדר פעמיים"),
    ("there's also a glob `{}` at {}", "יש גם ציבורי `{}` ב-{}"),
    ("`{}` is in another file that this file doesn't include", "`{}` נמצא בקובץ אחר שהקובץ הזה לא כולל"),
    ("add this at the top of the file: include {}", "הוסיפו בראש הקובץ: כלול {}"),
    ("`{}` is private to {}", "`{}` פרטי ל-{}"),
    ("there's no function named `{}`", "אין פעולה בשם `{}`"),

    // ---------- check.rs: types, constants, numbers ----------
    ("can't tell the type of `{}` here yet", "אי אפשר לדעת עדיין את הסוג של `{}` כאן"),
    ("give it a type where it's made, like: int {} := ...", "תנו לו סוג איפה שהוא נוצר, כמו: שלם {} := ..."),
    ("a thread type is a list of threads, like: thread int[] parts := []", "סוג תהליכון הוא רשימה של תהליכונים, כמו: תהליכון שלם[] חלקים := []"),
    ("a thread can't give back {} yet", "תהליכון עדיין לא יכול להחזיר {}"),
    ("unknown type `{}`", "סוג לא מוכר `{}`"),
    ("one thread needs no type: t := thread work(...)", "תהליכון בודד לא צריך סוג: t := תהליכון עבודה(...)"),
    ("a list can't hold {}", "רשימה לא יכולה להחזיק {}"),
    ("float (32 bits) isn't in Corfli yet; use double", "float (32 ביט) עדיין לא ב-hebrewlang; השתמשו ב-עשרוני"),
    ("`int.{}` isn't a type; use int.short, int or int.long", "`שלם.{}` הוא לא סוג; השתמשו ב-שלם.קצר, שלם או שלם.ארוך"),
    ("only int types can be unsigned", "רק סוגי שלם יכולים להיות חיוביים"),
    ("this constant depends on itself", "הקבוע הזה תלוי בעצמו"),
    ("a constant's value has to be known when compiling, like 100 or \"hi\"", "הערך של קבוע חייב להיות ידוע בזמן ההידור, כמו 100 או \"שלום\""),
    ("{} doesn't fit in {} ({})", "{} לא נכנס ל{} ({})"),
    ("expected {}, got {}", "ציפיתי ל{}, התקבל {}"),
    ("dividing by zero", "חלוקה באפס"),
    ("this number is too big", "המספר הזה גדול מדי"),
    ("{} is too small; the smallest number is {}", "{} קטן מדי; המספר הקטן ביותר הוא {}"),
    ("this is {}", "זה {}"),
    ("convert it if it fits: {}(...)", "המירו אותו אם הוא נכנס: {}(...)"),
    ("put it in a string like this: \"{x}\"", "שימו אותו במחרוזת כך: \"{x}\""),
    ("to get what the task gives back, use await", "כדי לקבל את מה שהמשימה מחזירה, השתמשו ב-חכה"),
    ("add a thread: .add(thread work(...))", "הוסיפו תהליכון: .הוסף(תהליכון עבודה(...))"),

    // ---------- check.rs: returns, loops, assign ----------
    ("`{}` calls itself (maybe through another function), so Corfli can't work out what it gives back", "`{}` קורא לעצמו (אולי דרך פעולה אחרת), אז hebrewlang לא יכול להבין מה הוא מחזיר"),
    ("write its return type: fn {}(...) -> int", "כתבו את סוג ההחזרה שלו: פעולה {}(...) מחזירה שלם"),
    ("`{}` has to give back {} here", "`{}` חייב להחזיר {} כאן"),
    ("the end of the function is reached without a return", "הגענו לסוף הפעולה בלי החזר"),
    ("add a return at the end", "הוסיפו החזר בסוף"),
    ("some returns give back a value and some don't", "חלק מההחזרות מחזירות ערך וחלק לא"),
    ("this returns {}, but an earlier return gives back {}", "זה מחזיר {}, אבל החזר קודם מחזיר {}"),
    ("write the return type to decide: fn name(...) -> type", "כתבו את סוג ההחזרה כדי להכריע: פעולה שם(...) מחזירה סוג"),
    ("`{}` is a type name; pick another name", "`{}` הוא שם של סוג; בחרו שם אחר"),
    ("can't use {}= on {}", "אי אפשר להשתמש ב-{}= על {}"),
    ("{} only works on numbers and chars, not {}", "{} עובד רק על מספרים ותווים, לא על {}"),
    ("the loop goes from {} to {}; use one type", "הלולאה הולכת מ{} ל{}; השתמשו בסוג אחד"),
    ("a for loop counts numbers or chars, not {} to {}", "לולאת עבור סופרת מספרים או תווים, לא {} עד {}"),
    ("{} only works inside a loop", "{} עובד רק בתוך לולאה"),
    ("fallthrough has to be the last line of a case", "המשך_למקרה_הבא חייב להיות השורה האחרונה של מקרה"),
    ("code outside functions can't return a value", "קוד מחוץ לפעולות לא יכול להחזיר ערך"),
    ("to end the program with a code, use exit(code)", "כדי לסיים את התוכנית עם קוד, השתמשו ב-סיים(קוד)"),
    ("`{}` doesn't give anything back", "`{}` לא מחזיר כלום"),
    ("add a return type to its fn line, like: -> int", "הוסיפו סוג החזרה לשורת הפעולה שלו, כמו: מחזירה שלם"),
    ("`{}` has to give back {}", "`{}` חייב להחזיר {}"),
    ("this gives back nothing", "זה לא מחזיר כלום"),
    ("a function can't give back a {}", "פעולה לא יכולה להחזיר {}"),
    ("await it and return the result: return await ...", "חכו לו והחזירו את התוצאה: החזר חכה ..."),
    ("`{}` belongs to the caller (it's a mut parameter)", "`{}` שייך לקורא (זה פרמטר משנה)"),
    ("change it with `{} = ...` instead", "שנו אותו עם `{} = ...` במקום"),
    ("`{}` is the loop counter; := can't replace it", "`{}` הוא מונה הלולאה; := לא יכול להחליף אותו"),
    ("use a different name for the new variable", "השתמשו בשם אחר למשתנה החדש"),
    ("this gives back nothing to store", "זה לא מחזיר כלום לשמור"),
    ("`{}` is {} outside, but this makes it {}", "`{}` הוא {} בחוץ, אבל זה הופך אותו ל{}"),
    ("inside a function a := replacement has to keep the type, or nobody knows what `{}` is afterwards", "בתוך פעולה, החלפה עם := חייבת לשמור על הסוג, אחרת אף אחד לא יודע מה `{}` אחר כך"),
    ("inside an if, loop or switch a := replacement has to keep the type, or nobody knows what `{}` is afterwards", "בתוך אם, לולאה או בחר, החלפה עם := חייבת לשמור על הסוג, אחרת אף אחד לא יודע מה `{}` אחר כך"),
    ("only a variable can be changed here", "רק משתנה אפשר לשנות כאן"),
    ("`{}` is a constant; it can't change", "`{}` הוא קבוע; אי אפשר לשנות אותו"),
    ("`{}` doesn't exist yet", "`{}` עדיין לא קיים"),
    ("make it first with: {} := ...", "צרו אותו קודם עם: {} := ..."),
    ("a method can change self's fields, not replace self", "פעולת מבנה יכולה לשנות את השדות של עצמי, לא להחליף את עצמי"),
    ("change them one by one: self.x = ...", "שנו אותם אחד-אחד: עצמי.x = ..."),
    ("self can't change in this method", "עצמי לא יכול להשתנות בפעולה הזו"),
    ("to let it change its fields, write mut self: fn {}(mut self, ...)", "כדי לאפשר לו לשנות את השדות שלו, כתבו משנה עצמי: פעולה {}(משנה עצמי, ...)"),
    ("`{}` is a read-only parameter", "`{}` הוא פרמטר לקריאה בלבד"),
    ("to change the caller's variable, write mut before its type: mut {} {}", "כדי לשנות את המשתנה של הקורא, כתבו משנה לפני הסוג: משנה {} {}"),
    ("to get a copy you can change, use: {} := {}", "כדי לקבל עותק שאפשר לשנות, השתמשו ב: {} := {}"),
    ("a condition has to be true or false, but this is {}", "תנאי חייב להיות אמת או שקר, אבל זה {}"),
    ("compare it, like: x != 0", "השוו אותו, כמו: x != 0"),
    ("this thread would be waited for right away", "היינו מחכים לתהליכון הזה מיד"),
    ("keep it, do other work, then await it: t := thread ... / x := await t", "שמרו אותו, עשו עבודה אחרת, ואז חכו לו: t := תהליכון ... / x := חכה t"),
    ("this line does nothing", "השורה הזו לא עושה כלום"),
    ("to keep a value, store it: x := ...", "כדי לשמור ערך, אחסנו אותו: x := ..."),

    // ---------- check.rs: destroy, print, switch ----------
    ("destroy() takes nothing inside the ( )", "השמד() לא מקבל כלום בתוך ( )"),
    ("only a variable can be destroyed", "רק משתנה אפשר להשמיד"),
    ("`{}` doesn't exist", "`{}` לא קיים"),
    ("`{}` belongs to the caller; a function can't destroy it", "`{}` שייך לקורא; פעולה לא יכולה להשמיד אותו"),
    ("destroy it in the code that made it", "השמידו אותו בקוד שיצר אותו"),
    ("`{}` is the loop counter; it can't be destroyed", "`{}` הוא מונה הלולאה; אי אפשר להשמיד אותו"),
    ("`{}` is shared with the top-level code; destroy it there, not inside a function", "`{}` משותף עם הקוד הראשי; השמידו אותו שם, לא בתוך פעולה"),
    ("{} can't be destroyed yet", "עדיין אי אפשר להשמיד {}"),
    ("destroy the fields that hold secrets instead", "השמידו במקום את השדות שמחזיקים סודות"),
    ("assert takes a condition, and maybe a message", "וודא מקבל תנאי, ואולי הודעה"),
    ("like: assert(hp >= 0, \"hp is {hp}\")", "כמו: וודא(חיים >= 0, \"החיים הם {hp}\")"),
    ("print doesn't take named values", "תדפיס לא מקבל ערכים עם שם"),
    ("decimals (.{}) work on numbers, not {}", "ספרות אחרי הנקודה (.{}) עובדות על מספרים, לא על {}"),
    ("this gives back nothing to show", "זה לא מחזיר כלום להציג"),
    ("{} can't be shown as text", "{} לא ניתן להצגה כטקסט"),
    ("to show what the {} gives back, use await", "כדי להציג את מה שה{} מחזיר, השתמשו ב-חכה"),
    ("switch works on numbers, chars, strings and enums, not {}", "בחר עובד על מספרים, תווים, מחרוזות ואפשרויות, לא על {}"),
    ("a switch without a value needs conditions in its cases, like: case hp < 30:", "בחר בלי ערך צריך תנאים במקרים שלו, כמו: מקרה חיים < 30:"),
    ("this case is already handled", "המקרה הזה כבר מטופל"),
    ("by the case at {}", "על ידי המקרה ב-{}"),
    ("ranges only work for numbers and chars, not {}", "טווחים עובדים רק על מספרים ותווים, לא על {}"),
    ("this range is backwards; write {} to {}", "הטווח הזה הפוך; כתבו {} עד {}"),
    ("part of this range is already handled", "חלק מהטווח הזה כבר מטופל"),
    ("there's no case after this one to fall into", "אין מקרה אחרי זה ליפול אליו"),
    ("default is last; there's nothing to fall into", "מקרה אחר הוא האחרון; אין לאן ליפול"),
    ("this switch has no cases", "לבחר הזה אין מקרים"),
    ("this case is {}, but the switch checks {}", "המקרה הזה הוא {}, אבל הבחר בודק {}"),
    ("{} can never be {} ({})", "{} לא יכול להיות אף פעם {} ({})"),
    ("a case needs a fixed value, like 1, 'q' or \"quit\"", "מקרה צריך ערך קבוע, כמו 1, 'q' או \"quit\""),
    ("to check conditions, use a switch without a value: switch { case x > 5: ... }", "כדי לבדוק תנאים, השתמשו בבחר בלי ערך: בחר: מקרה x > 5: ... סוף"),

    // ---------- check.rs: values, fields, methods, operators ----------
    ("`none` needs to know what it's none of", "`כלום` צריך לדעת של מה הוא כלום"),
    ("give it a place with a type, like: int? age := none", "תנו לו מקום עם סוג, כמו: שלם? גיל := כלום"),
    ("`{}` is a list of threads; await {} gives what they gave back, as a list", "`{}` הוא רשימה של תהליכונים; חכה {} מחזיר את מה שהם החזירו, כרשימה"),
    ("a list of threads can't be copied or passed on; it can .add(thread ...), .len and be awaited", "רשימה של תהליכונים אי אפשר להעתיק או להעביר; אפשר .הוסף(תהליכון ...), .אורך ולחכות לה"),
    ("`{}` is a {}; what it gives back comes from await", "`{}` הוא {}; מה שהוא מחזיר מגיע מ-חכה"),
    ("use: await {}", "השתמשו ב: חכה {}"),
    ("a {} can't be copied or passed on; each one is awaited once", "אי אפשר להעתיק או להעביר {}; מחכים לכל אחד פעם אחת"),
    ("`{}` is a type, not a value", "`{}` הוא סוג, לא ערך"),
    ("`{}` is a function; call it with {}(...)", "`{}` הוא פעולה; קראו לו עם {}(...)"),
    ("`{}` is used before the line that makes it", "`{}` בשימוש לפני השורה שיוצרת אותו"),
    ("{} can't be negative", "{} לא יכול להיות שלילי"),
    ("can't make {} negative", "אי אפשר להפוך {} לשלילי"),
    ("~ works on whole numbers, not {}", "~ עובד על מספרים שלמים, לא על {}"),
    ("not works on true/false, not {}", "לא עובד על אמת/שקר, לא על {}"),
    ("only lists and strings can be indexed with [ ], not {}", "רק רשימות ומחרוזות אפשר לאנדקס עם [ ], לא {}"),
    ("call it as its own line: x.destroy()", "קראו לו בשורה נפרדת: x.השמד()"),
    ("that's a type; to convert, call it: int.long(x)", "זה סוג; כדי להמיר, קראו לו: שלם.ארוך(x)"),
    (".done works on one thread, not a list of them", ".הסתיים עובד על תהליכון אחד, לא על רשימה שלהם"),
    ("await {} waits for them all", "חכה {} מחכה לכולם"),
    (".len works on strings and lists, not {}", ".אורך עובד על מחרוזות ורשימות, לא על {}"),
    (".done works on tasks, not {}", ".הסתיים עובד על משימות, לא על {}"),
    (".done works on a task stored in a variable", ".הסתיים עובד על משימה ששמורה במשתנה"),
    ("store it first: t := load(...), then check t.done", "אחסנו אותה קודם: t := load(...), ואז בדקו t.הסתיים"),
    ("unknown property `.{}`", "תכונה לא מוכרת `.{}`"),
    ("it's a method: call it with .{}()", "זו פעולה: קראו לה עם .{}()"),
    ("a type isn't a value; to convert, call it: unsigned int(x)", "סוג הוא לא ערך; כדי להמיר, קראו לו: שלם חיובי(x)"),
    ("{} has no field `{}`", "ל{} אין שדה `{}`"),
    ("its fields: {}", "השדות שלו: {}"),
    ("args can't be changed", "args אי אפשר לשנות"),
    ("copy it first: a := args", "העתיקו אותו קודם: a := args"),
    ("only something kept in a variable can be changed", "רק משהו ששמור במשתנה אפשר לשנות"),
    ("store it first: x := ..., then change x", "אחסנו אותו קודם: x := ..., ואז שנו את x"),
    ("{} has no fields", "ל{} אין שדות"),
    ("a string's letters can't be changed one by one", "אי אפשר לשנות את האותיות של מחרוזת אחת-אחת"),
    ("make a new string: s := s.slice(0, i) + \"x\" + s.slice(i + 1, s.len)", "צרו מחרוזת חדשה: s := s.חתוך(0, i) + \"x\" + s.חתוך(i + 1, s.אורך)"),
    ("only lists can be indexed with [ ], not {}", "רק רשימות אפשר לאנדקס עם [ ], לא {}"),
    ("+= on a string in a list needs a simple index", "+= על מחרוזת ברשימה צריך אינדקס פשוט"),
    ("store the index first: i := ..., then names[i] += ...", "אחסנו את האינדקס קודם: i := ..., ואז שמות[i] += ..."),
    ("{} works on numbers, not {}", "{} עובד על מספרים, לא על {}"),

    // ---------- check.rs: struct literals, binops, builtins ----------
    ("put plain values before named ones", "שימו ערכים רגילים לפני ערכים עם שם"),
    ("{} has {} field", "ל{} יש {} שדה"),
    ("{} has {} fields", "ל{} יש {} שדות"),
    ("`{}` is given twice", "`{}` ניתן פעמיים"),
    ("this default needs itself to be made, so it never ends", "ברירת המחדל הזו צריכה את עצמה כדי להיווצר, אז זה לא נגמר"),
    ("a default value has to be made of constants, like 100, \"hi\" or Point(1, 0)", "ברירת מחדל חייבת להיות עשויה מקבועים, כמו 100, \"שלום\" או Point(1, 0)"),
    ("a default for a {} field is made like [1, 2] (constants only)", "ברירת מחדל לשדה {} נעשית כמו [1, 2] (קבועים בלבד)"),
    ("a default for a {} field is made like Point(1, 0) (constants only)", "ברירת מחדל לשדה {} נעשית כמו Point(1, 0) (קבועים בלבד)"),
    (".address works on variables", ".כתובת עובד על משתנים"),
    ("{} works on whole numbers", "{} עובד על מספרים שלמים"),
    ("can't use {} on {} and {}", "אי אפשר להשתמש ב-{} על {} ו{}"),
    ("can't use {} on string and {}", "אי אפשר להשתמש ב-{} על מחרוזת ו{}"),
    ("can't use {} on strings (yet)", "אי אפשר להשתמש ב-{} על מחרוזות (עדיין)"),
    ("can't use {} on double", "אי אפשר להשתמש ב-{} על עשרוני"),
    ("can't use {} on {}", "אי אפשר להשתמש ב-{} על {}"),
    ("can't compare {} with {}", "אי אפשר להשוות {} עם {}"),
    ("to get what a task gives back, use await", "כדי לקבל את מה שמשימה מחזירה, השתמשו ב-חכה"),
    ("put the value inside the string instead: \"score: {x}\"", "שימו את הערך בתוך המחרוזת במקום: \"score: {x}\""),
    ("can't mix {} and {}", "אי אפשר לערבב {} ו{}"),
    ("convert one side, like: {}(x)", "המירו צד אחד, כמו: {}(x)"),
    ("double and float arrive in phase 2 of Corfli", "עשרוני ו-float מגיעים בשלב 2 של hebrewlang"),
    ("print doesn't give back a value", "תדפיס לא מחזיר ערך"),
    ("use it as its own line", "השתמשו בו כשורה נפרדת"),
    ("term.clear() doesn't give back a value", "מסוף.נקה() לא מחזיר ערך"),
    ("assert doesn't give back a value", "וודא לא מחזיר ערך"),
    ("{}() doesn't give back a value", "{}() לא מחזיר ערך"),
    ("clock() takes nothing inside the ( )", "שעון() לא מקבל כלום בתוך ( )"),
    ("cores() takes nothing inside the ( )", "ליבות() לא מקבל כלום בתוך ( )"),
    ("exit takes one number: exit(0)", "סיים מקבל מספר אחד: סיים(0)"),
    ("the exit code has to be a number, not {}", "קוד הסיום חייב להיות מספר, לא {}"),
    ("destroy() is its own line, not part of an expression", "השמד() הוא שורה נפרדת, לא חלק מביטוי"),
    (".pop() takes nothing inside the ( )", ".שלוף() לא מקבל כלום בתוך ( )"),
    (".remove() takes the index of the item", ".הסר() מקבל את האינדקס של הפריט"),
    (".{}() doesn't give back a value", ".{}() לא מחזיר ערך"),
    ("this can't be called", "אי אפשר לקרוא לזה"),
    ("{} takes two values", "{} מקבל שני ערכים"),
    ("{} takes one value", "{} מקבל ערך אחד"),
    ("{} works on doubles, not {}", "{} עובד על עשרוניים, לא על {}"),
    ("{} works on two numbers, not {} and {}", "{} עובד על שני מספרים, לא על {} ו{}"),
    ("convert it first: double(x)", "המירו אותו קודם: עשרוני(x)"),
    ("an index has to be a whole number, not {}", "אינדקס חייב להיות מספר שלם, לא {}"),

    // ---------- check.rs: lists, methods, casts, io ----------
    ("this gives back nothing to put in a list", "זה לא מחזיר כלום לשים ברשימה"),
    ("can't tell what this empty list holds", "אי אפשר לדעת מה הרשימה הריקה הזו מחזיקה"),
    ("write its type where it's made, like: int[] scores := []", "כתבו את הסוג שלה איפה שהיא נוצרת, כמו: שלם[] ניקוד := []"),
    ("a list of threads can't give back {} (there are no lists of lists)", "רשימה של תהליכונים לא יכולה להחזיר {} (אין רשימות של רשימות)"),
    ("keep each thread in a variable of its own", "שמרו כל תהליכון במשתנה משלו"),
    (".{}() changes a list, so it needs a list variable", ".{}() משנה רשימה, אז הוא צריך משתנה של רשימה"),
    (".{}() doesn't work on a list of threads", ".{}() לא עובד על רשימה של תהליכונים"),
    ("it can .add(thread ...), .len and be awaited", "אפשר .הוסף(תהליכון ...), .אורך ולחכות לה"),
    (".{}() works on lists, not {}", ".{}() עובד על רשימות, לא על {}"),
    ("can't .{}() while a for loop goes through this list", "אי אפשר .{}() בזמן שלולאת עבור עוברת על הרשימה הזו"),
    ("the loop would miss items or run past the end; collect the changes in another list", "הלולאה תפספס פריטים או תרוץ מעבר לסוף; אספו את השינויים ברשימה אחרת"),
    (".clear() takes nothing inside the ( )", ".נקה() לא מקבל כלום בתוך ( )"),
    (".sort_by() sorts lists of structs, not {}", ".מיין_לפי() ממיין רשימות של מבנים, לא {}"),
    ("for this list, use .sort()", "לרשימה הזו, השתמשו ב-.מיין()"),
    (".sort_by() takes the name of a field", ".מיין_לפי() מקבל את שם השדה"),
    ("can't sort by `{}`: it's {}", "אי אפשר למיין לפי `{}`: הוא {}"),
    (".{}() takes nothing inside the ( )", ".{}() לא מקבל כלום בתוך ( )"),
    (".sort() takes nothing inside the ( )", ".מיין() לא מקבל כלום בתוך ( )"),
    ("{} sorts by one of its fields", "{} ממיין לפי אחד השדות שלו"),
    ("{} can't be sorted: which list comes first isn't clear", "{} אי אפשר למיין: לא ברור איזו רשימה באה ראשונה"),
    ("sort the lists in it, or keep structs in it and sort_by a field", "מיינו את הרשימות שבו, או שמרו בו מבנים ומיינו_לפי שדה"),
    (".insert() takes where and what", ".הכנס() מקבל איפה ומה"),
    (".add() takes one value", ".הוסף() מקבל ערך אחד"),
    ("a for loop goes through a list, a string's letters or numbers, not {}", "לולאת עבור עוברת על רשימה, אותיות של מחרוזת או מספרים, לא על {}"),
    ("to count up to it: for {} in 0..{}", "כדי לספור עד זה: עבור {} מ-0 עד לפני {}"),
    ("the index and the item need different names", "האינדקס והפריט צריכים שמות שונים"),
    (".{}() works on strings, not {}", ".{}() עובד על מחרוזות, לא על {}"),
    (".{}() changes the list, so it's its own line", ".{}() משנה את הרשימה, אז הוא שורה נפרדת"),
    (".slice() takes where to start and where to stop", ".חתוך() מקבל מאיפה להתחיל ואיפה לעצור"),
    (".repeat() takes how many times", ".שכפל() מקבל כמה פעמים"),
    (".repeat() takes a whole number, not {}", ".שכפל() מקבל מספר שלם, לא {}"),
    (".{}() takes one value", ".{}() מקבל ערך אחד"),
    (".join() works on string[], not {}", ".חבר() עובד על מחרוזת[], לא על {}"),
    ("join each list in it first, like: rows[0].join(\" \")", "חברו קודם כל רשימה שבו, כמו: rows[0].חבר(\" \")"),
    ("put the numbers in strings first: \"{x}\"", "שימו קודם את המספרים במחרוזות: \"{x}\""),
    ("this is {}: maybe a value, maybe none", "זה {}: אולי ערך, אולי כלום"),
    ("use .value (the value; it stops the program if there's none), .or(another) or compare it with none", "השתמשו ב-.ערך (הערך; זה עוצר את התוכנית אם אין), ב-.או(אחר) או השוו אותו עם כלום"),
    (".or() is for optional values (like int?), not {}", ".או() הוא לערכים אופציונליים (כמו שלם?), לא {}"),
    (".or() takes the value to use when there's none", ".או() מקבל את הערך להשתמש בו כשאין"),
    ("there's no method `.{}()`", "אין פעולה `.{}()`"),
    ("{} has no method `.{}()`", "ל{} אין פעולה `.{}()`"),
    ("{} has no methods; `fn {}.{}(self)` would make one", "ל{} אין פעולות; `פעולה {}.{}(עצמי)` תיצור אחת"),
    ("{} has: {}", "ל{} יש: {}"),
    ("{} has {} methods, made with `fn {}.name(...)`", "ל{} יש {} פעולות, שנוצרות עם `פעולה {}.שם(...)`"),
    ("strings have: {}", "למחרוזות יש: {}"),
    ("lists have: {}", "לרשימות יש: {}"),
    ("strings have: {}; lists have: {}", "למחרוזות יש: {}; לרשימות יש: {}"),
    ("did you mean `.{}()`?", "התכוונתם ל`.{}()`?"),
    (".{}() takes nothing inside the ( )", ".{}() לא מקבל כלום בתוך ( )"),
    (".{}() takes one value", ".{}() מקבל ערך אחד"),
    (".{}() takes {} values", ".{}() מקבל {} ערכים"),
    ("{}(...) takes one value", "{}(...) מקבל ערך אחד"),
    ("can't turn {} into {}", "אי אפשר להפוך {} ל{}"),

    // ---------- check.rs: calls, input, sys, thread start, await ----------
    ("{} doesn't take named values", "{} לא מקבל ערכים עם שם"),
    ("{} takes a prompt and a variable", "{} מקבל הודעה ומשתנה"),
    ("or for the line itself: name := {}(\"Your name: \")", "או לשורה עצמה: name := {}(\"השם שלך: \")"),
    ("{} can't read into {}", "{} לא יכול לקלוט לתוך {}"),
    ("`{}` takes {} value", "`{}` מקבל {} ערך"),
    ("`{}` takes {} values", "`{}` מקבל {} ערכים"),
    ("`{}` has no parameter named `{}`", "ל`{}` אין פרמטר בשם `{}`"),
    ("`{}` needs a {} variable here (it can change it), but this is {}", "`{}` צריך כאן משתנה {} (הוא יכול לשנות אותו), אבל זה {}"),
    ("the same variable is passed twice to mut parameters", "אותו משתנה מועבר פעמיים לפרמטרים משנה"),
    ("first at {}", "הראשון ב-{}"),
    ("`{}` needs a value for `{}`", "ל`{}` חסר ערך ל`{}`"),
    ("`{}` changes `{}` (mut self), so it could change this while it uses it", "`{}` משנה `{}` (משנה עצמי), אז הוא עלול לשנות את זה בזמן שהוא משתמש בו"),
    ("`{}` goes to a mut parameter of `{}` too, which could change it while this uses it", "`{}` הולך גם לפרמטר משנה של `{}`, שעלול לשנות אותו בזמן שזה משתמש בו"),
    ("given to the mut parameter at {}", "ניתן לפרמטר המשנה ב-{}"),
    ("pass a copy instead: copy := {} on the line before, then copy here", "העבירו עותק במקום: copy := {} בשורה שלפני, ואז copy כאן"),
    ("{}() works on the computer directly, so a mistake in it can break the program", "{}() עובד ישירות על המחשב, אז טעות בו יכולה לשבור את התוכנית"),
    ("write it as: unsafe {}(...)", "כתבו אותו כך: לא_בטוח {}(...)"),
    ("{}() takes its values in order, without names", "{}() מקבל את הערכים שלו לפי הסדר, בלי שמות"),
    ("sys() takes the call's number and up to 5 values", "מערכת() מקבל את מספר הקריאה ועד 5 ערכים"),
    ("{}() starts with the function's name, written out", "{}() מתחיל עם שם הפונקציה, כתוב במלואו"),
    ("like: \"user32.MessageBeep\" (kernel32's need no DLL name)", "כמו: \"user32.MessageBeep\" (של kernel32 לא צריכות שם DLL)"),
    ("`{}` isn't a function's name; write \"dll.Name\", like \"user32.MessageBeep\"", "`{}` הוא לא שם של פונקציה; כתבו \"dll.Name\", כמו \"user32.MessageBeep\""),
    ("win_function() takes just the function's name", "win_function() מקבל רק את שם הפונקציה"),
    ("win() can pass up to 12 values", "win() יכול להעביר עד 12 ערכים"),
    ("memory() takes one list", "זיכרון() מקבל רשימה אחת"),
    ("memory() takes a list, not {}", "זיכרון() מקבל רשימה, לא {}"),
    ("thread starts a function", "תהליכון מתחיל פעולה"),
    ("like: t := thread work(1, 100)", "כמו: t := תהליכון עבודה(1, 100)"),
    ("thread starts a function by its name", "תהליכון מתחיל פעולה לפי השם שלה"),
    ("a method can't run on a thread of its own yet", "פעולת מבנה עדיין לא יכולה לרוץ על תהליכון משלה"),
    ("`{}` is built in; thread starts a function of the program's own", "`{}` מובנה; תהליכון מתחיל פעולה של התוכנית עצמה"),
    ("put the call in a fn, and start that: fn job(...) { {}(...) }", "שימו את הקריאה בפעולה, והתחילו אותה: פעולה עבודה(...): {}(...) סוף"),
    ("`{}` is an async fn; thread starts a plain fn", "`{}` הוא פעולה במקביל; תהליכון מתחיל פעולה רגילה"),
    ("an async fn runs as a task already (on the program's own core)", "פעולה במקביל רצה כבר כמשימה (על הליבה של התוכנית עצמה)"),
    ("`{}` can't run on a thread: it has a mut parameter (the thread can't change the caller's variables)", "`{}` לא יכול לרוץ על תהליכון: יש לו פרמטר משנה (התהליכון לא יכול לשנות את המשתנים של הקורא)"),
    ("the parameter: {}", "הפרמטר: {}"),
    ("a thread's function can take at most 50 values (a string counts as 2)", "הפעולה של תהליכון יכולה לקבל עד 50 ערכים (מחרוזת נספרת כ-2)"),
    ("wait doesn't need await", "השהה לא צריך חכה"),
    ("write just: wait(...)", "כתבו פשוט: השהה(...)"),
    ("{} isn't an async fn, so there's nothing to await", "{} הוא לא פעולה במקביל, אז אין למה לחכות"),
    ("`{}` isn't an async fn, so there's nothing to await", "`{}` הוא לא פעולה במקביל, אז אין למה לחכות"),
    ("call it without await: {}(...)", "קראו לו בלי חכה: {}(...)"),
    ("await needs a task, but `{}` is {}", "חכה צריך משימה, אבל `{}` הוא {}"),
    ("a task comes from calling an async fn: t := load(...)", "משימה מגיעה מקריאה לפעולה במקביל: t := load(...)"),
    ("a thread awaited right away is just a slower call", "תהליכון שמחכים לו מיד הוא רק קריאה איטית יותר"),
    ("await needs a task, but this is {}", "חכה צריך משימה, אבל זה {}"),
    ("{}() takes plain values", "{}() מקבל ערכים רגילים"),

    // ---------- check.rs: random, term, cursor, color, key, file, wait ----------
    ("seed() takes one whole number", "זרע() מקבל מספר שלם אחד"),
    ("seed() takes a whole number, not {}", "זרע() מקבל מספר שלם, לא {}"),
    ("random(a, b) gives whole numbers, so a and b are whole numbers, not {}", "אקראי(a, b) מחזיר מספרים שלמים, אז a ו-b הם מספרים שלמים, לא {}"),
    ("for a double between a and b: a + random() * (b - a)", "לעשרוני בין a ל-b: a + אקראי() * (b - a)"),
    ("random(a, b) needs a and b of one type, not {} and {}", "אקראי(a, b) צריך a ו-b מאותו סוג, לא {} ו{}"),
    ("random() takes nothing, or the lowest and highest number", "אקראי() לא מקבל כלום, או את המספר הנמוך והגבוה ביותר"),
    ("run takes the command to run, as a string", "הרץ מקבל את הפקודה להרצה, כמחרוזת"),
    ("the command has to be a string, not {}", "הפקודה חייבת להיות מחרוזת, לא {}"),
    ("{}() takes nothing inside the ( )", "{}() לא מקבל כלום בתוך ( )"),
    ("cursor() takes the column and the row, from 0", "סמן() מקבל את העמודה והשורה, מ-0"),
    ("like: cursor(0, 0) for the top left", "כמו: סמן(0, 0) לפינה השמאלית העליונה"),
    ("cursor() takes whole numbers, not {}", "סמן() מקבל מספרים שלמים, לא {}"),
    ("color() takes a color, or a color and a background", "צבע() מקבל צבע, או צבע ורקע"),
    ("color() takes the color's name as it's written, like color(\"red\")", "צבע() מקבל את שם הצבע כמו שהוא כתוב, כמו צבע(\"red\")"),
    ("there's no color named \"{}\"", "אין צבע בשם \"{}\""),
    ("did you mean \"{}\"?", "התכוונתם ל\"{}\"?"),
    ("the colors: {}, and \"reset\" for all back to normal", "הצבעים: {}, ו\"reset\" כדי להחזיר הכול לרגיל"),
    ("key() takes nothing, or how many milliseconds to wait", "מקש() לא מקבל כלום, או כמה מילישניות לחכות"),
    ("key() waits whole milliseconds, not {}", "מקש() מחכה מילישניות שלמות, לא {}"),
    ("{} takes the file's path", "{} מקבל את הנתיב של הקובץ"),
    ("{} takes the file's path and the text", "{} מקבל את הנתיב של הקובץ ואת הטקסט"),
    ("wait takes the time in milliseconds", "השהה מקבל את הזמן במילישניות"),
    ("wait takes milliseconds as a number, not {}", "השהה מקבל מילישניות כמספר, לא {}"),

    // generic note prefix (kept last; more specific `like:` lines win)
    ("like: {}", "כמו: {}"),
];

#[cfg(test)]
mod tests {
    use super::{hebrewize, translate};

    #[test]
    fn hebrewize_types() {
        assert_eq!(hebrewize("int[]"), "שלם[]");
        assert_eq!(hebrewize("int?"), "שלם?");
        assert_eq!(hebrewize("int.long"), "שלם.ארוך");
        assert_eq!(hebrewize("string"), "מחרוזת");
        assert_eq!(hebrewize("a list of int"), "רשימה של שלם");
        assert_eq!(hebrewize("unsigned int"), "שלם חיובי");
    }

    #[test]
    fn hebrew_input_unchanged() {
        let he = "\u{200f}'אז' בא אחרי התנאי של 'אם', כמו: אם x > 3 אז:";
        assert_eq!(translate(he), he);
    }

    #[test]
    fn unknown_english_passes_through_hebrewized() {
        assert_eq!(translate("while frobnicates the int"), "כל עוד frobnicates the שלם");
    }

    #[test]
    fn real_messages() {
        assert_eq!(translate("unexpected character `@`"), "תו לא צפוי `@`");
        assert_eq!(
            translate("empty {} in a string; put a value inside, or write { for a literal {"),
            "`{}` ריק במחרוזת; שימו ערך בפנים, או כתבו `{` בשביל `{` רגיל"
        );
        assert_eq!(translate("\\u{FFFFFF} is not a valid unicode character"), "FFFFFF הוא לא קוד תו יוניקוד תקין");
        assert_eq!(translate("expected a value, found `to`"), "ציפיתי לערך, נמצא `עד`");
        assert_eq!(translate("expected a name for the struct, found a number"), "ציפיתי לשם למבנה, נמצא מספר");
        assert_eq!(translate("expected a value"), "ציפיתי לערך");
        assert_eq!(translate("comparisons can't be chained; write: a < b and b < c"), "אי אפשר לשרשר השוואות; כתבו: a < b וגם b < c");
        assert_eq!(translate("this struct is never closed with }"), "חסר סוף למבנה הזה");
        assert_eq!(translate("dividing by zero"), "חלוקה באפס");
        assert_eq!(translate("this line does nothing"), "השורה הזו לא עושה כלום");
        assert_eq!(translate("use it as its own line"), "השתמשו בו כשורה נפרדת");
        assert_eq!(translate("`hp` is a constant; it can't change"), "`hp` הוא קבוע; אי אפשר לשנות אותו");
        assert_eq!(translate("`x` is built into Corfli; pick another name"), "`x` מובנה ב-hebrewlang; בחרו שם אחר");
        assert_eq!(translate("a list can't hold string"), "רשימה לא יכולה להחזיק מחרוזת");
        assert_eq!(translate("a list can't hold int[]"), "רשימה לא יכולה להחזיק שלם[]");
        assert_eq!(translate("expected int, got byte"), "ציפיתי לשלם, התקבל בייט");
        assert_eq!(translate("this is double"), "זה עשרוני");
        assert_eq!(translate("there's no function named `foo`"), "אין פעולה בשם `foo`");
        assert_eq!(translate("there's no struct named `Point`"), "אין מבנה בשם `Point`");
        assert_eq!(translate("`age` doesn't exist"), "`age` לא קיים");
        assert_eq!(translate("can't use + on int and byte"), "אי אפשר להשתמש ב-+ על שלם ובייט");
        assert_eq!(translate("can't compare int with string"), "אי אפשר להשוות שלם עם מחרוזת");
        assert_eq!(translate("300 doesn't fit in byte (0 to 255)"), "300 לא נכנס לבייט (0 עד 255)");
        assert_eq!(translate("a thread can't give back double yet"), "תהליכון עדיין לא יכול להחזיר עשרוני");
        assert_eq!(translate(".len works on strings and lists, not double"), ".אורך עובד על מחרוזות ורשימות, לא על עשרוני");
        assert_eq!(translate("there's no method `.foo()`"), "אין פעולה `.foo()`");
        assert_eq!(translate("`scores` takes 3 values"), "`scores` מקבל 3 ערכים");
        assert_eq!(translate("to count up to it: for i in 0..n"), "כדי לספור עד זה: עבור i מ-0 עד לפני n");
        assert_eq!(translate("like: scores.add(10)"), "כמו: scores.הוסף(10)");
        assert_eq!(translate("`total` can't run on a thread: it reads input"), "`total` לא יכול לרוץ על תהליכון: הוא קורא קלט");
        assert_eq!(translate("main.heb isn't valid UTF-8 text"), "main.heb הוא לא טקסט UTF-8 תקין");
    }
}
