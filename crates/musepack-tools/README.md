# musepack-tools

Rust SV8 container tools: sample-range cutting of SV8 streams (the Rust
equivalent of `mpccut`), on top of the encoder's block writers and the
decoder's SV8 parser.

## What lives here

* `cut` — the Rust equivalent of `mpccut`: sample-range cutting of SV8
  streams (new `SH` with cut-relative counts, zeroed `RG`, verbatim `EI`/`AP`
  copies, rebuilt seek table, `ST`/`SE`). No psychoacoustic encoding, no
  codec state; `AP` payloads are never re-encoded.

## What deliberately does NOT live here

* `mpc2sv8` (SV7 → SV8 conversion) is **not** ported: beyond the container
  writes (already covered by `FrameEncoder` + block writers), it requires
  **SV7 decoding**, which is decoder scope — the Rust decoder is SV8-only and
  no SV7 corpus can be produced by the current reference toolchain.

## Licensing treatment (engineering boundary, not legal advice)

Source-derived from LGPL-2.1-or-later Musepack encoder/`mpccut` sources →
**LGPL-2.1-or-later**. Published to crates.io as `musepack-tools` starting
at 0.2.0 in lockstep with `musepack-rs` and `musepack-encoder`; its
dependencies carry matching `version = "0.2.0"` requirements alongside their
path. See `LICENSE` and the encoder crate README
(`crates/musepack-encoder/README.md`) for the full boundary.

## Testing

```sh
cargo test -p musepack-tools
cargo clippy -p musepack-tools --all-targets -- -D warnings
cargo check -p musepack-tools --target wasm32-unknown-unknown
```

`tests/cut_compat.rs` replays 12 committed C-`mpccut` outputs byte-for-byte
(fixtures via `tools/gen_cut_fixtures.py`; tests never invoke C).
