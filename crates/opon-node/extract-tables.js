// Writes `src/tables.rs` and `tests/bindings.json`: facts about a release of
// Node.js that its library expects from the native side. `vendor.sh` runs this
// with the release's own executable:
//
//     node --expose-internals --no-warnings extract-tables.js
'use strict';
const { execFileSync } = require('child_process');
const fs = require('fs');
const path = require('path');
const { internalBinding } = require('internal/test/binding');

const string = (s) => `"${s.replace(/[\\"]/g, '\\$&').replace(/\n/g, '\\n')}"`;
const entries = (x) => (typeof x.forEach === 'function' ?
  (() => { const out = []; x.forEach((v, k) => out.push([k, v])); return out; })() :
  Object.entries(x));
const byName = (a, b) => (a[0] < b[0] ? -1 : 1);

let out = `//! Made by \`extract-tables.js\` from Node.js ${process.version}. Do not edit.
#![cfg_attr(rustfmt, rustfmt_skip)]

/// Names and numbers, in Node's order.
pub type Numbers = &'static [(&'static str, f64)];

`;
const numbers = (name, object) => {
  const rows = Object.entries(object).filter(([, v]) => typeof v === 'number');
  out += `pub static ${name}: Numbers = &[\n${rows.map(([k, v]) =>
    `    (${string(k)}, ${v === Infinity ? 'f64::INFINITY' : Number.isInteger(v) ? `${v}.0` : v}),`).join('\n')}\n];\n`;
};
const strings = (name, list) => {
  out += `pub static ${name}: &[&str] = &[\n${list.map((s) => `    ${string(s)},`).join('\n')}\n];\n`;
};

const { os, fs: files, crypto, zlib, trace } = internalBinding('constants');
numbers('OS_ERRNO', os.errno);
numbers('OS_SIGNALS', os.signals);
numbers('OS_PRIORITY', os.priority);
numbers('OS_DLOPEN', os.dlopen);
numbers('FS', files);
numbers('CRYPTO', crypto);
out += `pub static CRYPTO_STRINGS: &[(&str, &str)] = &[\n${Object.entries(crypto)
  .filter(([, v]) => typeof v === 'string').map(([k, v]) => `    (${string(k)}, ${string(v)}),`).join('\n')}\n];\n`;
numbers('ZLIB', zlib);
numbers('TRACE', trace);

const errors = process.binding('uv').getErrorMap();
out += `/// libuv's errors: number, name and message.\npub static UV_ERRORS: &[(i32, &str, &str)] = &[\n`;
for (const [number, [name, message]] of errors) out += `    (${number}, ${string(name)}, ${string(message)}),\n`;
out += '];\n';

const util = internalBinding('util');
numbers('UTIL', util.constants);
out += `pub static PRIVATE_SYMBOLS: &[(&str, &str)] = &[\n${Object.entries(util.privateSymbols)
  .map(([k, v]) => `    (${string(k)}, ${string(v.description)}),`).join('\n')}\n];\n`;
strings('SYMBOLS', Object.keys(internalBinding('symbols')));
numbers('ASYNC_WRAP', internalBinding('async_wrap').constants);
strings('PROVIDERS', Object.keys(internalBinding('async_wrap').Providers));
numbers('EXIT_CODES', internalBinding('errors').exitCodes);
const { constants: performance } = internalBinding('performance');
numbers('PERFORMANCE', performance);
// Only the library knows about these: they are not enumerable.
numbers('PERFORMANCE_HIDDEN', Object.fromEntries(Object.getOwnPropertyNames(performance)
  .filter((k) => !Object.keys(performance).includes(k)).map((k) => [k, performance[k]])));
strings('HEAP_SPACES', internalBinding('v8').kHeapSpaces);

// --- Options ---------------------------------------------------------------------

const options = internalBinding('options');
const { options: info, aliases } = options.getCLIOptionsInfo();
const values = options.getCLIOptionsValues();
const env = new Map(entries(options.getEnvOptionsInputType()));
const namespaces = new Map();
for (const [namespace, list] of entries(options.getNamespaceOptionsInputType())) {
  for (const [name] of entries(list)) namespaces.set(name, namespace);
}
const kinds = ['NoOp', 'V8', 'Boolean', 'Integer', 'UInteger', 'String', 'HostPort', 'StringList'];
out += `
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum OptionKind { ${kinds.join(', ')} }

/// An option of the command.
pub struct OptionInfo {
    pub name: &'static str,
    pub kind: OptionKind,
    /// Allowed in \`NODE_OPTIONS\`.
    pub in_env: bool,
    pub default_is_true: bool,
    /// The default of an option that is no boolean.
    pub default: &'static str,
    pub help: &'static str,
    /// The part of a configuration file it belongs to.
    pub namespace: &'static str,
}

pub static OPTIONS: &[OptionInfo] = &[
`;
const changedHere = new Set(['--expose-internals', '--warnings']);
for (const [name, { helpText, envVarSettings, type, defaultIsTrue }] of entries(info)) {
  let value = values[name];
  if (value === undefined || value === null || typeof value === 'boolean' || changedHere.has(name)) value = '';
  if (typeof value === 'object') value = Array.isArray(value) ? value.join(',') : `${value.host}:${value.port}`;
  out += `    OptionInfo { name: ${string(name)}, kind: OptionKind::${kinds[type]}, in_env: ${envVarSettings === 0}, ` +
    `default_is_true: ${defaultIsTrue}, default: ${string(String(value))}, help: ${string(helpText)}, ` +
    `namespace: ${string(namespaces.get(name) ?? '')} },\n`;
}
out += `];
/// Options that a configuration file may set under \`nodeOptions\`.
`;
strings('CONFIG_FILE_OPTIONS', [...env.keys()]);
out += `/// Other spellings, and what each stands for.
pub static ALIASES: &[(&str, &[&str])] = &[
${entries(aliases).map(([k, v]) => `    (${string(k)}, &[${[...v].map(string).join(', ')}]),`).join('\n')}
];
`;

// V8's own options are accepted, as Node does, and mean nothing here unless the
// command says otherwise.
const text = execFileSync(process.execPath, ['--v8-options'], { encoding: 'utf8', maxBuffer: 1 << 24 });
const v8 = [...text.matchAll(/^ {2}--([a-z0-9-]+) .*\n +type: (\w+)/gm)].map((m) => [m[1], m[2]]).sort(byName);
out += `/// V8's options, sorted, and whether each takes a value.\npub static V8_OPTIONS: &[(&str, bool)] = &[\n`;
for (const [name, type] of v8) out += `    (${string(name)}, ${!type.includes('bool')}),\n`;
out += '];\n';

fs.writeFileSync(path.join(__dirname, 'src/tables.rs'), out);

// --- Shapes of bindings ------------------------------------------------------------

const ids = new Set(process.moduleLoadList.filter((x) => x.startsWith('Internal Binding ')).map((x) => x.slice(17)));
(function walk(directory) {
  for (const entry of fs.readdirSync(directory, { withFileTypes: true })) {
    const file = path.join(directory, entry.name);
    if (entry.isDirectory()) { walk(file); continue; }
    for (const m of fs.readFileSync(file, 'utf8').matchAll(/internalBinding\('([a-z0-9_]+)'\)/g)) ids.add(m[1]);
  }
})(path.join(__dirname, 'vendor/lib'));
const shapes = {};
for (const id of [...ids].sort()) {
  let binding;
  try { binding = internalBinding(id); } catch { continue; }
  shapes[id] = {};
  for (const key of Reflect.ownKeys(binding).map(String).sort()) {
    let value;
    try { value = binding[key]; } catch { continue; }
    let shape = value === null ? 'null' : typeof value;
    if (typeof value === 'function' && value.prototype) {
      const methods = Object.getOwnPropertyNames(value.prototype).filter((k) => k !== 'constructor').sort();
      if (methods.length) shape = { methods };
    }
    shapes[id][key] = shape;
  }
}
fs.writeFileSync(path.join(__dirname, 'tests/bindings.json'), `${JSON.stringify(shapes, null, 1)}\n`);

let rust = `//! Made by \`extract-tables.js\` from Node.js ${process.version}. Do not edit.
#![cfg_attr(rustfmt, rustfmt_skip)]

/// What Node's bindings have, by binding: functions, and classes with their
/// methods.
pub type Shape = (&'static str, &'static [(&'static str, &'static [&'static str])]);
pub static SHAPES: &[Shape] = &[
`;
for (const [id, shape] of Object.entries(shapes)) {
  const functions = Object.entries(shape).filter(([, s]) => s === 'function' || s.methods);
  rust += `    (${string(id)}, &[${functions.map(([name, s]) =>
    `(${string(name)}, &[${(s.methods ?? []).map(string).join(', ')}])`).join(', ')}]),\n`;
}
rust += '];\n';

// Plain values, for bindings that nobody has written yet: modules of the
// library read constants when they are loaded.
const isPlain = (v, depth = 0) => ['number', 'string', 'boolean'].includes(typeof v) || (v && depth < 3 &&
  typeof v === 'object' && !ArrayBuffer.isView(v) && (Array.isArray(v) || Object.getPrototypeOf(v) === null ||
  Object.getPrototypeOf(v) === Object.prototype) && Object.values(v).every((x) => isPlain(x, depth + 1)));
rust += `/// Numbers, texts and lists of them, by binding, as JSON.
pub static VALUES: &[(&str, &str)] = &[
`;
for (const id of Object.keys(shapes)) {
  const plain = Object.fromEntries(Object.entries(internalBinding(id)).filter(([, v]) => isPlain(v)));
  if (id !== 'builtins' && Object.keys(plain).length) rust += `    (${string(id)}, ${string(JSON.stringify(plain))}),\n`;
}
rust += '];\n';
fs.writeFileSync(path.join(__dirname, 'src/shapes.rs'), rust);
