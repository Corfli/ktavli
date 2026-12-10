# Obfuscation

`corfli build -b` leaves the built program encrypted on disk. The file carries
a small unpacking stub as its entry point; when the program runs, the stub
decrypts the code and data in memory and runs them. A disassembler pointed at
the file finds noise, and `strings` doesn't find the strings — the `Correct!`
and `Wrong!` of a crackme, a password, a message.

It works with `build` and `run`, for Linux and Windows:

```sh
$ corfli build -b game.cfl        # obfuscate, at the default strength (3)
$ corfli build -b6 game.cfl       # the strongest
$ corfli run -b4 game.cfl         # build obfuscated, then run it
$ corfli build -w -b6 game.cfl    # a Windows .exe, obfuscated
```

It's meant for crackmes and other programs you hand out for people to take
apart. The levels run from fast and light to slow and stubborn.

## The levels

| `-b` | What it does |
|---|---|
| 1 | The read-only data (every string) is encrypted; the code is left alone, so there's no real speed cost. |
| 2 | The code is encrypted too. |
| 3 | A stronger cipher, plus filler so there's no quiet padding to pick out. |
| 4 | Anti-debug. Run it under a debugger (or `strace`, or anything using `ptrace`) and it quits. |
| 5 | A second cipher layer, and the program checks itself: change one byte of it and it quits. |
| 6 | The key isn't in the file (below). |

Each level includes the ones below it. Higher ones make a bigger file and a
slightly slower start — level 6 does some busy-work while it rebuilds its key —
but the program's own speed, once it's up, is the same.

## Techniques, level by level

The exact techniques each level adds, cumulative — handy when a crackme site
asks you to label what it uses:

- **1** — strings and read-only data encrypted with XTEA (CTR mode); the
  entry-point stub decrypts them in memory at startup (runtime decrypt).
- **2** — the code is encrypted too, and decrypted in place before it runs
  (self-modifying code).
- **3** — full-strength cipher (full XTEA rounds); junk filler bytes, so
  there's no plain padding to carve out (anti-disassembly).
- **4** — anti-debug: on Linux the stub reads `TracerPid` from
  `/proc/self/status` (so a debugger, `strace`, or anything on `ptrace` is
  seen); on Windows it reads the PEB's `BeingDebugged`. Caught → it quits.
- **5** — a second, additive cipher layer; an FNV checksum the program runs
  over itself (anti-tamper / integrity) — one changed byte and it quits.
- **6** — the key isn't in the file: it's rebuilt at startup from that
  checksum, an anti-debug reading, and a slow key-stretch, guarded by an rdtsc
  single-step tripwire (timing anti-debug). Tamper or a debugger → wrong key →
  the code decrypts to garbage.

In the labels a crackme site tends to use, a `-b6` build is: **XTEA (TEA/XTEA)
encryption** of data and code, **self-modifying / runtime decrypt**,
**anti-debug** (ptrace / PEB-BeingDebugged / rdtsc timing), **anti-tamper /
integrity** (a self-checksum), a **custom hash** (FNV), and **junk / garbage
bytes**. It's a custom packer — not any named one (UPX, VMProtect, and the
like).

## Level 6

At level 6 the decryption key isn't stored anywhere. The stub rebuilds it at
startup from a checksum of the whole binary, a reading that comes out zero only
when no debugger is watching, and a slow key-stretch that mixes the two.

Change any byte of the program and the checksum is off. Attach a debugger and
the reading is off. Either way the rebuilt key is wrong, so the code decrypts to
garbage and the program crashes before it runs anything. There's no check sitting
in a branch to patch out and no key in the file to read; the only way through is
to work out the whole derivation and run it yourself.

## What it does and doesn't do

Obfuscation makes reverse-engineering expensive, not impossible — nothing makes
it impossible. Someone patient with a debugger can still crack a level-6 binary;
that's the point of a crackme. What the levels take away are the cheap wins:
reading the strings, grepping the file, breakpointing, flipping a byte.

A `-b` build is not a way past antivirus. It looks like what it is, a packed
executable, and writable self-decrypting code is exactly what a scanner flags.
For anything that should look ordinary, build without `-b`.
