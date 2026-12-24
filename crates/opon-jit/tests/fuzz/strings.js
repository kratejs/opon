// Random work on strings that grow, are cut and joined, read and used as names, checked against a model: lists of code units that no
// string operation has touched. `strings.py` puts a line with `SEED` and `ROUNDS` before this. Prints the same in every engine and mode.
let r = SEED * 2654435761 >>> 0 || 1;
const rnd = n => { r ^= r << 13; r >>>= 0; r ^= r >>> 17; r ^= r << 5; r >>>= 0; return r % n; };
const pieces = ['a', 'bc', 'def', '\u00e9', 'x'.repeat(30), 'words, words ', '\u20ac', '\ud83d', '\ude00!', '0', '12', 'long piece of text that is a rope or a slice by itself'];
let checks = 0, h = 0, keep;
function units(s) { let k = 0; for (let i = 0; i < s.length; i++) k = (k * 31 + s.charCodeAt(i)) | 0; return k; }
// The model: a list of char codes.
const codes = s => { const a = []; for (let i = 0; i < s.length; i++) a.push(s.charCodeAt(i)); return a; };
const P = pieces.map(codes);
function same(s, m) {
    checks++;
    if (s.length !== m.length) throw new Error('length ' + s.length + ' ' + m.length + ' seed ' + SEED);
    const step = m.length > 400 ? 1 + rnd(7) : 1;
    for (let i = m.length - 1; i >= 0; i -= step) if (s.charCodeAt(i) !== m[i]) throw new Error('unit ' + i + ' of ' + m.length + ' seed ' + SEED);
}
const S = [['', []], ['start of a text that is long enough', codes('start of a text that is long enough')], ['', []], ['', []]];
for (let round = 0; round < ROUNDS; round++) {
    const k = rnd(S.length), [s, m] = S[k];
    switch (rnd(13)) {
        case 0: case 1: case 2: { // many pieces at once
            let t = s; const n = m.slice(), c = rnd(60), one = rnd(P.length);
            for (let i = 0; i < c; i++) { const p = rnd(3) ? one : rnd(P.length); t += pieces[p]; n.push(...P[p]); }
            S[k] = [t, n]; break; }
        case 3: { const p = rnd(P.length); S[k] = [pieces[p] + s, P[p].concat(m)]; break; }
        case 4: { const j = rnd(S.length); if (m.length + S[j][1].length < 6000) S[k] = [s + S[j][0], m.concat(S[j][1])]; break; }
        case 5: { const j = rnd(S.length); S[j] = [s, m]; break; } // two of one start
        case 6: { const a = rnd(m.length + 1), b = a + rnd(m.length - a + 1); S[rnd(S.length)] = [s.slice(a, b), m.slice(a, b)]; break; }
        case 7: { const a = rnd(m.length + 1); S[k] = [s.substring(a), m.slice(a)]; break; }
        case 8: { const o = {}; o[s] = 1; if (!(s in o)) throw new Error('key'); S[k] = [Object.keys(o)[0], m]; break; }
        case 9: for (let i = 0, n = rnd(300); i < n; i++) keep = [i, { i }]; break;
        case 10: if (S.length < 12) S.push([s, m]); else S.splice(rnd(S.length), 1); break;
        case 11: { const p = rnd(P.length); const a = s + pieces[p], b = s + '#'; same(a, m.concat(P[p])); same(b, m.concat([35])); S[k] = rnd(2) ? [a, m.concat(P[p])] : [b, m.concat([35])]; break; }
        case 12: same(s, m); h = (h * 7 + units(s)) | 0; break;
    }
    if (S[k] && S[k][1].length > 6000) S[k] = ['', []];
}
for (const [s, m] of S) { same(s, m); h = (h * 7 + units(s)) | 0; }
(typeof print === 'function' ? print : console.log)(SEED, checks, h);
