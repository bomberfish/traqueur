#!/bin/sh
# Builds traqueur for the browser into web/pkg. Needs the wasm target
# (`rustup target add wasm32-unknown-unknown`) and a wasm-bindgen CLI of
# exactly the version in Cargo.lock (`cargo install wasm-bindgen-cli
# --version <that>`); set WASM_BINDGEN to use one that is not on the PATH.
set -e
cd "$(dirname "$0")/.."
profile="${1:-release}"
if [ "$profile" = release ]; then flag=--release; else flag=; fi

# The CLI reads only what its own version of the crate wrote. Say so now,
# not after the build.
wanted=$(awk '$0 == "name = \"wasm-bindgen\"" { getline; gsub(/"/, "", $3); print $3; exit }' Cargo.lock)
found=$("${WASM_BINDGEN:-wasm-bindgen}" --version 2>/dev/null | awk '{ print $2 }') || found=
if [ "$found" != "$wanted" ]; then
    echo "web/build.sh: Cargo.lock needs wasm-bindgen $wanted, but ${WASM_BINDGEN:-wasm-bindgen} is ${found:-not there}" >&2
    echo "install it with: cargo install wasm-bindgen-cli --version $wanted" >&2
    echo "or set WASM_BINDGEN to a copy of that version" >&2
    exit 1
fi
cargo rustc --lib --target wasm32-unknown-unknown $flag --crate-type cdylib
dir=target/wasm32-unknown-unknown/$profile
"${WASM_BINDGEN:-wasm-bindgen}" --target web --no-typescript --out-dir web/pkg "$dir/traqueur.wasm"
# What the service worker tells one build from another by.
version=$(cat web/index.html web/sw.js web/manifest.webmanifest web/icons/* web/pkg/traqueur.js web/pkg/traqueur_bg.wasm | cksum | tr ' ' '-')
echo "self.VERSION = \"$version\";" > web/pkg/version.js
echo "built web/pkg; serve the web/ directory over http and open index.html"
