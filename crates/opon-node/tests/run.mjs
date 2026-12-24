// Runs Node's own tests on opon.
//
//   node run.mjs [options] [what...]
//
// `what` is the start of a path below Node's test directory, such as
// `parallel/test-fs-` or `es-module`; all of parallel, sequential and
// es-module without one. A test passes if it exits with 0.
//
//   --exe FILE       the command to test (default: `opon` on the PATH)
//   --node-src DIR   a checkout of Node (default: $NODE_SRC)
//   -j N             tests at a time (default 3)
//   --timeout S      seconds for each (default 20)
//   --save FILE      write the results, as JSON
//   --baseline FILE  compare with such results; exit with 1 if a test that
//                    passed then fails now
//   --shard I/N      only every Nth test, from the Ith on (from 1)
//   --failed FILE    only tests that did not pass in these results
//   --verbose        show the output of failing tests
//   --causes         count failures by their first line of error
//   --list           list failing tests
import { spawn } from 'node:child_process';
import { existsSync, mkdirSync, readFileSync, readdirSync, realpathSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { availableParallelism } from 'node:os';
import path from 'node:path';

const here = import.meta.dirname;
const options = { exe: 'opon', nodeSrc: process.env.NODE_SRC, jobs: 3, timeout: 20, what: [] };
const words = process.argv.slice(2);
while (words.length) {
  const word = words.shift();
  switch (word) {
    case '--exe': options.exe = path.resolve(words.shift()); break;
    case '--node-src': options.nodeSrc = path.resolve(words.shift()); break;
    case '-j': options.jobs = Math.min(Number(words.shift()), availableParallelism()); break;
    case '--timeout': options.timeout = Number(words.shift()); break;
    case '--save': options.save = words.shift(); break;
    case '--baseline': options.baseline = words.shift(); break;
    case '--failed': options.failed = words.shift(); break;
    case '--shard': options.shard = words.shift().split('/').map(Number); break;
    case '--verbose': case '--causes': case '--list': options[word.slice(2)] = true; break;
    default:
      if (word.startsWith('-')) { console.error(`unknown option ${word}`); process.exit(9); }
      options.what.push(word);
  }
}
if (!options.nodeSrc) { console.error('say where Node is with --node-src or $NODE_SRC'); process.exit(9); }
const tests = path.join(options.nodeSrc, 'test');

// --- Which tests -------------------------------------------------------------------

/** `skip.txt`: a pattern and why on each line. */
const skips = readFileSync(path.join(here, 'skip.txt'), 'utf8').split('\n')
  .filter((line) => line && !line.startsWith('#'))
  .map((line) => {
    const [, pattern, reason] = /^(\S+)\s+(.+)$/.exec(line);
    return { test: new RegExp(`^${pattern.replaceAll('.', '\\.').replaceAll('*', '.*')}$`), reason };
  });
const skipReason = (name) => skips.find((skip) => skip.test.test(name))?.reason;

let names = [];
for (const directory of ['parallel', 'sequential', 'es-module']) {
  for (const file of readdirSync(path.join(tests, directory))) {
    if (/^test-.*\.(m?js|cjs|mts|cts|ts)$/.test(file)) names.push(`${directory}/${file}`);
  }
}
names.sort();
if (options.what.length) names = names.filter((name) => options.what.some((what) => name.startsWith(what)));
if (options.failed) {
  const old = JSON.parse(readFileSync(options.failed, 'utf8'));
  names = names.filter((name) => old[name] && old[name].result !== 'pass' && old[name].result !== 'skip');
}
if (options.shard) names = names.filter((_, i) => i % options.shard[1] === options.shard[0] - 1);

/** The area of a test: the first word of its name. */
const area = (name) => (name.startsWith('es-module/') ? 'es-module' :
  /^[^/]+\/test-([a-z0-9]+)/i.exec(name)?.[1].toLowerCase() ?? 'other');

// --- Running -----------------------------------------------------------------------

const temporary = path.resolve(process.env.OPON_TEST_TMP ?? path.join(process.cwd(), '.node-test'));
mkdirSync(temporary, { recursive: true });
// Under this name the command is a Node, also for the programs that tests start.
const link = path.join(temporary, 'node');
rmSync(link, { force: true });
symlinkSync(realpathSync(options.exe), link);

function flagsOf(file) {
  const flags = [];
  for (const [, line] of readFileSync(file, 'utf8').matchAll(/^\/\/ Flags:(.*)$/gm)) {
    flags.push(...line.trim().split(/\s+/).filter(Boolean));
  }
  return flags;
}

function run(name, slot) {
  const file = path.join(tests, name);
  return new Promise((resolve) => {
    const started = performance.now();
    const child = spawn(link, [...flagsOf(file), file], {
      cwd: options.nodeSrc,
      stdio: ['ignore', 'pipe', 'pipe'],
      detached: true,
      env: {
        ...process.env,
        NODE_TEST_DIR: temporary,
        TEST_THREAD_ID: String(slot),
        TEST_SERIAL_ID: String(slot),
        TEST_PARALLEL: name.startsWith('sequential/') ? undefined : '1',
        NODE_OPTIONS: undefined,
      },
    });
    let output = '';
    const add = (data) => { if (output.length < 1 << 16) output += data; };
    child.stdout.setEncoding('utf8').on('data', add);
    child.stderr.setEncoding('utf8').on('data', add);
    let timedOut = false;
    // The whole group: tests start programs of their own.
    const kill = () => { try { process.kill(-child.pid, 'SIGKILL'); } catch { /* gone */ } };
    const timer = setTimeout(() => { timedOut = true; kill(); }, options.timeout * 1000);
    child.on('error', (error) => { add(String(error)); });
    child.on('close', (code, signal) => {
      clearTimeout(timer);
      kill();
      const ms = Math.round(performance.now() - started);
      const skipped = code === 0 && /^1\.\.0 # Skipped: (.*)$/m.exec(output);
      const result = timedOut ? 'timeout' : skipped ? 'skip' :
        signal ? 'crash' : code === 0 ? 'pass' : 'fail';
      resolve({ result, ms, ...(skipped && { cause: skipped[1] }), ...(result !== 'pass' && !skipped &&
        { cause: signal && !timedOut ? signal : causeOf(output) }), output });
    });
  });
}

/** The line that tells most about what went wrong. */
function causeOf(output) {
  const missing = /(internalBinding\('\w+'\)[.\w]*|The option \w+ of [\w.]+|[\w.' ]+) is not implemented in opon/.exec(output);
  if (missing) return `missing: ${missing[1]}`;
  const line = output.split('\n').find((l) => /^(\s*\[?)?([A-Z]\w*)?(Error|Exception|Warning|Rejection)\b.*:|panicked at/.test(l));
  return (line ?? output.split('\n').find((l) => l.trim()) ?? '').trim().slice(0, 160);
}

const results = {};
let next = 0;
let done = 0;
async function worker(slot) {
  while (next < names.length) {
    const name = names[next++];
    const reason = skipReason(name);
    const { output, ...result } = reason ? { result: 'skip', cause: reason } : await run(name, slot);
    results[name] = result;
    done++;
    if (options.verbose && !['pass', 'skip'].includes(result.result)) {
      console.log(`--- ${name}: ${result.result}\n${output.split('\n').slice(0, 25).join('\n')}`);
    }
    if (process.stderr.isTTY) process.stderr.write(`\r${done}/${names.length} `);
  }
}
// Tests in `sequential` must have the machine to themselves, more or less.
const all = names;
const sequential = all.filter((name) => name.startsWith('sequential/'));
names = all.filter((name) => !name.startsWith('sequential/'));
await Promise.all(Array.from({ length: options.jobs }, (_, i) => worker(i + 1)));
names = sequential;
next = 0;
await worker(1);
rmSync(temporary, { recursive: true, force: true });

// --- Telling -----------------------------------------------------------------------

const areas = new Map();
const count = { pass: 0, fail: 0, timeout: 0, crash: 0, skip: 0 };
for (const [name, { result }] of Object.entries(results)) {
  count[result]++;
  const entry = areas.get(area(name)) ?? { pass: 0, run: 0 };
  if (result !== 'skip') { entry.run++; entry.pass += result === 'pass'; }
  areas.set(area(name), entry);
}
const line = [...areas].filter(([, a]) => a.run).sort(([a], [b]) => (a < b ? -1 : 1))
  .map(([name, a]) => `${name} ${a.pass}/${a.run}`);
console.log(line.join(', '));
console.log(`passed ${count.pass} of ${all.length - count.skip}; failed ${count.fail}, timed out ${count.timeout}, ` +
  `crashed ${count.crash}, skipped ${count.skip}`);
const failing = Object.entries(results).filter(([, r]) => !['pass', 'skip'].includes(r.result)).sort();
if (options.list) for (const [name, r] of failing) console.log(`${name}: ${r.result}: ${r.cause}`);
if (options.causes) {
  const causes = Object.groupBy(failing, ([, r]) => (r.result === 'timeout' ? 'timeout' : r.cause));
  for (const [cause, list] of Object.entries(causes).sort((a, b) => b[1].length - a[1].length).slice(0, 40)) {
    console.log(`${String(list.length).padStart(4)}  ${cause}  (${list[0][0]})`);
  }
}
if (options.save) {
  // What was not run this time keeps its old result.
  const old = existsSync(options.save) ? JSON.parse(readFileSync(options.save, 'utf8')) : {};
  const merged = Object.entries({ ...old, ...results }).sort(([a], [b]) => (a < b ? -1 : 1));
  writeFileSync(options.save, `{\n${merged.map(([k, v]) => `${JSON.stringify(k)}: ${JSON.stringify(v)}`).join(',\n')}\n}\n`);
}
if (options.baseline) {
  const old = JSON.parse(readFileSync(options.baseline, 'utf8'));
  const worse = failing.filter(([name]) => old[name]?.result === 'pass');
  for (const [name, r] of worse) console.log(`REGRESSION ${name}: ${r.cause}`);
  if (worse.length) process.exitCode = 1;
}
