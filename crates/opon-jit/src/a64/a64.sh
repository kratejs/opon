#!/bin/bash
# Makes a64.txt, the reference for the tests of asm.rs: a64.sh SCRATCH-DIRECTORY
# Needs `zig`, whose C compiler contains LLVM's assembler.
set -e
here=$(dirname "$(readlink -f "$0")"); mkdir -p "$1"; cd "$1"
(cd "$here" && cargo test -q -p opon-jit --lib print_texts -- --ignored --nocapture) | sed -n 's/^.*TEXT //p' > texts
{ echo '.arch armv8.3-a'; cat texts; } > a.s
zig cc -target aarch64-linux-musl -c a.s -o a.o
# The words of the only section with code, in the order of the texts.
python3 - texts a.o > "$here/a64.txt" <<'PY'
import struct, sys
texts, o = open(sys.argv[1]).read().splitlines(), open(sys.argv[2], "rb").read()
at, = struct.unpack_from("<Q", o, 40); size, count = struct.unpack_from("<HH", o, 58)
heads = [struct.unpack_from("<IIQQQQ", o, at + i * size) for i in range(count)]
words = next(struct.unpack_from(f"<{h[5] // 4}I", o, h[4]) for h in heads if h[1] == 1 and h[2] & 4 and h[5])
assert len(words) == len(texts), (len(words), len(texts))
for word, text in zip(words, texts): print(f"{word:08x} {text}")
PY
wc -l "$here/a64.txt"
