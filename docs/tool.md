# The corfli tool

One program does everything: it checks your code, writes the machine code
and puts the executable together. There is no separate assembler or linker,
and nothing else to install.

```text
Usage: corfli <command> [options] [file]

Commands:
  new <name>    Create a new project
  build         Build the program
  run           Build and run the program
  check         Check for errors without building
  test          Build and run the programs in tests/
  fmt           Lay out the code the standard way
  fix           Repair corfli.toml, or make one
  clean         Remove the out folder

Options:
  -d, --debug       Debug build
  -w, --windows     Build a Windows .exe
  -l, --linux       Build a Linux executable
  -o, --out <path>  Output file
  -b[N], --obfuscate[=N]  Obfuscate the build (N = 1..6, default 3)
      --check       fmt, fix: say what would change, change nothing
  -h, --help        Print help
  -V, --version     Print version
```

That's what `corfli` on its own prints. `corfli --help` prints the long
version: every option, including `-t linux|windows`, `--no-opt` (a
release build without the optimizer) and `--` (for `corfli run -- a b`,
which hands `a b` to the program), plus `CORFLI_DUMP=1`, which prints the
optimized code of each function, and a few examples.

`-b` leaves the built program [encrypted on disk](obfuscate), for crackmes
and the like.

## Projects

A project is a folder with a `corfli.toml` and a `src/main.cfl`:

```text
[project]
name = "hello"
version = "0.1.0"
```

Run `corfli` anywhere inside the folder. It looks for `corfli.toml` in the
current folder and the folders above it. The program starts at
`src/main.cfl`; other files come in with [include](files).

| key | |
|---|---|
| `name` | the program's name: letters, digits, `-` and `_` |
| `version` | like `1.2.3` |
| `main` | the file the program starts in, if it isn't `src/main.cfl`: `main = "game.cfl"` |

Builds go to `out/`:

| command | output |
|---|---|
| `corfli build` | `out/hello` |
| `corfli build -d` | `out/debug/hello` |
| `corfli build -w` | `out/hello.exe` |

`corfli build file.cfl` builds a single file instead, into `out/` next to it.

## Release and debug

`corfli build` makes a release build. Add `-d` for a debug build.

| | release | debug (`-d`) |
|---|---|---|
| optimizer | on | off, so it builds faster |
| number overflow | wraps around | stops with file and line |
| dividing by zero | stops with file and line | stops with file and line |
| a conversion that doesn't fit | stops with file and line | stops with file and line |

See [Errors](errors) for what these messages look like.

## Big projects

A release build uses every core: files are read and parsed together, and
each function is lowered, optimized and given its registers on whichever
core is free (a function waits only for the ones it calls, since their
code may be copied into it). The program comes out the same, byte for
byte, whatever the number of threads. `-j 4` (or `CORFLI_JOBS=4`) sets
how many; `CORFLI_TIME=1` prints how long each stage took:

```sh
$ CORFLI_TIME=1 corfli build
  compiling big (release)
      92.8 ms  read and parse
     167.7 ms  check
      16.2 ms  flow
     133.6 ms  lower
     391.1 ms  optimize
     277.9 ms  narrow, registers
     227.7 ms  emit
   -> out/big  6946211 bytes  (1.33s)
```

That's a project of 100,000 lines in 201 files on an 8-core i7: 4.2
seconds on one thread, 1.3 on all 16. Checking and emitting still run on
one.

## Windows programs

`corfli` builds programs for the system it runs on: on Windows, `corfli
build` makes a `.exe`, and `-l` makes a Linux program instead. On Linux,
`-w` builds a Windows `.exe`. Nothing extra is needed either way: the
compiler writes both file formats itself. A Windows program named with
`-o` and no extension gets `.exe` added.

```sh
$ corfli build -w
  compiling hello (release, windows)
   -> out/hello.exe  1024 bytes  (0.00s)
```

Copy `out/hello.exe` to a 64-bit Windows PC and run it from a terminal. It
uses only `kernel32.dll`, which every Windows has.

`corfli run -w` doesn't work on Linux, since a Windows program can't run
there (nor `corfli run -l` on Windows).

## Tests

`corfli test` builds and runs every program in the project's `tests/`
folder. A test passes when it ends without an error; `assert` (see
[Errors](errors#checking-with-assert)) is how a test checks things. If a
file `NAME.out` sits next to `NAME.cfl`, the test also has to print
exactly that, and `NAME.in` is fed to it as input.

```text
$ corfli test
  testing 3 programs in tests
    ok      lists
    FAILED  math
            it ended with code 1
            error: assertion failed: total is 6
              --> math.cfl:4:1
    ok      strings
  failed 1 of 3 (0.04s)
```

`corfli test some/folder` tests the programs in another folder, and
`corfli test file.cfl` runs just one.

## Formatting

`corfli fmt` lays out every `.cfl` file in the project the same way:

- 4 spaces for each level inside `{ }`, `( )` and `[ ]`
- `case` and `default` one level inside a `switch`, their code one more
- one extra level for a line that goes on from the line above, like
  the `b` after `a +`
- no spaces at the ends of lines, never two blank lines in a row, and
  no blank line just inside a `{` or just before a `}`

```text
$ corfli fmt
  formatted src/main.cfl
  formatted 1 of 3 files
```

Before:

```text
fn total(int[] xs) -> int {
  sum := 0
	for x in xs {
sum += x
      }


  return sum
}
print(total([1, 2, 3]))
```

After:

```corfli
fn total(int[] xs) -> int {
    sum := 0
    for x in xs {
        sum += x
    }

    return sum
}
print(total([1, 2, 3]))
```

```output
6
```

It only changes the space at the start and end of lines and the blank
lines between them. Everything else stays as you wrote it, including the
inside of `/* */` comments. After formatting, `corfli fmt` reads the result
again and writes it only if the code is exactly the same as before. A file
with errors in it, like a string that's never closed, is skipped.

`corfli fmt file.cfl` formats one file, and `corfli fmt some/folder` the
`.cfl` files in a folder and the folders inside it. `out/` and folders
whose names start with `.` are left out.

`corfli fmt --check` changes nothing. It lists the files that would
change and exits with 1 if there are any, which is handy before a commit.

## Fixing corfli.toml

`corfli fix` repairs `corfli.toml`, or writes one if there isn't one yet.
It changes nothing else.

```text
$ corfli fix
  fixed corfli.toml
      wrote `name =` for `name:`
      put version's value in double quotes
      name = "my-game"  (a name has letters, digits, - and _; it was "my game")
      version = "1.2.0"  (it was "1.2")
```

It puts in a `[project]` table if there's none and moves the keys there.
It also does these:

- quotes values that should have them, and writes `name = ...` for
  `name: ...`
- keeps the first of two keys with the same name
- fills in a missing name (from the folder's name) and version
  (`0.1.0`)
- turns a line that isn't TOML into a comment

Comments, other tables and keys it doesn't know stay as they are.

It also reads the `include`s to find the file the program starts in, the
one no other file includes. If there's no `src/main.cfl`, that file
becomes `main`:

```text
$ ls
game.cfl  lib
$ corfli fix
  wrote corfli.toml
      name = "tool"  (the folder's name)
      version = "0.1.0"  (every project starts there)
      main = "game.cfl"  (there's no src/main.cfl; this is the file the program starts in: no other file includes it)
$ corfli run
```

If several files could be the start, it lists them and leaves the choice to
you. An `include` of a file that isn't there is reported too.

Without a `corfli.toml` in this folder or the ones above, `corfli fix`
makes one in the current folder, but only if there's Corfli code in it
or in its `src/`. `corfli fix --check` only says what it would change, and
exits with 1 if anything would.

## Neovim

`editors/nvim` in the source is a plugin for Neovim (0.11 or later). It
gives colors and indenting the way `corfli fmt` lays code out. Saving
formats the file and checks it, and errors show where they are. It also
adds `:CorfliRun`, `:CorfliTest`, `:CorfliBuild`, `:CorfliCheck`,
`:CorfliFmt` and `:CorfliFix`. To install it:

```sh
sh editors/nvim/install.sh
```

`:help corfli` in Neovim tells the rest.

## Exit codes

`corfli build` and `corfli check` exit with 1 when the code has errors,
`corfli test` when a test fails, `corfli fmt --check` when a file needs
formatting, and `corfli fix --check` when `corfli.toml` needs fixing.
`corfli run` exits with whatever code the program ends with.
