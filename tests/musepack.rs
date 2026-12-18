//! Direct Musepack decoder-seam tests: metadata, PCM, chunk equivalence, EOF.

use std::path::{Path, PathBuf};

use musepack_rs::Error;
use musepack_rs::audio::musepack::{MpcDecoder, sv8};
use musepack_rs::audio::{self, Codec};

fn fixture(name: &str) -> Vec<u8> {
    let path = format!(
        "{}/tests/fixtures/musepack/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn decode_all(bytes: &[u8], chunk: usize) -> (Vec<f32>, usize) {
    let channels = sv8::parse(bytes).unwrap().channels as usize;
    let mut decoder = MpcDecoder::new(bytes.to_vec()).unwrap();
    let mut pcm = Vec::new();
    let mut buffer = vec![0.0f32; chunk * channels];
    loop {
        let frames = decoder.read_f32(&mut buffer).unwrap();
        if frames == 0 {
            break;
        }
        pcm.extend_from_slice(&buffer[..frames * channels]);
    }
    (pcm, channels)
}

#[test]
fn open_recognizes_sv8_and_decodes_pcm() {
    let bytes = fixture("sine44-q5.mpc");
    let mut decoder =
        audio::open(Box::new(std::io::Cursor::new(bytes.clone()))).expect("SV8 container opens");
    let info = decoder.info();
    assert_eq!(info.codec, Codec::Musepack);
    assert_eq!(info.sample_rate, 44_100);
    assert!(info.channels == 1 || info.channels == 2);
    assert_eq!(info.bits_per_sample, 0, "codec-native float marker");
    assert!(info.is_float);
    let expected = info.total_frames.unwrap();
    assert!(expected > 0);

    let channels = info.channels as usize;
    let mut pcm = Vec::new();
    let mut buffer = vec![0.0f32; 4096];
    loop {
        let frames = decoder.read_f32(&mut buffer).unwrap();
        if frames == 0 {
            break;
        }
        pcm.extend_from_slice(&buffer[..frames * channels]);
    }
    assert_eq!(pcm.len() / channels, expected as usize, "playable length");
    assert!(
        pcm.iter().any(|s| s.abs() > 0.01),
        "decoded audio is non-silent"
    );
    assert!(pcm.iter().all(|s| s.is_finite()), "no NaN/Inf");

    // Float-only: no integer representation.
    let mut pcm32 = vec![0i32; 32];
    assert!(matches!(
        decoder.read_s32(&mut pcm32),
        Err(Error::Unsupported { .. })
    ));
}

#[test]
fn all_fixtures_decode_to_the_declared_length() {
    for name in [
        "sine32-q8.mpc",
        "sine37-q4.mpc",
        "sine44-q5.mpc",
        "sine44-q7.mpc",
        "sine44-q5-48s.mpc",
        "sine48-q6.mpc",
    ] {
        let bytes = fixture(name);
        let info = sv8::parse(&bytes).unwrap();
        let expected = info.length_samples() as usize;
        let (pcm, channels) = decode_all(&bytes, 1152);
        assert_eq!(pcm.len() / channels, expected, "{name}: decoded length");
        assert!(pcm.iter().any(|s| s.abs() > 1e-4), "{name}: non-silent");
    }
}

#[test]
fn chunked_reads_are_byte_identical() {
    let bytes = fixture("sine44-q5.mpc");
    let (whole, _) = decode_all(&bytes, 1 << 20);
    for chunk in [1usize, 7, 31, 1152, 17, 4096, 3, 100_000] {
        let (part, _) = decode_all(&bytes, chunk);
        assert_eq!(part, whole, "chunk size {chunk}");
    }
}

#[test]
fn eof_is_stable_across_repeated_reads() {
    let bytes = fixture("sine44-q5.mpc");
    let mut decoder = MpcDecoder::new(bytes).unwrap();
    let mut buffer = vec![0.0f32; 2048];
    // Drain to EOF.
    let mut total = 0usize;
    loop {
        let frames = decoder.read_f32(&mut buffer).unwrap();
        if frames == 0 {
            break;
        }
        total += frames;
    }
    // Repeated reads stay at EOF and produce nothing.
    for _ in 0..3 {
        let frames = decoder.read_f32(&mut buffer).unwrap();
        assert_eq!(frames, 0);
    }
    assert!(total > 0);
}

#[test]
fn malformed_and_truncated_inputs_error_cleanly() {
    assert!(audio::open(Box::new(std::io::Cursor::new(b"MPCK".to_vec()))).is_err());
    let mut junk = b"MPCK".to_vec();
    junk.extend_from_slice(&[0xff; 64]);
    assert!(audio::open(Box::new(std::io::Cursor::new(junk))).is_err());

    // Every truncation of a valid fixture either opens+decodes partially or
    // errors; it must never panic or hang.
    let bytes = fixture("sine44-q5.mpc");
    for cut in (0..bytes.len()).step_by(97) {
        if let Ok(mut decoder) = audio::open(Box::new(std::io::Cursor::new(bytes[..cut].to_vec())))
        {
            let mut buffer = vec![0.0f32; 2048];
            let _ = decoder.read_f32(&mut buffer);
        }
    }
}

fn collect_mpc(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "mpc"))
        .collect();
    files.sort();
    out.extend(files);
}

#[test]
fn all_committed_mpc_fixtures_decode_without_block_bound_errors() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    collect_mpc(&root.join("tests/fixtures/musepack"), &mut files);
    let encoder_dir = root.join("crates/musepack-encoder/tests/data/encoder");
    let tools_dir = root.join("crates/musepack-tools/tests/data/cut");
    let have_encoder = encoder_dir.is_dir();
    let have_tools = tools_dir.is_dir();
    // In a packaged root crate the sibling workspace crates are absent; the
    // sibling corpora are skipped there while the root fixtures still run.
    collect_mpc(&encoder_dir, &mut files);
    collect_mpc(&tools_dir, &mut files);

    assert!(files.len() >= 6, "root decoder fixtures must be present");
    if have_encoder {
        assert!(
            files.iter().any(|p| p
                .file_name()
                .is_some_and(|n| n == "q10-44100-multiblock.mpc")),
            "encoder fixture corpus must be visible"
        );
    }
    if have_tools {
        assert!(
            files
                .iter()
                .any(|p| p.starts_with(&tools_dir) && p.extension().is_some_and(|e| e == "mpc")),
            "tools cut fixtures must be visible"
        );
    }

    let mut decoded_files = 0usize;
    for path in files {
        let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let info = sv8::parse(&bytes).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let channels = info.channels as usize;
        let expected = info.length_samples() as usize;
        let mut decoder = MpcDecoder::new(bytes)
            .unwrap_or_else(|e| panic!("{}: open failed: {e}", path.display()));
        let mut buffer = vec![0.0f32; 1152 * channels];
        let mut frames = 0usize;
        loop {
            let n = decoder
                .read_f32(&mut buffer)
                .unwrap_or_else(|e| panic!("{}: decode failed: {e}", path.display()));
            if n == 0 {
                break;
            }
            assert!(
                buffer[..n * channels].iter().all(|s| s.is_finite()),
                "{}: non-finite PCM",
                path.display()
            );
            frames += n;
        }
        if path.starts_with(&tools_dir) {
            // Cutting at an exact AP-block boundary can omit the 481-sample
            // synthesizer-delay tail the decoder needs beyond the declared
            // length; the stream is still valid and must decode without any
            // block-bound rejection (multi-aligned yields 73,247 frames for
            // 73,728 declared).
            assert!(
                frames > 0 && frames <= expected,
                "{}: decoded {frames}, expected at most {expected}",
                path.display()
            );
        } else {
            assert_eq!(
                frames,
                expected,
                "{}: decoded length differs from stream info",
                path.display()
            );
        }
        decoded_files += 1;
    }
    assert!(decoded_files >= 6);
}

fn push_base128(out: &mut Vec<u8>, mut value: u64) {
    let mut groups = Vec::new();
    loop {
        groups.push((value & 0x7f) as u8);
        value >>= 7;
        if value == 0 {
            break;
        }
    }
    groups.reverse();
    for (i, byte) in groups.iter().enumerate() {
        let cont = if i + 1 < groups.len() { 0x80 } else { 0 };
        out.push(byte | cont);
    }
}

fn split_ap_prefix(bytes: &[u8]) -> (Vec<u8>, usize) {
    let info = sv8::parse(bytes).unwrap();
    let offset = info.audio_offset.unwrap() as usize;
    assert_eq!(&bytes[offset..offset + 2], b"AP");
    (bytes[..offset].to_vec(), offset)
}

fn block_header(key: &[u8; 2], payload_len: usize) -> Vec<u8> {
    // Solve `declared = payload_len + 2 + encoded_varint_len`.
    let mut header_len = 0usize;
    let mut encoded = Vec::new();
    for _ in 0..8 {
        let declared = payload_len as u64 + 2 + header_len as u64;
        encoded.clear();
        push_base128(&mut encoded, declared);
        if encoded.len() == header_len {
            break;
        }
        header_len = encoded.len();
    }
    let mut out = Vec::with_capacity(2 + encoded.len());
    out.extend_from_slice(key);
    out.extend_from_slice(&encoded);
    out
}

#[test]
fn declared_bounds_and_ap_truncation_error_cleanly() {
    let bytes = fixture("sine44-q5.mpc");
    let (prefix, _audio_offset) = split_ap_prefix(&bytes);

    // Declared AP payload above INT32_MAX / 8 is rejected before any payload
    // bytes are read or buffered, even though the file ends after the header.
    let mut huge_ap = prefix.clone();
    huge_ap.extend_from_slice(&block_header(b"AP", musepack_rs::decoder::MAX_AP_BYTES + 1));
    let err = MpcDecoder::new(huge_ap)
        .err()
        .expect("oversized AP declared size");
    assert!(err.0.contains("audio block exceeds"), "{err}");

    // Non-audio blocks retain the legacy 61,173-byte cap.
    let mut huge_header = prefix.clone();
    huge_header.extend_from_slice(&block_header(
        b"RG",
        musepack_rs::decoder::MAX_BLOCK_BYTES + 1,
    ));
    let err = MpcDecoder::new(huge_header)
        .err()
        .expect("oversized header block");
    assert!(err.0.contains("block exceeds"), "{err}");

    // Truncating inside the AP payload opens (payload is streamed lazily) but
    // surfaces a clean truncation error while decoding.
    let blocks = sv8::audio_blocks(&bytes).unwrap();
    let payload_offset = blocks[0].offset as usize;
    let cut = payload_offset + (blocks[0].size as usize) / 2;
    let mut decoder = MpcDecoder::new(bytes[..cut].to_vec()).expect("open truncated AP");
    let channels = decoder.info().channels as usize;
    let mut buffer = vec![0.0f32; 1152 * channels];
    let mut saw_error = false;
    loop {
        match decoder.read_f32(&mut buffer) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) => {
                assert!(e.0.contains("truncated"), "unexpected error: {e}");
                saw_error = true;
                break;
            }
        }
    }
    assert!(saw_error, "truncated AP payload must error");
}
