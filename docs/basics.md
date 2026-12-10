# Basics

A Corfli program runs from the top of `main.cfl` to the bottom. There is no
`main` function to write.

```corfli
print("first")
print("second")
```

```output
first
second
```

## print

`print` shows its values separated by spaces, then a new line.

```corfli
age := 15
print("age:", age, true)
```

```output
age: 15 true
```

To put values inside text, use `{ }` in a string. See [Strings](strings).

## Comments

```corfli
// to the end of the line
/* across
   lines /* and nested */ */
print("ok")
```

```output
ok
```

## Lines and blocks

A statement ends at the end of the line. To put more than one on a line,
separate them with `;`:

```corfli
a := 1; b := 2; print(a + b)
```

```output
3
```

A line keeps going when it ends with an operator or inside `( )`:

```corfli
total := 1 +
    2 +
    3
print(total)
```

```output
6
```

Blocks use `{ }`. They're required after `if`, `while`, `for` and `fn`,
even for one statement.

## Names

Names use letters, digits and `_`, and can't start with a digit. Letters can
be from any alphabet:

```corfli
שם := "נועה"
print(שם)
```

```output
נועה
```

Words that mean something in Corfli (`fn`, `if`, `int`, `print`, ...) can't
be used as names.

## Ending the program

The program ends after its last line, with exit code 0. `exit` ends it
early with the code you give:

```corfli
print("bye")
exit(0)
print("never shown")
```

```output
bye
```
