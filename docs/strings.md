# Strings

Strings are built in. They know their own length, so there's no `\0` at the
end and no buffer to overflow. Text is stored as UTF-8.

## Putting values in text

Anything inside `{ }` is worked out and put into the string:

```corfli
name := "noa"
hp := 70
print("{name} has {hp} hp, {100 - hp} lost")
```

```output
noa has 70 hp, 30 lost
```

After a `:` comes how to lay the value out:

```corfli
price := 3.14159
print("[{price:.2}] [{price:8.3}] [{42:5}] [{42:<5}] [{"ok":^6}] [{7:03}]")
for i in 1 to 3 {
    print("{i:>2}. {"item {i}":<8}|{i * 1.5:6.2}")
}
```

```output
[3.14] [   3.142] [   42] [42   ] [  ok  ] [007]
 1. item 1  |  1.50
 2. item 2  |  3.00
 3. item 3  |  4.50
```

| | |
|---|---|
| `{x:.2}` | 2 digits after the point (rounded); for numbers |
| `{x:8}` | at least 8 letters wide: numbers to the right, the rest to the left |
| `{x:<8}` `{x:>8}` `{x:^8}` | to the left, to the right, in the middle |
| `{x:08}` | zeros in front instead of spaces (after a minus) |
| `{x:8.2}` | both: 8 wide, 2 decimals |

Write `{{` and `}}` for the braces themselves:

```corfli
print("{{like this}}")
```

```output
{like this}
```

## Escapes

| | |
|---|---|
| `\n` | new line |
| `\t` | tab |
| `\r` | carriage return |
| `\0` | zero byte |
| `\\` `\"` `\'` | `\` `"` `'` |
| `\{` `\}` | `{` `}` |
| `\x41` | a byte below 0x80 |
| `\u{05D0}` | any Unicode letter |

A raw string, `r"..."`, keeps everything as typed, with no escapes and no
`{ }`:

```corfli
print(r"C:\games\{save}")
```

```output
C:\games\{save}
```

A string ends on the line it starts.

## Joining and comparing

```corfli
greeting := "hi " + "there"
greeting += "!"
print(greeting)
print(greeting == "hi there!", greeting != "hi")
print("apple" < "banana", "Zoo" < "apple")
```

```output
hi there!
true true
true true
```

`<`, `>`, `<=` and `>=` compare strings letter by letter, by the letters'
Unicode numbers: capitals come before small letters, and a string comes
before a longer one that starts the same.

A string and a number can't be added. Put the number inside the string
instead: `"score: {score}"`.

## Length

`.len` counts letters, not bytes:

```corfli
print("shalom".len, "שלום".len)
```

```output
6 4
```

## Letters

`for c in s` goes through a string's letters, each a `char`:

```corfli
count := 0
for c in "Hello, שלום" {
    if c >= 'a' and c <= 'z' {
        count++
    }
}
print(count, "abc".chars())
```

```output
4 ['a', 'b', 'c']
```

The loop reads the letters where they are, without making a list of them,
and it goes through the string as it was when the loop started: changing
the string inside it is fine (only then is it copied).

`s[i]` is one letter and `s.slice(from, to)` the letters from `from` up to
(not with) `to`, counted like `.len` counts them:

```corfli
name := "Noa Levi"
space := name.find(" ")
print(name[0], name.slice(0, space), name.slice(space + 1, name.len))
print("שלום"[1], "abc".slice(1, 99))
```

```output
N Noa Levi
ל bc
```

A slice that reaches past either end stops at the end; `s[i]` outside the
string stops the program with an error. Letters can't be changed in place:
make a new string from slices.

## Copies

Every string variable has its own copy of the text:

```corfli
a := "copy"
b := a
a += "!"
print(a, b)
```

```output
copy! copy
```

## Turning a value into a string

```corfli
n := 42
s := string(n)
print(s + "!", "{n}" == s)
```

```output
42! true
```

## Methods

Each method gives back a new string or a value; the string it's called on
doesn't change.

| method | gives back |
|---|---|
| `s.upper()`, `s.lower()` | the string with `a`-`z` / `A`-`Z` changed (other letters stay) |
| `s.trim()` | the string without spaces, tabs and new lines at either end |
| `s.contains(t)` | `true` if `t` is somewhere in `s` |
| `s.starts_with(t)`, `s.ends_with(t)` | `true` if `s` starts / ends with `t` |
| `s.find(t)` | where `t` first starts, counted in letters like `.len`, or `-1` |
| `s.replace(old, new)` | the string with every `old` changed to `new` |
| `s.repeat(n)` | `n` copies one after another (nothing if `n` is 0 or less) |
| `s.split(sep)` | a `string[]` of the parts between each `sep` (`""`: each letter) |
| `s.words()` | a `string[]` of the words between spaces, tabs and new lines |
| `s.lines()` | a `string[]` of the lines, without `\n` or `\r\n` |
| `s.chars()` | a `char[]` of the letters |
| `s.slice(from, to)` | the letters from `from` up to `to` (see [Letters](#letters)) |
| `s.is_int()` | `true` if `int(s)` would work |

```corfli
line := "  Hello, World  "
clean := line.trim()
print(clean.upper(), clean.lower())
print(clean.contains("World"), clean.starts_with("Hello"), clean.find("W"))
print(clean.replace("World", "Noa"))
print("-".repeat(clean.len))
```

```output
HELLO, WORLD hello, world
true true 7
Hello, Noa
------------
```

Methods work on any string value, like `(a + b).trim()` or
`"{x}".repeat(2)`.

```corfli
csv := "noa,16,,haifa"
print(csv.split(","))
print("  read   the\tmanual ".words())
for line in "first\nsecond\n".lines() {
    print("> {line}")
}
```

```output
["noa", "16", "", "haifa"]
["read", "the", "manual"]
> first
> second
```

To take one part, index the list straight away:

```corfli
row := "noa,16,haifa"
city := row.split(",")[2]
age := int(row.split(",")[1])
print(city, age + 1, "red green blue".words()[1].upper())
```

```output
haifa 17 GREEN
```
