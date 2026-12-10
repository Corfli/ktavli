# Threads

A thread runs a function on another core of the computer, at the same time
as the rest of the program. Put `thread` before a call: the thread starts
at once, and you get back the thread. `await` waits for it to end and gives
what the function returned:

```corfli
fn digits(int.long lo, int.long hi) -> int.long {
    total := int.long(0)
    for n in lo..hi {
        total += n % 10
    }
    return total
}

low := thread digits(0, 50_000_000)
high := thread digits(50_000_000, 100_000_000)
print(await low + await high)
```

```output
450000000
```

Both halves run at once, so on two free cores this takes about half the
time of `digits(0, 100_000_000)`.

## One thread per core

`cores()` tells how many cores the program may run on. To start a thread
for each, keep them in a list of threads: `thread int.long[]` holds threads
that give back an `int.long`. `await` on the list waits for every thread and
gives what they gave back, as a list in the order they were added:

```corfli
fn digits(int.long lo, int.long hi) -> int.long {
    total := int.long(0)
    for n in lo..hi {
        total += n % 10
    }
    return total
}

size := int.long(100_000_000)
parts := cores()
thread int.long[] workers := []
for i in 0..parts {
    workers.add(thread digits(size * i / parts, size * (i + 1) / parts))
}
sum := int.long(0)
for part in await workers {
    sum += part
}
print(sum)
```

```output
450000000
```

A list of threads can `.add(thread ...)`, tell its `.len` and be awaited;
nothing else (no indexing, no copies). After `await` it's empty again, ready
for more. `[thread a(), thread b()]` makes one too, and `thread[]` holds
threads whose function gives back nothing (`await jobs` then just waits).
The threads in a list can give back anything a list can hold, structs too
(`thread Point[]`), but not lists, since there are no lists of lists.

## What a thread gets

A thread gets its own copies of the arguments, and gives back its result
with `return`. That's all it shares with the rest of the program, so threads
never step on each other: no locks, and no values that change halfway.

So the function a thread runs, and every function that one calls, can't
use variables of the whole program (the top-level ones). Pass the values in
instead:

```corfli-error
fn add_up(int n) -> int {
    return n * step
}
step := 3
t := thread add_up(10)
print(await t)
```

```text
error: `add_up` can't run on a thread: it uses `step`, a variable of the whole program
```

It also can't read input or keys, run commands, use `args`, or start
tasks; read or prepare those first and pass in what the thread needs. It
can do everything else: math, strings, lists and structs of its own,
files (`read_file`, `write_file` and the rest: threads can each work on
their own at once), `print`, `random`, `clock()`, `wait` (which pauses
just that thread, as precisely as on the program's own), and starting
threads of its own.

The function can take any values. Strings, lists and structs are copied
for the thread, so changing the original afterwards doesn't reach it; a
value made right in the call, like `xs.slice(0, half)`, is handed over
without a copy. That's the way to give each thread its part of a big list:

```corfli
fn total(int[] xs) -> int.long {
    sum := int.long(0)
    for x in xs {
        sum += x
    }
    return sum
}

int[] numbers := []
for i in 0..1_000_000 {
    numbers.add(i % 100)
}
half := numbers.len / 2
low := thread total(numbers.slice(0, half))
high := thread total(numbers.slice(half, numbers.len))
print(await low + await high)
```

```output
49500000
```

It can give back any value, lists and structs too; `await` hands it over
without copying it:

```corfli
fn primes_below(int n) -> int[] {
    int[] found := []
    for k in 2..n {
        prime := true
        for d in 2..k {
            if d * d > k {
                break
            }
            if k % d == 0 {
                prime = false
                break
            }
        }
        if prime {
            found.add(k)
        }
    }
    return found
}

small := thread primes_below(30)
print(await small)
```

```output
[2, 3, 5, 7, 11, 13, 17, 19, 23, 29]
```

`mut` parameters can't be used, since the thread can't change the
caller's variables.

## Waiting for threads

`await t` gives a thread's result once, like a task's. `t.done` tells
whether it has ended, without waiting:

```corfli
fn spin(int n) -> int {
    x := 0
    for k in 0..n {
        x = (x * 31 + k) % 1_000_003
    }
    return x
}
t := thread spin(1000)
while not t.done {
}
print(await t)
```

```output
729977
```

A thread whose variable goes away (at the end of its block, or when the
variable is set to another thread) is waited for right then, so no thread
outlives the code that started it. The same goes for a list of threads. A `thread` call that isn't kept at all
would be waited for immediately, so that's an error: keep the thread, do
other work, then `await` it.

`print` from several threads works: each `print` comes out whole, in the
order the threads get to it. An error in a thread (like an index outside a
list) stops the whole program, with the thread's line; so does `exit`.

## Random numbers

Each thread has its own random numbers. They follow from the numbers of the
thread that starts it, so after `seed(n)` a program that starts its threads
in the same order gets the same numbers every run.

## Threads and tasks

[Tasks](tasks) take turns on one core: they're for waiting (timers,
and later network and files) without stopping everything else. Threads run
at the same time on different cores: they're for work that keeps the
processor busy. A program can use both; an `async fn` can't be started as a
thread, and `await` on a thread pauses the tasks too until it ends.

## How it works

Each thread is a real system thread with its own stack (8 MB of address
space, used only as far as it's touched) and its own memory for strings and
lists, so threads never wait on each other to make a string. When a thread
ends, its memory and (on Linux) its stack go to the thread that awaited it,
for the next thread it starts or for its own use; and a thread starting
another hands over the free memory it isn't using itself, like the results
of earlier threads it threw away. So a loop that starts and awaits threads
runs in the same memory each time. Starting a thread and
awaiting it takes about 30 µs on Linux and 80 µs on Windows; worth it for
anything that takes a millisecond or more.

Limits for now: threads (or lists of them) can't be passed to functions or
kept in structs.
