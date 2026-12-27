# Third-party notices — `mpc-convert`

Inventory for release review; not legal advice. Versions are pinned by
`apps/mpc-convert/Cargo.lock`.

`mpc-convert` is independently developed application code licensed
`MIT OR Apache-2.0` (`Cargo.toml`, `LICENSE-MIT`, `LICENSE-APACHE`). It links
two sibling workspace crates:

- `musepack-rs` (root decoder/tagging crate) — `BSD-3-Clause` (root `LICENSE`)
- `musepack-encoder` — `LGPL-2.1-or-later` (`crates/musepack-encoder/LICENSE`)

The LGPL encoder is statically linked into `mpc-convert` binaries. Distribution
must retain the LGPL-2.1-or-later license text, source availability for the
encoder, and the corresponding source/relinking rights. No encoder source is
relicensed under MIT/Apache.

## Direct runtime dependencies

| Package | Version | License |
|---|---|---|
| `musepack-rs` (path) | 0.2.0 | BSD-3-Clause |
| `musepack-encoder` (path) | 0.2.0 | LGPL-2.1-or-later |
| `symphonia` (features `flac`, `wav`, `aiff`, `pcm`, `alac`, `isomp4`) | 0.6.1 | MPL-2.0 |
| `ebur128` | 0.1.11 | MIT |
| `rubato` (default features disabled) | 0.16.2 | MIT |
| `rayon` | 1.12.0 | MIT OR Apache-2.0 |

Transitive dependencies are recorded in `Cargo.lock`; notably Symphonia's
format/codec crates are MPL-2.0, and `ebur128`/`rubato` pull MIT/Apache-2.0
support crates. Distribution should satisfy MPL-2.0 notice/source obligations
for Symphonia and retain the MIT/Apache/BSD texts for the remaining graph.

## Origin

The application structure and portions of the converter pipeline are adapted
from the MIT/Apache-2.0 licensed `aac-convert` in
<https://github.com/whepper/ferrite>. See `apps/mpc-convert/README.md`.
