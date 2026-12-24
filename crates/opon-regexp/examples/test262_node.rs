//! Runs test262's RegExp tests in Node with this crate as the matcher.
//!
//!     cargo run --release --example test262_node -- <test262-dir>
//!
//! Every test runs in its own realm, in which `RegExp` and
//! `RegExp.prototype.exec` ask this process over a pipe whether a pattern is
//! valid and where it matches. The built-ins of V8 that are layered on `exec`
//! do the rest. Tests that also fail in plain Node, for want of a feature,
//! are listed apart. Literals Node cannot parse (buffer boundaries) are
//! rewritten into constructor calls.

use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use opon_regexp::{Flags, Limits, Regex, Scratch, compile};

const DIRS: &[&str] = &[
    "built-ins/RegExp",
    "built-ins/RegExpStringIteratorPrototype",
    "built-ins/String/prototype/match",
    "built-ins/String/prototype/matchAll",
    "built-ins/String/prototype/replace",
    "built-ins/String/prototype/replaceAll",
    "built-ins/String/prototype/search",
    "built-ins/String/prototype/split",
    "language/literals/regexp",
    "annexB/built-ins/RegExp",
    "annexB/language/literals/regexp",
    "staging/built-ins/RegExp",
    "staging/sm/RegExp",
];

/// Requests are `[kind, pattern units, flag units, input units, last index]`
/// as u32, then the three strings in UTF-16. The answer is a u32 count and
/// that many i32: capture slots, nothing for no match, or -1 for an error.
const DRIVER: &str = r#"
const fs = require('fs'), vm = require('vm');
const [, root, ...files] = process.argv;
const write = b => { for (let i = 0; i < b.length;) i += fs.writeSync(1, b, i); };
const read = n => { const b = Buffer.alloc(n); for (let i = 0; i < n;) { const k = fs.readSync(0, b, i, n - i); if (!k) process.exit(3); i += k; } return b; };
const ask = (kind, p, f, s, at) => {
  const head = Buffer.alloc(20);
  [kind, p.length, f.length, s.length, at].forEach((v, i) => head.writeUInt32LE(v, 4 * i));
  write(Buffer.concat([head, Buffer.from(p + f + s, 'utf16le')]));
  const n = read(4).readInt32LE();
  if (n < 0) return null;
  const b = read(4 * n);
  return Array.from({ length: n }, (_, i) => b.readInt32LE(4 * i));
};
const patch = `((ask, wrap) => {
  const Original = RegExp, proto = RegExp.prototype, call = Function.prototype.call;
  const getter = n => call.bind(Object.getOwnPropertyDescriptor(proto, n).get);
  const get = { __proto__: null, source: getter('source') };
  const letters = { __proto__: null, hasIndices: 'd', global: 'g', ignoreCase: 'i', multiline: 'm', dotAll: 's', unicode: 'u', unicodeSets: 'v', sticky: 'y' };
  for (const n in letters) get[n] = getter(n);
  const includes = call.bind(String.prototype.includes), substring = call.bind(String.prototype.substring), slice = call.bind(Array.prototype.slice), parse = JSON.parse;
  const originalExec = call.bind(proto.exec);
  const { min, max, trunc } = Math, SE = SyntaxError, str = String, defineProperty = Object.defineProperty, A = Array, create = Object.create;
  const sources = new WeakMap(), weakGet = call.bind(WeakMap.prototype.get), weakSet = call.bind(WeakMap.prototype.set);
  const flagsOf = r => { let f = ''; for (const n in letters) if (get[n](r)) f += letters[n]; return f; };
  const names = p => ask(2, p, '', '', 0);
  proto.exec = { exec(string) {
    let f;
    try { f = flagsOf(this); if (this === proto) throw 0; } catch { return originalExec(this, string); }
    const s = str(string === undefined ? 'undefined' : typeof string === 'symbol' ? originalExec(this, string) : \`\${string}\`);
    const l = +this.lastIndex;
    let at = l > 0 ? min(trunc(l), 2 ** 53 - 1) : 0;
    const uses = get.global(this) || get.sticky(this);
    if (!uses) at = 0;
    const source = weakGet(sources, this) ?? get.source(this);
    let m = at > s.length ? [] : ask(1, source, f, s, at);
    if (m === null) throw new SE('opon rejects /' + source + '/' + f);
    const set = v => { 'use strict'; this.lastIndex = v; };
    if (!m.length) { if (uses) set(0); return null; }
    if (uses) set(m[1]);
    const result = new A();
    const def = (o, k, value) => defineProperty(o, k, { value, writable: true, enumerable: true, configurable: true });
    const extra = includes(source, '(?<') ? parse(ask.names(source, f)) : [];
    def(result, 'index', m[0]); def(result, 'input', s);
    const groups = extra.length ? create(null) : undefined;
    const indexGroups = extra.length ? create(null) : undefined;
    def(result, 'groups', groups);
    const indices = get.hasIndices(this) ? new A() : null;
    for (let i = 0; 2 * i < m.length; i++) {
      const a = m[2 * i], b = m[2 * i + 1];
      def(result, i, a < 0 ? undefined : substring(s, a, b));
      if (indices) def(indices, i, a < 0 ? undefined : [a, b]);
    }
    for (let e = 0; e < extra.length; e++) {
      const name = extra[e][0], list = extra[e][1];
      let i = list[0];
      for (let g = 0; g < list.length; g++) if (m[2 * list[g]] >= 0) i = list[g];
      def(groups, name, result[i]);
      if (indices) def(indexGroups, name, indices[i]);
    }
    if (indices) { def(indices, 'groups', indexGroups); def(result, 'indices', indices); }
    return result;
  } }.exec;
  defineProperty(proto, 'exec', { value: proto.exec, writable: true, enumerable: false, configurable: true });
  const check = made => {
    if (get.source(made) && ask(0, get.source(made), flagsOf(made), '', 0) === null) throw new SE('opon rejects /' + get.source(made) + '/');
    return made;
  };
  const verdict = make => check(make());
  if (wrap) {
  globalThis.RegExp = new Proxy(Original, {
    apply: (t, self, args) => verdict(() => Reflect.apply(t, self, args)),
    construct: (t, args, n) => verdict(() => Reflect.construct(t, args, n === globalThis.RegExp ? t : n)),
  });
  defineProperty(proto, 'constructor', { value: globalThis.RegExp, writable: true, enumerable: false, configurable: true });
  defineProperty(globalThis, 'RegExp', { enumerable: false });
  }
  // For patterns that Node cannot parse.
  globalThis.__shim = (source, flags) => {
    if (ask(0, source, flags, '', 0) === null) throw new SE('opon rejects /' + source + '/');
    const stand = new Original('(?:)', flags);
    weakSet(sources, stand, source);
    return stand;
  };
  globalThis.__constructor = function (source, flags) { return __shim(str(source), flags ?? ''); };
})`;
ask.names = (p, f) => { const units = ask(2, p, f, '', 0); return units ? String.fromCharCode(...units) : '[]'; };
const harness = n => fs.readFileSync(root + '/harness/' + n, 'utf8');
const run = (file, ours, wrap) => {
  const source = fs.readFileSync(file, 'utf8');
  const meta = source.slice(source.indexOf('/*---'), source.indexOf('---*/'));
  if (/^negative:/m.test(meta) || /flags:.*(module|async)/.test(meta)) return 'skip';
  const list = /includes:\s*\[([^\]]*)\]/.exec(meta)?.[1].split(',').map(s => s.trim()) ?? [...(/includes:\s*\n((?:\s+-.*\n)+)/.exec(meta)?.[1] ?? '').matchAll(/-\s*(\S+)/g)].map(m => m[1]);
  let code = source;
  const context = vm.createContext({ print() {}, console });
  const evaluate = c => vm.runInContext(c, context, { timeout: 60000 });
  context.$262 = { createRealm() { const c = vm.createContext({}); return { global: vm.runInContext('globalThis', c), evalScript: s => vm.runInContext(s, c) }; }, evalScript: evaluate, global: vm.runInContext('globalThis', context), gc() {} };
  try {
    if (ours) evaluate(patch)(ask, wrap);
    for (const h of ['assert.js', 'sta.js', ...list.filter(Boolean)]) evaluate(harness(h));
    if (ours && /buffer-boundaries/.test(file)) {
      code = source.slice(source.indexOf('---*/') + 5)
        .replace(/new RegExp\(/g, '__constructor(')
        .replace(/(?<=[(!=\s]|^)\/((?:\\.|\[(?:\\.|[^\]\\])*\]|[^\/\\\n\[*])+)\/([a-z]*)(?=[.,;)])/gm, (_, p, f) => `__shim(${JSON.stringify(p)}, "${f}")`);
    }
    const strict = /onlyStrict/.test(meta) ? '"use strict";\n' : '';
    evaluate(strict + code);
    return 'ok';
  } catch (e) {
    return 'fail ' + String(e?.message ?? e).split('\n')[0].slice(0, 200);
  }
};
for (const f of files) {
  const plain = run(f, false);
  if (plain === 'skip') { fs.writeSync(2, 'skip ' + f + '\n'); continue; }
  // The wrapped constructor is not quite RegExp itself. Tests that notice get
  // another chance with the real one, where only `exec` is ours.
  let ours = run(f, true, true);
  if (ours !== 'ok') ours = run(f, true, false);
  fs.writeSync(2, (ours === 'ok' ? 'ok ' : plain === 'ok' ? 'FAIL ' : 'both ') + f + (ours === 'ok' ? '' : ': ' + ours) + '\n');
}
"#;

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(&path, out);
        } else if path.extension().is_some_and(|e| e == "js") {
            out.push(path);
        }
    }
}

/// `[[name, [groups]], ...]` as JSON.
fn names(re: &Regex) -> String {
    let entry = |(name, groups): (&[u16], &[u32])| {
        let name: String = name.iter().map(|u| format!("\\u{u:04x}")).collect();
        format!("[\"{name}\",{groups:?}]")
    };
    format!(
        "[{}]",
        re.group_names().map(entry).collect::<Vec<_>>().join(",")
    )
}

fn answer(kind: u32, text: [&[u16]; 3], at: usize, scratch: &mut Scratch) -> Option<Vec<i32>> {
    let re = compile(text[0], Flags::parse(text[1])?).ok()?;
    let mut limits = Limits::default();
    let slots = |s: &[u32]| s.iter().map(|&v| v as i32).collect();
    match kind {
        0 => Some(Vec::new()),
        2 => Some(names(&re).bytes().map(i32::from).collect()),
        _ => {
            let input = text[2];
            let latin1: Option<Vec<u8>> = input.iter().map(|&u| u8::try_from(u).ok()).collect();
            // Strings that fit go through the Latin-1 matcher, as in an engine.
            let found = match latin1 {
                Some(s) => re.exec(&s[..], at, scratch, &mut limits),
                None => re.exec(input, at, scratch, &mut limits),
            };
            Some(found.ok()?.map(slots).unwrap_or_default())
        }
    }
}

/// Runs one Node process over `files`, serving its requests; returns its log.
fn serve(root: &str, files: &[PathBuf]) -> String {
    let mut node = Command::new("node")
        .args(["-e", DRIVER, root])
        .args(files)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("node on PATH");
    let mut to = node.stdin.take().expect("piped");
    let mut from = BufReader::new(node.stdout.take().expect("piped"));
    let mut log = node.stderr.take().expect("piped");
    let log = std::thread::spawn(move || {
        let mut text = String::new();
        log.read_to_string(&mut text).map(|_| text)
    });
    let mut scratch = Scratch::new();
    let mut head = [0; 20];
    while from.read_exact(&mut head).is_ok() {
        let field = |i: usize| u32::from_le_bytes([0, 1, 2, 3].map(|b| head[4 * i + b])) as usize;
        let mut bytes = vec![0; 2 * (field(1) + field(2) + field(3))];
        from.read_exact(&mut bytes).expect("a whole request");
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&b| u16::from_le_bytes(b))
            .collect();
        let (pattern, rest) = units.split_at(field(1));
        let (flags, input) = rest.split_at(field(2));
        let reply = answer(
            field(0) as u32,
            [pattern, flags, input],
            field(4),
            &mut scratch,
        );
        let mut out = Vec::new();
        out.extend(reply.as_ref().map_or(-1, |r| r.len() as i32).to_le_bytes());
        out.extend(
            reply
                .unwrap_or_default()
                .iter()
                .flat_map(|v| v.to_le_bytes()),
        );
        to.write_all(&out).expect("node reads");
    }
    drop(to);
    let _ = node.wait();
    log.join().expect("no panic").expect("text")
}

fn main() {
    let root = std::env::args()
        .nth(1)
        .expect("usage: test262_node <test262-dir>");
    let mut files = Vec::new();
    DIRS.iter()
        .for_each(|d| collect(&Path::new(&root).join("test").join(d), &mut files));
    // Two tests call `exec` 65536 times; start with them.
    files.sort_by_key(|f| !f.to_string_lossy().contains("escape-non-whitespace"));
    let chunks: Vec<&[PathBuf]> = files.chunks(10).collect();
    let next = AtomicUsize::new(0);
    let logs = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..6 {
            scope.spawn(|| {
                while let Some(chunk) = chunks.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let log = serve(&root, chunk);
                    logs.lock().unwrap().push(log);
                }
            });
        }
    });
    let logs = logs.into_inner().unwrap().concat();
    let of = |kind: &str| {
        logs.lines()
            .filter(|l| l.starts_with(kind))
            .collect::<Vec<_>>()
    };
    let (ok, skipped) = (of("ok "), of("skip "));
    let (failed, both) = (of("FAIL "), of("both "));
    for (title, list) in [
        ("Fails in plain Node too", &both),
        ("Fails with this crate only", &failed),
    ] {
        println!("{title}: {}", list.len());
        list.iter()
            .for_each(|l| println!("  {}", l.replace(&root, "").split_once(' ').unwrap().1));
    }
    let done = ok.len() + skipped.len() + failed.len() + both.len();
    println!(
        "{} files: {} pass, {} fail, {} fail in Node too, {} negative or async skipped, {} lost",
        files.len(),
        ok.len(),
        failed.len(),
        both.len(),
        skipped.len(),
        files.len() - done
    );
}
