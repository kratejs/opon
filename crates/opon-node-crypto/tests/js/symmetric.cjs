// Makes the cases that tests/symmetric_diff.rs replays: hashes, MACs, key derivation and ciphers.
// `node symmetric.cjs PART SEED`. A line is tab-separated; the last field is what node answered.
'use strict';
const c = require('crypto');
let seed = +process.argv[3] || 1;
const rnd = (n) => { seed = (Math.imul(seed, 1103515245) + 12345) >>> 0; return (seed >>> 8) % n; };
const bytes = (n) => Buffer.from(Array.from({ length: n }, () => rnd(256)));
const K = (n) => Buffer.from(Array.from({ length: n }, (_, i) => i + 1));
const P = (n) => Buffer.alloc(n, 'abcdefghijk');
const hex = (b) => b == null ? 'null' : b.length ? Buffer.from(b).toString('hex') : '-';
const opt = (v) => v === undefined ? '~' : String(v);
const optHex = (v) => v === undefined ? '~' : hex(v);
const err = (e) => `!${e.name}|${e.code}|${e.message}`;
const attempt = (f) => { try { return hex(f()); } catch (e) { return err(e); } };
const line = (...f) => console.log(f.join('\t'));

const sizes = [0, 1, 8, 15, 16, 17, 31, 32, 33, 55, 56, 63, 64, 65, 111, 112, 127, 128, 129, 135, 136, 137, 167, 168, 169, 300, 5000];

function hashes() {
  for (const name of [...c.getHashes(), 'SHA256', 'md4', 'nope', '2.16.840.1.101.3.4.2.1']) {
    for (const n of [0, 3, sizes[rnd(sizes.length)], sizes[rnd(sizes.length)], sizes[rnd(sizes.length)]]) {
      const d = bytes(n);
      for (const len of [undefined, 0, 20, 300]) {
        const o = len === undefined ? {} : { outputLength: len };
        line('hash', name, opt(len), hex(d), attempt(() => c.createHash(name, o).update(d).digest()));
      }
    }
    for (const k of [0, 20, 64, 65, 200]) {
      const d = bytes(rnd(300)); const key = bytes(k);
      line('hmac', name, hex(key), hex(d), attempt(() => c.createHmac(name, key).update(d).digest()));
    }
  }
}

function macs() {
  const mac = (name, key, o) => {
    const d = bytes(rnd(100));
    line('mac', name, hex(key), opt(o.digest), opt(o.cipher), optHex(o.iv), optHex(o.customization), optHex(o.salt), opt(o.outputLength), hex(d),
         attempt(() => { const m = c.createMac(name, key, o); const n = rnd(d.length + 1); return m.update(d.subarray(0, n)).update(d.subarray(n)).final(); }));
  };
  const b = (n) => bytes(n);
  for (let i = 0; i < 3; i++) {
    for (const digest of ['sha256', 'SHA3-512', 'sm3', 'nope', 'shake128']) mac('hmac', b(rnd(200)), { digest });
    for (const a of ['aes', 'camellia', 'aria']) for (const s of [128, 192, 256]) mac('CMAC', b(s / 8), { cipher: `${a}-${s}-cbc` });
    mac('cmac', b(16), { cipher: 'sm4-cbc' }); mac('cmac', b(24), { cipher: 'des-ede3-cbc' }); mac('cmac', b(16), { cipher: 'des-ede-cbc' });
    for (const s of [128, 192, 256]) for (const iv of [1, 12, 16, 33]) mac('gmac', b(s / 8), { cipher: `aes-${s}-gcm`, iv: b(iv) });
    for (const n of ['kmac128', 'KMAC-256']) for (const o of [{}, { outputLength: 0 }, { outputLength: 200, customization: b(20) }, { customization: b(300) }]) mac(n, b(4 + rnd(300)), o);
    mac('poly1305', b(32), {}); mac('siphash', b(16), {}); mac('siphash', b(16), { outputLength: 8 }); mac('siphash', b(16), { outputLength: 16 });
    for (const o of [{}, { outputLength: 20 }, { salt: b(8), customization: b(5) }]) { mac('blake2bmac', b(1 + rnd(64)), o); mac('blake2smac', b(1 + rnd(32)), o); }
  }
  for (const [n, k, o] of [['hmac', 32, {}], ['cmac', 32, {}], ['cmac', 32, { cipher: 'aes-128-cbc' }], ['cmac', 32, { cipher: 'aes-256-gcm' }], ['cmac', 16, { cipher: 'aes-128-ecb' }], ['cmac', 16, { cipher: 'nope' }],
    ['gmac', 32, { cipher: 'aes-256-gcm' }], ['gmac', 32, { cipher: 'aes-256-cbc', iv: K(12) }], ['gmac', 16, { cipher: 'aes-256-gcm', iv: K(12) }], ['kmac128', 3, {}], ['kmac256', 513, {}], ['kmac256', 512, {}], ['poly1305', 16, {}], ['poly1305', 32, { outputLength: 16 }],
    ['siphash', 16, { outputLength: 9 }], ['siphash', 15, {}], ['siphash', 16, { outputLength: 0 }], ['blake2smac', 32, { outputLength: 33 }], ['blake2bmac', 65, {}], ['blake2smac', 0, {}], ['blake2bmac', 5, { outputLength: 0 }], ['blake2smac', 5, { salt: K(9) }], ['nope', 5, {}], ['hmac', 5, { digest: 'sha256', outputLength: 5 }]]) mac(n, K(k), o);
}

function kdfs() {
  const names = ['md5', 'sha1', 'sha224', 'sha256', 'sha384', 'sha512', 'sha512-256', 'sha3-256', 'blake2b512', 'ripemd160', 'sm3', 'md5-sha1', 'shake128', 'nope'];
  for (const n of names) for (let i = 0; i < 4; i++) {
    const [p, s, it, l] = [bytes(rnd(150)), bytes(rnd(100)), 1 + rnd(20), rnd(150)];
    line('pbkdf2', n, hex(p), hex(s), it, l, attempt(() => c.pbkdf2Sync(p, s, it, l, n)));
    const [k, info, hl] = [bytes(1 + rnd(100)), bytes(rnd(100)), [1 + rnd(200), 0, 255 * 16, 255 * 64 + 1][i]];
    line('hkdf', n, hex(k), hex(s), hex(info), hl, attempt(() => Buffer.from(c.hkdfSync(n, k, s, info, hl))));
  }
  for (const [N, r, p, maxmem, l] of [[2, 1, 1, 1 << 25, 64], [16, 1, 1, 1 << 25, 64], [1024, 8, 3, 1 << 25, 40], [16384, 8, 1, 1 << 25, 64], [32768, 8, 1, 1 << 25, 64], [15, 8, 1, 1 << 25, 64], [1, 8, 1, 1 << 25, 64], [65536, 1, 1, 1 << 25, 10], [131072, 1, 1, 2 ** 30, 10], [16, 8, 2 ** 28, 2 ** 40, 5], [1024, 8, 1, 1024 * 1024 + 3 * 1024, 5], [1024, 8, 1, 1024 * 1024 + 3 * 1024 - 1, 5], [2, 1, 1, 1 << 25, 0]]) {
    const pw = bytes(rnd(100)); const s = bytes(rnd(40));
    line('scrypt', hex(pw), hex(s), N, r, p, maxmem, l, attempt(() => c.scryptSync(pw, s, l, { N, r, p, maxmem })));
  }
  for (const t of ['argon2d', 'argon2i', 'argon2id']) for (const [parallelism, tagLength, memory, passes, sec, ad] of [[1, 32, 64, 1, 0, 0], [2, 64, 67, 3, 5, 100], [4, 4, 1024, 2, 40, 33], [3, 100, 24, 1, 0, 5]]) {
    const o = { message: bytes(rnd(50)), nonce: bytes(8 + rnd(20)), parallelism, tagLength, memory, passes, secret: bytes(sec), associatedData: bytes(ad) };
    line('argon2', t, hex(o.message), hex(o.nonce), parallelism, tagLength, memory, passes, hex(o.secret), hex(o.associatedData), attempt(() => c.argon2Sync(t, o)));
  }
}

function cipher(enc, name, key, iv, o, steps) {
  const out = []; let x;
  try {
    x = c[enc ? 'createCipheriv' : 'createDecipheriv'](name, key, iv, o);
    for (const [m, ...a] of steps) {
      try { const r = x[{ u: 'update', f: 'final', t: 'getAuthTag', T: 'setAuthTag', p: 'setAutoPadding', a: 'setAAD' }[m]](...(m === 'a' && a[1] !== undefined ? [a[0], { plaintextLength: a[1] }] : a)); out.push(Buffer.isBuffer(r) ? hex(r) : 'ok'); } catch (e) { out.push(err(e)); }
    }
  } catch (e) { out.push('new' + err(e)); }
  const ops = steps.map(([m, a, l]) => m + ':' + (Buffer.isBuffer(a) ? hex(a) : opt(a)) + ':' + opt(l)).join(';');
  line('cipher', +enc, name, hex(key), hex(iv), opt(o.authTagLength), opt(o.ctsMode), opt(o.xtsStandard), ops, out.join(';'));
  return out;
}
const split = (b, one) => { const r = []; while (!one && b.length && r.length < 4 && rnd(4)) { const n = rnd(b.length + 1); r.push(['u', b.subarray(0, n)]); b = b.subarray(n); } r.push(['u', b]); return r; };

function ciphers() {
  for (const name of c.getCiphers()) {
    if (name === 'aes-192-gcm-siv') continue; // Not offered.
    const i = c.getCipherInfo(name); const oneShot = /ccm|siv|xts|cts|wrap/.test(name); const aead = /gcm|ccm|ocb|siv|poly/.test(name);
    if (/3des|des3-wrap/.test(name)) { // Random, so only node's output can be checked.
      const k = bytes(24); const p = bytes(8 * rnd(6)); const w = c.createCipheriv(name, k, null); const z = Buffer.concat([w.update(p), w.final()]);
      cipher(false, name, k, null, {}, [['u', z], ['f']]); if (z.length) { z[3] ^= 1; cipher(false, name, k, null, {}, [['u', z], ['f']]); } continue;
    }
    for (let round = 0; round < 6; round++) {
      let n = sizes[rnd(sizes.length)]; if (/wrap/.test(name)) n = /pad/.test(name) ? 1 + rnd(50) : 8 * (2 + rnd(6)); else if (/xts|cts/.test(name)) n = 16 + rnd(80); else if (/siv/.test(name)) n = Math.max(1, n);
      const p = bytes(n); const key = bytes(i.keyLength);
      let ivn = i.ivLength ?? 0; if (/gcm$/.test(name) && round > 3) ivn = 1 + rnd(40); if (/ccm/.test(name)) ivn = 7 + rnd(n < 60000 ? 7 : 5); if (/ocb/.test(name)) ivn = 1 + rnd(15);
      const iv = ivn ? bytes(ivn) : null;
      const o = {}; if (aead && (round & 1 || /ccm|ocb/.test(name))) o.authTagLength = /siv/.test(name) ? 16 : [16, 12, 8, 4][rnd(4)];
      if (/cts/.test(name)) o.ctsMode = [undefined, 'CS1', 'CS2', 'CS3'][rnd(4)]; if (/sm4-xts/.test(name)) o.xtsStandard = [undefined, 'GB', 'IEEE'][rnd(3)];
      const aad = aead && rnd(3) ? [['a', bytes(rnd(100)), /ccm/.test(name) ? n : undefined]] : []; if (aad.length && !/ccm/.test(name) && rnd(2)) aad.push(['a', bytes(rnd(40))]);
      const r = cipher(true, name, key, iv, o, [...aad, ...split(p, oneShot), ['f'], ...(aead ? [['t']] : [])]);
      const parts = r.slice(aad.length).map((h) => Buffer.from(h === '-' ? '' : h, 'hex')); const tag = aead ? parts.pop() : null; const z = Buffer.concat(parts);
      const dec = (z, tag) => cipher(false, name, key, iv, o, [...(aead ? [['T', tag]] : []), ...aad, ...split(z, oneShot), ['f']]);
      dec(z, tag); if (z.length) { const bad = Buffer.from(z); bad[rnd(bad.length)] ^= 1 << rnd(8); if (aead || /wrap/.test(name)) dec(bad, tag); }
      if (!aead && !oneShot) cipher(rnd(2) === 1, name, key, iv, o, [['p', false], ...split(p), ['f']]);
    }
  }
}

function cases() {
  const U = (n) => [['u', P(n)], ['f']]; const T = (e, n, k, iv, o, s) => cipher(!!e, n, k, iv, o, s);
  T(1, 'aes-128-cbc', K(15), K(16), {}, []); T(1, 'aes-128-cbc', K(16), K(15), {}, []); T(1, 'aes-128-cbc', K(16), null, {}, []); T(1, 'aes-128-ecb', K(16), K(16), {}, []); T(1, 'aes-129-cbc', K(16), K(16), {}, []); T(1, 'AES-128-CBC', K(16), K(16), {}, U(5));
  T(0, 'aes-128-cbc', K(16), K(16), {}, U(16)); T(0, 'aes-128-cbc', K(16), K(16), {}, U(17)); T(0, 'aes-128-cbc', K(16), K(16), {}, [['f']]); T(1, 'aes-128-cbc', K(16), K(16), {}, [['f'], ['f'], ['u', P(1)], ['p', true], ['t']]);
  for (const [n, ks] of [['aes-128-gcm', 16], ['chacha20-poly1305', 32], ['aes-128-ccm', 16], ['aes-128-ocb', 16], ['aes-128-gcm-siv', 16], ['aria-128-gcm', 16], ['sm4-ccm', 16]]) {
    T(1, n, K(ks), K(12), {}, [['a', P(5)], ['u', P(20)], ['f'], ['t'], ['t'], ['a', P(1)]]); T(1, n, K(ks), K(12), { authTagLength: 17 }, []); T(1, n, K(ks), K(12), { authTagLength: 3 }, []); T(1, n, K(ks), K(12), { authTagLength: 16 }, [['u', P(20)], ['u', P(20)], ['f'], ['t']]);
    T(1, n, K(ks), K(12), { authTagLength: 16 }, [['f'], ['t']]); T(1, n, K(ks), K(12), { authTagLength: 16 }, [['t'], ['a', P(5)]]); for (const l of [0, 1, 7, 13, 16]) T(1, n, K(ks), K(l), { authTagLength: 16 }, U(3)); T(1, n, K(ks), null, { authTagLength: 16 }, []);
    if (!/poly/.test(n)) T(0, n, K(ks), K(12), {}, U(20)); T(0, n, K(ks), K(12), { authTagLength: 16 }, [['T', P(16)], ...U(20)].slice(0, /siv/.test(n) ? 0 : 3)); T(0, n, K(ks), K(12), { authTagLength: 16 }, [['T', P(12)], ['T', P(17)], ['T', P(16)], ['T', P(16)]]);
    if (!/siv/.test(n)) T(0, n, K(ks), K(12), { authTagLength: 16 }, [['u', P(3)], ['T', P(16)], ['f']]);
  }
  for (const s of [0, 15, 16, 17]) { T(1, 'aes-128-xts', K(32), K(16), {}, U(s)); T(1, 'aes-128-cbc-cts', K(16), K(16), {}, U(s)); } T(1, 'aes-128-xts', Buffer.alloc(32, 1), K(16), {}, U(16)); T(1, 'aes-128-xts', K(32), K(16), { xtsStandard: 'IEEE' }, U(33)); T(1, 'aes-128-cbc', K(16), K(16), { ctsMode: 'CS3' }, U(33)); T(1, 'aes-128-xts', K(32), K(16), {}, [['u', P(16)], ['u', P(16)], ['f']]);
  for (const [n, k, iv] of [['aes128-wrap', 16, 8], ['aes256-wrap-pad', 32, 4], ['aes-128-wrap-inv', 16, 8]]) { for (const s of [0, 5, 8, 16]) T(1, n, K(k), K(iv), {}, U(s)); T(0, n, K(k), K(iv), {}, U(24)); T(1, n, K(k), K(iv + 1), {}, []); T(1, n, K(k), K(iv), {}, [['u', P(16)], ['u', P(16)], ['f']]); }
  T(1, 'des3-wrap', K(24), K(8), {}, []); T(1, 'des3-wrap', K(24), null, {}, U(7)); T(1, 'aes-128-ctr', K(16), Buffer.alloc(16, 255), {}, U(40)); T(1, 'chacha20', K(32), Buffer.alloc(16, 254), {}, U(200)); T(1, 'aes-256-gcm', K(32), K(128), {}, U(5)); T(1, 'aes-256-gcm', K(32), K(129), {}, U(5));
  T(1, 'aes-128-ccm', K(16), K(12), { authTagLength: 16 }, [['a', P(5), 21], ['u', P(20)], ['f']]); T(1, 'aes-128-ccm', K(16), K(13), { authTagLength: 16 }, [['u', Buffer.alloc(65536)]]); T(0, 'aes-128-ccm', K(16), K(12), { authTagLength: 16 }, [['a', P(5), 20], ...U(20)]);
  T(1, 'aes-128-cbc', K(16), K(16), {}, [['a', P(5)], ['t']]); T(0, 'aes-128-gcm', K(16), K(12), {}, [['T', P(13)], ['T', P(5)]]); T(0, 'aes-128-gcm', K(16), K(12), {}, [['T', P(5)]]); T(0, 'aes-128-gcm', K(16), K(12), {}, [['T', P(12)], ['f']]); T(1, 'aes-128-gcm', K(16), K(12), {}, [['a', P(5)], ['u', P(7)], ['a', P(5)], ['u', P(40)], ['f'], ['t']]);
  T(1, 'aes-256-siv', K(64), null, {}, [['a', P(5)], ['a', P(6)], ['u', P(20)], ['f'], ['t']]); T(1, 'aes-128-siv', K(32), Buffer.alloc(0), {}, [['u', P(20)], ['u', P(20)], ['f'], ['t']]); T(1, 'aes-128-siv', K(32), null, {}, [['f'], ['t']]);
  for (const x of c.getCiphers()) if (x !== 'aes-192-gcm-siv') for (const [k, v] of [[], [16], [undefined, 12], [undefined, 16], [undefined, 0], [undefined, 200]]) { const r = c.getCipherInfo(x, { keyLength: k, ivLength: v }); line('info', x, opt(k), opt(v), r ? [r.name, r.nid ?? 0, r.blockSize ?? 0, r.ivLength ?? 0, r.keyLength, r.mode].join() : 'none'); }
}
({ hashes, macs, kdfs, ciphers, cases })[process.argv[2]]();
