# Structs

A struct puts several values together under one name:

```corfli
struct Point {
    int x
    int y
}

a := Point(3, 4)
b := Point(y = 1, x = 2)
print(a, b.x + b.y)
```

```output
Point(x = 3, y = 4) 3
```

Values are given in the order of the fields, or by name like the values of
a function. `print` shows a struct the way you would write it.

## Fields

Each field is a type and a name, one per line (or separated with `;`). A
field can have a default value; the others start at zero: `0`, `""`,
`false`, an empty list, or a struct with its own defaults.

```corfli
struct Point { int x; int y }

struct Player {
    string name
    int hp := 100
    bool alive := true
    Point pos
    string[] items
}

p := Player(name = "noa")
p.hp -= 30
p.pos.x = 5
p.items = ["map", "rope"]
p.name += "!"
print(p)
print(p.pos.x, p.items.len)
```

```output
Player(name = "noa!", hp = 70, alive = true, pos = Point(x = 5, y = 0), items = ["map", "rope"])
5 2
```

A field can be any type except a task. A default is made of constants:
`100`, `"hi"`, and for struct and list fields things like `Point(1, 0)` or
`[1, 2]`; each struct gets its own fresh copy. A struct can be used in every file of the
program, without `include`.

## Copies

Like strings and lists, each struct variable has its own copy:

```corfli
struct Point { int x; int y }

a := Point(1, 2)
b := a
b.x = 10
print(a.x, b.x)
```

```output
1 10
```

## Structs and functions

A struct parameter is read-only and isn't copied; mark it `mut` to change
the caller's struct. A function can give back a struct:

```corfli
struct Point { int x; int y }

fn moved(Point p, int dx) -> Point {
    return Point(p.x + dx, p.y)
}

fn reset(mut Point p) {
    p.x = 0
    p.y = 0
}

a := moved(Point(1, 2), 5)
print(a)
reset(a)
print(a)
```

```output
Point(x = 6, y = 2)
Point(x = 0, y = 0)
```

## Lists of structs

A list can hold structs, and a struct can hold a list of structs, even of
its own kind:

```corfli
struct Point { int x; int y }
struct Node {
    int value
    Node[] kids
}

pts := [Point(1, 2), Point(3, 4)]
pts.add(Point(5, 6))
pts[0].x = 10
pts[1].y += 1
for p in pts {
    print(p.x + p.y)
}

tree := Node(1, [Node(2, []), Node(3, [Node(4, [])])])
print(tree.kids[1].kids[0].value, tree.kids.len)
```

```output
12
8
11
4 2
```

`for p in pts` gives a copy of each item; to change the items, use the
index: `for i, p in pts { pts[i].x = 0 }`.

## Changing what's inside

A list in a struct changes where it is, however deep it sits:

```corfli
struct Team {
    string name
    string[] players
}
struct League { Team[] teams }

lg := League([Team(name = "red"), Team(name = "blue")])
lg.teams[0].players.add("noa")
lg.teams[0].players.add("dan")
lg.teams[1].players.add("tal")
lg.teams[0].players[1] += "!"
lg.teams[1].name = "navy"
print(lg.teams[0].players, lg.teams[1])
```

```output
["noa", "dan!"] Team(name = "navy", players = ["tal"])
```

## Comparing

`==` and `!=` compare structs field by field, and lists item by item
(also lists of structs):

```corfli
struct Point { int x; int y }

a := Point(1, 2)
print(a == Point(1, 2), a != Point(2, 1))
pts := [a, Point(3, 4)]
print(pts == [Point(1, 2), Point(3, 4)], pts.contains(Point(3, 4)))
```

```output
true true
true true
```

## Methods

A function written `fn Name.method(self, ...)` belongs to the struct and is
called on one: `p.method(...)`. `self` is the struct it's called on. With
`mut self` the method can change self's fields, also in a list or another
struct:

```corfli
struct Point { int x; int y }

fn Point.len2(self) -> int {
    return self.x * self.x + self.y * self.y
}

fn Point.move(mut self, int dx, int dy) {
    self.x += dx
    self.y += dy
}

p := Point(3, 4)
print(p.len2())
p.move(1, 1)
pts := [Point(0, 0), p]
pts[0].move(5, 0)
print(p, pts[0])
```

```output
25
Point(x = 4, y = 5) Point(x = 5, y = 0)
```

A method can't replace `self` as a whole, only change its fields. A
method's name can't be the same as one of the struct's fields.

## Sorting

`.sort_by(field)` puts a list of structs in order by one field (a number,
`char`, `bool`, `double` or string), smallest first. Ones that are equal
there keep the order they had, so sorting by one field and then by
another sorts by both:

```corfli
struct Player { string name; int score }

ps := [Player("noa", 30), Player("dan", 10), Player("avi", 30)]
ps.sort_by(name)
ps.sort_by(score)
ps.reverse()
for p in ps {
    print(p.score, p.name)
}
```

```output
30 noa
30 avi
10 dan
```

## Not yet

- Structs in `async fn`s, and `destroy` on a struct.
