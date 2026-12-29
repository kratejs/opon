<p align="center">
  <img src=".github/assets/banner.svg" width="960" alt="Opon. A JavaScript and TypeScript engine written in Rust.">
</p>

<p align="center">
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/Rust-1.90%2B-c2410c" alt="Rust 1.90 or later"></a>
  <a href="https://github.com/kratejs/opon/actions/workflows/ci.yml?query=branch%3Amain"><img src="https://github.com/kratejs/opon/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-57606a" alt="Apache-2.0 license"></a>
</p>

<p align="center">
  <a href="#start">Get started</a> ·
  <a href="#embed-in-rust">Embed in Rust</a> ·
  <a href="docs/architecture.md">Architecture</a> ·
  <a href="docs/jit.md">JIT</a> ·
  <a href="https://github.com/kratejs/krate">Krate</a>
</p>

Opon runs JavaScript and TypeScript from the command line or inside a Rust application.
[Krate](https://github.com/kratejs/krate) uses it to run JavaScript plugins. You can expose
Rust functions to a script and get typed values back in the same process.

## Start

Build the command on Linux or in Ubuntu on WSL with a recent stable Rust toolchain.

```sh
git clone https://github.com/kratejs/opon.git
cd opon
cargo build --release --locked -p opon-cli
./target/release/opon -p '6 * 7'
```

This prints `42`. Run `./target/release/opon` on its own for an interactive session.

## What it looks like

```ts
// sizes.ts
const sizes: number[] = [1240, 860, 972];
const total = sizes.reduce((sum, bytes) => sum + bytes, 0);
console.log(`${total / 1024} KiB`);
```

Run `./target/release/opon sizes.ts` to print `3 KiB`. Opon strips type annotations
as it loads the file. Run a separate type checker if you need diagnostics.

## Embed in Rust

Add Opon to your Rust project with `cargo add --git https://github.com/kratejs/opon.git opon`.
Here, JavaScript calls a Rust closure and Rust reads the result as an integer.

```rust
use opon::{Context, Function, Runtime};

fn main() -> opon::Result<()> {
    let runtime = Runtime::new()?;
    let context = Context::full(&runtime)?;
    context.with(|ctx| {
        let double = Function::new(ctx.clone(), |n: i32| n * 2)?;
        ctx.globals().set("double", double)?;
        let n: i32 = ctx.eval("double(20) + 2")?;
        assert_eq!(n, 42);
        Ok(())
    })
}
```

The [embedding guide](crates/opon/README.md) covers modules, async code and Rust classes.
If you use rquickjs, see the [API comparison](crates/opon/docs/rquickjs.md).

## What you get

| Area | How it works |
|---|---|
| **Execution** | The interpreter starts running bytecode immediately. A baseline JIT and an optimizing JIT compile hot code on [x86-64 and ARM64](docs/jit.md). Other targets use the interpreter. |
| **TypeScript** | Run files directly. Add `--transform-types` for enums and parameter properties. |
| **Embedding** | The Rust crate enables `jit` and `intl` by default. Turn off default features for an interpreter build without locale data. |
| **Standard library** | The [`std`, `os` and `bjson` modules](docs/std.md) provide file access, timers and binary serialization. |
| **Node.js compatibility** | `--node` opts into an experimental runtime. See [what works and what remains untested](docs/node.md). |

<details>
<summary><b>Commands</b></summary>

Run these from the repository root after building the CLI.

| Command | What it does |
|---|---|
| `./target/release/opon --no-jit sizes.ts` | Run with the interpreter alone |
| `./target/release/opon -d sizes.ts` | Show memory statistics on exit |
| `./target/release/opon -b -c sizes.ts -o sizes.bc` | Save compiled bytecode |
| `./target/release/opon sizes.bc` | Run the saved bytecode |
| `./target/release/opon -c sizes.ts -o sizes` | Build a standalone executable |
| `./target/release/opon --help` | List command-line options |

</details>

## Contributing

Start with the [engine architecture](docs/architecture.md). For changes to execution,
run the same programs through the interpreter and both JIT tiers with the development profile.

```sh
cargo fmt --all --check
cargo test --locked --profile dev-opt -p opon-jit --test tiers
```

The [CI workflow](.github/workflows/ci.yml) also covers cross-platform builds and scheduled
[Test262](https://github.com/tc39/test262) runs.

[Apache-2.0](LICENSE) · [Notices](NOTICE)
