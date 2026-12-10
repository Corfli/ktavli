# Types

| type | size | values |
|---|---|---|
| `int.short` | 16 bits | -32768 to 32767 |
| `int` | 32 bits | -2147483648 to 2147483647 |
| `int.long` | 64 bits | about ±9.2 × 10¹⁸ |
| `unsigned int.short` | 16 bits | 0 to 65535 |
| `unsigned int` | 32 bits | 0 to 4294967295 |
| `unsigned int.long` | 64 bits | 0 to 18446744073709551615 |
| `byte` | 8 bits | 0 to 255 |
| `double` | 64 bits | numbers with a fraction, about ±1.8 × 10³⁰⁸ |
| `bool` | | `true`, `false` |
| `char` | | one Unicode letter |
| `string` | | text, see [Strings](strings) |

The sizes are the same on Linux and Windows.

## Numbers

```corfli
a := 1_000_000      // _ is ignored
b := 0xFF
c := 0b1010
d := 0o17
print(a, b, c, d)
```

```output
1000000 255 10 15
```

A whole number is an `int`. A number too big for `int` becomes an
`int.long`:

```corfli
small := 7
big := 3000000000
int.long sum := big + small
print(sum)
```

```output
3000000007
```

## Types that grow

A number takes a type it fits in. Next to a bigger number, or a variable
with a bigger type, a smaller one becomes that type too. A variable made
with `:=` and no written type gets a type that holds everything put in
it later:

```corfli
for i in 1 to 200000000000 {
    if i == 3 {
        break
    }
}
total := 0
total += 5000000000
n := 7
print(total, n < 5000000000, [1, 5000000000])
```

```output
5000000000 true [1, 5000000000]
```

`i` counts in `int.long`, because 200000000000 doesn't fit in an `int`.
`total` starts at 0 but becomes an `int.long`, since 5000000000 goes into
it later. The same goes for a top-level variable that a function changes,
and for a function whose returns give back numbers of different sizes.

A type you write stays as you wrote it: after `int x := 0`,
`x += 5000000000` is an error. A signed and an unsigned number meet in a
signed type that holds both (`int` and `unsigned int` make an
`int.long`). Only `unsigned int.long` and a signed number don't mix,
since no type holds both.

## Chars

A `char` holds one letter, in single quotes. Any Unicode letter works:

```corfli
a := 'A'
alef := 'א'
newline := '\n'
smile := '\u{1F600}'
print(a, alef, smile)
```

```output
A א 😀
```

## Conversions

A smaller type turns into a bigger one by itself:

```corfli
int.short s := 300
int.long l := s
print(l)
```

```output
300
```

To go smaller, or between numbers and chars, convert with the type's name.
The program checks that the value fits:

```corfli
x := 300
print(int.short(x), int.long(x) * 2)
print(char(65), int('A'))
print(unsigned int(42), string(7) + "!")
```

```output
300 600
A 65
42 7!
```

If the value doesn't fit, the program stops with an error:

```text
error: this value doesn't fit in byte (0 to 255)
  --> main.cfl:2:6
```

Mixing a signed and an unsigned `int.long` needs a conversion on one
side first.

## Numbers from text

Converting a string reads the whole number written in it. Spaces around it
and a `+` or `-` in front are fine:

```corfli
total := 0
for w in "12 30 -2".words() {
    total += int(w)
}
print(total, int.long(" 9000000000 "), byte("200"))
```

```output
40 9000000000 200
```

Text that isn't a whole number, or a number that doesn't fit the type,
stops the program with an error at that line:

```text
error: this text isn't a whole number that fits in byte (0 to 255)
  --> main.cfl:3:7
```

`s.is_int()` tells whether `int(s)` would work, so you can check first:

```corfli
for a in ["12", "twelve"] {
    if a.is_int() {
        print(int(a) * 2)
    } else {
        print("{a} isn't a number")
    }
}
```

```output
24
twelve isn't a number
```

To ask the user for a number, `input` is friendlier: it asks again until
the answer fits.

## Doubles

A number with a point or an exponent is a `double`:

```corfli
price := 19.99
qty := 3
total := price * qty
print(total, total / 2, 1.5e3)
print(1.0 / 3.0, 0.1 + 0.2)
```

```output
59.97 29.985 1500
0.333333333333333 0.3
```

A double shows up to 15 digits; past that the last digits are noise from
working in binary, so `0.1 + 0.2` shows `0.3`. Very big and very small
numbers show like `1.5e+20`.

An `int` (or a smaller whole number) turns into a double by itself, since
every one fits exactly. An `int.long` doesn't always, so convert it with
`double(x)`. Going the other way cuts off the fraction:

```corfli
d := 7.9
print(int(d), int(-d), double(10) / 4)
```

```output
7 -7 2.5
```

`double("2.5")` reads a double from text (`s.is_double()` checks first),
like `int("42")` does for whole numbers.

If the double doesn't fit the type, or is `nan`, the program stops with an
error, like for other conversions. Dividing a double by zero gives `inf`
(or `nan` for 0 / 0) instead of stopping. `+ - * / %` and the comparisons
work on doubles (`%` keeps the sign of the left side, like C's fmod:
`-7.5 % 2` is `-1.5`); the bit operators don't.

## Math

| | |
|---|---|
| `sqrt(x)` | square root (`nan` below 0) |
| `floor(x)`, `ceil(x)` | the whole number below / above, as a double |
| `round(x)` | the nearest whole number, halves away from zero (2.5 → 3) |
| `abs(x)` | without its sign; works on whole numbers too |
| `min(a, b)`, `max(a, b)` | the smaller / bigger; works on whole numbers and chars too |
| `sin(x)`, `cos(x)`, `tan(x)` | x in radians |
| `atan(x)`, `atan2(y, x)` | angles back, in radians (`atan2` knows the quadrant) |
| `exp(x)`, `log(x)` | e to the x, and its opposite (`log(0)` is `-inf`) |
| `log2(x)`, `log10(x)` | logarithms base 2 and 10 |
| `pow(x, y)` | x to the y; a negative x needs a whole y |

```corfli
side := sqrt(2.0)
print(side, round(side * 100) / 100)
print(floor(-2.5), ceil(-2.5), round(-2.5), abs(-7), max(3, 9))
print(int(round(9.6)), double("3.5") * 2)
```

```output
1.4142135623731 1.41
-3 -2 -3 7 9
10 7
```

```corfli
const PI := 3.141592653589793
angle := PI / 6
print(sin(angle), cos(0), atan2(1, -1) * 180 / PI)
print(pow(2, 10), exp(1), log10(1000))
```

```output
0.5 1 135
1024 2.71828182845905 3
```

These use the processor's own math unit, with 64 bits of precision inside.
`sin`, `cos` and `tan` give all 15 digits for angles up to about 10¹⁵
radians (Corfli brings the angle within π/4 itself, with π/2 to 120
bits); past that they lose digits.

## Random numbers

```corfli
seed(42)
die := random(1, 6)
cards := ["A", "K", "Q", "J"]
cards.shuffle()
print(die, cards, random() < 1.0)
```

```output
5 ["K", "Q", "J", "A"] true
```

| | |
|---|---|
| `random(a, b)` | a whole number from `a` to `b` (both included), of their type |
| `random()` | a double from 0 up to (not with) 1 |
| `xs.shuffle()` | the list's items in a random order |
| `seed(n)` | start over from `n`: the same seed gives the same numbers |

Without `seed`, each run gives different numbers. They're good for games
and simulations, not for passwords or keys. `random(a, b)` with `a`
bigger than `b` stops the program with an error.

## Enums

An enum is a type with a few named values:

```corfli
enum Light { red, yellow, green }

fn next(Light l) -> Light {
    switch l {
        case Light.red:
            return Light.green
        case Light.green:
            return Light.yellow
        default:
            return Light.red
    }
}

l := Light.red
for i in 0..3 {
    print(l, int(l))
    l = next(l)
}
print(l == Light.red)
```

```output
red 0
green 2
yellow 1
true
```

The values can also go one per line. An enum variable starts at the first
value. Enums work with `==`, `!=` and `switch`, as struct fields, and
print as their name; `int(x)` gives the value's number (from 0, in the
order they're written). A list of them, like `Light[]`, sorts in that
order too. They can't be added up or compared with `<`.


## Maybe a value

A type with `?` after it holds a value or nothing: `none`. It's for "there
might not be one": a search that can come up empty, a field that's only
sometimes filled in.

```corfli
fn find_age(string who) -> int? {
    if who == "dan" {
        return 41
    }
    return none
}

int? age := find_age("noa")
print(age, age == none)
age = 30
print(age, age == 30, age.value + 1, find_age("x").or(0))
```

```output
none true
30 true 31 0
```

`x == none` and `x != none` say whether there's one; `x.value` is the
value (the program stops with an error if it's none), and `x.or(other)`
the value or, when there's none, `other`. A value goes where an optional
goes as it is (`age = 30`), and an optional prints as its value or `none`.
Any type can be optional: `string?`, `Point?`, `int[]?` (a list, or
none), and `int?[]` is a list whose items may be none. A variable or
field of one starts as `none`.
