# AGENTS.md — musepack-rs

This repository is the standalone native-Rust **Musepack SV8** workspace
extracted from `whepper/musicpack-core` at commit
`fec4caca7a4aabf40793fe449b16e225a484c40d`. It contains only the decoder,
encoder and container-tools pieces. Keep changes small, safe, WASM-clean and
license-aware.

## Hard invariants

* **No unsafe / FFI / C.** No `unsafe` in production crates (every crate has
  `#![forbid(unsafe_code)]`), no C or `.c`/`.h` files, no `build.rs`, no
  `extern "C"`, no bindgen, no FFmpeg, no C dependencies, and no subprocess
  calls in production or tests. Do not reintroduce the removed legacy C oracle
  extractor tools.
* **No new runtime dependencies without review.** The crates are `std`-only
  (the encoder/decoder tests use `sha2` as a dev-dependency only). Keep every
  workspace crate compiling for `wasm32-unknown-unknown`.
* **Frozen encoder compatibility corpus is untouchable.** Never edit,
  regenerate or re-freeze manifests, expected bytes, `.mpc` streams, oracle
  text/dumps or fixture generators to accommodate a Rust change. This covers
  `crates/musepack-encoder/tests/data/**` (including
  `encoder_reference_manifest.txt`, `*_manifest.txt`, `container-*.txt`,
  `filterbank/`, `coding/`, `psy/`), `crates/musepack-tools/tests/data/**`,
  and the decoder's `tests/fixtures/musepack/**` plus
  `tests/data/musepack_oracle.jsonl`. Preserve encoder numerical semantics,
  tables, evaluation order, state ownership and no-FMA/no-fast-math behaviour.
* **Licensing boundaries.** Root `musepack-rs` is BSD-3-Clause (root
  `LICENSE`). `crates/musepack-encoder` and `crates/musepack-tools` are
  source-derived LGPL-2.1-or-later; keep their `LICENSE` files, attribution
  and SPDX/copyright headers intact. Never move source-derived encoder/tools
  logic into the permissively-licensed root crate. The root decoder must not
  depend on the encoder; `musepack-tools` may depend on both.
* **No MusicPack domain re-entry.** Do not bring back `.mpack`/MPAK formats,
  manifests, validation, storage, identity, lyrics, player, policy,
  engine/host, server, web or author code, WAV/FLAC/loudness/waveform code, or
  a `musicpack-core` dependency. Provenance references to `musicpack-core` and
  the legacy C repository `whepper/musicpack` are welcome; code coupling is not.
* **Legacy C repository is immutable.** Never modify
  `whepper/musicpack` or its checkouts as part of work here; it is only
  historical provenance.

## Validation

Targeted during iteration, then run the full gate once when work is complete:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo build --workspace --all-targets --locked
cargo test --workspace --locked
cargo test --workspace --doc --locked
cargo check --workspace --target wasm32-unknown-unknown --locked
```

Relevant frozen-corpus gates (included in `cargo test --workspace`):

```sh
cargo test -p musepack-rs
cargo test -p musepack-encoder --test encoder_whole
cargo test -p musepack-encoder --test encoder_matrix
cargo test -p musepack-encoder --test encoder_fractional
cargo test -p musepack-encoder --test encoder_wide
cargo test -p musepack-tools --test cut_compat
```

The encoder whole-corpus tests are numerically heavy; the dev profile raises
the encoder's optimization level to keep the gate practical without changing
floating-point semantics.
