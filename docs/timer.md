# Timing code

`timer` measures how long code takes, down to the nanosecond:

```corfli-part
timer.start()
sum := 0
for i in 1 to 300000000 {
    sum += i % 7
}
timer.stop()
print(sum)
print("took {timer.output}")
```

```text
900000003
took 215.405 ms
```

`timer` on its own is the program's timer, the same one in every file.
`t := timer` makes a timer of its own, so several things can be timed at
once:

```corfli-part
total := timer
total.start()
step := timer
step.start()
load()
step.stop()
print("loading: {step.output}")
work()
total.stop()
print("all of it: {total.output}")
```

| | |
|---|---|
| `t.start()` | starts timing (again from 0) |
| `t.stop()` | stops, and fills in what's below |
| `t.output` | the time as text, like `523.140 ms`, `84.211 µs` or `950 ns` |
| `t.ns` | the time in nanoseconds, as an `int.long` |
| `t.us`, `t.ms`, `t.s` | the time in microseconds, milliseconds or seconds, as `double`s |

Until the first `stop()`, `output` is `""` and the numbers are 0.

## Comparing with C

Time the same loop in C with `clock_gettime(CLOCK_MONOTONIC, ...)` around
it, build it with `gcc -O2`, and run both on one core (`taskset -c 0` on
Linux):

```c
struct timespec a, b;
clock_gettime(CLOCK_MONOTONIC, &a);
long sum = 0;
for (long i = 1; i <= 300000000; i++) sum += i % 7;
clock_gettime(CLOCK_MONOTONIC, &b);
printf("%ld\n", sum);
```

Print what the loop works out, in both. A loop whose result is never used
can be left out by the optimizer, in Corfli as in C, and then there's
nothing to time.

The timer reads the same clock as [`clock()`](tasks#clock) at `start()` and
at `stop()`, and nothing in between. No thread runs alongside it, so it
doesn't slow down what it measures. Reading the clock takes well under a
microsecond.
