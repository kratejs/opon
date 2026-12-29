function createClass() {
  return function() {
    this.initialize.apply(this, arguments);
  };
}

var Vec = createClass();
Vec.prototype = {
  x: 0,
  y: 0,
  z: 0,
  initialize: function(x, y, z) {
    this.x = x ? x : 0;
    this.y = y ? y : 0;
    this.z = z ? z : 0;
  },
  dot: function(w) {
    return this.x * w.x + this.y * w.y + this.z * w.z;
  }
};

function run(n) {
  var s = 0;
  for (var i = 0; i < n; i++) {
    var a = new Vec(i, i + 1, i + 2);
    var b = new Vec(1, 2, 3);
    s += a.dot(b);
  }
  return s;
}

var r1 = run(300);

// Mutate initialize after optimization -> must deopt and use new initialize.
Vec.prototype.initialize = function(x, y, z) {
  this.x = x * 2;
  this.y = y * 2;
  this.z = z * 2;
};
var r2 = run(10);

// Override apply on initialize -> must deopt and call custom apply.
var customCalls = 0;
Vec.prototype.initialize.apply = function(self, args) {
  customCalls++;
  self.x = args[0] + 10;
  self.y = args[1] + 10;
  self.z = args[2] + 10;
};
var r3 = run(5);

// Verify `arguments` is still a real Arguments object when custom apply runs.
var tag = "";
Vec.prototype.initialize.apply = function(self, args) {
  tag = Object.prototype.toString.call(args);
  self.x = 1;
  self.y = 2;
  self.z = 3;
};
var r4 = run(2);

print(r1, r2, r3, customCalls, r4, tag);
