// Tests fused string concat chains, CopyArray inline allocation,
// Inc/Dec on double-encoded ints, and Mul -0 observability.

function makeLeaf(tag) {
  var arr = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9];
  var s = "String for key " + tag + " in leaf node";
  arr[0] = tag.length;
  return arr[0] + arr[9] + s.length;
}

function makeChain5(a, b, c) {
  return "[" + a + ":" + b + ":" + c + "]";
}

function copyWithHole() {
  var a = [1, , 3];
  return (1 in a) ? -1 : a[0] + a[2];
}

function incDecDouble(start, n) {
  var j = start;
  var sum = 0;
  while (--n >= 0) {
    sum += j;
    j++;
  }
  return sum;
}

function mulNegZero(a, b) {
  var x = a * b;
  var y = (a * b) | 0;
  return [Object.is(x, -0), Object.is(y, -0), y];
}

var r1 = 0, r2 = "", r3 = 0, r4 = 0;
for (var i = 0; i < 300; i++) {
  r1 += makeLeaf("k" + i);
  r2 = makeChain5("a", "b", "c");
  r3 += copyWithHole();
  r4 += incDecDouble(i % 2 === 0 ? -0.0 : 2.5 - 0.5, 5.5 - 0.5);
}

// Exercise non-int double & i32 overflow on incDecDouble
var r5 = incDecDouble(1.5, 3);
var r6 = incDecDouble(2147483647, 2);
var r7 = mulNegZero(-1, 0);
var r8 = mulNegZero(-3, 4);

print(r1, r2, r3, r4, r5, r6, r7.join(","), r8.join(","));
