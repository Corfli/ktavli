# Input

`input` asks a question and reads the answer into a variable:

```corfli-part
string name
int age
input("name: ", name)
input("hi {name}, how old are you? ", age)
print("{name} is {age}")
```

```text
name: Noa
hi Noa, how old are you? sixteen
please enter a whole number from -2147483648 to 2147483647
hi Noa, how old are you? 16
Noa is 16
```

The variable's type decides what counts as an answer. A wrong answer is
asked again; the program never crashes on it.

| type | accepts |
|---|---|
| `string` | the whole line |
| `int`, `byte`, ... | a whole number that fits the type, spaces around it are fine |
| `char` | exactly one letter |
| `bool` | `yes` `no` `y` `n` `true` `false` `1` `0`, in any case |
| `double` | a number like `2.5`, `-3` or `1e6` |

The question is optional: `input(age)` just reads.

## The line itself

Without a variable, `input` gives back the line it read, so it can go
straight where a string goes:

```corfli-part
fn greet(string who) {
    print("hi {who}!")
}
greet(input("your name: "))
city := input("and your city? ")
input("press Enter to go on")
```

`input()` reads a line without asking anything. At the end of the input,
this way gives back `""`. A variable on its own, as in `input(name)`, is
still read into.

## End of input

`input` gives back `true` when it read an answer. At the end of the input
(Ctrl+D on Linux, Ctrl+Z then Enter on Windows, or the end of a file or
pipe) it gives back `false` and leaves the variable as it was:

```corfli-part
string line
while input(line) {
    print("got: {line}")
}
print("done")
```

After the end, every later `input` gives back `false` too, so a loop like
this one always stops.

## Safe by design

- There is no buffer size: a line of any length is read.
- The whole line is read, so no newline is left over for the next `input`.
- Windows line endings (`\r\n`) are handled.
- The typed text is only ever data. `{name}` or `%s` in an answer is just
  text.
- The question always appears before the program waits, even when output
  goes through a pipe.
- On the Windows console, Hebrew and other non-English text is read and
  shown correctly.

## Passwords

`input.secret` works the same way, but hides what's typed:

```corfli-part
string password
input.secret("password: ", password)
login(password)
password.destroy()
```

The terminal shows its typing again afterwards, even if the user presses
Ctrl+C while it's hidden. [destroy](variables#destroy) then wipes the
password from memory.

## Keys

`key()` waits for one key and gives it back as a string, without the user
pressing Enter and without showing it. `key(ms)` waits at most `ms`
milliseconds and gives back `""` if no key came; `key(0)` only looks.

```corfli-part
x := 10
while true {
    k := key(50)
    if k == "left" { x-- }
    if k == "right" { x++ }
    if k == "q" or k == "esc" { break }
    print("{x}")
}
```

A letter key gives that letter (also `"ש"` or `"é"`); the others give
`"up"` `"down"` `"left"` `"right"` `"enter"` `"esc"` `"backspace"`
`"tab"` `"delete"` `"insert"` `"home"` `"end"` `"pageup"` `"pagedown"`,
or `"ctrl+a"` to `"ctrl+z"`.

While a program uses `key()`, typing doesn't show and doesn't wait for
Enter; the terminal goes back to normal when the program ends, however
it ends (also on Ctrl+C or an error), and while `input` reads a line.
Other [tasks](tasks) keep running while `key()` waits. When the input
isn't a terminal (a file or a pipe), `key()` reads its bytes one key at a
time, and gives back `""` at the end.

## The screen

For games and tools that draw in the terminal:

| | |
|---|---|
| `clear()` | empties the screen; writing starts at the top left again |
| `cursor(x, y)` | writing goes on at column `x`, row `y` (from 0, like indexes) |
| `color("red")` | text from here on in that color |
| `color("white", "blue")` | and on that background |
| `color("reset")` | normal colors again |
| `hide_cursor()`, `show_cursor()` | hides / shows the blinking cursor |

The colors are `black` `red` `green` `yellow` `blue` `magenta` `cyan`
`white` `gray`, the brighter `bright_red` and the like, and `default`.

```corfli-part
hide_cursor()
x := 10
while true {
    clear()
    cursor(x, 5)
    color("yellow")
    print("@")
    k := key(100)
    if k == "left" { x-- }
    if k == "right" { x++ }
    if k == "q" { break }
}
```

When the program ends, however it ends, colors and the cursor go back to
normal. These write escape sequences, which terminals on Linux and
Windows 10 and later understand (Corfli turns them on in the Windows
console); written to a file, they're just bytes in it.

## Program arguments

`args` is a `string[]` with what the program was started with, after its
own name:

```corfli-part
print("{args.len} arguments")
for a in args {
    print("- {a}")
}
```

```text
$ corfli run greet.cfl -- noa "dan levi"
2 arguments
- noa
- dan levi
```

`args` can be read like any list; to change it, copy it first:
`list := args`. Arguments in quotes stay in one piece on both Linux and
Windows.
