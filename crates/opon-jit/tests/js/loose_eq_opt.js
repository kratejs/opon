// Tests loose equality (== / !=) specialization across types and edge cases.
function eqNull(x) {
  return x == null;
}
function neNull(x) {
  return x != null;
}
function eqInt(a, b) {
  return a == b;
}
function eqObj(a, b) {
  return a == b;
}

var objA = { valueOf: function() { return 42; } };
var objB = { valueOf: function() { return 42; } };

var c1 = 0, c2 = 0, c3 = 0, c4 = 0;
for (var i = 0; i < 400; i++) {
  if (eqNull(i % 4 === 0 ? null : i % 4 === 1 ? undefined : objA)) c1++;
  if (neNull(i % 3 === 0 ? null : i)) c2++;
  if (eqInt(i & 7, 3)) c3++;
  if (eqObj(i % 2 === 0 ? objA : objB, objA)) c4++;
}

// Now exercise type transitions / deopts: NaN, -0, string-to-number, object valueOf
var edge = [
  eqNull(0),
  eqNull(""),
  eqNull(false),
  eqNull(undefined),
  eqNull(null),
  eqInt(NaN, NaN),
  eqInt(-0, 0),
  eqInt(42, "42"),
  eqInt(42, objA),
  eqObj(objA, 42),
  eqObj(objA, objB),
  eqObj(null, undefined),
];

print(c1, c2, c3, c4, edge.join(","));
