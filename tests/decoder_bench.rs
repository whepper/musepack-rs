//! Release-mode decoder throughput benchmarks over the committed SV8 fixtures.
//!
//! Measurement only: uses the public streaming decoder API, fresh decoder per
//! iteration, and black-boxes the decoded PCM so the work cannot be elided.
//!
//! Run with:
//! ```sh
//! cargo test --release --test decoder_bench -- --ignored --nocapture
//! ```

use std::time::{Duration, Instant};

use musepack_rs::MpcDecoder;

const FIXTURES: [&str; 6] = [
    "sine32-q8.mpc",
    "sine37-q4.mpc",
    "sine44-q5.mpc",
    "sine44-q7.mpc",
    "sine44-q5-48s.mpc",
    "sine48-q6.mpc",
];

fn median(mut v: Vec<Duration>) -> Duration {
    v.sort_unstable();
    v[v.len() / 2]
}

fn minimum(v: &[Duration]) -> Duration {
    *v.iter().min().unwrap()
}

fn sink_pcm(pcm: &[f32]) -> u64 {
    let mut acc = pcm.len() as u64;
    for &sample in pcm {
        acc = acc
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .wrapping_add(u64::from(sample.to_bits()).rotate_left((acc & 31) as u32));
    }
    acc
}

fn measure(warmup: usize, iters: usize, mut f: impl FnMut()) -> Vec<Duration> {
    for _ in 0..warmup {
        f();
    }
    let mut times = Vec::with_capacity(iters);
    for _ in 0..iters {
        let t0 = Instant::now();
        f();
        times.push(t0.elapsed());
    }
    times
}

struct DecodeRow {
    fixture: &'static str,
    rate: u32,
    channels: usize,
    frames: usize,
    min: Duration,
    median: Duration,
}

fn bench_decode(name: &'static str, bytes: &[u8]) -> DecodeRow {
    let mut decoder = MpcDecoder::new(bytes.to_vec()).expect("decoder");
    let info = decoder.info().clone();
    let channels = info.channels as usize;
    let rate = info.sample_rate;
    let mut buffer = vec![0.0f32; 1152 * channels];
    let mut frames = 0usize;
    let mut checksum = 0u64;
    loop {
        let n = decoder.read_f32(&mut buffer).expect("decode");
        if n == 0 {
            break;
        }
        frames += n;
        checksum ^= sink_pcm(&buffer[..n * channels]);
    }
    std::hint::black_box(checksum);
    assert_eq!(
        frames,
        info.length_samples() as usize,
        "{name}: frame count"
    );

    let times = measure(2, 9, || {
        let mut decoder = MpcDecoder::new(bytes.to_vec()).expect("decoder");
        let mut buffer = vec![0.0f32; 1152 * channels];
        loop {
            let n = decoder.read_f32(&mut buffer).expect("decode");
            if n == 0 {
                break;
            }
            std::hint::black_box(&buffer[..n * channels]);
        }
    });
    DecodeRow {
        fixture: name,
        rate,
        channels,
        frames,
        min: minimum(&times),
        median: median(times),
    }
}

#[test]
#[ignore = "benchmark; run with --release --ignored --nocapture"]
fn bench_decoder_fixtures() {
    println!(
        "{:<20} {:>7} {:>4} {:>8} {:>11} {:>11} {:>10}",
        "fixture", "rate", "ch", "audio", "min", "median", "realtime"
    );
    for name in FIXTURES {
        let path = format!(
            "{}/tests/fixtures/musepack/{name}",
            env!("CARGO_MANIFEST_DIR")
        );
        let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
        let r = bench_decode(name, &bytes);
        let secs_audio = r.frames as f64 / f64::from(r.rate);
        println!(
            "{:<20} {:>7} {:>4} {:>7.2}s {:>10.1?} {:>10.1?} {:>9.1}x",
            r.fixture,
            r.rate,
            r.channels,
            secs_audio,
            r.min,
            r.median,
            secs_audio / r.median.as_secs_f64(),
        );
    }
}
