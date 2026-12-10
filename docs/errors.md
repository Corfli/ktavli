# Errors

## While compiling

The compiler shows where each mistake is and what it expected:

```text
error: expected int, got string
 --> main.cfl:2:6
  |
2 | hp = "full"
  |      ^^^^^^ this is string

error: couldn't compile main (1 error)
```

When a name is almost right, it says so:

```text
error: `scroe` doesn't exist
 --> main.cfl:2:7
  |
2 | print(scroe)
  |       ^^^^^
   = did you mean `score`?
```

It keeps going after a mistake and reports as many as it can find at once.
`corfli check` shows them without building.

## While running

A few things stop a program with a message on stderr and exit code 1:

| message | when |
|---|---|
| `dividing by zero` | `/` or `%` by 0, in every build |
| `this value doesn't fit in byte (0 to 255)` | a conversion like `byte(x)` gets a value that's too big or too small |
| `this isn't a valid char` | char arithmetic goes past the last Unicode letter |
| `the result doesn't fit in int (...)` | a number overflows, in a debug build only |
| `out of memory` | the system has no memory left |
| `stack overflow: the program went too deep` | functions called inside each other too deep, most often one that calls itself and never stops |

Each message ends with the file, line and column:

```text
error: dividing by zero
  --> main.cfl:3:7
```

In a release build an overflowing number wraps around instead; see
[Operators](operators#when-a-number-doesnt-fit).

A stack overflow has no line to point at; it names the functions that
call themselves, since that's where to look:

```text
error: stack overflow: the program went too deep (`down` calls itself; does it stop?)
```

## Checking with assert

`assert(condition)` stops the program when the condition is false, and
says where. A message after it, with `{ }` values in it, says more:

```corfli-part
scores := [70, 90]
total := 0
for s in scores {
    total += s
}
assert(total == 170, "total is {total}")
assert(scores.len > 5, "only {scores.len} scores")
```

```text
error: assertion failed: only 2 scores
  --> main.cfl:7:1
```

`corfli test` runs programs full of these; see
[the corfli tool](tool#tests).
