// Array methods as bytecode, for callbacks that are hot: see hosted.rs. `this`
// is an array. `k` is where to start and `n` the length, which is read once.
// Each is a copy of what builtins/array does, step by step: which of the two
// runs must not show.

function forEach(f, t, k, n) {
  const a = this;
  for (; k < n; k++) if (k in a) $call(f, t, a[k], k, a);
}
function map(f, t, k, n, out) {
  const a = this;
  for (; k < n; k++) {
    if (k in a) {
      const v = $call(f, t, a[k], k, a);
      $push(out, v);
    } else {
      $hole(out);
    }
  }
  return out;
}
function filter(f, t, k, n, out) {
  const a = this;
  for (; k < n; k++) {
    if (k in a) {
      const v = a[k];
      if ($call(f, t, v, k, a)) $push(out, v);
    }
  }
  return out;
}
function some(f, t, k, n) {
  const a = this;
  for (; k < n; k++) if (k in a && $call(f, t, a[k], k, a)) return true;
  return false;
}
function every(f, t, k, n) {
  const a = this;
  for (; k < n; k++) if (k in a && !$call(f, t, a[k], k, a)) return false;
  return true;
}
function find(f, t, k, n) {
  const a = this;
  for (; k < n; k++) {
    const v = a[k];
    if ($call(f, t, v, k, a)) return v;
  }
}
function findIndex(f, t, k, n) {
  const a = this;
  for (; k < n; k++) if ($call(f, t, a[k], k, a)) return k;
  return -1;
}
function reduce(f, r, k, n) {
  const a = this;
  for (; k < n; k++) if (k in a) r = $call(f, undefined, r, a[k], k, a);
  return r;
}
// From the end: `k` is how many elements have been dealt with.
function findLast(f, t, k, n) {
  const a = this;
  for (; k < n; k++) {
    const i = n - 1 - k, v = a[i];
    if ($call(f, t, v, i, a)) return v;
  }
}
function findLastIndex(f, t, k, n) {
  const a = this;
  for (; k < n; k++) {
    const i = n - 1 - k;
    if ($call(f, t, a[i], i, a)) return i;
  }
  return -1;
}
function reduceRight(f, r, k, n) {
  const a = this;
  for (; k < n; k++) {
    const i = n - 1 - k;
    if (i in a) r = $call(f, undefined, r, a[i], i, a);
  }
  return r;
}

// `merge_sort` of sort.rs with the same comparisons in the same order. Sorts
// the plain array `this` from `at`, where nothing is sorted yet, to `n`, with
// another array of that length to work in, `runs` of at least `size` elements
// and an empty array for where they start.
function sort(f, b, at, n, size, runs) {
  const a = this;
  let count = 0;
  while (at < n) {
    // The ordered run that starts here. A descending one is turned around.
    let end = at + 1;
    if (end < n) {
      const falls = +$call(f, undefined, a[end], a[at]) < 0;
      end++;
      while (end < n && +$call(f, undefined, a[end], a[end - 1]) < 0 === falls) end++;
      if (falls) {
        for (let i = at, j = end - 1; i < j; i++, j--) {
          const v = a[i];
          a[i] = a[j];
          a[j] = v;
        }
      }
    }
    // Made longer by binary insertion.
    const wanted = at + size < n ? at + size : n;
    for (; end < wanted; end++) {
      const v = a[end];
      let low = at, high = end;
      while (low < high) {
        const middle = (low + high) >> 1;
        if (+$call(f, undefined, v, a[middle]) < 0) high = middle;
        else low = middle + 1;
      }
      for (let i = end; i > low; i--) a[i] = a[i - 1];
      a[low] = v;
    }
    runs[count++] = at;
    at = end;
    while (count > 1) {
      // Lengths of the last three runs. The last one ends at `at`.
      const c = at - runs[count - 1], l = runs[count - 1] - runs[count - 2];
      const h = count > 2 ? runs[count - 2] - runs[count - 3] : 0x7fffffff;
      if (at < n && h > l + c && l > c) break;
      const older = count > 2 && h < c;
      let start = runs[older ? count - 3 : count - 2];
      const middle = runs[older ? count - 2 : count - 1];
      let stop = older ? runs[count - 1] : at;
      if (older) runs[count - 2] = runs[count - 1];
      count--;

      // What the left run has below the right one's first is in place.
      const first = a[middle];
      let step = 1;
      while (start + step <= middle && !(+$call(f, undefined, first, a[start + step - 1]) < 0)) {
        start += step;
        step *= 2;
      }
      let high = start + step - 1 < middle ? start + step - 1 : middle;
      while (start < high) {
        const i = (start + high) >> 1;
        if (+$call(f, undefined, first, a[i]) < 0) high = i;
        else start = i + 1;
      }
      if (start === middle) continue;
      // So is what the right run has above the left one's last.
      const last = a[middle - 1];
      step = 1;
      while (stop >= middle + step && !(+$call(f, undefined, a[stop - step], last) < 0)) {
        stop -= step;
        step *= 2;
      }
      let low = stop + 1 - step > middle ? stop + 1 - step : middle;
      while (low < stop) {
        const i = (low + stop) >> 1;
        if (+$call(f, undefined, a[i], last) < 0) low = i + 1;
        else stop = i;
      }
      if (middle - start <= stop - middle) {
        const size = middle - start;
        for (let i = 0; i < size; i++) b[i] = a[start + i];
        let left = 0, right = middle, to = start;
        while (left < size && right < stop) {
          if (+$call(f, undefined, a[right], b[left]) < 0) a[to++] = a[right++];
          else a[to++] = b[left++];
        }
        while (left < size) a[to++] = b[left++];
      } else {
        const size = stop - middle;
        for (let i = 0; i < size; i++) b[i] = a[middle + i];
        let left = middle, right = size, to = stop;
        while (left > start && right > 0) {
          if (+$call(f, undefined, b[right - 1], a[left - 1]) < 0) a[--to] = a[--left];
          else a[--to] = b[--right];
        }
        while (right > 0) a[--to] = b[--right];
      }
    }
  }
}
