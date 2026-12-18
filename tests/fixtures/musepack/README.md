# Musepack fixtures

Six SV8 (`.mpc`) fixtures committed for the container/metadata and
synthesizer tests.

**Provenance.** Copied verbatim from `whepper/musicpack-core` at commit
`fec4caca7a4aabf40793fe449b16e225a484c40d` (which mirrored the generated
fixtures of the legacy reference repository). They are **generated sine
tones** produced by `mpcenc`, not commercial music, and carry the
BSD-3-Clause licensing.

| File | Rate | Notes |
|---|---|---|
| `sine32-q8.mpc` | 32 kHz | quality 8 |
| `sine37-q4.mpc` | 37.8 kHz | quality 4 |
| `sine44-q5.mpc` | 44.1 kHz | quality 5 |
| `sine44-q7.mpc` | 44.1 kHz | quality 7 |
| `sine44-q5-48s.mpc` | 44.1 kHz | ~48 s long stream |
| `sine48-q6.mpc` | 48 kHz | quality 6 |

`tests/data/musepack_oracle.jsonl` was generated upstream from these files
with the reference `libmpcdec` built to WebAssembly (the generator scripts
are not part of this repository). The Rust decoder reproduces the reference
PCM byte-for-byte (`tests/musepack_oracle.rs`); the oracle records each
file's SHA-256 so a swap is detected.
