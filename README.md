# Ktavli · כתבלי

[![CI](https://github.com/Corfli/ktavli/actions/workflows/ci.yml/badge.svg)](https://github.com/Corfli/ktavli/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

> **English:** Ktavli is a programming language you write in Hebrew. It is
> a real compiler, not an interpreter: `.heb` files become small, fast native
> executables for Linux and Windows. The compiler is written in Rust with
> zero dependencies and its own x86-64 code generator. `ktavli convert`
> translates programs between Hebrew and English keywords.

שפת תכנות שכותבים בעברית, והיא מתקמפלת לתוכנית אמיתית: קובץ הרצה קטן
ומהיר ללינוקס ולווינדוס, בלי מפרש ובלי שום דבר להתקין.

```
שם := "עולם"
תדפיס("שלום, {שם}!")

עבור i מ1 עד 3
    אם i == 2
        תדפיס("{i} — זוגי")
    אחרת
        תדפיס("{i} — אי-זוגי")
    סוף
סוף
```

```
$ ktavli run shalom.heb
שלום, עולם!
1 — אי-זוגי
2 — זוגי
3 — אי-זוגי
```

## הורדה

קובץ מוכן ללינוקס ולווינדוס נמצא ב-[Releases](https://github.com/Corfli/ktavli/releases).
או לבנות לבד (צריך [Rust](https://rustup.rs)):

```
git clone https://github.com/Corfli/ktavli
cd ktavli
cargo build --release      # target/release/ktavli
```

Ktavli הוא פיצול (fork) של [Corfli](https://github.com/Corfli/corfli). הקומפיילר זהה: אותו מהדר, אותה
מהירות (ברמה של gcc -O2) ואותם קבצים זעירים ("שלום, עולם" שוקל 295 בתים).
רק המילים בעברית.

## להתחיל

```
ktavli new shalom      # פרויקט חדש: ktavli.toml + src/main.heb
cd shalom
ktavli run             # בונה ומריץ
ktavli build -w        # out/shalom.exe לווינדוס
ktavli run game.heb    # קובץ אחד, בלי פרויקט
ktavli fmt             # מסדר את הקוד (הזחות, סוף)
```

קבצי קוד נגמרים ב-`.heb`.

## בלוקים

אין סוגריים ואין נקודתיים: בלוק נפתח בסוף השורה של `אם`, `כל עוד`, `עבור`,
`פעולה`, `מבנה`, `אפשרויות` או `בחר`, ונסגר ב-`סוף`.

```
אם x > 3
    תדפיס("גדול")
סוף
```

רוצים הכול בשורה אחת? אז צריך מילה שמפרידה בין התנאי לקוד:
`אם x > 3 אז: תדפיס("גדול") סוף` (וגם `כל עוד … בצע: … סוף`).

בלוק נסגר ב-`סוף`, וגם לבד:
- `אחרת` סוגרת את ה-`אם` שלפניה;
- `מקרה` סוגר את מה שנפתח במקרה הקודם;
- `פעולה` חדשה סוגרת את הקודמת;
- סוף הקובץ סוגר הכול.

אפשר לכתוב `סוף אם`, `סוף כל עוד`, `סוף פעולה`… ואז הקומפיילר בודק
שבאמת זה מה שנסגר. הזחה לא חובה (אבל `ktavli fmt` מוסיף אותה).

קוד שאחרי פעולה צריך `סוף` לפניו, אחרת הוא נחשב חלק מהפעולה.

## דוגמה

```
פעולה כפול(שלם מספר) מחזירה שלם
    החזר מספר * 2
סוף

מבנה נקודה
    שלם x
    שלם y
סוף

פעולה נקודה.זוז(משנה עצמי, שלם dx)
    עצמי.x += dx
סוף

פירות := ["תפוח", "בננה"]
פירות.הוסף("ענבים")
עבור פרי בתוך פירות
    תדפיס(פרי)
סוף
תדפיס("יש {פירות.אורך} פירות")

עבור i מ1 עד 10
    אם i % 2 == 0 וגם לא (i == 6)
        תדפיס(כפול(i))
    סוף
סוף

שלם גיל := 0
קלוט("בן/בת כמה? ", גיל)
בחר גיל
מקרה 0 עד 12:
    תדפיס("ילד/ה")
מקרה 13 עד 17:
    תדפיס("נוער")
מקרה אחר:
    תדפיס("מבוגר/ת")
סוף
```

עוד דוגמאות: `examples/shalom.heb` (הדוגמה שלמעלה), `examples/guess.heb` (משחק ניחוש), `examples/snake.heb` (סנייק
לטרמינל, שהומר מאנגלית), ו-`tests/hebrew/`.

## המרה: אנגלית ⇄ עברית

```
ktavli convert snake.cfl         # כותב snake.heb: אותה תוכנית בעברית
ktavli convert snake.heb         # כותב snake.cfl: קוד Corfli באנגלית
ktavli convert game.heb -o -     # מדפיס במקום לכתוב קובץ
```

ההמרה מחליפה את המילים השמורות ואת השמות המובנים (`print` ⇄ `תדפיס`),
ושומרת הערות, מחרוזות ושמות שלכם כמו שהם. כל תוכניות הבדיקה של Corfli
עוברות המרה לעברית וחזרה, ונבנות לאותו קוד מכונה בדיוק.

## המילים

| עברית | אנגלית (Corfli) |
|---|---|
| `אם …` / `אחרת` / `אחרת אם …` | `if … {` / `} else {` / `} else if … {` |
| `כל עוד …` | `while … {` |
| `עבור i מ1 עד 10` | `for i in 1 to 10 {` |
| `עבור i מ0 עד לפני n` | `for i in 0..n {` |
| `עבור x בתוך רשימה` (או `לכל`) | `for x in list {` |
| `סוף` | `}` |
| `פעולה f(שלם n) מחזירה שלם` | `fn f(int n) -> int {` |
| `פעולה פרטית` / `פעולה במקביל` | `priv fn` / `async fn` |
| `החזר` / `צא` / `המשך` | `return` / `break` / `continue` |
| `בחר x` / `מקרה 1, 2:` / `מקרה אחר:` | `switch x {` / `case 1, 2:` / `default:` |
| `המשך_למקרה_הבא` | `fallthrough` |
| `מבנה` / `אפשרויות` / `קבוע` / `כלול` | `struct` / `enum` / `const` / `include` |
| `אמת` / `שקר` / `כלום` | `true` / `false` / `none` |
| `וגם` / `או` / `לא` | `and` / `or` / `not` |
| `עצמי` / `משנה` / `חכה` | `self` / `mut` / `await` |
| `שלם` / `שלם.קצר` / `שלם.ארוך` / `חיובי` | `int` / `int.short` / `int.long` / `unsigned` |
| `עשרוני` / `בוליאני` / `תו` / `מחרוזת` / `בייט` | `double` / `bool` / `char` / `string` / `byte` |
| `תדפיס` (או `הדפס`) / `קלוט` / `סיים` | `print` / `input` / `exit` |
| `אקראי` / `השהה` / `שעון` / `מקש` / `וודא` | `random` / `wait` / `clock` / `key` / `assert` |
| `.אורך` / `.הוסף` / `.שלוף` / `.הסר` / `.מיין` / `.מכיל` / `.מצא` | `.len` / `.add` / `.pop` / `.remove` / `.sort` / `.contains` / `.find` |
| `.פצל` / `.קצץ` / `.החלף` / `.מילים` / `.שורות` / `.הוא_שלם` | `.split` / `.trim` / `.replace` / `.words` / `.lines` / `.is_int` |
| `קרא_קובץ` / `כתוב_קובץ` / `קובץ_קיים` / `מחק_קובץ` | `read_file` / `write_file` / `file_exists` / `delete_file` |
| `שורש` / `חזקה` / `עגל` / `ערך_מוחלט` / `מינימום` / `מקסימום` | `sqrt` / `pow` / `round` / `abs` / `min` / `max` |
| `טיימר` / `מסוף` / `ארגומנטים` | `timer` / `term` / `args` |

הרשימה המלאה (עם כל השמות המובנים) נמצאת ב-`src/hebrew.rs`, ב-`NAMES`.

`מ1`, `מ 1` ו-`מ-1` הם אותו דבר: אין צורך במקף. אם ההתחלה שלילית, כותבים
רווח לפני המינוס: `עבור i מ -5 עד 5`.

גם הכתיב הישן (`אז:`, `בצע:`, `:` אחרי כותרת) עדיין עובד.

## תוכנית שרצה בעברית

תוכנית שנבנתה מקובץ `.heb` מדברת עברית: `תדפיס(3 > 2)` מדפיס `אמת`, שגיאות
בזמן ריצה נראות כך:

```
שגיאה: המקום 5 מחוץ לרשימה (אורך 3: המקומות הם 0 עד 2)
  --> game.heb:10:7
```

ו-`קלוט` לערך בוליאני מקבל `כן`/`לא` (וגם `אמת`/`שקר`).

## בלי מודולים

ב-Ktavli אין מערכת מודולים (`corfli add` וכו'). `כלול` עובד על קבצים
של התוכנית עצמה: `כלול משחק/שחקן.heb`.

## לבנות את הקומפיילר

```
cargo build --release
cargo build --release --target x86_64-pc-windows-gnu    # ktavli.exe
cargo test --release
```

התיעוד באנגלית ב-`docs/` הוא של Corfli. כל מה שכתוב שם עובד אותו דבר
ב-Ktavli, ו-`ktavli convert` הופך כל דוגמה משם לעברית.

## מה עוד חסר

- בקונסול של ווינדוס (cmd) עברית מודפסת הפוך (משמאל לימין). ב-Windows
  Terminal ובלינוקס זה תקין.
- ההודעות של כלי השורה (`compiling`, `created`…) עדיין באנגלית.
- `ktavli convert` על תיקייה שלמה.
- תיעוד מלא בעברית.

רוצים לעזור? Issues ו-Pull Requests מתקבלים בשמחה.

## רישיון

[MIT](LICENSE)
