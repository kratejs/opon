#!/bin/sh
# Writes a patch for one file of the library:
#
#     make-patch.sh internal/per_context/primordials edited.js 01-primordials
set -eu
cd "$(dirname "$0")"
diff -U2 --label "a/$1.js" --label "b/$1.js" "vendor/lib/$1.js" "$2" > "patches/$3.patch" || true
