---
title: os
description: Directories, processes, signals, timers and file descriptors.
---

# os

```js
import * as os from "os";

console.log(os.platform); // linux
```

Most functions return an error number instead of throwing. Those with a result return a pair,
`[result, error]`, where an error of 0 means success. Others return 0 or more for success, and
minus the error number for a failure.

```js
import * as os from "os";

const [info, error] = os.stat("/nope");
console.log(info, error); // null 2
```

`std.strerror(error)` gives the text.

## Files and directories

| | |
|---|---|
| `readdir(path)` | `[names, error]`, with `.` and `..` |
| `stat(path)`, `lstat(path)` | `[info, error]`; `lstat` doesn't follow links |
| `mkdir(path, mode?)`, `remove(path)`, `rename(from, to)` | |
| `realpath(path)`, `readlink(path)` | `[path, error]` |
| `symlink(target, path)` | |
| `utimes(path, atime, mtime)` | times in milliseconds |
| `getcwd()`, `chdir(path)` | `getcwd` gives `[path, error]` |
| `mkdtemp(pattern?)`, `mkstemp(pattern?)` | a new temporary directory, as `[path, error]`, or file, as `[path, fd]` |

```js
import * as os from "os";

os.mkdir("shelf");
const [info] = os.stat("shelf");
console.log((info.mode & os.S_IFMT) === os.S_IFDIR); // true
os.remove("shelf");
```

`info` has `dev`, `ino`, `mode`, `nlink`, `uid`, `gid`, `rdev`, `size`, `blocks`, `atime`, `mtime`
and `ctime`.

## Processes

`exec` starts a program without a shell. It waits for the end and returns the exit code:

```js
import * as os from "os";

console.log(os.exec(["sh", "-c", "exit 7"])); // 7
```

| Option | |
|---|---|
| `block` | `false`: don't wait, and return the process number |
| `cwd`, `env` | the directory and the environment |
| `stdin`, `stdout`, `stderr` | file descriptors to use |
| `usePath` | `false`: don't look in `PATH` |
| `file` | the file to run, if it isn't the first argument |
| `uid`, `gid`, `groups` | who runs it |

To read what a program prints, give it one end of a pipe:

```js
import * as os from "os";
import * as std from "std";

const [read, write] = os.pipe();
const pid = os.exec(["echo", "from a child"], { block: false, stdout: write });
os.close(write);
const output = std.fdopen(read, "r");
console.log(output.readAsString().trim()); // from a child
output.close();
os.waitpid(pid, 0);
```

| | |
|---|---|
| `waitpid(pid, options)` | `[pid, status]`; `os.WNOHANG` doesn't wait |
| `kill(pid, signal)`, `getpid()` | |
| `pipe()` | `[read, write]` |
| `exePath()` | the file of the running program |

## Signals

```js no-check
import * as os from "os";

os.signal(os.SIGINT, () => console.log("Ctrl+C"));
```

`null` restores what the system does, `undefined` ignores the signal. Only the main program can set
handlers, not [workers](/docs/std/workers/).

## Time

| | |
|---|---|
| `setTimeout`, `setInterval`, `clearTimeout`, `clearInterval` | timers |
| `sleep(ms)` | stops everything for so long |
| `sleepAsync(ms)` | a promise |
| `now()`, `cputime()` | milliseconds of a clock, and of processor time |

## File descriptors

| | |
|---|---|
| `open(path, flags, mode?)`, `close(fd)` | flags such as `os.O_RDONLY`, `O_WRONLY`, `O_CREAT` |
| `read(fd, buffer, offset, length)`, `write(…)` | bytes in an `ArrayBuffer` |
| `seek(fd, offset, whence)`, `dup(fd)`, `dup2(from, to)` | |
| `setReadHandler(fd, f)`, `setWriteHandler(fd, f)` | call `f` whenever `fd` is ready; `null` ends that |
| `isatty(fd)`, `ttyGetWinSize(fd)`, `ttySetRaw(fd)` | terminals |

## Workers

`os.Worker` runs a file on another thread. See [Workers](/docs/std/workers/).
