// Runs the examples in the docs. See "Examples are run" on the page about writing docs.
//
//   OPON=path/to/opon node scripts/check-examples.mjs [part of a file name]
//
// Rust examples are built in EXAMPLES_DIR (default: ../target/docs-examples).
import { execFile } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const website = fileURLToPath(new URL("../", import.meta.url));
const docs = join(website, "src/content/docs");
const opon = resolve(process.env.OPON || join(website, "../target/release/opon"));
const only = process.argv[2] || "";

const run = (command, args, options) =>
  new Promise((done) =>
    execFile(command, args, { timeout: 600_000, maxBuffer: 1 << 26, ...options }, (error, out, err) =>
      done({ code: error ? (error.code ?? 1) : 0, out, err }),
    ),
  );

const examples = [];
for (const file of readdirSync(docs, { recursive: true }).filter((f) => f.endsWith(".md") && f.includes(only)).sort()) {
  const text = readFileSync(join(docs, file), "utf8");
  for (const m of text.matchAll(/^```(js|ts|rust)((?: [^\n]*)?)\n([\s\S]*?)^```$/gm)) {
    if (m[2].includes("no-check")) continue;
    const line = text.slice(0, m.index).split("\n").length;
    examples.push({ file, where: `${file}:${line}`, lang: m[1], options: m[2], code: m[3] });
  }
}

let failed = 0;
const fail = (example, message) => {
  failed++;
  console.error(`\n${example.where}: ${message}`);
};

/** What the comments after `console.log(…)`, and those that stand alone below, say is printed. */
function expected(code) {
  const lines = code.split("\n");
  const out = [];
  let printed = false;
  for (const line of lines) {
    const beside = /console\.log\(.*\);? \/\/ (.*)$/.exec(line) || /printf\(.*\); \/\/ (.*)$/.exec(line);
    const alone = /^\/\/ (.*)$/.exec(line);
    if (beside) out.push(beside[1]);
    else if (alone && printed && !/^[\w./-]+\.[jt]s$/.test(alone[1])) out.push(alone[1]);
    printed ||= /console\.log\(/.test(line);
  }
  return out.join("\n");
}

async function script(directory, example) {
  const name = /^\/\/ ([\w.-]+\.[jt]s)\n/.exec(example.code)?.[1] || `example.${example.lang === "js" ? "mjs" : "ts"}`;
  writeFileSync(join(directory, "package.json"), '{ "type": "module" }');
  writeFileSync(join(directory, name), example.code);
  if (example.last === false) return;
  const { code, out, err } = await run(opon, [example.start || name], { cwd: directory });
  const wanted = Number(/exit=(\d+)/.exec(example.options)?.[1] || 0);
  if (code !== wanted) return fail(example, `ended with ${code}\n${err}`);
  const text = expected(example.whole || example.code);
  if (out.trimEnd() !== text) fail(example, `printed\n${out}\nand the comments say\n${text}`);
}

async function scripts() {
  // The files of a page are kept for its later examples.
  const pages = Map.groupBy(examples.filter((e) => e.lang !== "rust"), (e) => e.file);
  await Promise.all(
    [...pages.values()].map(async (list) => {
      const directory = mkdtempSync(join(tmpdir(), "opon-docs-"));
      for (const [i, example] of list.entries()) {
        // Examples of several files: only the last one starts, with the first.
        const several = /file=(\S+)/.exec(example.options);
        if (several) {
          example.last = i === list.length - 1 || !/file=/.test(list[i + 1].options);
          const group = list.filter((e) => /file=/.test(e.options));
          example.start = /file=(\S+)/.exec(group[0].options)[1];
          example.whole = group.map((e) => e.code).join("");
        }
        // A program that waits for arguments has nothing to check without them.
        if (/scriptArgs\[1\]/.test(example.code)) example.options += " exit=1";
        await script(directory, example);
      }
      rmSync(directory, { recursive: true });
    }),
  );
}

const inside = (code) => {
  const lines = code.split("\n").filter((l) => !/^use opon::\{?Runtime\}?;$/.test(l));
  return `#![allow(unused)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let runtime = opon::Runtime::new()?;
    let context = opon::Context::full(&runtime)?;
    context.with(|ctx| -> opon::Result<()> {
${lines.join("\n")}
        Ok(())
    })?;
    Ok(())
}
`;
};

async function rust() {
  const list = examples.filter((e) => e.lang === "rust");
  if (!list.length) return;
  const directory = resolve(process.env.EXAMPLES_DIR || join(website, "../target/docs-examples"));
  rmSync(directory, { recursive: true, force: true });
  mkdirSync(join(directory, "src/bin"), { recursive: true });
  writeFileSync(
    join(directory, "Cargo.toml"),
    `[package]
name = "docs-examples"
version = "0.0.0"
edition = "2024"

[dependencies]
opon = { path = "${resolve(website, "../crates/opon")}", features = ["full-async", "std"] }
serde = { version = "1", features = ["derive"] }
tokio = { version = "1", features = ["rt", "macros", "time"] }

[profile.dev]
opt-level = 1
debug = false

[workspace]
`,
  );
  for (const [i, example] of list.entries()) {
    example.name = `example_${i}`;
    const code = /fn main\(/.test(example.code) ? example.code : inside(example.code);
    writeFileSync(join(directory, "src/bin", `${example.name}.rs`), code);
  }
  const built = await run("cargo", ["build", "--bins", "--keep-going", "--message-format=short"], { cwd: directory });
  const target = process.env.CARGO_TARGET_DIR || join(directory, "target");
  await Promise.all(
    list.map(async (example) => {
      const errors = built.err.split("\n").filter((l) => l.includes(`${example.name}.rs`) && l.includes("error"));
      if (errors.length) return fail(example, errors.join("\n"));
      const { code, err } = await run(join(target, "debug", example.name), [], { cwd: directory });
      if (code !== 0) fail(example, `ended with ${code}\n${err || built.err.slice(-2000)}`);
    }),
  );
}

await Promise.all([scripts(), rust()]);
console.log(`${examples.length} examples, ${failed} failed`);
process.exit(failed ? 1 : 0);
