//! Encoder → decoder round-trip for a high-quality multi-megabit stream whose
//! first `AP` payload exceeds the non-audio `MAX_BLOCK_BYTES` bound.

use musepack_encoder::encoder::{EncoderConfig, MusepackEncoder};
use musepack_rs::MpcDecoder;
use musepack_rs::audio::musepack::sv8;

fn lcg(state: &mut u32) -> u32 {
    *state = state.wrapping_mul(1664525).wrapping_add(1013904223);
    *state
}

fn signed16(state: u32) -> i16 {
    (((state >> 16) & 0xFFFF) as i32 - 32768) as i16
}

fn noise_pcm(frames: usize) -> Vec<i16> {
    let mut sl = 0x1234_5678u32;
    let mut sr = 0x9ABC_DEF0u32;
    let mut out = Vec::with_capacity(frames * 2);
    for _ in 0..frames {
        out.push(signed16(lcg(&mut sl)));
        out.push(signed16(lcg(&mut sr)));
    }
    out
}

#[test]
fn encoded_large_ap_payload_round_trips_through_decoder() {
    let frames = 93_728usize;
    let pcm = noise_pcm(frames);
    let mut encoder = MusepackEncoder::new(EncoderConfig::new(10.0, 44_100, 2)).unwrap();
    let encoded = encoder.encode(&pcm).expect("encode q10 noise");
    let blocks = sv8::audio_blocks(&encoded).expect("audio blocks");
    assert!(
        blocks
            .iter()
            .any(|b| b.size > musepack_rs::decoder::MAX_BLOCK_BYTES as u64),
        "encoded stream must contain an AP payload above the header-block bound"
    );

    let info = sv8::parse(&encoded).expect("parse encoded stream");
    assert_eq!(info.length_samples(), frames as u64);

    let mut decoder = MpcDecoder::new(encoded).expect("decoder opens encoded stream");
    let mut decoded = Vec::new();
    let mut buffer = vec![0.0f32; 1152 * 2];
    loop {
        let n = decoder.read_f32(&mut buffer).expect("decode round-trip");
        if n == 0 {
            break;
        }
        assert!(buffer[..n * 2].iter().all(|s| s.is_finite()));
        decoded.extend_from_slice(&buffer[..n * 2]);
    }
    assert_eq!(decoded.len() / 2, frames, "gapless round-trip length");
    assert!(
        decoded.iter().any(|s| s.abs() > 0.01),
        "decoded signal is non-silent"
    );
}
