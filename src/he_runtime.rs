// What a program built from a .heb file says when it runs: its runtime
// errors, `קלוט`'s "please enter …" and how it prints true/false/none are
// Hebrew. A program built from an English .cfl file stays English.
// HEBREWLANG_RUNTIME=en keeps a .heb program English too (the tests compare
// the Hebrew copies of every test program with the English output).

use std::sync::atomic::{AtomicBool, Ordering};

static ON: AtomicBool = AtomicBool::new(false);

/// Set once per build: is the program's first file a .heb one?
pub fn set(hebrew: bool) {
    let english = std::env::var("HEBREWLANG_RUNTIME").map(|v| v == "en").unwrap_or(false);
    ON.store(hebrew && !english, Ordering::Relaxed);
}

pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// "error: " in the program's language.
pub fn error_word() -> &'static str {
    if on() {
        "שגיאה: "
    } else {
        "error: "
    }
}

/// How the program writes true, false and none (and other fixed words).
pub fn word(en: &'static str) -> &'static str {
    if !on() {
        return en;
    }
    match en {
        "true" => "אמת",
        "false" => "שקר",
        "none" => "כלום",
        "error: index " => "שגיאה: המקום ",
        " is outside the list (" => " מחוץ לרשימה (",
        "length " => "אורך ",
        ": indexes go 0 to " => ": המקומות הם 0 עד ",
        "it's empty" => "היא ריקה",
        "please enter a whole number from " => "נא לכתוב מספר שלם מ-",
        " to " => " עד ",
        "please enter exactly one letter\n" => "נא לכתוב אות אחת בדיוק\n",
        "please answer yes or no\n" => "נא לענות כן או לא\n",
        "please enter a number\n" => "נא לכתוב מספר\n",
        "error: assertion failed" => "שגיאה: הבדיקה נכשלה",
        _ => en,
    }
}

/// A type's name as the program's language writes it (`int` → `שלם`).
fn ty(en: &str) -> String {
    if let Some(he) = crate::hebrew::he_name(en) {
        return he.to_string();
    }
    // int.long, unsigned int
    let (unsigned, rest) = match en.strip_prefix("unsigned ") {
        Some(r) => (true, r),
        None => (false, en),
    };
    let mut out: Vec<String> = rest.split('.').map(|p| crate::hebrew::he_name(p).unwrap_or(p).to_string()).collect::<Vec<_>>();
    let mut s = out.drain(..).collect::<Vec<_>>().join(".");
    if unsigned {
        s.push_str(" חיובי");
    }
    s
}

/// "-128 to 127" → "-128 עד 127"
fn range(s: &str) -> String {
    s.replace(" to ", " עד ")
}

/// A runtime error's message in the program's language.
pub fn msg(en: &str) -> String {
    if !on() {
        return en.to_string();
    }
    let exact = match en {
        "dividing by zero" => Some("חילוק באפס"),
        "this isn't a valid char (chars go from 0 to 1114111)" => Some("זה לא תו תקין (תווים הם מ-0 עד 1114111)"),
        "pop() on an empty list" => Some("שלוף() על רשימה ריקה"),
        "random(a, b) needs a to be at most b" => Some("ב-אקראי(a, b) צריך ש-a יהיה לכל היותר b"),
        "this has no value: it's none" => Some("אין כאן ערך: זה כלום"),
        "this index is outside the string" => Some("המקום הזה מחוץ למחרוזת"),
        "there's no thread here to await (it was awaited already)" => Some("אין כאן תהליכון לחכות לו (כבר חיכו לו)"),
        "there's no task here to await (it was awaited already)" => Some("אין כאן משימה לחכות לה (כבר חיכו לה)"),
        "can't set up threads (no TLS slot)" => Some("אי אפשר להכין תהליכונים (אין מקום TLS)"),
        "can't start a thread (out of memory, or too many threads)" => Some("אי אפשר להתחיל תהליכון (נגמר הזיכרון, או שיש יותר מדי תהליכונים)"),
        "every task is waiting for another task, so none can go on" => Some("כל משימה מחכה למשימה אחרת, אז אף אחת לא יכולה להמשיך"),
        "out of memory (the repeated string is too long)" => Some("נגמר הזיכרון (המחרוזת המשוכפלת ארוכה מדי)"),
        "out of memory (too many tasks at once)" => Some("נגמר הזיכרון (יותר מדי משימות בבת אחת)"),
        "out of memory" => Some("נגמר הזיכרון"),
        "this text isn't a number" => Some("הטקסט הזה הוא לא מספר"),
        _ => None,
    };
    if let Some(he) = exact {
        return he.to_string();
    }
    // "the result doesn't fit in int (-2147483648 to 2147483647)"
    for (pre, he) in [
        ("the result doesn't fit in ", "התוצאה לא נכנסת ב-"),
        ("this value doesn't fit in ", "הערך הזה לא נכנס ב-"),
        ("this text isn't a whole number that fits in ", "הטקסט הזה הוא לא מספר שלם שנכנס ב-"),
    ] {
        if let Some(rest) = en.strip_prefix(pre) {
            if let Some((t, r)) = rest.split_once(" (") {
                return format!("{}{} ({}", he, ty(t), range(r));
            }
            return format!("{}{}", he, ty(rest));
        }
    }
    if let Some(r) = en.strip_prefix("this value isn't a char (chars go from 0 to ") {
        return format!("הערך הזה לא תו (תווים הם מ-0 עד {}", r);
    }
    // files: "can't read the file: there's no such file"
    for (verb, he) in [("read", "לקרוא את"), ("write", "לכתוב את"), ("add to", "להוסיף ל"), ("delete", "למחוק את"), ("open", "לפתוח את")] {
        let pre = format!("can't {} the file", verb);
        if let Some(rest) = en.strip_prefix(&pre) {
            let why = match rest.strip_prefix(": ") {
                Some("the folder it goes in doesn't exist") => ": התיקייה שהוא אמור להיות בה לא קיימת",
                Some("there's no such file") => ": אין קובץ כזה",
                Some("no permission") => ": אין הרשאה",
                Some("it's a folder") => ": זו תיקייה",
                _ => "",
            };
            return format!("אי אפשר {} הקובץ{}", he, why);
        }
    }
    en.to_string()
}

/// "stack overflow: the program went too deep (`f` calls itself; does it stop?)"
pub fn stack_overflow(who_one: Option<&str>, who_many: &[String]) -> String {
    if !on() {
        let who = match who_one {
            Some(n) => format!("{} calls itself", n),
            None => format!("{} call themselves", who_many.join(", ")),
        };
        return format!("error: stack overflow: the program went too deep ({}; does it stop?)\n", who);
    }
    let who = match who_one {
        Some(n) => format!("{} קוראת לעצמה", n),
        None => format!("{} קוראות לעצמן", who_many.join(", ")),
    };
    format!("שגיאה: המחסנית התמלאה: התוכנית נכנסה עמוק מדי ({}; האם היא נעצרת?)\n", who)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hebrew_messages() {
        ON.store(true, Ordering::Relaxed);
        assert_eq!(msg("dividing by zero"), "חילוק באפס");
        assert_eq!(msg("the result doesn't fit in int (-2147483648 to 2147483647)"), "התוצאה לא נכנסת ב-שלם (-2147483648 עד 2147483647)");
        assert_eq!(msg("this value doesn't fit in unsigned int.long (0 to 18446744073709551615)"), "הערך הזה לא נכנס ב-שלם.ארוך חיובי (0 עד 18446744073709551615)");
        assert_eq!(msg("can't read the file: there's no such file"), "אי אפשר לקרוא את הקובץ: אין קובץ כזה");
        assert_eq!(word("true"), "אמת");
        ON.store(false, Ordering::Relaxed);
        assert_eq!(msg("dividing by zero"), "dividing by zero");
        assert_eq!(word("true"), "true");
    }
}
