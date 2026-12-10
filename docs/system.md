# Talking to the system

Most programs never need this page. It's for modules that do what the
language itself doesn't, like `gui` opening windows: they talk to the
operating system directly.

## os

`os` is `"linux"` or `"windows"`: the system the program is built for. It's
known while compiling, so the code for the other system isn't even in the
program:

```corfli
if os == "windows" {
    print("on Windows")
} else {
    print("on Linux")
}
```

```output
on Linux
```

(The example was built for Linux; `corfli build -w` would print the other.)

## unsafe

These four can break a program if a number in them is wrong: they reach
memory and the system without the checks Corfli does everywhere else. So
each one is written after `unsafe`, which says "I know":

| call | does |
|---|---|
| `unsafe sys(n, a, b, c, d, e)` | Linux system call `n` with up to 5 values; gives back its result (on Windows: -38) |
| `unsafe win("user32.MessageBeep", 0)` | calls a Windows function with up to 12 values (on Linux: 0); `"Sleep"` alone means kernel32's |
| `unsafe win_function("user32.DefWindowProcW")` | a Windows function's address, to give to Windows |
| `unsafe memory(xs)` | where a list's items are in memory |

Every value is an `int.long`, addresses too. A list is the way to hand the
system a piece of memory: make it as long as needed, pass `memory(list)`,
and read what the system wrote back from the list's items. The address
stays good while the list doesn't grow.

```corfli
byte[] hello := [104, 105, 10]
if os == "linux" {
    // write(1, hello, 3): to standard output
    n := unsafe sys(1, 1, unsafe memory(hello), hello.len)
}
```

```output
hi
```

A Windows program that calls `win("user32.CreateWindowExW", ...)` is built
as a windowed program: started from Explorer it gets no console window, and
started from a terminal it prints there.
