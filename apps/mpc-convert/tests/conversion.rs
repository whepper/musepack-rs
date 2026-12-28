use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use mpc_convert::{
    ConvertError, ConvertOptions, CoverArtAction, CoverArtMode, DitherMode, ResampleMode,
    convert_file_with_options, convert_file_with_options_and_loudness,
};
use musepack_rs::apev2;
use musepack_rs::{MpcDecoder, sv8};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "mpc-convert-test-{}-{label}-{sequence}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn decode(bytes: &[u8]) -> (sv8::MusepackInfo, Vec<f32>) {
    let info = sv8::parse(bytes).expect("valid SV8 header");
    let mut decoder = MpcDecoder::new(bytes.to_vec()).expect("decoder opens output");
    let channels = info.channels as usize;
    let mut pcm = Vec::new();
    let mut frame = vec![0.0f32; 1152 * channels];
    loop {
        let frames = decoder.read_f32(&mut frame).expect("decode output");
        if frames == 0 {
            break;
        }
        pcm.extend_from_slice(&frame[..frames * channels]);
    }
    (info, pcm)
}

#[test]
fn converts_flac_and_produces_decodable_stream_with_apev2_encoder_tag() {
    let dir = TempDir::new("basic");
    let out = dir.path.join("out.mpc");
    let (summary, diagnostics, covers) = convert_file_with_options(
        &fixture("stereo-48k-16.flac"),
        &out,
        &ConvertOptions::default(),
    )
    .unwrap();
    assert_eq!(summary.properties.sample_rate, 48_000);
    assert_eq!(summary.properties.channels, 2);
    assert_eq!(summary.quality, 5.0);
    assert_eq!(summary.encoded_frames, 12_000);
    assert_eq!(summary.output_bytes, fs::metadata(&out).unwrap().len());
    assert!(covers.is_empty());
    assert!(diagnostics.mapped == 0);

    let bytes = fs::read(&out).unwrap();
    let (info, pcm) = decode(&bytes);
    assert_eq!(info.sample_rate, 48_000);
    assert_eq!(info.channels, 2);
    assert_eq!(info.samples, 12_000);
    assert!(!pcm.is_empty());

    let tags = apev2::read_tags(&mut std::io::Cursor::new(&bytes)).unwrap();
    let encoder = tags
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("ENCODER"))
        .expect("ENCODER item");
    assert!(encoder.1.contains("mpc-convert"));
}

#[test]
fn supports_all_input_containers_and_native_rates() {
    let dir = TempDir::new("containers");
    for (name, rate) in [
        ("mono-441k-16.flac", 44_100u32),
        ("mono-32k-16.flac", 32_000),
        ("stereo-48k-16.wav", 48_000),
        ("stereo-48k-16.aiff", 48_000),
        ("stereo-48k-16.m4a", 48_000),
        ("mono-441k-16.m4a", 44_100),
    ] {
        let out = dir.path.join(format!("{}.mpc", name.replace('.', "_")));
        let summary = convert_file_with_options(&fixture(name), &out, &ConvertOptions::default())
            .unwrap()
            .0;
        let bytes = fs::read(&out).unwrap();
        let (info, pcm) = decode(&bytes);
        assert_eq!(info.sample_rate, rate, "{name}");
        assert!(!pcm.is_empty(), "{name}");
        assert_eq!(summary.properties.sample_rate, rate, "{name}");
    }
}

#[test]
fn rejects_non_alac_mp4_and_multichannel_and_bad_rates() {
    let dir = TempDir::new("reject");
    let out = dir.path.join("x.mpc");
    let err = convert_file_with_options(
        &fixture("three-channel-48k-16.flac"),
        &out,
        &ConvertOptions::default(),
    )
    .unwrap_err();
    assert!(matches!(err, ConvertError::UnsupportedChannels(3)), "{err}");

    let err = convert_file_with_options(
        &fixture("hires-stereo-96k-24.wav"),
        &out,
        &ConvertOptions {
            resample: ResampleMode::Off,
            ..ConvertOptions::default()
        },
    )
    .unwrap_err();
    assert!(
        matches!(err, ConvertError::UnsupportedSampleRate(96_000)),
        "{err}"
    );

    // AAC m4a (if fixture copied) is not an admitted codec.
    let aac = fixture("mono-441k-16.aac");
    if aac.exists() {
        let err = convert_file_with_options(&aac, &out, &ConvertOptions::default()).unwrap_err();
        assert!(matches!(err, ConvertError::UnsupportedInput(_)), "{err}");
    }

    let err = convert_file_with_options(
        &fixture("stereo-48k-16.flac"),
        &out,
        &ConvertOptions {
            quality: 11.0,
            ..ConvertOptions::default()
        },
    )
    .unwrap_err();
    assert!(matches!(err, ConvertError::InvalidQuality(_)), "{err}");
}

#[test]
fn resampling_honours_auto_and_fixed_targets() {
    let dir = TempDir::new("resample");
    for (name, expected_rate) in [
        ("hires-stereo-96k-24.wav", 48_000u32),
        ("hires-stereo-882k-24.wav", 44_100),
        ("hires-mono-882k-24.wav", 44_100),
        ("mono-441k-16.flac", 44_100),
    ] {
        let out = dir.path.join(format!("{}.mpc", name.replace('.', "_")));
        let (summary, diagnostics, _) =
            convert_file_with_options(&fixture(name), &out, &ConvertOptions::default()).unwrap();
        assert_eq!(summary.properties.sample_rate, expected_rate, "{name}");
        let bytes = fs::read(&out).unwrap();
        let (info, pcm) = decode(&bytes);
        assert_eq!(info.sample_rate, expected_rate, "{name}");
        assert!(!pcm.is_empty(), "{name}");
        if name.contains("hires") {
            assert!(
                diagnostics.warnings.iter().any(|w| w.contains("resampled")),
                "{name}: {:?}",
                diagnostics.warnings
            );
        }
    }

    let out = dir.path.join("fixed32.mpc");
    let summary = convert_file_with_options(
        &fixture("mono-441k-16.flac"),
        &out,
        &ConvertOptions {
            resample: ResampleMode::Fixed(32_000),
            ..ConvertOptions::default()
        },
    )
    .unwrap()
    .0;
    assert_eq!(summary.properties.sample_rate, 32_000);
    assert_eq!(fs::read(&out).unwrap().len() as u64, summary.output_bytes);
}

#[test]
fn wide_integer_and_float_inputs_convert() {
    let dir = TempDir::new("wide");
    for name in [
        "stereo-48k-24.flac",
        "stereo-48k-24.wav",
        "stereo-48k-24.aiff",
        "int32-stereo-48k.wav",
        "float-stereo-48k.wav",
    ] {
        let out = dir.path.join(format!("{}.mpc", name.replace('.', "_")));
        let (summary, diagnostics, _) = convert_file_with_options(
            &fixture(name),
            &out,
            &ConvertOptions {
                dither: DitherMode::Tpdf,
                ..ConvertOptions::default()
            },
        )
        .unwrap_or_else(|err| panic!("{name}: {err}"));
        assert!(summary.output_bytes > 64, "{name}");
        if name.starts_with("float") {
            assert!(
                diagnostics
                    .warnings
                    .iter()
                    .any(|w| w.contains("32-bit float") && w.contains("TPDF")),
                "{name}: {:?}",
                diagnostics.warnings
            );
        } else {
            // Integer inputs preserve their native width without a precision
            // reduction notice.
            assert!(
                !diagnostics.warnings.iter().any(|w| w.contains("quantized")),
                "{name}: {:?}",
                diagnostics.warnings
            );
        }
        let bytes = fs::read(&out).unwrap();
        assert_eq!(decode(&bytes).0.channels, 2, "{name}");
    }
}

#[test]
fn metadata_maps_to_apev2_items_and_cover_art_embeds() {
    let dir = TempDir::new("tags");
    let out = dir.path.join("tagged.mpc");
    let (_, diagnostics, _) = convert_file_with_options(
        &fixture("tagged-full-48k-16.flac"),
        &out,
        &ConvertOptions::default(),
    )
    .unwrap();
    let bytes = fs::read(&out).unwrap();
    let tags = apev2::read_tags(&mut std::io::Cursor::new(&bytes)).unwrap();
    let get = |key: &str| {
        tags.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(get("TITLE"), Some("Multi Title"));
    assert_eq!(get("ARTIST"), Some("Artist B; Artist A"));
    assert_eq!(get("ALBUM"), Some("Multi Album"));
    assert_eq!(
        get("ALBUMARTIST"),
        Some("Album Artist One; Album Artist Two")
    );
    assert_eq!(get("GENRE"), Some("Genre One; Genre Two"));
    assert_eq!(get("COMPOSER"), Some("Composer One; Composer Two"));
    assert_eq!(get("COMMENT"), Some("Comment One; Comment Two"));
    assert_eq!(get("YEAR"), Some("2020-01-01; 2019-01-01"));
    assert_eq!(get("TRACK"), Some("7/9"));
    assert_eq!(get("DISC"), Some("1/3"));
    assert!(!tags.iter().any(|(k, _)| {
        k.eq_ignore_ascii_case("ENCODER")
            && tags
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("ENCODER"))
                .count()
                > 1
    }));
    assert!(diagnostics.mapped >= 10);
    let cover = apev2::read_cover_art(&mut std::io::Cursor::new(&bytes))
        .unwrap()
        .expect("embedded cover");
    assert!(cover.starts_with(&[0xFF, 0xD8]), "JPEG cover retained");
}

#[test]
fn metadata_from_wav_aiff_and_alac_sources_maps() {
    let dir = TempDir::new("source-tags");
    let wav_out = dir.path.join("wav.mpc");
    convert_file_with_options(
        &fixture("tagged-wav-48k-16.wav"),
        &wav_out,
        &ConvertOptions::default(),
    )
    .unwrap();
    let tags = apev2::read_tags(&mut std::io::Cursor::new(fs::read(&wav_out).unwrap())).unwrap();
    assert!(
        tags.iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("TITLE") && v == "WAV Title")
    );
    assert!(
        tags.iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("TRACK") && v == "5/12")
    );

    let aiff_out = dir.path.join("aiff.mpc");
    convert_file_with_options(
        &fixture("tagged-aiff-48k-16.aiff"),
        &aiff_out,
        &ConvertOptions::default(),
    )
    .unwrap();
    let tags = apev2::read_tags(&mut std::io::Cursor::new(fs::read(&aiff_out).unwrap())).unwrap();
    assert!(
        tags.iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("TITLE") && v == "AIFF Title")
    );
    assert!(
        tags.iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("COMMENT") && v == "AIFF Comment")
    );

    let alac_out = dir.path.join("alac.mpc");
    let (_, diag, _) = convert_file_with_options(
        &fixture("tagged-alac-48k-16.m4a"),
        &alac_out,
        &ConvertOptions::default(),
    )
    .unwrap();
    let bytes = fs::read(&alac_out).unwrap();
    assert_eq!(decode(&bytes).0.channels, 2);
    let tags = apev2::read_tags(&mut std::io::Cursor::new(&bytes)).unwrap();
    assert!(tags.iter().any(|(k, _)| k.eq_ignore_ascii_case("ENCODER")));
    assert!(diag.warnings.iter().all(|w| !w.contains("tags not copied")));
}

#[test]
fn cover_art_external_and_both_modes_publish_without_overwriting() {
    let dir = TempDir::new("cover");
    let external_out = dir.path.join("external.mpc");
    let (_, _, reports) = convert_file_with_options(
        &fixture("tagged-cover-jpeg-48k-16.flac"),
        &external_out,
        &ConvertOptions {
            cover_art: CoverArtMode::External,
            ..ConvertOptions::default()
        },
    )
    .unwrap();
    assert_eq!(reports.len(), 1);
    assert!(matches!(reports[0].action, CoverArtAction::Written));
    assert_eq!(reports[0].file_name.as_deref(), Some("cover.jpg"));
    assert!(dir.path.join("cover.jpg").exists());
    let bytes = fs::read(&external_out).unwrap();
    assert!(
        apev2::read_cover_art(&mut std::io::Cursor::new(&bytes))
            .unwrap()
            .is_none()
    );

    let dir2 = TempDir::new("cover-both");
    let both_out = dir2.path.join("both.mpc");
    let (_, _, reports) = convert_file_with_options(
        &fixture("tagged-cover-png-48k-16.flac"),
        &both_out,
        &ConvertOptions {
            cover_art: CoverArtMode::Both,
            ..ConvertOptions::default()
        },
    )
    .unwrap();
    assert!(matches!(reports[0].action, CoverArtAction::Written));
    assert!(dir2.path.join("cover.png").exists());
    let bytes = fs::read(&both_out).unwrap();
    assert!(
        apev2::read_cover_art(&mut std::io::Cursor::new(&bytes))
            .unwrap()
            .is_some()
    );

    // Existing external file is never overwritten by a rerun into another audio name.
    let second_out = dir2.path.join("second.mpc");
    fs::write(dir2.path.join("cover.png"), b"keep").unwrap();
    let (_, _, reports) = convert_file_with_options(
        &fixture("tagged-cover-png-48k-16.flac"),
        &second_out,
        &ConvertOptions {
            cover_art: CoverArtMode::External,
            ..ConvertOptions::default()
        },
    )
    .unwrap();
    assert!(matches!(reports[0].action, CoverArtAction::Existing));
    assert_eq!(fs::read(dir2.path.join("cover.png")).unwrap(), b"keep");
}

#[test]
fn no_tags_writes_only_technical_encoder_item_and_no_cover_or_loudness() {
    let dir = TempDir::new("notags");
    let out = dir.path.join("notags.mpc");
    let (_, diag, _) = convert_file_with_options(
        &fixture("tagged-full-48k-16.flac"),
        &out,
        &ConvertOptions {
            write_tags: false,
            ..ConvertOptions::default()
        },
    )
    .unwrap();
    let bytes = fs::read(&out).unwrap();
    let tags = apev2::read_tags(&mut std::io::Cursor::new(&bytes)).unwrap();
    assert_eq!(tags.len(), 1);
    assert!(tags[0].0.eq_ignore_ascii_case("ENCODER"));
    assert!(
        apev2::read_cover_art(&mut std::io::Cursor::new(&bytes))
            .unwrap()
            .is_none()
    );
    assert!(diag.warnings.is_empty());
}

#[test]
fn loudness_writes_replaygain_tags_and_no_loudness_skips_them() {
    let dir = TempDir::new("loudness");
    let out = dir.path.join("loud.mpc");
    let (_, _, _) = convert_file_with_options(
        &fixture("loud-tone-48k-16.flac"),
        &out,
        &ConvertOptions::default(),
    )
    .unwrap();
    let bytes = fs::read(&out).unwrap();
    let tags = apev2::read_tags(&mut std::io::Cursor::new(&bytes)).unwrap();
    let keys: Vec<&str> = tags.iter().map(|(k, _)| k.as_str()).collect();
    assert!(
        keys.iter()
            .any(|k| k.eq_ignore_ascii_case("REPLAYGAIN_TRACK_GAIN")),
        "{keys:?}"
    );
    assert!(
        keys.iter()
            .any(|k| k.eq_ignore_ascii_case("REPLAYGAIN_TRACK_PEAK")),
        "{keys:?}"
    );
    assert!(!keys.iter().any(|k| k.eq_ignore_ascii_case("iTunNORM")));

    let out2 = dir.path.join("noloud.mpc");
    convert_file_with_options_and_loudness(
        &fixture("loud-tone-48k-16.flac"),
        &out2,
        &ConvertOptions::default(),
        false,
    )
    .unwrap();
    let tags = apev2::read_tags(&mut std::io::Cursor::new(fs::read(&out2).unwrap())).unwrap();
    assert!(
        !tags
            .iter()
            .any(|(k, _)| k.to_ascii_uppercase().starts_with("REPLAYGAIN"))
    );
}

#[test]
fn sample_peak_is_the_default_and_true_peak_is_opt_in() {
    let dir = TempDir::new("peak-mode");
    let input = fixture("loud-tone-48k-16.flac");
    let sample_out = dir.path.join("sample.mpc");
    let true_out = dir.path.join("true.mpc");
    convert_file_with_options(&input, &sample_out, &ConvertOptions::default()).unwrap();
    convert_file_with_options(
        &input,
        &true_out,
        &ConvertOptions {
            true_peak: true,
            ..ConvertOptions::default()
        },
    )
    .unwrap();

    let peak = |path: &Path| {
        let bytes = fs::read(path).unwrap();
        let tags = apev2::read_tags(&mut std::io::Cursor::new(&bytes)).unwrap();
        tags.into_iter()
            .find(|(key, _)| key.eq_ignore_ascii_case("REPLAYGAIN_TRACK_PEAK"))
            .map(|(_, value)| value)
            .expect("ReplayGain peak tag")
    };
    let sample_peak = peak(&sample_out);
    let true_peak = peak(&true_out);
    assert_eq!(sample_peak, "0.125000");
    assert_eq!(true_peak, "0.125100");
    assert!(
        true_peak.parse::<f64>().unwrap() > sample_peak.parse::<f64>().unwrap(),
        "sample {sample_peak}, true {true_peak}"
    );
}

#[test]
fn existing_output_is_never_overwritten() {
    let dir = TempDir::new("no-overwrite");
    let out = dir.path.join("existing.mpc");
    fs::write(&out, b"sentinel").unwrap();
    let err = convert_file_with_options(
        &fixture("stereo-48k-16.flac"),
        &out,
        &ConvertOptions::default(),
    )
    .unwrap_err();
    assert!(matches!(err, ConvertError::OutputExists(_)), "{err}");
    assert_eq!(fs::read(&out).unwrap(), b"sentinel");
}

#[test]
fn output_is_deterministic_across_repeated_conversions() {
    let dir = TempDir::new("deterministic");
    let first = dir.path.join("first.mpc");
    let second = dir.path.join("second.mpc");
    let options = ConvertOptions::default();
    convert_file_with_options(&fixture("tagged-full-48k-16.flac"), &first, &options).unwrap();
    convert_file_with_options(&fixture("tagged-full-48k-16.flac"), &second, &options).unwrap();
    assert_eq!(fs::read(&first).unwrap(), fs::read(&second).unwrap());
}
