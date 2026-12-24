// Strings that grow: pieces are added to a buffer behind the text, which older strings and other strings with the same start
// must not notice. Collections turn long ropes into such buffers.
function sum(s) {
    let h = 0;
    for (let i = 0; i < s.length; i++) h = (h * 31 + s.charCodeAt(i)) | 0;
    return s.length + ':' + h;
}
function garbage(n) {
    let o;
    for (let i = 0; i < n; i++) o = { i, a: [i, i + 1] };
    return o;
}

// Two different texts from one start, read in turns.
function fork(rounds) {
    let s = 'a start that is long enough for a rope';
    const seen = [];
    for (let i = 0; i < rounds; i++) {
        const before = s, text = sum(before);
        const one = before + '<' + i + '>', two = before + '[' + i + ']';
        if (one.charCodeAt(one.length - 1) !== 62 || two.charCodeAt(two.length - 1) !== 93) print('wrong end', i);
        if (one[before.length] !== '<' || two[before.length] !== '[') print('wrong start', i);
        const three = one + '-one', four = one + '-two', five = two + '-one';
        if (!three.endsWith('>-one') || !four.endsWith('>-two') || !five.endsWith(']-one')) print('wrong piece', i);
        if (sum(before) !== text) print('changed', i);
        s = i % 3 ? one : two;
        if (i % 20 === 0) seen.push(s);
    }
    return seen.map(sum).join();
}
print(fork(200));

// Read after every addition.
function read(n) {
    let s = '', h = 0;
    for (let i = 0; i < n; i++) {
        s += 'xy' + (i & 15);
        h = (h + s.charCodeAt(s.length >> 1) * i) | 0;
    }
    return h + ' ' + sum(s);
}
print(read(20000));

// Long ropes, with collections on the way, whose older parts are still there.
function long(n, piece, keep) {
    let s = '';
    const kept = [];
    for (let i = 0; i < n; i++) {
        s += piece;
        if (i % keep === 0) kept.push(s);
    }
    garbage(3e4);
    s += '!';
    let h = 0;
    for (const k of kept) h = (h * 7 + k.length + k.charCodeAt(k.length - 1)) | 0;
    return kept.length + ' ' + h + ' ' + sum(s) + ' ' + sum(kept[kept.length - 1] + '?');
}
print(long(150000, 'ab', 1e9));
print(long(60000, 'abc', 1000));
print(long(20000, 'abc', 1));
print(long(40000, '\u20ac\u00e9', 5000));

// Added in front, and in the middle of nowhere.
function front(n) {
    let s = '', t = '';
    for (let i = 0; i < n; i++) {
        s = 'ab' + s;
        t = i & 1 ? t + 'x' : 'y' + t;
    }
    garbage(3e4);
    return sum(s + '.') + ' ' + sum(t) + ' ' + sum(t + s);
}
print(front(60000));

// Narrow text that becomes wide, and wide text cut down to narrow parts.
function wide(n) {
    let s = 'narrow narrow narrow narrow';
    for (let i = 0; i < n; i++) s += 'ab';
    const narrow = s;
    sum(s);
    s += '\u20ac';
    sum(s);
    for (let i = 0; i < n; i++) s += 'cd';
    garbage(3e4);
    const part = s.slice(5, 50);
    return sum(narrow + '|') + ' ' + sum(s) + ' ' + sum(part + '+') + ' ' + (part === narrow.slice(5, 50));
}
print(wide(30000));

// One rope in many places.
function doubled(n) {
    let s = 'twice as long as before..';
    for (let i = 0; i < n; i++) s = s + s;
    const t = s + '-' + s;
    return sum(t.slice(-3000)) + ' ' + t.length + ' ' + (t.slice(0, s.length) === s);
}
print(doubled(20));

// Property names made of growing text.
function names(n) {
    const o = {};
    let s = 'a property with a long name ';
    for (let i = 0; i < n; i++) {
        s += i % 10;
        o[s] = i;
        s += '';
        if (o[s] !== i) print('lost', i);
    }
    let h = 0;
    for (const k in o) h = (h * 3 + k.length + o[k]) | 0;
    return h + ' ' + Object.keys(o).length + ' ' + sum(s);
}
print(names(300));

// Parts of buffers, added to again.
function parts(n) {
    let s = '';
    const out = [];
    for (let i = 0; i < n; i++) {
        s += 'some words, ';
        if (i % 50 === 49) {
            const end = s.slice(-40), middle = s.slice(10, 60);
            out.push(end + 'E', middle + 'M', end + 'F', s.slice(0, 30) + 'S');
            s = i % 100 === 99 ? end + '#' : s + '~';
        }
    }
    return sum(out.join('/')) + ' ' + sum(s);
}
print(parts(2000));

// A flat string that has parts, used as a name that an equal string has already.
function named() {
    const make = () => ['abcdefghij', 'klmnopqrst', 'uvwxyz0123', '456789ABCD'].join('');
    const o = {}, first = make();
    o[first] = 1;
    const s = make(), part = s.slice(5, 38);
    return o[s] + part + (part === make().slice(5, 38)) + s;
}
print(named());

// Narrow text that comes to share the storage of wide text while it is part of a narrow rope.
function shared(n) {
    const wide = ('\u20ac' + 'narrow text narrow text narrow text').slice(1), o = {}, out = [];
    o[wide] = 1;
    for (let i = 0; i < n; i++) {
        const s = ['narrow text ', 'narrow text ', 'narrow text'].join(''), t = s + '-'.repeat(40 + i);
        let u = s + '='.repeat(60);
        const v = u + ' and more of it', w = '\u20ac' + u + '\u20ac';
        out.push(o[s], sum(w), sum(v), sum(t), sum(s + '\u20ac'), sum(s));
    }
    return sum(out.join());
}
print(shared(50));

// Small parts of large texts, which get copies of their own when a collection finds nothing else of the text.
function cuts(n) {
    const out = [], wide = [];
    for (let i = 0; i < n; i++) {
        const s = ('some text to cut ' + i + ' ').repeat(400);
        s.charCodeAt(5);
        const a = s.slice(1000, 1000 + 24 + i % 50);
        out.push(a, a + a, s.slice(-30));
        const w = s + '\u20ac';
        w.charCodeAt(7);
        wide.push(w.slice(2000, 2040), w.slice(-30));
        if (i % 50 === 0) out.push(s);
        const m = /cut (\d+ some text to cut)/.exec(s);
        if (m[1] !== i + ' some text to cut') print('wrong match', m[1]);
    }
    garbage(3e4);
    const o = {};
    for (const s of out) o[s] = s.length;
    let h = 0;
    for (const s of out) if (o[s] !== s.length) print('lost', s);
    for (const s of out.concat(wide)) h = (h * 5 + s.length + s.charCodeAt(s.length - 1) + s.charCodeAt(3)) | 0;
    return h + ' ' + sum(out.slice(0, 50).join()) + ' ' + sum(wide.join());
}
print(cuts(400));
