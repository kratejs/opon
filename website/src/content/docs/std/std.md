---
title: std
description: Files, standard input and output, the environment and scripts.
---

# std

```js
import * as std from "std";

std.printf("%05.1f\n", 3.14159); // 003.1
```

## Read and write whole files

```js
import * as std from "std";

std.writeFile("notes.txt", "first\nsecond\n");
console.log(std.loadFile("notes.txt").split("\n").length); // 3
console.log(std.loadFile("missing.txt")); // null
```

| | |
|---|---|
| `loadFile(path, options?)` | the text, or `null` if the file can't be read. `{ binary: true }` gives a `Uint8Array` |
| `writeFile(path, data)` | writes a string or bytes |
| `loadScript(path)` | runs a file as a script |
| `evalScript(code, options?)` | runs a string as a script |

## Files

`open` gives a `FILE` for reading or writing in parts. The second argument is a mode as in C:
`r`, `w`, `a`, with `+` for both directions. It returns `null` when it fails; an object in the
third argument gets the error number.

```js
import * as std from "std";

std.writeFile("log.txt", "one\ntwo\n");
const file = std.open("log.txt", "r");
let line;
while ((line = file.getline()) !== null) console.log(line);
file.close();
// one
// two

const problem = {};
std.open("/nope", "r", problem);
console.log(std.strerror(problem.errno)); // No such file or directory
```

| Method | |
|---|---|
| `getline()` | the next line without its end, or `null` |
| `readAsString(max?)`, `readAsArrayBuffer(max?)` | the rest, or so many bytes |
| `read(buffer, position, length)`, `write(buffer, position, length)` | bytes in an `ArrayBuffer`; return how many |
| `getByte()`, `putByte(byte)` | one byte; −1 at the end |
| `puts(text)`, `printf(format, ...args)` | write text |
| `seek(offset, whence)`, `tell()`, `tello()` | the position; `whence` is `std.SEEK_SET`, `SEEK_CUR` or `SEEK_END` |
| `eof()`, `error()`, `clearerr()` | the state |
| `flush()`, `fileno()`, `close()` | |

`std.in`, `std.out` and `std.err` are such files, too. `tmpfile()` makes one that disappears, and
`fdopen(fd, mode)` uses a file descriptor that is already open.

## Output

| | |
|---|---|
| `puts(text)` | writes text to standard output, without a line end |
| `printf(format, ...args)` | writes formatted text, as in C |
| `sprintf(format, ...args)` | returns it |

## Run a command and read its output

```js
import * as std from "std";

const pipe = std.popen("echo hello", "r");
console.log(pipe.readAsString().trim()); // hello
pipe.close();
```

`popen` runs a shell. For arguments that come from somebody else, use
[`os.exec`](/docs/std/os/#processes).

## Environment

| | |
|---|---|
| `getenv(name)` | the value, or `undefined` |
| `setenv(name, value)`, `unsetenv(name)` | change it |
| `getenviron()` | all of it as an object |

## The rest

| | |
|---|---|
| `exit(code)` | ends the program |
| `gc()` | collects garbage |
| `urlGet(url, options?)` | gets a page over HTTP. No HTTPS. `{ full: true }` gives `status`, `response` and `responseHeaders` |
| `strerror(number)`, `Error` | the text of an error number, and their names, such as `std.Error.ENOENT` |
