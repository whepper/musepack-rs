#!/usr/bin/env bash
# SPDX-License-Identifier: BSD-3-Clause
# Builds the musepack-wasm web-target bindings into dist/wasm/.
#
# Requirements:
#   rustup target add wasm32-unknown-unknown
#   cargo install wasm-bindgen-cli --version 0.2.128 --locked
#
# Offline repeat builds use the committed Cargo.lock; generated dist/ output is
# gitignored and never committed.
set -euo pipefail

expected_wasm_bindgen="0.2.128"
repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

if ! command -v wasm-bindgen >/dev/null 2>&1; then
  echo "error: wasm-bindgen CLI not found; install version ${expected_wasm_bindgen} with:" >&2
  echo "  cargo install wasm-bindgen-cli --version ${expected_wasm_bindgen} --locked" >&2
  exit 1
fi

actual_wasm_bindgen="$(wasm-bindgen --version | awk '{print $2}')"
if [[ "$actual_wasm_bindgen" != "$expected_wasm_bindgen" ]]; then
  echo "error: wasm-bindgen CLI version mismatch: found '${actual_wasm_bindgen}', expected '${expected_wasm_bindgen}'" >&2
  echo "install the pinned CLI with:" >&2
  echo "  cargo install wasm-bindgen-cli --version ${expected_wasm_bindgen} --locked" >&2
  exit 1
fi

cargo build -p musepack-wasm --target wasm32-unknown-unknown --release --locked

rm -rf dist/wasm
mkdir -p dist/wasm
wasm-bindgen \
  --target web \
  --out-dir dist/wasm \
  target/wasm32-unknown-unknown/release/musepack_wasm.wasm

echo "built dist/wasm (wasm-bindgen ${actual_wasm_bindgen}); run: node wasm/smoke.mjs"
