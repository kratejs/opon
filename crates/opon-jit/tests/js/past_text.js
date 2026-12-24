// A constant end after an int or a short string: what is written in eights before it must stay inside the cell.
const say = typeof print === 'function' ? print : console.log;
const int = (s, n) => `${s}${n};`, two = (s, t) => `${s}${t};`, none = (n, s) => `${n}abcdefg${s}`, mid = (s, n) => `${s}${n}.${n}`;
const keep = [], texts = []; for (let i = 0; i <= 24; i++) texts.push('abcdefghijklmnopqrstuvwxyz'.slice(0, i));
let h = 0; const add = s => { for (let i = 0; i < s.length; i++) h = (h * 31 + s.charCodeAt(i)) | 0; };
for (let r = 0; r < 60; r++) { keep.length = 0; for (let i = 0; i < 2000; i++) { const t = texts[i % 25]; keep.push(int(t, i % 10), two(t, texts[(i >> 3) % 9]), none(10 + i % 90, texts[(i >> 2) % 3]), mid(t, i % 7)); } for (const s of keep) add(s); }
say(h, keep.length, keep.slice(40, 60).join(' '));
