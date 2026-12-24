// Array buffers of all small sizes, which have their bytes in their own cell, and what takes the bytes away from them.
const say = typeof print === 'function' ? print : console.log, t = f => { try { return f(); } catch (e) { return e.name; } }, litter = n => { for (let i = 0; i < n; i++) [i, { i }, new Uint8Array(i & 31)]; };
const kinds = [Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array, Uint32Array, Float32Array, Float64Array, BigInt64Array, BigUint64Array];
for (const K of kinds) { const big = K.name.startsWith('Big'), out = []; for (const n of [0, 1, 2, 3, 4, 7, 8, 9, 15, 16, 17, 32, 63, 64, 65, 100]) { const a = new K(n); const zero = a.every(x => x == 0); for (let i = 0; i < n; i++) a[i] = big ? BigInt(i * 3) : i * 3; litter(3); let sum = 0; for (const x of a) sum += Number(x); out.push(zero, a.length, a.byteLength, a.buffer.byteLength, sum, a[n]); } say(K.name, out.join()); }
// Many at a time, some kept: no two share a byte, and what was freed comes back as zeros.
const kept = []; let bad = 0; for (let i = 0; i < 6000; i++) { const a = new Uint8Array(i % 70); for (const x of a) if (x) bad++; a.fill(i & 255 || 1); if (i % 41 === 0) kept.push([a, i & 255 || 1]); } say(bad, kept.every(([a, v]) => a.every(x => x === v)), kept.length);
// Views of one buffer, and a buffer that only a view keeps.
const b = new Uint8Array(40).buffer, d = new DataView(b, 4, 32), f = new Float64Array(b, 8, 2), whole = new Uint8Array(b); d.setFloat64(4, 2.5, true); d.setUint16(20, 513); litter(50); say(f[0], [...whole].join(), f.buffer === b, d.buffer === b);
const alone = (() => new Uint16Array(new Uint8Array([1, 2, 3, 4, 5, 6]).buffer, 2))(); litter(300); say(alone.join(), new Uint8Array(alone.buffer).join());
// Bytes that go to another buffer, whose first owner is gone.
const move = (n, to) => { const a = new Uint8Array(n).map((_, i) => i + 1), old = a.buffer, moved = to === undefined ? old.transfer() : old.transfer(to); return [moved, old.detached, a.length, a.byteOffset, old.byteLength, t(() => new Uint8Array(old))]; };
const moved = []; for (const n of [0, 1, 16, 63, 64, 65, 90]) for (const to of [undefined, 0, 8, 64, 80]) moved.push(move(n, to)); litter(2000); for (const m of moved) say(new Uint8Array(m[0]).join(), m.slice(1).join());
const again = new Uint8Array([9, 8, 7]).buffer.transfer().transfer(5).transfer(); litter(200); say(new Uint8Array(again).join(), again.resizable);
if (typeof structuredClone === 'function') { const a = new Uint8Array([1, 2, 3]), c = structuredClone(a, { transfer: [a.buffer] }); litter(100); say(c.join(), a.length); } else say('1,2,3', 0);
// Slices, copies, resizable ones and the rest of what makes buffers.
const s = new Uint8Array([5, 6, 7, 8]); say(s.buffer.slice(1, 3).byteLength, new Uint8Array(s.buffer.slice(1)).join(), s.subarray(1, 3).join(), s.slice(1).join(), new Uint8Array(s).join(), Uint8Array.from('123').join(), Uint8Array.of(1, 2).join(), new Float32Array([1.5, 2]).join());
const r = new ArrayBuffer(8, { maxByteLength: 40 }), rv = new Uint8Array(r); rv.fill(3); r.resize(20); say(rv.join(), rv.length); r.resize(2); r.resize(4); say(rv.join()); class My extends Uint8Array { } const my = new My(5); my[2] = 4; say(my.join(), my.map(x => x + 1) instanceof My, my.buffer.constructor === ArrayBuffer);
say(t(() => new Uint8Array(-1)), t(() => new Uint8Array(2 ** 53)), Object.prototype.toString.call(new Uint8Array(3).buffer), new Uint8Array(3).buffer instanceof ArrayBuffer, Object.keys(new Uint8Array(2)).join());
const i32 = new Int32Array(4); say(Atomics.add(i32, 1, 5), Atomics.load(i32, 1), Atomics.compareExchange(i32, 1, 5, 9), i32.join());
