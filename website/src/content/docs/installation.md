---
title: Installation
description: Build the opon command from source and check that it runs.
---

# Installation

There are no prebuilt downloads yet. Building Opon takes Rust and a few minutes.

To use Opon as a library, you don't need the command. Go to
[Embed in Rust](/docs/embedding/getting-started/).

## Requirements

- Linux on x86-64 or ARM64. The command does not build on macOS or Windows yet,
  but [the library does](/docs/reference/platforms/).
- [Rust](https://rustup.rs) 1.90 or later.
- Git, and a few GB of free disk space for the build.

## Build the command

```sh
git clone https://github.com/kratejs/opon
cd opon
cargo build --release -p opon-cli
```

The result is one file, `target/release/opon`. Copy it to a directory on your
`PATH`:

```sh
install -m 755 target/release/opon ~/.local/bin/opon
```

Release builds keep line numbers for debugging Opon itself. Without them the file is
about a third of the size:

```sh
strip ~/.local/bin/opon
```

## Check that it works

```sh
opon --version
opon -p "[1, 2, 3].map(n => n * 2)"
```

The second command prints `[ 2, 4, 6 ]`. Next, [run a file](/docs/first-program/).

## Remove it

Delete the file. Opon writes nothing else but `~/.opon_repl_history`, the history of
the [interactive session](/docs/cli/repl/).
