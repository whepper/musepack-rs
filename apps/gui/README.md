# Musepack Converter desktop GUI

A macOS-first desktop front end for the `mpc-convert` Musepack converter, built
with Tauri v2 and React. It exposes the same conversion options and defaults as
the `mpc-convert` CLI and links the converter library directly; it does not
launch the CLI as a subprocess.

The frontend and Tauri shell are adapted from Ferrite's MIT/Apache-2.0 desktop
GUI, wired to `mpc-convert` and the native Rust `musepack-encoder` instead of
AAC/M4A.

## What is in the box

- One queue for audio files and folders.
- Automatic plan preview: destination mapping, existing-output checks,
  cross-source collisions, and ignored entries before anything is written.
- Settings for Musepack quality (0.0–10.0, default 5.0), metadata and APEv2
  cover art, dithering, sample-rate policy (Auto, Off, 32/37.8/44.1/48 kHz),
  recursion, skip-existing, worker count, and activity-log detail.
- Background conversion with structured progress, cooperative file-boundary
  cancellation, per-file results, warnings/errors in the activity log, and
  output reveal via Tauri's opener plugin.
- Last-used settings and destination remembered across launches, with **Reset
  to Defaults** restoring the CLI conversion defaults.
- Light and dark appearance, keyboard-operable native controls, and reduced
  motion support.

## Layout

```text
apps/gui/
  app-icon.svg            Source icon
  src/                    React + TypeScript frontend
  src-tauri/              Tauri desktop shell (its own Cargo project)
  THIRD-PARTY-NOTICES.md  Dependency and distribution notes
  LICENSE-MIT / LICENSE-APACHE
```

The GUI contains no encoder or conversion logic. The shell resolves settings
through `mpc_convert::settings`, plans with the converter's batch planner, and
calls `convert_file_with_options` (standalone files) or
`execute_plan_with_options_events_cancel_and_loudness` (folders).

## Requirements

- macOS with Xcode Command Line Tools
- Rust 1.85+ (tested with the repository toolchain)
- Node.js 20+ and npm

## Build and run

Run from `apps/gui/`:

```sh
npm ci
npm run tauri dev          # Vite dev server + desktop app
npm test                   # frontend unit tests
npm run build              # TypeScript check + production frontend build
cargo test --locked --manifest-path src-tauri/Cargo.toml --lib
npm run tauri build        # unsigned .app bundle
```

The optimized bundle is written under
`src-tauri/target/release/bundle/macos/`.

## CLI-to-GUI mapping

| `mpc-convert` | GUI control | Default |
|---|---|---|
| `--quality 0..10` | Quality | 5.0 |
| `--no-tags` | Metadata & artwork → Write metadata tags off | On |
| `--cover-art embedded\|external\|both` | Metadata & artwork → Cover art | Embedded |
| `--dither tpdf\|none` | Sample handling → Dither | TPDF |
| `--resample off\|auto\|32000\|37800\|44100\|48000` | Sample handling → Resample audio | Auto |
| `--recursive`, `--no-recursive` | Batch → Include subfolders | On |
| `--skip-existing` | Batch → Skip existing outputs | Off |
| `--jobs N` | Batch → Parallel conversions | Auto (logical CPUs) |
| `--dry-run` | Automatic live plan + Plan details | Always before Convert |
| `-v`, `-q` | Activity log → Log detail | Normal |

Not exposed in the GUI: stdin/stdout piping (`-`, `-o -`). The GUI always
converts named files or folders into a chosen destination folder.

## Output mapping and safety

- A standalone file maps to `<destination>/<stem>.mpc`.
- A folder maps to the CLI batch layout: contents mirror under the destination,
  preserving relative directories and using lowercase `.mpc`.
- Multiple queued sources that map to the same destination are blocked in the
  plan until resolved.
- An existing destination blocks conversion unless **Skip existing outputs** is
  enabled. Planning writes nothing; conversion uses atomic, no-overwrite
  publication.

## Cancellation

Cancellation is cooperative at file boundaries: files already encoding finish
and keep their outputs; files that have not started are reported as canceled.
The first cancellation check happens as encoding begins.

## Preferences

Stored as versioned JSON at:

```text
~/Library/Application Support/dev.musepack.converter/preferences.json
```

Invalid, corrupt, or unknown-version data falls back to the shared CLI defaults
with a startup notice. **Reset to Defaults** restores every conversion setting
(and log detail) but leaves the destination, queue, and logs alone.

## Known limits

- No presets, playback, retagging mode, or saved queue across launches.
- Cancellation does not interrupt work inside a single encoding file.
- macOS only for packaging; the app bundle is unsigned.
- The encoder buffers one whole track's PCM before encoding, so memory scales
  with track length. The project's wider license/notice collection for the full
  Tauri/Rust dependency graph should be completed before public distribution.

## Licensing

The GUI application code is licensed `MIT OR Apache-2.0` (see `LICENSE-MIT` and
`LICENSE-APACHE`). It links `mpc-convert` (MIT OR Apache-2.0), the LGPL-2.1-or-later
`musepack-encoder`, and the BSD-3-Clause root `musepack-rs` crate. See
[`THIRD-PARTY-NOTICES.md`](THIRD-PARTY-NOTICES.md) before distributing any
binary built from this directory.
