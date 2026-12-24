#!/bin/sh
# Refreshes `vendor/` from a checkout of Node.js, whose version becomes the one
# that `opon` follows:
#
#     crates/opon-node/vendor.sh ~/src/node
#
# Nothing in `vendor/` is edited by hand. What must differ is in `patches/`,
# which the build applies and which fails loudly when it no longer fits.
set -eu
node=$1
cd "$(dirname "$0")"
define() { sed -n "s/^#define $1 //p" "$node/src/node_version.h"; }
version=${2:-$(define NODE_MAJOR_VERSION).$(define NODE_MINOR_VERSION).$(define NODE_PATCH_VERSION)}

rm -rf vendor
mkdir -p vendor/deps/acorn/acorn vendor/deps/acorn/acorn-walk vendor/deps/minimatch vendor/deps/undici
cp -R "$node/lib" vendor/lib
find vendor/lib -type f ! -name '*.js' -delete
cp "$node/LICENSE" vendor/LICENSE
for part in acorn acorn-walk; do
  name=${part#acorn-}
  mkdir -p "vendor/deps/acorn/$part/dist"
  cp "$node/deps/acorn/$part/dist/$name.js" "vendor/deps/acorn/$part/dist/$name.js"
  cp "$node/deps/acorn/$part/LICENSE" "vendor/deps/acorn/$part/LICENSE"
done
cp "$node/deps/minimatch/index.js" "$node/deps/minimatch/LICENSE.md" vendor/deps/minimatch/
cp "$node/deps/undici/undici.js" "$node/deps/undici/LICENSE" vendor/deps/undici/
printf '%s\n' "$version" > node-version
if [ "$(node --version)" = "v$version" ]; then
  node --expose-internals --no-warnings extract-tables.js
else
  echo "node on PATH is not $version: src/tables.rs was left alone" >&2
fi
