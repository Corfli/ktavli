# Running commands

`term` is the terminal the program runs in.

## term.run

`term.run(cmd)` runs a command, the way typing it in the terminal would,
and waits for it to finish. What it prints shows up where the program's own
printing goes. It gives back the command's exit code, which is 0 when the
command went well:

```corfli-part
code := term.run("git pull")
if code != 0 {
    print("git pull didn't work")
}
```

On Linux the command goes to `/bin/sh`, on Windows to `cmd`, so write it
the way that system's terminal takes it.

## A term of your own

`t := term` makes a terminal of its own. Commands run with `t.run(cmd)`
print nothing on the screen: what they print, errors too, goes into
`t.output`. Another term doesn't see it:

```corfli
t := term
t.run("echo hello")
other := term
other.run("echo bye")
print(t.output.trim())
print(other.output.trim())
print(t.run("exit 3"))
```

```output
hello
bye
3
```

Each `run` adds to `output`, the way a terminal keeps everything printed in
it. `t.clear()` empties it again. `t.output.lines()` splits it into lines.

## term.clear

`term.clear()` empties the screen, like [`clear()`](input#the-screen).

| | |
|---|---|
| `term.run(cmd)` | runs `cmd` in the terminal; gives back its exit code |
| `term.clear()` | empties the screen |
| `t := term` | a terminal of its own |
| `t.run(cmd)` | runs `cmd` and keeps what it prints in `t.output`; gives back its exit code |
| `t.output` | everything its commands printed, as a string |
| `t.clear()` | empties `t.output` |

## Good to know

- While a command runs, the program waits for it, and so do its other
  [tasks](tasks).
- After [`key()`](input#keys), a command gets the terminal as it normally
  is, with typing shown. The next `key()` turns key mode back on.
- Each `run` starts a new shell, so a `cd` in one doesn't carry over to the
  next. Put the commands in one: `t.run("cd src && ls")`.
- A command that can't start gives 127. On Linux, one stopped by a signal
  gives 128 plus the signal's number.
- On Windows, `cmd` programs print in the console's code page, so letters
  outside ASCII can come out wrong in `t.output`.
- If the program has something of its own called `term` (a variable, a
  parameter or a struct), that's what `term` means there.
