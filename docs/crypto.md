# Cryptography, TLS and compression

`crates/opon-node-crypto` is what Node takes from OpenSSL, zlib, brotli and
zstd, in Rust alone: nothing in its dependency tree compiles C or assembly. It
does not know the engine; `crates/opon-node` puts it behind the bindings
`crypto`, `tls_wrap` and `zlib`.

| module | contents |
|---|---|
| `hash`, `mac`, `kdf`, `sponge` | hashes by OpenSSL's names, HMAC, CMAC, GMAC, KMAC, Poly1305, SipHash, BLAKE2 MACs, PBKDF2, HKDF, scrypt, Argon2 |
| `cipher`, `modes`, `ghash`, `block` | `createCipheriv()`: state and errors in the first, modes in the second |
| `keys` | key objects: `rsa`, `modp` (DSA, DH, primes), `ec`, `cfrg` (Ed/X25519, Ed/X448), `pqc`; `format` (DER, PEM), `jwk`, `pbe` (passphrases); `ops` (sign, encrypt, agree, encapsulate) |
| `x509` | certificates as Node shows and checks them, SPKAC, PKCS #12 |
| `tls` | `provider` for rustls, `verify` (chains), `context`, `session` |
| `compress` | deflate, gzip, brotli, zstd, with Node's streaming and errors |
| `asn1`, `pem`, `random`, `error` | |

Without the crate's feature `crypto` only `compress` is left; the feature
`crypto` of `opon-node` and `opon-cli`, on by default, turns it on.

## The bindings

In `crates/opon-node/src/bindings`: `zlib.rs`, `crypto/` (its `mod.rs` lists the
files) and `tls_wrap.rs`.

- Work on other threads gets copies and never sees memory that JavaScript has.
  Results are written back only if the buffer still has room for them.
- `crypto/job.rs` runs all `*Job` classes: a constructor reads the arguments and
  makes a closure that knows no engine. WebCrypto's promises are fulfilled
  without looking for `then`, so no prototype can catch a key.
- `KeyObject`, `CryptoKey` and `X509Certificate` go to other threads and through
  `structuredClone` as `messaging::Part`.
- A `TLSWrap` is a `stream::Stream` that listens to the stream below it, whatever
  that is.
- What cannot be done says so: engines and providers, FIPS mode, `pskCallback`,
  `getFinished()`, compressed certificates and callbacks for ticket keys throw;
  `setMaxSendFragment()` returns false.

`error::Ossl` rebuilds OpenSSL's errors from library and reason numbers, as
programs look at their codes and texts.

## Judging it

`tests/*_diff.rs` ask the `node` on PATH (24.22.2, OpenSSL 3.5.9) and compare
results and errors; without a `node` they pass. `NODE_FIXTURES` and
`NODE_TEST_FIXTURES` name Node's `test/fixtures/keys` and `test/fixtures`.

| test | cases | differences |
|---|---|---|
| `symmetric_diff`: hashes, MACs, key derivation, ciphers | 9298 | 0 |
| `keys_diff`: formats, signatures, encryption, agreement | 2712, and 501 that node checks | 0 |
| `x509_diff`: certificates, names, SPKAC, PKCS #12, DH groups, primes | 6004 | 0 |
| `zlib_diff`: decompression; node reading what is compressed here | 1200; 560 | 0 |
| `tls`: sessions with each other and with node as either side | 9 tests | |

## Where it differs from Node on purpose

- Decrypting ChaCha20-Poly1305 without `setAuthTag()` fails in `final()`, as
  Node's documentation says. Node itself lets it pass.
- GCM-SIV, SIV and CCM give out no plaintext before the tag is checked. Node
  gives out that of GCM-SIV.
- ChaCha20 stops at the end of its counter instead of starting over.

## What is missing

- `aes-192-gcm-siv`, which no standard has; X9.31 padding; engines and
  providers; FIPS mode.
- Curves other than P-192 to P-521, secp256k1 and brainpool P256 and P384.
  `getCurves()` lists what there is.
- TLS before 1.2, and in 1.2 all suites without both ECDHE and authenticated
  encryption; CCM suites; DHE groups; renegotiation (always refused).
- `createPrivateKey(url)` for anything but files.
- `enableTrace` does nothing, and `dhparam` is not used, as there are no suites
  for it.
- With rustls impossible: pre-shared keys (`pskCallback`), `getFinished()`,
  `getPeerFinished()`, and sessions that outlive the process: what
  `getSession()` returns is a name for one kept in memory.

## How much to trust it

OpenSSL has had decades of attacks and paid audits. This has not. In detail:

- **Primitives** come from crates that many use. Audited at some time were
  `curve25519-dalek`, RustCrypto's `aes-gcm`, `chacha20poly1305` and `k256`
  (earlier versions), `rustls` and `zlib-rs`. Not audited: `rsa`, `dsa`, the NIST
  curves but in part, Ed448 and X448 (whose authors say so), ML-KEM, ML-DSA,
  SLH-DSA, SM3, SM4, ARIA, Camellia.
- **RSA** private operations are blinded, checked and meant to take constant
  time since `rsa` 0.10, which closed the "Marvin" attack (RUSTSEC-2023-0071).
  Bad PKCS #1 v1.5 padding gives made-up plaintext, the same as OpenSSL's.
  OpenSSL's assembly has been measured far more than this. For new uses prefer
  OAEP, or X25519.
- **AES** uses the processor's instructions if it has them, and otherwise
  bit-sliced code without tables. Triple DES, SM4, Camellia and ARIA use tables
  and can leak through caches; they are here for old data.
- **Written here** are thin things over those crates: CCM, OCB, XTS, ciphertext
  stealing, key wrapping, CFB1, OAEP and PSS encoding, Ed25519ctx, the KMAC and
  TurboSHAKE sponge, RFC 9180's DHKEM; the parsers for DER, PEM, X.509 and
  PKCS #12, which have no unsafe code; and the rules for certificate chains.
- **Certificate chains** follow OpenSSL's rules and codes. If a chain ends in
  one of Mozilla's roots, `rustls-webpki` must accept it as well, so for the
  public web a mistake here alone lets nobody in. With `ca`, only the rules here
  decide. Verification is on by default. Signatures of the handshake are always
  checked, `rejectUnauthorized` or not.
- The parsers have not been fuzzed yet, nor has speed been measured.

## Crates and why

Age, users, publisher, unsafe code, build scripts and advisories of each were
looked at in December 2026. All known advisories are fixed in the versions used.

- **RustCrypto** for primitives; **dalek** for Curve25519.
- **rustls** for the protocol with a provider of our own. `rustls-rustcrypto` is
  a preview that warns against its use; `graviola` is largely assembly inside
  Rust; `ring` and `aws-lc-rs` compile C and assembly.
- **libz-rs-sys** on **zlib-rs** (Trifecta Tech Foundation): zlib's own interface,
  hence the same behaviour. **brotli** (Dropbox).
- **zstd**: no crate would do as it is. `ruzstd`, the established one, decodes
  well but holds output back until a window of it has gathered; so its block
  decoder is copied into `compress/ruzstd` (MIT licence) with a history buffer
  that has no unsafe code. Its encoder has one level and panics on some input;
  the encoder here is our own, of about 900 lines of safe code whose output is
  tested against libzstd. `structured-zstd`, `oxiarc-zstd` and `zstd-pure-rs` are
  less than a year old with few users, and the two that were tried failed tests.
- **rust-argon2** rather than RustCrypto's `argon2`, which takes 32 bytes of
  associated data at most.
- **webpki-root-certs** (rustls) for Mozilla's roots as whole certificates.

When updating: `rsa`, `rustls`, `rustls-webpki` and `ruzstd` have had
advisories; compare the copied decoder with new releases of the last.
