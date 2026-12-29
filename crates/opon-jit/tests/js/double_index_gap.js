// Tests double-encoded integer array indices and backwards dense gap-filling writes.
function sumWithDoubleIndex(arr, start) {
  var j = start;
  var total = 0;
  for (var k = 0; k < 20; k++) {
    total += arr[j];
    j = j + 1.0;
  }
  return total;
}

function fillBackwards(n) {
  var a = new Array();
  for (var i = n - 1; i >= 0; i--) {
    a[i] = i * 3;
  }
  return a;
}

var base = [];
for (var i = 0; i < 40; i++) base[i] = i + 1;

var s1 = 0;
for (var r = 0; r < 100; r++) {
  // Pass -0.0 and double-encoded integer indices
  s1 += sumWithDoubleIndex(base, r % 2 === 0 ? -0.0 : 2.5 - 0.5);
}

var s2 = 0;
for (var r = 0; r < 200; r++) {
  var a = fillBackwards(64);
  s2 += a[0] + a[31] + a[63] + a.length;
}

// Inline array literals of sizes 9..16
function makeArrays(x) {
  var a10 = [0, 1, 2, 3, 4, 5, 6, 7, 8, x];
  var a16 = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, x];
  return a10[9] + a10.length + a16[15] + a16.length;
}
var s3 = 0;
for (var r = 0; r < 300; r++) s3 += makeArrays(r);

print(s1, s2, s3);
