# Third-party notices — Musepack Converter desktop GUI

Inventory for release review; not legal advice. Versions are pinned by
`apps/gui/package-lock.json` and `apps/gui/src-tauri/Cargo.lock`.

The GUI application (frontend under `src/`, desktop shell under `src-tauri/src/`)
is adapted from Ferrite's MIT/Apache-2.0 GUI and is licensed `MIT OR Apache-2.0`
(`LICENSE-MIT`, `LICENSE-APACHE`). The shell links:

- `mpc-convert` (`apps/mpc-convert`, MIT OR Apache-2.0) — conversion, settings,
  batch planning, and progress.
- `musepack-encoder` (`crates/musepack-encoder`, LGPL-2.1-or-later) — statically
  linked through `mpc-convert`. Distributions that include the GUI must retain
  the LGPL-2.1-or-later text and corresponding-source/relinking rights for the
  encoder.
- `musepack-rs` (`src`, BSD-3-Clause) — decoder/tagging support, linked through
  the converter.

The `.app` bundle copies the GUI license texts, the mpc-convert notices, the
root `musepack-rs` license, and the encoder's LGPL license into
`Contents/Resources/notices/` (see `src-tauri/tauri.conf.json`).

## Direct runtime dependencies (Rust shell)

| Package | Version | License |
|---|---|---|
| `tauri` | 2.13.x | MIT OR Apache-2.0 |
| `tauri-plugin-dialog` | 2.9.x | MIT OR Apache-2.0 |
| `tauri-plugin-opener` | 2.5.x | MIT OR Apache-2.0 |
| `serde` / `serde_json` | 1.0.x | MIT OR Apache-2.0 |
| `mpc-convert` (path) | 0.1.0 | MIT OR Apache-2.0 |

The Tauri runtime additionally links platform webview/windowing crates
(`tao`, `wry`, `rfd`, `objc2-*`, `muda`, `window-vibrancy`, etc.) and the
converter dependency graph; see `src-tauri/Cargo.lock` and
`apps/mpc-convert/THIRD-PARTY-NOTICES.md`.

## Bundled web frontend

| Package | Version | License |
|---|---|---|
| `react` / `react-dom` | 19.3.x | MIT |
| `lucide-react` | 1.92.x | ISC |
| `@tauri-apps/api` | 2.13.x | Apache-2.0 OR MIT |
| `@tauri-apps/plugin-dialog` | 2.9.x | MIT OR Apache-2.0 |
| `vite`, `typescript`, `vitest`, etc. (build-only) | per lockfile | MIT/Apache-2.0/etc. |

Before public distribution, collect the complete third-party license texts for
the Tauri/Rust and JavaScript dependency graph and add code signing/notarization.
The app is currently a local unsigned macOS build.
