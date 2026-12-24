// Makes the cases for tests/x509_diff.rs: `node x509.cjs PART FIXTURES`.
'use strict';
const tls = require('node:tls'); const c = require('crypto'); const fs = require('fs'); const [, , part, dir] = process.argv;
const hex = (b) => b == null ? '~' : b.length ? Buffer.from(b).toString('hex') : '-';
const err = (e) => `!${e.name}|${e.code}|${e.message}`;
const attempt = (f) => { try { const r = f(); return r === undefined ? '~' : typeof r === 'string' ? r : JSON.stringify(r); } catch (e) { return err(e); } };
const line = (...f) => console.log(f.join('\t'));
const text = (s) => hex(Buffer.from(s, 'utf8'));
const all = () => ['keys', 'x509-escaping', 'x509-escaping/google', '.'].flatMap((d) => fs.readdirSync(`${dir}/${d}`).filter((f) => /pem|crt|cert/.test(f)).map((f) => `${dir}/${d}/${f}`)).filter((f) => fs.statSync(f).isFile());
function describe(x) {
  const l = x.toLegacyObject(); const o = [];
  for (const k of ['subject', 'issuer', 'subjectAltName', 'infoAccess', 'validFrom', 'validTo', 'serialNumber', 'signatureAlgorithm', 'signatureAlgorithmOid', 'ca', 'keyUsage', 'fingerprint', 'fingerprint256', 'fingerprint512']) o.push(attempt(() => x[k]));
  o.push(String(x.validFromDate.getTime()), String(x.validToDate.getTime()), x.toString(), attempt(() => hex(x.publicKey.export({ format: 'der', type: 'spki' }))));
  o.push([l.modulus, l.bits, l.exponent, l.pubkey && hex(l.pubkey), l.asn1Curve, l.nistCurve].map((v) => v ?? '~').join());
  return o.map(text).join(',');
}
function certificates() {
  const certs = [];
  for (const f of all()) { const b = fs.readFileSync(f); line('cert', hex(b), attempt(() => describe(new c.X509Certificate(b)))); try { const x = new c.X509Certificate(b); certs.push(x); line('cert', hex(x.raw), describe(x)); } catch { /* Not one. */ } }
  for (const b of ['garbage', '', '-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----']) line('cert', text(b), attempt(() => describe(new c.X509Certificate(b))));
  for (const a of certs) for (const b of certs) if (a.issuer === b.subject || Math.abs(certs.indexOf(a) - certs.indexOf(b)) < 2) line('issued', hex(a.raw), hex(b.raw), `${a.checkIssued(b)},${attempt(() => a.verify(b.publicKey))}`);
}
function hosts() {
  const names = ['*.example.com', 'f*.example.com', '*f.example.com', 'a.example.com', '*.com', 'xn--*.example.com', '*.*.example.com', 'www.*.com', '*.EXAMPLE.com', 'ex*mple.example.com', '*', '.example.com', 'example.com', '*.a-.com', 'mail@example.com'];
  const hs = ['a.example.com', 'A.Example.COM', 'foo.example.com', 'f.example.com', 'of.example.com', 'a.b.example.com', 'example.com', '.example.com', 'x.com', 'xn--abc.example.com', 'www.x.com', '*.example.com', 'exAmple.example.com', '', '.', 'a.a-.com', 'mail@example.com', 'mail@EXAMPLE.com', 'Mail@example.com'];
  for (const n of names) for (const san of [true, false]) {
    const x = make({ cn: n, san: san && [[0x82, Buffer.from(n)], [0x81, Buffer.from(n)]] });
    for (const h of hs) for (const [f, o] of [[0, {}], [1, { subject: 'always' }], [0x20, { subject: 'never' }], [2, { wildcards: false }], [4, { partialWildcards: false }], [8, { multiLabelWildcards: true }], [0x10, { singleLabelSubdomains: true }]]) line('host', hex(x.raw), text(h), f, attempt(() => x.checkHost(h, o)), attempt(() => x.checkEmail(h, o)));
  }
  const x = make({ cn: 'a', san: [[0x87, Buffer.from([1, 2, 3, 4])], [0x87, Buffer.from('20010db8000000000000000000000001', 'hex')]] });
  for (const ip of ['1.2.3.4', '1.2.3.5', '2001:db8::1', '2001:DB8:0::1', '::ffff:1.2.3.4', 'nope', '1.2.3', '::', '1.2.3.4 ']) line('ip', hex(x.raw), text(ip), attempt(() => x.checkIP(ip)));
}
// A small certificate maker, for what openssl would not write.
const tlv = (t, ...b) => { const x = Buffer.concat(b); const n = x.length; return Buffer.concat([Buffer.from(n < 128 ? [t, n] : n < 256 ? [t, 0x81, n] : [t, 0x82, n >> 8, n & 255]), x]); };
const oid = (s) => { const [a, b, ...r] = s.split('.').map(Number); return tlv(6, Buffer.from([a * 40 + b, ...r.flatMap((n) => { const o = [n & 127]; while (n > 127) { n = Math.floor(n / 128); o.unshift(n & 127 | 128); } return o; })])); };
const key = c.createPrivateKey(fs.readFileSync(`${dir}/keys/ec_p256_private.pem`)); const spki = c.createPublicKey(key).export({ format: 'der', type: 'spki' });
function make({ cn = 'x', cnTag = 0x0c, san, from = tlv(0x17, Buffer.from('220101000000Z')), to = tlv(0x17, Buffer.from('490101000000Z')), serial = Buffer.from([1]), exts = [], name }) {
  const n = name ?? tlv(0x30, tlv(0x31, tlv(0x30, oid('2.5.4.3'), tlv(cnTag, Buffer.from(cn))))); const alg = tlv(0x30, oid('1.2.840.10045.4.3.2'));
  if (san) exts = [...exts, tlv(0x30, oid('2.5.29.17'), tlv(4, tlv(0x30, ...san.map(([t, b]) => tlv(t, b)))))];
  const tbs = tlv(0x30, tlv(0xa0, tlv(2, Buffer.from([2]))), tlv(2, serial), alg, n, tlv(0x30, from, to), n, spki, ...(exts.length ? [tlv(0xa3, tlv(0x30, ...exts))] : []));
  return new c.X509Certificate(tlv(0x30, tbs, alg, tlv(3, Buffer.from([0]), c.sign('sha256', tbs, key))));
}
function odd() {
  const show = (o) => { let x; try { x = make(o); } catch (e) { return; } line('cert', hex(x.raw), describe(x)); };
  for (const s of ['00', '7f', 'ff', '80', '0080', 'ff00', '00ffffffffffffffffffffffffffffffffffffffff', '8000000000']) show({ serial: Buffer.from(s, 'hex') });
  for (const [t, s] of [[0x17, '491231235959Z'], [0x17, '500101000000Z'], [0x18, '20500101000000Z'], [0x18, '19500101000000Z'], [0x18, '99991231235959Z'], [0x17, '220229000000Z'], [0x17, '200229000000Z'], [0x17, '2201010000Z'], [0x18, '20220101000000'], [0x18, '00010101000000Z'], [0x17, '221301000000Z']]) show({ from: tlv(t, Buffer.from(s)) });
  for (const cn of ['a,b', ' lead', '#x', 'trail ', 'a+b="c"<>;\\', 'tab\t\x7f\x01', 'ünï', '日本', "it's", '']) { show({ cn }); show({ cn, san: [[0x82, Buffer.from(cn)], [0x86, Buffer.from(cn)], [0xa4, tlv(0x30, tlv(0x31, tlv(0x30, oid('2.5.4.10'), tlv(0x0c, Buffer.from(cn))), tlv(0x30, oid('1.2.3.4'), tlv(0x0c, Buffer.from(cn)))))]] }); }
  show({ cn: Buffer.from('00410042', 'hex'), cnTag: 0x1e }); show({ cn: Buffer.from('e9e8', 'hex'), cnTag: 0x14 }); show({ cn: Buffer.from('0000004100000042', 'hex'), cnTag: 0x1c });
  const attr = (o, v) => tlv(0x31, tlv(0x30, oid(o), tlv(0x0c, Buffer.from(v))));
  show({ name: tlv(0x30, ...['2.5.4.3', '2.5.4.4', '2.5.4.5', '2.5.4.6', '2.5.4.7', '2.5.4.8', '2.5.4.9', '2.5.4.10', '2.5.4.11', '2.5.4.12', '2.5.4.13', '2.5.4.15', '2.5.4.17', '2.5.4.20', '2.5.4.41', '2.5.4.42', '2.5.4.43', '2.5.4.44', '2.5.4.45', '2.5.4.46', '2.5.4.65', '2.5.4.97', '1.2.840.113549.1.9.1', '1.2.840.113549.1.9.2', '1.2.840.113549.1.9.8', '0.9.2342.19200300.100.1.1', '0.9.2342.19200300.100.1.25', '1.3.6.1.4.1.311.60.2.1.1', '1.3.6.1.4.1.311.60.2.1.2', '1.3.6.1.4.1.311.60.2.1.3', '1.2.3.4.5'].map((o, i) => attr(o, `v${i}`))) }); show({ name: tlv(0x30) });
  const bc = (...b) => tlv(0x30, oid('2.5.29.19'), tlv(4, tlv(0x30, ...b))); const ku = (h) => tlv(0x30, oid('2.5.29.15'), tlv(4, tlv(3, Buffer.from(h, 'hex')))); const T = tlv(1, Buffer.from([255]));
  for (const e of [[bc()], [bc(T)], [bc(T), ku('0204')], [bc(T), ku('0106')], [bc(T), ku('0780')], [bc(T, tlv(2, Buffer.from([3])))], [ku('0204')], [tlv(0x30, oid('2.5.29.37'), tlv(4, tlv(0x30, oid('1.3.6.1.5.5.7.3.1'), oid('2.5.29.37.0'))))]]) show({ exts: e });
  show({ san: [[0xa0, Buffer.concat([oid('1.3.6.1.4.1.311.20.2.3'), tlv(0xa0, tlv(0x0c, Buffer.from('me@x')))])], [0xa3, tlv(0x30)], [0xa5, tlv(0xa1, tlv(0x0c, Buffer.from('p')))], [0x88, oid('1.2.3').subarray(2)]] });
  for (const f of fs.readdirSync(`${dir}/keys`).filter((f) => /p12$|pfx$/.test(f))) for (const p of ['sample', 'password', '', undefined]) line('p12', hex(fs.readFileSync(`${dir}/keys/${f}`)), p === undefined ? '~' : text(p), f, attempt(() => { tls.createSecureContext({ pfx: fs.readFileSync(`${dir}/keys/${f}`), passphrase: p }); return 'ok'; }));
  for (const f of fs.readdirSync(dir).filter((f) => /spkac/.test(f))) { const b = fs.readFileSync(`${dir}/${f}`); for (const x of [b, b.subarray(0, 40), Buffer.concat([b.subarray(0, 60), Buffer.from('AAAA'), b.subarray(64)])]) line('spkac', hex(x), attempt(() => [c.Certificate.verifySpkac(x), hex(c.Certificate.exportPublicKey(x)), hex(c.Certificate.exportChallenge(x))].join())); }
}
function groups() {
  const sp = Buffer.from(c.generatePrimeSync(512, { safe: true })); const pr = Buffer.from(c.generatePrimeSync(512)); const P = (n) => c.getDiffieHellman(n).getPrime();
  for (const [p, g] of [[sp, 2], [sp, 3], [sp, 5], [pr, 2], [P('modp14'), 2], [P('modp14'), 5], [P('modp1'), 2], [Buffer.from([23]), 5], [Buffer.alloc(64, 255), 2], [Buffer.alloc(64, 254), 2], [Buffer.from(c.generatePrimeSync(1024)), 2], [Buffer.from([0xab]), 1]]) line('dhcheck', hex(p), g, attempt(() => c.createDiffieHellman(Buffer.from(p), g).verifyError));
  for (const n of ['modp1', 'modp2', 'modp5', 'modp14', 'MODP15']) { const d = c.getDiffieHellman(n); const k = c.randomBytes(30); const e = c.createDiffieHellman(d.getPrime(), 2); e.setPrivateKey(k); for (const peer of [Buffer.from([5]), c.randomBytes(60), Buffer.alloc(0), Buffer.from([1]), d.getPrime()]) line('dhnamed', n, hex(k), hex(peer), hex(e.generateKeys()), attempt(() => hex(e.computeSecret(peer)))); }
  for (const n of [0n, 1n, 2n, 3n, 4n, 9n, 561n, 7919n, 2n ** 61n - 1n, 2n ** 127n - 1n, 2n ** 128n - 1n, 2n ** 521n - 1n, 3215031751n, 3825123056546413051n]) line('prime', hex(Buffer.from(n.toString(16).padStart(n.toString(16).length + n.toString(16).length % 2, '0'), 'hex')), String(c.checkPrimeSync(n)));
  for (let i = 0; i < 20; i++) { const b = c.randomBytes(8); b[7] |= 1; line('prime', hex(b), String(c.checkPrimeSync(b))); }
}
({ certificates, hosts, odd, groups })[part]();
