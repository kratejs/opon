// Large arrays: ends given back, long lists of numbers, and room to grow, with collections on the way.
function garbage(n) {
    let o;
    for (let i = 0; i < n; i++) o = { i, a: [i, i + 1] };
    return o;
}

// Arrays that shrink and grow again after a collection has given their ends back.
function ends(n) {
    const a = [], b = [];
    for (let i = 0; i < n; i++) { a.push(i); b.push('v' + i); }
    a.length = 10; b.length = 3;
    garbage(1e4);
    for (let i = 0; i < 1000; i++) a.push(-i);
    b.length = 5;
    b[7] = 'x';
    garbage(1e4);
    let h = 0;
    for (const x of a) h = (h * 3 + x) | 0;
    return h + ' ' + a.length + ' ' + b.length + ' ' + (3 in b) + (6 in b) + ' ' + b;
}
print(ends(20000));

// Collections look at long lists bit by bit: all numbers for a long while, and then the only references to something.
function lists(n) {
    const a = [], holes = [];
    for (let i = 0; i < n; i++) a.push(i);
    for (let i = 0; i < 50; i++) a.push({ i, s: 'at the end ' + i, list: [i, [i]] });
    holes[n >> 3] = { last: 'after ' + n + ' holes' };
    garbage(1e4);
    let h = holes[n >> 3].last.length;
    for (let i = n; i < a.length; i++) h = (h * 3 + a[i].i + a[i].s.length + a[i].list[1][0]) | 0;
    return h + ' ' + a.length;
}
print(lists(5000), lists(30000));

// Arrays that grow large, in several ways, with collections on the way.
function growing(n) {
    const a = [], b = [], c = [], d = [0.5];
    for (let i = 0; i < n; i++) {
        a.push(i);
        b[i] = { i };
        if (i % 3 === 0) c.unshift === undefined || c.push('t' + i);
        d[d.length] = i / 2;
    }
    const e = a.concat(b.slice(0, 5));
    a.length = 100;
    for (let i = 0; i < n; i++) a.push(-i);
    const f = [...e, ...a];
    a.splice(50, 20);
    garbage(1e4);
    let h = 0;
    for (const x of a) h = (h * 3 + x) | 0;
    for (const x of b) h = (h * 3 + x.i) | 0;
    for (const x of d) h = (h * 3 + x * 2) | 0;
    return [h, a.length, b.length, c.length, c[c.length - 1], d.length, e.length, f.length, f[n + 7]].join();
}
print(growing(9000));
