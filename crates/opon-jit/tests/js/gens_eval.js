// Loops over generators in a function with `eval`, where every register counts as needed, also those that it does not have.
// Found by test262, staging/sm/generators/regress-366941.js.
var out = [], actual = '', expect = '', summary = 'loops';
var check = { same(a, b, m) { out.push(m + ' ' + (a === b) + ' ' + b); } };
test();
function test() {
  var list1 = [[1, 2], [3, 4], [5, 6]];
  var list2 = [[1, 2, 3], [4, 5, 6], [7, 8, 9]];
  expect = '1,2;3,4;5,6;';
  actual = '';
  for (var [foo, bar] of list1) { actual += foo + "," + bar + ";"; }
  check.same(expect, actual, summary + ': 1');
  expect = '1,2,3;4,5,6;7,8,9;';
  actual = '';
  for (var [foo, bar, baz] of list2) { actual += foo + "," + bar + "," + baz + ";"; }
  check.same(expect, actual, summary + ': 2');
  function* gen(list) { for (var test of list) { yield test; } }
  var iter1 = gen(list1);
  expect = '1,2;3,4;5,6;';
  actual = '';
  for (var [foo, bar] of iter1) { actual += foo + "," + bar + ";"; }
  check.same(expect, actual, summary + ': 3');
  var iter2 = gen(list2);
  expect = '1,2,3;4,5,6;7,8,9;';
  actual = '';
  try {
    eval('for (var [foo, bar, baz] of iter2) {' + 'actual += foo + "," + bar + "," + baz + ";";' + '}');
  } catch (ex) { actual = ex + ''; }
  check.same(expect, actual, summary + ': 4');
}
(typeof print === 'function' ? print : console.log)(out.join('\n'));
