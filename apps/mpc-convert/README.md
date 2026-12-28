# mpc-convert

`mpc-convert` converts FLAC, WAV, AIFF and ALAC-in-M4A files to **Musepack SV8**
(`.mpc`) using the native-Rust `musepack-encoder`. It runs as a single-file or
directory-batch CLI and exposes the `mpc_convert` library used by the desktop
GUI in `apps/gui`.

The converter pipeline is adapted from Ferrite's MIT/Apache-2.0 `aac-convert`
application, replacing the AAC/M4A/ADTS backend with Musepack SV8 encoding and
APEv2 metadata tagging (`musepack-rs::apev2`).

## Features

- Single file, directory tree, stdin (`-`) and stdout (`-o -`).
- Mono and stereo input only (1–2 channels); multichannel input is rejected.
- Sample rates 32000, 37800, 44100 and 48000 Hz pass through untouched. Other
  rates are resampled under `--resample off|auto|32000|37800|44100|48000`
  (`auto` keeps native rates, maps 88.2/176.4 kHz to 44.1 kHz and other rates
  above 48 kHz to 48 kHz).
- 16/24/32-bit integer input reaches the encoder through the native wide-PCM
  path (`MusepackEncoder::encode_s32`) without a 16-bit reduction. 32-bit
  float and resampled streams are deterministically quantized to full-scale
  `i32`, with TPDF dither by default (`--dither none` for truncation).
- `--quality 0.0..=10.0` (default `5.0`), fractional values accepted.
- Source metadata from Vorbis comments, WAV `LIST`/`INFO`, AIFF chunks and
  ALAC `ilst` atoms maps to trailing APEv2 text items; cover art embeds as
  `Cover Art (Front)` and can be extracted as `cover.jpg`/`cover.png`/
  `cover.webp`. Album artwork discovery reuses conventional files from the
  source directory and compares JPEG/PNG resolution against embedded artwork.
- ReplayGain analysis (`ebur128`) writes
  `REPLAYGAIN_TRACK_GAIN/PEAK` and `REPLAYGAIN_ALBUM_GAIN/PEAK`; peaks and
  clipping protection use sample peaks by default, and `--true-peak` opts
  into 4×-oversampled true-peak measurement. `--no-loudness` skips analysis.
  `--no-tags` keeps only the technical `ENCODER` item.
- Directory batch with recursive traversal, deterministic planning,
  collision detection, `--dry-run`, `--skip-existing`, `--jobs N` parallel
  file-level workers, structured progress, warnings and atomic no-overwrite
  publication.

## Usage

```sh
cargo run --manifest-path apps/mpc-convert/Cargo.toml -- input.flac output.mpc
cargo run --manifest-path apps/mpc-convert/Cargo.toml -- --quality 6 input.wav out.mpc
cargo run --manifest-path apps/mpc-convert/Cargo.toml -- --resample auto hi-res.flac out.mpc
cargo run --manifest-path apps/mpc-convert/Cargo.toml -- --true-peak loud.flac out.mpc
cargo run --manifest-path apps/mpc-convert/Cargo.toml -- --cover-art both tagged.flac out.mpc
cargo run --manifest-path apps/mpc-convert/Cargo.toml -- --dry-run album/ out/
cargo run --manifest-path apps/mpc-convert/Cargo.toml -- --jobs 4 --skip-existing album/ out/
cat song.flac | cargo run --manifest-path apps/mpc-convert/Cargo.toml -- - -o song.mpc
```

Run the tests with:

```sh
cargo test --manifest-path apps/mpc-convert/Cargo.toml
```

## Known limits

- The current encoder API encodes one whole in-memory PCM buffer per track, so
  memory use scales with track length rather than streaming chunk by chunk.
- Cancellation is cooperative at file boundaries (`--jobs`), not inside one
  file being encoded.
- No overwrite/force mode exists; existing outputs are never replaced.
