// Makes the cases that tests/zlib_diff.rs replays: `node --expose-internals zlib.cjs make SEED COUNT`.
// With `check` it reads "kind dict compressed plain" lines (hex) and decompresses them.
'use strict';
const { internalBinding } = require('internal/test/binding');
const binding = internalBinding('zlib');
const zlib = require('zlib');
const c = zlib.constants;
const kinds = { inflate: 2, gunzip: 4, inflateraw: 6, unzip: 7 };
let seed = 1;
const rnd = (n) => { seed = (Math.imul(seed, 1103515245) + 12345) >>> 0; return (seed >>> 8) % n; };
const hex = (b) => b.length ? b.toString('hex') : '-';

function open(kind, dict, reject) {
  const state = new Uint32Array(2);
  let handle;
  if (kind === 'brotli') handle = new binding.BrotliDecoder(c.BROTLI_DECODE);
  else if (kind === 'zstd') handle = new binding.ZstdDecompress();
  else handle = new binding.Zlib(kinds[kind]);
  let error = null;
  handle.onerror = (m, e, k) => { error = [m, e, k]; };
  if (kind === 'brotli') handle.init(new Uint32Array(9).fill(-1), state, () => {}, dict);
  else if (kind === 'zstd') handle.init(new Uint32Array(101).fill(-1), undefined, state, () => {}, dict, reject);
  else handle.init(15, -1, 8, 0, state, () => {}, dict, reject);
  return (flush, input, size) => {
    const out = []; let off = 0; let left = input.length;
    for (;;) {
      const buf = Buffer.alloc(size);
      handle.writeSync(flush, input, off, left, buf, 0, size);
      if (error) return { out, error };
      out.push(buf.subarray(0, size - state[0]));
      off += left - state[1]; left = state[1];
      if (state[0] !== 0) return { out, left };
    }
  };
}

function plain() {
  const n = [0, 1, 10, 300, 5000, 70000, 300000][rnd(7)];
  const b = Buffer.alloc(n); const how = rnd(3);
  for (let i = 0; i < n; i++) b[i] = how === 0 ? rnd(256) : how === 1 ? 97 + rnd(4) : (i * i >> 5) & 63;
  return b;
}

function make(count) {
  for (let i = 0; i < count; i++) {
    const kind = [...Object.keys(kinds), 'brotli', 'zstd'][rnd(6)];
    const data = plain();
    const dict = rnd(3) === 0 && kind !== 'gunzip' && kind !== 'unzip' ? plain().subarray(0, 5000) : undefined;
    const o = { dictionary: dict && dict.length ? dict : undefined };
    if (kind === 'zstd') o.params = { [c.ZSTD_c_compressionLevel]: 1 + rnd(19), [c.ZSTD_c_checksumFlag]: rnd(2) };
    else if (kind === 'brotli') o.params = { [c.BROTLI_PARAM_QUALITY]: rnd(10) };
    else o.level = rnd(10);
    const one = (d) => kind === 'zstd' ? zlib.zstdCompressSync(d, o) : kind === 'brotli' ? zlib.brotliCompressSync(d, o) :
      kind === 'inflate' ? zlib.deflateSync(d, o) : kind === 'inflateraw' ? zlib.deflateRawSync(d, o) :
      kind === 'unzip' && rnd(2) ? zlib.deflateSync(d, o) : zlib.gzipSync(d, o);
    let z = Buffer.from(one(data));
    const what = rnd(8);
    if (what === 1 && z.length) z[rnd(z.length)] ^= 1 << rnd(8);
    if (what === 2) z = z.subarray(0, rnd(z.length + 1));
    if (what === 3) z = Buffer.concat([z, one(plain())]);
    if (what === 4) z = Buffer.concat([z, Buffer.alloc(rnd(20), rnd(3))]);
    if (what === 5 && z.length > 3) z[rnd(4)] = rnd(256);
    const flipped = what === 1;
    const reject = rnd(5) === 0;
    const finish = kind === 'brotli' || kind === 'zstd' ? 2 : 4;
    const write = open(kind, o.dictionary, reject);
    const size = [64, 100, 4096, 16384, 70000][rnd(5)];
    const step = [z.length + 1, z.length + 1, 1 + rnd(z.length + 1), 1 + (z.length >> 6)][rnd(4)];
    const crypto = require('crypto'); const h = crypto.createHash('md5'); let total = 0; let end = '';
    for (let at = 0; ; at += step) {
      const last = at + step >= z.length;
      const r = write(last ? finish : 0, z.subarray(at, at + step), size);
      for (const b of r.out) { h.update(b); total += b.length; }
      if (r.error) { end = r.error.join('|'); break; }
      end = `left ${r.left}`;
      if (last || r.left) break;
    }
    console.log([kind, hex(o.dictionary ?? Buffer.alloc(0)), +reject, step, size, hex(z), total, h.digest('hex'), end, +flipped].join('\t'));
  }
}

if (process.argv[2] === 'make') { seed = +process.argv[3]; make(+process.argv[4]); } else {
  let bad = 0; let n = 0;
  for (const line of require('fs').readFileSync(0, 'latin1').split('\n')) {
    if (!line) continue;
    const [kind, d, z, p, note] = line.split('\t'); n++;
    const un = (s) => Buffer.from(s === '-' ? '' : s, 'hex');
    const o = d === '-' ? {} : { dictionary: un(d) };
    const f = { inflate: zlib.inflateSync, gunzip: zlib.gunzipSync, inflateraw: zlib.inflateRawSync, brotli: zlib.brotliDecompressSync, zstd: zlib.zstdDecompressSync }[kind];
    try { if (!f(un(z), o).equals(un(p))) throw new Error('different'); } catch (e) { bad++; console.log(kind, note, e.message); }
  }
  console.log(`checked ${n} bad ${bad}`);
}
