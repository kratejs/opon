// `node keys.cjs make FIXTURES PART` makes the cases for tests/keys_diff.rs; `check` answers lines
// that were made there: an operation, keys and data, for which node says whether they are right.
'use strict';
const c = require('crypto'); const fs = require('fs');
const hex = (b) => b == null ? '~' : b.length ? Buffer.from(b).toString('hex') : '-';
const un = (s) => s === '~' ? undefined : Buffer.from(s === '-' ? '' : s, 'hex');
const err = (e) => `!${e.name}|${e.code}|${e.message}`;
const attempt = (f) => { try { const r = f(); return typeof r === 'string' ? r : typeof r === 'boolean' ? String(r) : hex(r); } catch (e) { return err(e); } };
const line = (...f) => console.log(f.join('\t'));
const D = Buffer.from('some data to sign');
const der = (k) => hex(k.export({ format: 'der', type: k.type === 'private' ? 'pkcs8' : 'spki' }));
const det = (k) => JSON.stringify(k.asymmetricKeyDetails, (_, v) => typeof v === 'bigint' ? v.toString(16) : v);
const g = (t, o) => c.generateKeyPairSync(t, o);

function describe(k) {
  const r = [k.asymmetricKeyType, det(k), der(k), attempt(() => JSON.stringify(k.export({ format: 'jwk' })))];
  if (k.type === 'public') r.push(attempt(() => k.export({ format: 'der', type: 'pkcs1' })), attempt(() => k.export({ format: 'raw-public' })), attempt(() => k.asymmetricKeyType === 'ec' ? k.export({ format: 'raw-public', type: 'compressed' }) : 'x'));
  else r.push(attempt(() => k.export({ format: 'der', type: 'pkcs1' })), attempt(() => k.export({ format: 'der', type: 'sec1' })), attempt(() => k.export({ format: 'raw-private' })), attempt(() => k.export({ format: 'raw-seed' })));
  return r.join('\x01');
}
function fixtures(dir) {
  const pass = { rsa_private_encrypted: 'password', dsa_private_encrypted: 'password', dsa_private_encrypted_1025: 'secret', ml_dsa_44_private_encrypted: 'password', ml_kem_768_private_encrypted: 'password' };
  for (const f of fs.readdirSync(dir).filter((f) => /\.pem$/.test(f)).sort()) {
    const text = fs.readFileSync(dir + '/' + f); if (/CRL|REQUEST/.test(text)) continue;
    for (const p of [undefined, pass[f.slice(0, -4)] ?? 'password', 'wrong']) for (const [w, make] of [['pub', c.createPublicKey], ['priv', c.createPrivateKey]]) {
      if (p !== undefined && !/ENCRYPTED/.test(text)) continue;
      line('pem', w, hex(text), hex(p && Buffer.from(p)), attempt(() => describe(make({ key: text, passphrase: p }))), f);
    }
  }
}
const kinds = [['rsa', { modulusLength: 1024 }], ['rsa', { modulusLength: 1536, publicExponent: 3 }], ['rsa-pss', { modulusLength: 1024, hashAlgorithm: 'sha256', mgf1HashAlgorithm: 'sha512', saltLength: 20 }], ['rsa-pss', { modulusLength: 1024 }], ['rsa-pss', { modulusLength: 1024, hashAlgorithm: 'sha1', mgf1HashAlgorithm: 'sha1', saltLength: 5 }], ['dsa', { modulusLength: 1024, divisorLength: 160 }], ['dh', { group: 'modp5' }], ['ed25519'], ['ed448'], ['x25519'], ['x448'],
  ...['P-192', 'P-224', 'P-256', 'P-384', 'P-521', 'secp256k1', 'brainpoolP256r1', 'brainpoolP256t1', 'brainpoolP384r1', 'brainpoolP384t1'].flatMap((n) => [['ec', { namedCurve: n }], ['ec', { namedCurve: n, paramEncoding: 'explicit' }]]), ['ml-kem-512'], ['ml-kem-768'], ['ml-kem-1024'], ['ml-dsa-44'], ['ml-dsa-65'], ['ml-dsa-87'], ['slh-dsa-sha2-128f'], ['slh-dsa-shake-128f']];
function formats() {
  for (const [t, o] of kinds) {
    const { publicKey, privateKey } = g(t, o);
    line('der', 'pub', 'spki', der(publicKey), '~', describe(publicKey)); line('der', 'priv', 'pkcs8', der(privateKey), '~', describe(privateKey));
    for (const [w, k] of [['pub', publicKey], ['priv', privateKey]]) { const j = attempt(() => JSON.stringify(k.export({ format: 'jwk' }))); if (j[0] === '{') line('jwk', j, describe((w === 'pub' ? c.createPublicKey : c.createPrivateKey)({ key: JSON.parse(j), format: 'jwk' }))); }
    if (t === 'ec') line('der', 'priv', 'sec1', hex(privateKey.export({ format: 'der', type: 'sec1' })), '~', describe(privateKey));
    if (t === 'rsa') line('der', 'priv', 'pkcs1', hex(privateKey.export({ format: 'der', type: 'pkcs1' })), '~', describe(privateKey));
    for (const cipher of ['aes-256-cbc', 'des-ede3-cbc', 'aes-128-cbc']) line('der', 'priv', 'pkcs8', hex(privateKey.export({ format: 'der', type: 'pkcs8', cipher, passphrase: 'pw' })), hex(Buffer.from('pw')), describe(privateKey));
    if (t === 'rsa' || t === 'ec') line('pem', 'priv', hex(Buffer.from(privateKey.export({ format: 'pem', type: t === 'ec' ? 'sec1' : 'pkcs1', cipher: 'aes-192-cbc', passphrase: 'pw' }))), hex(Buffer.from('pw')), describe(privateKey), t);
  }
  for (const [w, make] of [['pub', c.createPublicKey], ['priv', c.createPrivateKey]]) for (const b of ['garbage', '', '-----BEGIN PUBLIC KEY-----\nAAAA\n-----END PUBLIC KEY-----', '-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----', '-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----']) line('pem', w, hex(Buffer.from(b)), '~', attempt(() => describe(make(b))), 'bad');
  for (const j of [{ kty: 'nope' }, { kty: 'EC', crv: 'P-256', x: 'AA' }, { kty: 'EC', crv: 'nope', x: 'AA', y: 'AA' }, { kty: 'OKP', crv: 'nope', x: 'AA' }, { kty: 'RSA', n: 'AA' }, { kty: 'AKP', alg: 'ML-DSA-44', pub: 'AA' }, { kty: 'AKP', alg: 'nope', pub: 'AA' }, {}, { kty: 'OKP', crv: 'Ed25519', x: 'AA' }]) line('jwk', JSON.stringify(j), attempt(() => describe(c.createPublicKey({ key: j, format: 'jwk' }))));
}
function signing() {
  const S = c.constants; const one = (k, md, o, data = D) => {
    const f = [md ?? '~', o.padding ?? '~', o.saltLength ?? '~', o.dsaEncoding === 'ieee-p1363' ? 1 : 0, hex(o.context)];
    const s = attempt(() => c.sign(md, data, { key: k.privateKey, ...o }));
    line('sign', der(k.privateKey), der(k.publicKey), ...f, hex(data), s[0] === '!' ? s : 'ok');
    if (s[0] !== '!') { line('verify', der(k.publicKey), ...f, hex(data), s, 'true'); const b = un(s); b[b.length >> 1] ^= 1; line('verify', der(k.publicKey), ...f, hex(data), hex(b), attempt(() => c.verify(md, data, { key: k.publicKey, ...o }, b))); line('verify', der(k.publicKey), ...f, '00', s, 'false'); }
  };
  const rsa = g('rsa', { modulusLength: 1024 }); const odd = g('rsa', { modulusLength: 1025 }); const r512 = g('rsa', { modulusLength: 512 });
  for (const md of [...['md5', 'sha1', 'sha224', 'sha256', 'sha384', 'sha512', 'sha512-256', 'sha3-256', 'ripemd160', 'sm3', 'md5-sha1', 'shake128', 'blake2b512', 'keccak-256'], null]) { one(rsa, md, {}); one(rsa, md, { padding: 6 }); one(odd, md, { padding: 6, saltLength: 5 }); }
  for (const saltLength of [-1, -2, 0, 20, 94, 95, 200]) { one(rsa, 'sha256', { padding: 6, saltLength }); one(odd, 'sha256', { padding: 6, saltLength }); }
  for (const padding of [3, 4]) one(rsa, 'sha256', { padding }); one(r512, 'sha512', {}); one(r512, 'sha512', { padding: 6 }); one(rsa, 'sha256', { context: K(1) });
  for (const o of [{ hashAlgorithm: 'sha256', mgf1HashAlgorithm: 'sha1', saltLength: 20 }, {}]) { const p = g('rsa-pss', { modulusLength: 1024, ...o }); for (const x of [['sha256', {}], ['sha1', {}], [null, {}], ['sha256', { saltLength: 10 }], ['sha256', { saltLength: 30 }], ['sha256', { padding: 1 }]]) one(p, ...x); }
  for (const [t, o] of kinds.filter(([t]) => /ec|dsa|ed|ml|slh|x25519|^dh/.test(t))) {
    const k = g(t, o); const named = /^(ed|x|ml|slh)/.test(t); one(k, null, {});
    if (named) { one(k, 'sha256', {}); one(k, null, { context: K(3) }); one(k, null, { context: K(256) }); one(k, null, {}, Buffer.alloc(0)); } else for (const md of ['sha1', 'sha256', 'sha512', 'shake256', 'keccak-256', 'blake2b512']) { one(k, md, {}); one(k, md, { dsaEncoding: 'ieee-p1363' }); }
  }
}
const K = (n) => Buffer.from(Array.from({ length: n }, (_, i) => i + 1));
function using() {
  const rsa = g('rsa', { modulusLength: 1024 }); const odd = g('rsa', { modulusLength: 1031 }); const small = g('rsa', { modulusLength: 512 }); const pss = g('rsa-pss', { modulusLength: 1024 }); const ec = g('ec', { namedCurve: 'P-256' });
  const enc = (k, o, d) => { const f = [o.padding ?? 4, o.oaepHash ?? '~', o.mgf1Hash ?? '~', hex(o.oaepLabel)]; const z = attempt(() => c.publicEncrypt({ key: k.publicKey, ...o }, d)); line('encrypt', der(k.privateKey), der(k.publicKey), ...f, hex(d), z[0] === '!' ? z : 'ok'); if (z[0] !== '!') line('decrypt', der(k.privateKey), ...f, z, hex(d)); };
  for (const k of [rsa, odd, small, pss, ec]) for (const o of [{}, { padding: 1 }, { padding: 3 }, { oaepHash: 'sha256' }, { oaepHash: 'sha256', mgf1Hash: 'sha512', oaepLabel: K(7) }, { oaepHash: 'nope' }]) for (const n of [0, 1, 20, 53, 62, 64, 86, 87, 117, 118, 128, 129]) enc(k, o, K(n));
  for (const k of [rsa, odd]) for (let i = 0; i < 25; i++) for (const padding of [1, 4]) { const z = Buffer.concat([Buffer.alloc(1), c.randomBytes((k === rsa ? 128 : 129) - 1)]); line('decrypt', der(k.privateKey), padding, '~', '~', '~', hex(z), attempt(() => c.privateDecrypt({ key: k.privateKey, padding }, z))); }
  for (const n of [0, 10, 127, 129, 200]) for (const padding of [1, 3, 4]) line('decrypt', der(rsa.privateKey), padding, '~', '~', '~', hex(K(n)), attempt(() => c.privateDecrypt({ key: rsa.privateKey, padding }, K(n))));
  for (const k of [rsa, odd, ec]) for (const padding of [1, 3, 4]) for (const n of [0, 5, 117, 118, 128, 129]) { const z = attempt(() => c.privateEncrypt({ key: k.privateKey, padding }, K(n))); line('privenc', der(k.privateKey), padding, hex(K(n)), z); line('pubdec', der(k.publicKey), padding, z[0] === '!' ? hex(K(n)) : z, attempt(() => c.publicDecrypt({ key: k.publicKey, padding }, z[0] === '!' ? K(n) : un(z)))); }
  const all = [...kinds.filter(([t]) => /^(ec|x|dh)/.test(t)), ['dh', { group: 'modp14' }], ['rsa', { modulusLength: 1024 }], ['ed25519']].map(([t, o]) => [g(t, o), g(t, o)]);
  for (const [a, b] of all) line('dh', der(a.privateKey), der(b.publicKey), attempt(() => c.diffieHellman({ privateKey: a.privateKey, publicKey: b.publicKey })));
  for (let i = 1; i < all.length; i++) line('dh', der(all[i][0].privateKey), der(all[i - 1][0].publicKey), attempt(() => c.diffieHellman({ privateKey: all[i][0].privateKey, publicKey: all[i - 1][0].publicKey })));
  for (const [t, o] of kinds.filter(([t, o]) => /^(ml-kem|x|rsa$|ec|ed)/.test(t) && !/brain|k1|192|224/.test(o?.namedCurve))) { const k = g(t, o); const z = attempt(() => { const r = c.encapsulate(k.publicKey); return hex(r.sharedKey) + '/' + hex(r.ciphertext); }); line('encap', der(k.privateKey), der(k.publicKey), z[0] === '!' ? z : 'ok'); if (z[0] !== '!') { const [s, ct] = z.split('/'); line('decap', der(k.privateKey), ct, s); line('decap', der(k.privateKey), hex(un(ct).subarray(1)), attempt(() => c.decapsulate(k.privateKey, un(ct).subarray(1)))); } }
}
if (process.argv[2] === 'make') ({ fixtures, formats, signing, using })[process.argv[4]](process.argv[3]); else {
  let n = 0; let bad = 0; const pub = (h) => c.createPublicKey({ key: un(h), format: 'der', type: 'spki' }); const priv = (h) => c.createPrivateKey({ key: un(h), format: 'der', type: 'pkcs8' });
  const ops = {
    signed: (k, md, pad, sl, enc, ctx, data, sig) => c.verify(md === '~' ? null : md, un(data), { key: pub(k), padding: pad === '~' ? undefined : +pad, saltLength: sl === '~' ? undefined : +sl, dsaEncoding: +enc ? 'ieee-p1363' : 'der', context: un(ctx) }, un(sig)),
    encrypted: (k, pad, h, m, l, data, z) => c.privateDecrypt({ key: priv(k), padding: +pad, oaepHash: h === '~' ? undefined : h, mgf1Hash: m === '~' ? undefined : m, oaepLabel: un(l) }, un(z)).equals(un(data)),
    encapsulated: (k, secret, z) => c.decapsulate(priv(k), un(z)).equals(un(secret)),
    pair: (k, p) => { const a = priv(k); if (!c.createPublicKey(a).equals(pub(p))) return false; if (a.asymmetricKeyType === 'rsa') c.publicDecrypt(pub(p), c.privateEncrypt(a, D)); return true; },
    locked: (p, w, k) => c.createPrivateKey({ key: un(p), passphrase: un(w) }).equals(priv(k)),
  };
  for (const l of fs.readFileSync(0, 'latin1').split('\n')) { if (!l) continue; n++; const [op, ...f] = l.split('\t'); let r; try { r = ops[op](...f); } catch (e) { r = e.message; } if (r !== true) { bad++; console.log(op, f.map((x) => x.slice(0, 40)).join(' '), r); } }
  console.log(`checked ${n} bad ${bad}`);
}
