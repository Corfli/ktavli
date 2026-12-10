# Getting started

## Install

On Arch Linux:

```sh
$ curl -LO {{base}}/download/corfli-{{version}}-1-x86_64.pkg.tar.zst
$ sudo pacman -U corfli-{{version}}-1-x86_64.pkg.tar.zst
```

On any other x86-64 Linux:

```sh
$ curl -LO {{base}}/download/corfli
$ chmod +x corfli
$ sudo mv corfli /usr/local/bin/
```

On Windows 10 or 11, download
[corfli-{{version}}-setup.exe]({{base}}/download/corfli-{{version}}-setup.exe)
and run it. It installs Corfli for your account and puts it on your PATH;
then open a new terminal.

Check that it works:

```sh
$ corfli --version
corfli {{version}}
```

`corfli` runs on Linux and Windows. It builds programs for the system it
runs on, and for the other one with `-w` or `-l`.

## Your first program

```sh
$ corfli new hello
  created hello/  (corfli.toml, src/main.cfl)
$ cd hello
$ corfli run
  compiling hello (release)
   -> out/hello  299 bytes  (0.00s)
hello, world
```

`corfli new` makes a folder with two files:

```text
hello/
  corfli.toml
  src/main.cfl
```

`src/main.cfl` is the whole program:

```corfli
print("hello, world")
```

```output
hello, world
```

Change it and run it again:

```corfli
name := "noa"
for i in 1 to 3 {
    print("{i}: hi {name}")
}
```

```output
1: hi noa
2: hi noa
3: hi noa
```

## One file, no project

To try something quickly, give `corfli` a file:

```sh
$ corfli run test.cfl
```

The program is written to `out/` next to the file.

## Where to go next

- [The corfli tool](tool): every command and option.
- [Basics](basics): how a Corfli file is put together.
