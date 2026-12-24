var s = "héllo"; print(s.length, s[1], s + "→", ("→" + s).length);
var o = {}; for (var i = 0; i < 40; i++) o["k" + i] = i; delete o.k5; delete o.k39; var c = 0, t = 0; for (var k in o) { c++; t += o[k]; } print(c, t, o.k5, o.k38);
var arr = [1, , 3]; print(arr.length, arr[1], 1 in arr, 0 in arr); arr[10] = 5; print(arr.length); arr.length = 2; print(arr.length, arr[2]);
var big = []; for (var i = 0; i < 1000; i++) big[i] = i * i; print(big[999], big.length); big[5000000] = 1; print(big.length, big[999], big[4000]);
print(`a${1}b${"c"}${[1][0]}`, ((a, b) => { return a + b; })(1, 2));
var tag = (s, ...v) => s[0] + v[0] + s[1] + s.length; print(tag`x${5}y`);
label: { print("in"); break label; } var u = { a: { b: null } }; print(u?.a?.b?.c, u.z?.(), u.a.b?.[1]);
var { length } = "four"; print(length); print([..."añb"].length, [...'ab'][1]);
var w = 0; while (true) { if (++w > 5) break; } print(w); do w--; while (w > 2); print(w);
