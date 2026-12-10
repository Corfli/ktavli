# Lists

A list holds any number of values of one type, in order:

```corfli
scores := [90, 75, 100]
print(scores, scores.len)
print(scores[0], scores[2])
```

```output
[90, 75, 100] 3
90 100
```

Items are counted from 0, and any list can be indexed, also one that was
just made: `["a", "b"][1]`, `line.split(",")[0]`. An index outside the list
stops the program with an error that says which index, how long the list
was, and where:

```text
error: index 3 is outside the list (length 3: indexes go 0 to 2)
  --> main.cfl:4:7
```

## Types

A list's type is its items' type with `[]` after it: `int[]`, `string[]`,
`char[]`, `int.long[]`, a list of [structs](structs) like `Point[]` or of
[enums](types#enums), and so on. A list declared without a value starts
empty:

```corfli
int[] empty
string[] names := []
print(empty, names.len)
```

```output
[] 0
```

## Lists of lists

A list can hold lists: `int[][]` is a list of `int[]` (a grid, rows of a
table), `string[][]` a list of `string[]`, and `int[][][]` goes one deeper.
Each list in it is its own: `grid[0].add(9)` grows just that one, and
taking one out (`row := grid[1]`) gives a copy.

```corfli
int[][] grid := [[1, 2], [3, 4, 5]]
grid[0].add(9)
grid[1][0] = 30
row := grid[1]
row.add(99)
print(grid, row, grid[1][2])
print(grid.contains([1, 2, 9]), grid == [[1, 2, 9], [30, 4, 5]])
```

```output
[[1, 2, 9], [30, 4, 5]] [30, 4, 5, 99] 5
true true
```

`==`, `.find()`, `.contains()`, `.slice()`, `.repeat()` and the rest work
on them as on any list, and copies (into a struct, a task or a thread)
copy the lists inside too. Sorting one isn't there: which list comes first
isn't clear, so sort the lists in it, or keep structs and `sort_by` a
field.

## Changing a list

```corfli
names := ["noa", "dan"]
names.add("tal")
names[0] = "Noa"
last := names.pop()
print(names, last)

counts := [1, 2, 3]
counts[1] += 10
counts[2]++
print(counts)
names.clear()
print(names.len)
```

```output
["Noa", "dan"] tal
[1, 12, 4]
0
```

| | |
|---|---|
| `xs.add(v)` | puts `v` at the end |
| `xs.insert(i, v)` | puts `v` at index `i`; the items from there on move up one |
| `xs.pop()` | takes the last item out and gives it back |
| `xs.remove(i)` | takes item `i` out and gives it back; later items move down |
| `xs.clear()` | takes every item out |
| `xs.sort()` | puts the items in order, smallest first (strings by letter, `nan` last) |
| `xs.sort_by(field)` | for a list of structs: in order by that field, equal ones keeping their order ([more](structs#sorting)) |
| `xs.reverse()` | turns the order of the items around |
| `xs.shuffle()` | puts the items in a random order (see [random numbers](types#random-numbers)) |
| `xs.slice(from, to)` | a new list of the items from `from` up to (not with) `to` |
| `xs.repeat(n)` | a new list of the items `n` times over: `[0].repeat(100)` is a hundred zeros |
| `xs.len` | how many items there are (an `int`) |
| `xs.contains(v)` | `true` if an item equals `v` |
| `xs.find(v)` | where the first item equal to `v` is, or `-1` |
| `xs == ys` | `true` if both have the same items in the same order |
| `xs.join(sep)` | for a `string[]`: one string with `sep` between the items |

`pop()` on an empty list, or an index outside the list, stops the program
with an error.

`repeat` is the quick way to make a list of a given size:

```corfli
grid := [0].repeat(3 * 4)
grid[5] = 9
print(grid, grid.len)
print(["ab", "c"].repeat(2))
```

```output
[0, 0, 0, 0, 0, 9, 0, 0, 0, 0, 0, 0] 12
["ab", "c", "ab", "c"]
```

```corfli
todo := ["shop", "cook"]
todo.insert(0, "wake up")
done := todo.remove(1)
print(todo.join(" -> "), done, todo.contains("cook"))
```

```output
wake up -> cook shop true
```

## Going through a list

```corfli
words := ["red", "green", "blue"]
for w in words {
    print("{w} has {w.len} letters")
}
```

```output
red has 3 letters
green has 5 letters
blue has 4 letters
```

To have the index too, name it first:

```corfli
podium := ["noa", "dan", "tal"]
for i, name in podium {
    print("{i + 1}. {name}")
}
```

```output
1. noa
2. dan
3. tal
```

A list can't grow or shrink while a `for` loop goes through it; Corfli
reports that when compiling. Changing items with `words[i] = ...` or
sorting it is fine.

## Copies and functions

Like strings, each list variable has its own copy:

```corfli
a := [1, 2]
b := a
b.add(3)
print(a, b)
```

```output
[1, 2] [1, 2, 3]
```

Passing a list to a function doesn't copy it; the function can only read
it, unless the parameter is `mut`:

```corfli
fn total(int[] xs) -> int {
    int t := 0
    for x in xs {
        t += x
    }
    return t
}
fn fill(mut int[] xs, int n) {
    for i in 1 to n {
        xs.add(i)
    }
}
int[] nums
fill(nums, 4)
print(nums, total(nums))
```

```output
[1, 2, 3, 4] 10
```

## Memory

Items are packed by their type: a `byte[]` or `bool[]` takes one byte per
item, an `int.short[]` two, an `int[]` or `char[]` four, an `int.long[]`
eight and a `string[]` sixteen (plus the text itself). A list grows by
doubling its room, so adding items one at a time stays fast.

Lists of lists come later. An `async fn` can't take or give back a list
yet.
