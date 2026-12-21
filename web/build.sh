#!/bin/sh
# Builds traqueur for the browser into web/pkg. Needs the wasm target
# (`rustup target add wasm32-unknown-unknown`) and a wasm-bindgen CLI of
# exactly the version in Cargo.lock (`cargo install wasm-bindgen-cli
# --version <that>`); set WASM_BINDGEN to use one that is not on the PATH.
set -e
cd "$(dirname "$0")/.."
profile="${1:-release}"
if [ "$profile" = release ]; then flag=--release; else flag=; fi
cargo rustc --lib --target wasm32-unknown-unknown $flag --crate-type cdylib
dir=target/wasm32-unknown-unknown/$profile
"${WASM_BINDGEN:-wasm-bindgen}" --target web --no-typescript --out-dir web/pkg "$dir/traqueur.wasm"
echo "built web/pkg; serve the web/ directory over http and open index.html"
