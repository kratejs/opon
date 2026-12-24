// The number -1 is one value for a whole function: what is learned about the last place of an array that is popped empty must not be believed of it elsewhere.
const say = typeof print === 'function' ? print : console.log;
const S = ['hello world, this is long enough', 'abcdefghij', 'x'], N = 4000;
const fs = [
  function (s, k) { const a = [s]; a.pop(); if (k) a.pop(); return s.slice(-1); },
  function (s, k) { const a = [s]; a.pop(); if (k) a.pop(); return s.slice(-3, -1); },
  function (s, k) { const a = [s, s]; a.pop(); a.pop(); if (k) a.pop(); return s.substring(-1, 2) + a.length; },
  function (s, k) { const a = []; if (k) a.pop(); a.push(s); return a.at(-1) + a[-1] + s.at(-1) + s.charAt(-1) + s.charCodeAt(-1); },
  function (s, k) { const a = [s]; a.pop(); if (k) a.pop(); let r = 0; for (let i = 3; i > -1; i--) r += s.indexOf('l', i) + i; return r + Math.max(-1, a.length - 5) + (a.length - 1 < 0); },
  function (s, k) { const a = [1, 2, 3], b = [s]; b.pop(); if (k) b.pop(); a[-1] = 7; const r = a[-1] + '' + a.length + (-1 in a); delete a[-1]; return r + a[-1]; },
  function (s, k) { const a = [s]; a.push(k); a.push(2); a.pop(); a.pop(); a.pop(); if (k) a.pop(); const n = -1; return (n >>> 28) + ',' + (n < 0) + ',' + n % 7 + ',' + (n >> 1) + ',' + Math.abs(n) + ',' + (n | 0); },
  function (s, k) { const t = new Uint8Array(4), a = [s]; a.pop(); if (k) a.pop(); t[-1] = 5; t[3] = -1; return t[-1] + ':' + t[3] + ':' + t.at(-1); },
];
for (const f of fs) { let last = '', h = 0; for (let i = 0; i < N; i++) { last = f(S[i % 3], i < 40 || i % 997 === 0); h = h * 31 + String(last).length + (String(last).charCodeAt(0) || 0) | 0; } say(h, last); }
