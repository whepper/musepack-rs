# AGENTS.md — musepack-rs

This repository is the standalone native-Rust **Musepack SV8** workspace. It
contains only the decoder, encoder and container-tools pieces. Keep changes
small, safe, WASM-clean and license-aware.

## Hard invariants

* **No unsafe / FFI / C.** No `unsafe` in hand-written production code (every
  crate has `#![forbid(unsafe_code)]`, including `musepack-wasm`), no C or
  `.c`/`.h` files, no `build.rs`, no `extern "C"`, no bindgen, no FFmpeg, no C
  dependencies, and no subprocess calls in production or tests. Do not
  reintroduce C oracle-extractor tools. The only FFI-ish
  boundary is `wasm-bindgen`/`js-sys` inside `crates/musepack-wasm`.
* **No new runtime dependencies without review.** Root `musepack-rs` and the
  encoder/tools crates are `std`-only (the encoder/decoder tests use `sha2` as
  a dev-dependency only). `wasm-bindgen` (pinned to the exact CLI version used
  by `scripts/build-wasm.sh` and CI, currently `=0.2.128`) and `js-sys` are
  allowed **only** in `crates/musepack-wasm`; keep every workspace crate
  compiling for `wasm32-unknown-unknown`. Generated `dist/` build output is
  gitignored and must never be committed.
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
  `LICENSE`). `crates/musepack-wasm` is a BSD-3-Clause binding crate over the
  root decoder (it carries its own BSD `LICENSE`) and must depend only on
  `musepack-rs` plus `wasm-bindgen`/`js-sys`, never on encoder/tools.
  `crates/musepack-encoder` and `crates/musepack-tools` are source-derived
  LGPL-2.1-or-later; keep their `LICENSE` files, attribution and
  SPDX/copyright headers intact. Never move source-derived encoder/tools logic
  into the permissively-licensed root or wasm crates. The root decoder must
  not depend on the encoder; `musepack-tools` may depend on both.
* **No MusicPack domain re-entry.** Do not bring back `.mpack`/MPAK formats,
  manifests, validation, storage, identity, lyrics, player, policy,
  engine/host, server, web or author code, or WAV/FLAC/loudness/waveform
  code. This repository stands alone: do not add dependencies on package,
  server, player, or other-domain code.
* **Applications are separate from the core workspace.** `apps/mpc-convert`
  and `apps/gui` are standalone excluded Cargo projects (each has its own
  `[workspace]`/lockfile) and are not published with the core crates. The core
  crate invariants above (std-only, no new runtime dependencies, wasm-clean)
  remain unchanged. Reviewed app dependencies are pinned in
  `apps/*/Cargo.lock` and inventoried in `THIRD-PARTY-NOTICES.md`: `symphonia`
  0.6.1 (MPL-2.0), `ebur128` =0.1.11 (MIT), `rubato` 0.16.2 default-features
  off (MIT), `rayon` 1.12.0 (MIT OR Apache-2.0), and Tauri v2/React for
  `apps/gui`. Do not move these dependencies or decoder/loudness code into
  root/encoder/tools/wasm crates.
* **App licensing and notices.** `apps/mpc-convert` and `apps/gui` are
  `MIT OR Apache-2.0` (adapted from Ferrite's MIT/Apache-2.0 `aac-convert` and
  GUI; keep attribution). They link the LGPL-2.1-or-later `musepack-encoder`
  and BSD-3-Clause root `musepack-rs`; keep the app `THIRD-PARTY-NOTICES.md`,
  license texts, and GUI bundle resource notices intact.
* **No direct subprocess calls in app code either.** The GUI reveal feature
  uses the Tauri opener plugin, not `std::process::Command`; app tests exercise
  the library, not a spawned binary.
* **Work only in this repository.** Do not modify other repositories or
  checkouts as part of work here.

## Publishing (crates.io)

* All four crates share version `0.2.0` lockstep. The crates.io publish set is
  `musepack-rs` (BSD-3-Clause), `musepack-encoder` and `musepack-tools`
  (LGPL-2.1-or-later), published in dependency order `musepack-rs` →
  `musepack-encoder` → `musepack-tools`. `musepack-wasm` stays `publish = false`
  and is intentionally unpublished at this stage.
* Published path dependencies must keep a matching `version` field
  (`musepack-tools` → `musepack-rs`/`musepack-encoder`, `musepack-wasm` →
  `musepack-rs`). `musepack-encoder` packages only `Cargo.toml`, `README.md`,
  `LICENSE` and `src/**/*.rs` via `include`; the frozen `tests/data/**` corpus
  stays in the repo, untouched, and is never shipped in the `.crate`.
* Releases use `.github/workflows/release.yml` on `v*` tag pushes only (the tag
  must equal the root `Cargo.toml` version): crates.io Trusted Publishing via
  `rust-lang/crates-io-auth-action@v1` (`id-token: write`), configured for
  owner `whepper`, repo `musepack-rs`, workflow `release.yml`, no environment.
  The 0.2.0 bootstrap is published from a local `cargo login` checkout; later
  releases bump versions + `Cargo.lock` in lockstep, commit, tag `vX.Y.Z`, and
  push the tag. The workflow checks crates.io and skips crate/version pairs
  that already exist.

## Validation

Targeted during iteration, then run the full gate once when work is complete:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo build --workspace --all-targets --locked
cargo test --workspace --locked
cargo test --workspace --doc --locked
cargo check --workspace --target wasm32-unknown-unknown --locked
cargo clippy --workspace --target wasm32-unknown-unknown --locked -- -D warnings

# WASM bindings build + Node >= 18 smoke (pinned wasm-bindgen CLI 0.2.128)
./scripts/build-wasm.sh
node wasm/smoke.mjs

# Applications (excluded from the core workspace; run from repo root)
cargo fmt --manifest-path apps/mpc-convert/Cargo.toml --check
cargo clippy --manifest-path apps/mpc-convert/Cargo.toml --all-targets --locked -- -D warnings
cargo test --manifest-path apps/mpc-convert/Cargo.toml --locked

cd apps/gui
npm ci
npm test
npm run build
cargo test --locked --manifest-path src-tauri/Cargo.toml --lib
cargo clippy --locked --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings
```

The app test corpus under `apps/mpc-convert/tests/fixtures` is independent of
the frozen encoder/tools/decoder corpora; never move or regenerate those frozen
files to accommodate app changes.

`wasm-bindgen` CLI must match the crate pin (`=0.2.128`):
`cargo install wasm-bindgen-cli --version 0.2.128 --locked`. Generated
`dist/` output stays untracked; the smoke test also exercises the generic
plain-file HTTP Range/plain-fetch helper against a local `node:http` server.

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
