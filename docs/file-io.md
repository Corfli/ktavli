# Reading and writing files

```corfli
write_file("notes.txt", "milk\neggs\n")
append_file("notes.txt", "bread\n")

for line in read_file("notes.txt").lines() {
    print("- {line}")
}
print(file_exists("notes.txt"))
delete_file("notes.txt")
print(file_exists("notes.txt"))
```

```output
- milk
- eggs
- bread
true
false
```

| | |
|---|---|
| `read_file(path)` | everything in the file, as a string |
| `write_file(path, text)` | makes the file (or empties it) and writes `text` |
| `append_file(path, text)` | adds `text` at the end, making the file if needed |
| `file_exists(path)` | `true` if there's a file or folder at `path` |
| `delete_file(path)` | deletes the file |

A path is relative to the folder the program runs in, and `/` works on
Windows too. Files are read and written as they are: what you write is
exactly what ends up in the file, so add `"\n"` for new lines.

## When it doesn't work

If a file can't be read, written or deleted, the program stops with an
error that says why and points at the line:

```text
error: can't read the file: there's no such file
  --> main.cfl:3:9
```

The reasons are "there's no such file", "the folder it goes in doesn't
exist", "no permission" and "it's a folder". To check first, use
`file_exists`:

```corfli
if file_exists("settings.txt") {
    print(read_file("settings.txt"))
} else {
    print("no settings yet")
}
```

```output
no settings yet
```
