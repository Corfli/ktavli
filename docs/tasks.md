# Tasks and wait

## wait

`wait` pauses the program for a number of milliseconds. Fractions work too:

```corfli-part
wait(1)      // 1 millisecond
wait(1000)   // 1 second
wait(0.1)    // 0.1 milliseconds (100 microseconds)
```

The time can be any number: a whole number, a `double` like `frame / 2.0`,
or a fixed one like `1000 / 60.0`.

A wait never ends early, and it usually ends within a few microseconds of
the time you asked for: the program sleeps until just before it and waits
out the last moment itself. How long that last moment is depends on how
late the computer has been waking up, so a fast desktop barely spends any
of it.

`wait(0)` doesn't pause, but lets other tasks run first (see below). A time
below 0 counts as 0.

## clock

`clock()` gives the time since the program started, in nanoseconds, as an
`int.long`. Use it to measure:

```corfli-part
start := clock()
wait(20)
ms := (clock() - start) / 1_000_000
print("took {ms} ms")
```

## Tasks

Put `async` before `fn` and calling the function starts a **task**: it runs
alongside the rest of the program, and the call gives back the task right
away. `await` waits for the task to finish and gives what it returned:

```corfli
async fn brew(string what, int ms) -> string {
    wait(ms)
    return "{what} is ready"
}

tea := brew("tea", 300)
toast := brew("toast", 200)
print(await toast)
print(await tea)
```

```output
toast is ready
tea is ready
```

Both tasks wait at the same time, so this takes 300 ms, not 500.

A task starts running the moment it's made. When it gets to a `wait` or an
`await`, the code that made it goes on:

```corfli
async fn job(string name) {
    print("{name} starts")
    wait(10)
    print("{name} ends")
}

a := job("a")
b := job("b")
print("both started")
await a
await b
```

```output
a starts
b starts
both started
a ends
b ends
```

Only one task runs at a time, and a task only pauses at `wait` and
`await`. Tasks can share top-level variables without any locks: nothing
else runs in the middle of a line. To use more than one core, see
[Threads](threads).

## await

`await t` gives a task's result once; after that `t` is used up, and using
it again is an error:

```corfli-error
async fn roll() -> int {
    return 4
}
t := roll()
a := await t
b := await t
```

```text
error: `t` was already awaited on line 5
```

To start a task and wait for it straight away, write `await` before the
call. That's just a plain call, with no task made:

```corfli
async fn twice(int n) -> int {
    wait(1)
    return n * 2
}
print(await twice(21))
```

```output
42
```

`await` works anywhere: in top-level code, in a plain `fn` or in an
`async fn`. Only the function that should run as a task needs `async`.

`t.done` tells whether a task has finished, without waiting for it:

```corfli
async fn slow() {
    wait(100)
}
t := slow()
while not t.done {
    print("still working")
    wait(40)
}
print("done")
```

```output
still working
still working
still working
done
```

## Tasks you don't await

A task you don't keep, or whose variable goes away, keeps running on its
own; its result is thrown away when it ends:

```corfli
async fn beep(int n) {
    wait(n * 10)
    print("beep {n}")
}
for i in 1 to 3 {
    beep(i)
}
print("started three")
```

```output
started three
beep 1
beep 2
beep 3
```

The program ends when its last line has run **and** every task has
finished. `exit(code)` ends it at once, tasks and all.

## Rules

- A task can't be copied, printed, passed to a function or returned from
  one; get its result with `await` first.
- An `async fn` can't have `mut` parameters (nor an async method `mut
  self`): the task can still be running after the caller's variable is
  gone. Strings, lists and structs it's given are copied for the task, so
  changing the originals afterwards doesn't affect it; it can give any of
  them back too.
- A method can be async: `p.later()` starts a task with a copy of `p`.
- `wait(0)` is the polite way for a long loop inside a task to let the
  others run.

## How it works

Each task gets its own stack. On Linux it's 1 MB of address space, but
memory is only used as the stack grows, so a waiting task costs about
4 KB. On Windows it's a fiber. When a task ends, its stack is kept and
reused by the next task, so starting a task and awaiting it takes well
under a microsecond. Waiting tasks sit in a queue sorted by time, and when
nothing can run, the program sleeps until the first one is due.

Limits for now: about 60,000 tasks can wait at once on Linux (each task's
stack is one of the 65,530 memory mappings Linux allows a program), and
`input` pauses every task while it waits for the keyboard.
