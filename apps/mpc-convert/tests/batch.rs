use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use mpc_convert::batch::{
    BatchFileOutcome, BatchOptions, execute_plan_with_options_events_cancel_and_loudness,
    is_supported_input, plan_batch,
};
use mpc_convert::{CoverArtMode, DitherMode, ResampleMode};
use musepack_rs::apev2;

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "mpc-convert-batch-test-{}-{label}-{sequence}",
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

fn copy_fixture(input: &Path, relative: &str) {
    let destination = input.join(relative);
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::copy(fixture(relative_source(relative)), destination).unwrap();
}

fn relative_source(relative: &str) -> &str {
    // Use a valid fixture matching the extension, ignoring the original name.
    let lower = relative.to_ascii_lowercase();
    if lower.ends_with(".wav") {
        "stereo-48k-16.wav"
    } else if lower.ends_with(".aiff") {
        "stereo-48k-16.aiff"
    } else if lower.ends_with(".m4a") {
        "stereo-48k-16.m4a"
    } else if lower.contains("mono") {
        "mono-441k-16.flac"
    } else {
        "stereo-48k-16.flac"
    }
}

#[test]
fn supported_input_extension_matching() {
    assert!(is_supported_input(Path::new("song.FLAC")));
    assert!(is_supported_input(Path::new("song.aif")));
    assert!(is_supported_input(Path::new("song.alac")));
    assert!(!is_supported_input(Path::new("song.mpc")));
    assert!(!is_supported_input(Path::new("song.mp3")));
}

#[test]
fn plan_is_deterministic_recursive_and_skips_ignored_extensions() {
    let root = TempDir::new("plan");
    let input = root.path.join("in");
    let output = root.path.join("out");
    fs::create_dir_all(&input).unwrap();
    copy_fixture(&input, "b.flac");
    copy_fixture(&input, "sub/a.wav");
    fs::write(input.join("notes.txt"), b"ignored").unwrap();

    let recursive = plan_batch(&input, &output, true).unwrap();
    let names: Vec<String> = recursive
        .entries
        .iter()
        .map(|e| e.relative_input.display().to_string())
        .collect();
    assert_eq!(names, vec!["b.flac", "sub/a.wav"]);
    assert!(
        recursive
            .entries
            .iter()
            .all(|e| e.relative_output.extension().unwrap() == "mpc")
    );
    assert_eq!(recursive.ignored.len(), 1);

    let flat = plan_batch(&input, &output, false).unwrap();
    assert_eq!(flat.entries.len(), 1);
    assert_eq!(flat.entries[0].relative_input, PathBuf::from("b.flac"));
    assert_eq!(flat.ignored.len(), 2);
}

#[test]
fn duplicate_destinations_abort_before_writing() {
    let root = TempDir::new("collision");
    let input = root.path.join("in");
    let output = root.path.join("out");
    fs::create_dir_all(&input).unwrap();
    fs::copy(fixture("stereo-48k-16.flac"), input.join("same.flac")).unwrap();
    fs::copy(fixture("stereo-48k-16.wav"), input.join("same.wav")).unwrap();
    let err = plan_batch(&input, &output, true).unwrap_err();
    assert!(matches!(
        err,
        mpc_convert::batch::BatchError::DuplicateDestination { .. }
    ));
    assert!(!output.exists());
}

#[test]
fn dry_run_creates_nothing_and_probes_inputs() {
    let root = TempDir::new("dry");
    let input = root.path.join("in");
    let output = root.path.join("out");
    fs::create_dir_all(&input).unwrap();
    copy_fixture(&input, "a.flac");
    fs::copy(fixture("hires-stereo-96k-24.wav"), input.join("hires.wav")).unwrap();
    let plan = plan_batch(&input, &output, true).unwrap();
    let options = BatchOptions {
        dry_run: true,
        ..BatchOptions::default()
    };
    let mut events = Vec::new();
    let execution = execute_plan_with_options_events_cancel_and_loudness(
        &plan,
        &options,
        true,
        || false,
        |event| events.push(format!("{event:?}")),
    )
    .unwrap();
    assert!(!output.exists(), "dry run must not create output root");
    assert_eq!(execution.outcome.summary.failed, 0);
    assert_eq!(execution.outcome.summary.converted, 2);
    assert!(
        execution
            .outcome
            .results
            .iter()
            .any(|r| matches!(r.outcome, BatchFileOutcome::PlannedResample { .. }))
    );
    assert!(events.iter().any(|e| e.contains("FilePlanned")));
}

#[test]
fn parallel_batch_output_matches_sequential_and_writes_tags_and_covers() {
    let root = TempDir::new("parallel");
    let input = root.path.join("in");
    fs::create_dir_all(&input).unwrap();
    fs::copy(fixture("stereo-48k-16.flac"), input.join("one.flac")).unwrap();
    fs::copy(fixture("mono-441k-16.flac"), input.join("two.flac")).unwrap();
    fs::copy(
        fixture("tagged-cover-jpeg-48k-16.flac"),
        input.join("cover.flac"),
    )
    .unwrap();
    let plan = plan_batch(&input, &root.path.join("out1"), true).unwrap();
    let options = BatchOptions {
        jobs: 1,
        cover_art: CoverArtMode::Both,
        ..BatchOptions::default()
    };
    let sequential = execute_plan_with_options_events_cancel_and_loudness(
        &plan,
        &options,
        true,
        || false,
        |_| {},
    )
    .unwrap();
    assert_eq!(sequential.outcome.summary.converted, 3);
    assert_eq!(sequential.outcome.summary.failed, 0);
    let out1 = root.path.join("out1");
    let bytes1: Vec<Vec<u8>> = ["one.mpc", "two.mpc", "cover.mpc"]
        .iter()
        .map(|name| fs::read(out1.join(name)).unwrap())
        .collect();
    assert!(out1.join("cover.jpg").exists());

    let plan2 = plan_batch(&input, &root.path.join("out2"), true).unwrap();
    let options2 = BatchOptions {
        jobs: 4,
        cover_art: CoverArtMode::Both,
        ..BatchOptions::default()
    };
    let parallel = execute_plan_with_options_events_cancel_and_loudness(
        &plan2,
        &options2,
        true,
        || false,
        |_| {},
    )
    .unwrap();
    assert_eq!(parallel.outcome.summary.converted, 3);
    let out2 = root.path.join("out2");
    for (name, expected) in ["one.mpc", "two.mpc", "cover.mpc"].iter().zip(&bytes1) {
        assert_eq!(&fs::read(out2.join(name)).unwrap(), expected, "{name}");
    }
    assert!(out2.join("cover.jpg").exists());

    let tagged = fs::read(out1.join("cover.mpc")).unwrap();
    let tags = apev2::read_tags(&mut std::io::Cursor::new(&tagged)).unwrap();
    assert!(tags.iter().any(|(k, _)| k.eq_ignore_ascii_case("TITLE")));
    assert!(
        apev2::read_cover_art(&mut std::io::Cursor::new(&tagged))
            .unwrap()
            .is_some()
    );
}

#[test]
fn skip_existing_skips_without_rewriting_and_without_reanalyzing_album() {
    let root = TempDir::new("skip");
    let input = root.path.join("in");
    let output = root.path.join("out");
    fs::create_dir_all(&input).unwrap();
    fs::copy(fixture("loud-tone-48k-16.flac"), input.join("track.flac")).unwrap();
    let plan = plan_batch(&input, &output, true).unwrap();
    let first_options = BatchOptions::default();
    let first = execute_plan_with_options_events_cancel_and_loudness(
        &plan,
        &first_options,
        true,
        || false,
        |_| {},
    )
    .unwrap();
    assert_eq!(first.outcome.summary.converted, 1);
    let destination = output.join("track.mpc");
    let before = fs::read(&destination).unwrap();

    let second_plan = plan_batch(&input, &output, true).unwrap();
    let second_options = BatchOptions {
        skip_existing: true,
        ..BatchOptions::default()
    };
    let mut loudness_events = 0usize;
    let second = execute_plan_with_options_events_cancel_and_loudness(
        &second_plan,
        &second_options,
        true,
        || false,
        |event| {
            if format!("{event:?}").contains("LoudnessFinished") {
                loudness_events += 1;
            }
        },
    )
    .unwrap();
    assert_eq!(second.outcome.summary.skipped, 1);
    assert_eq!(second.outcome.summary.failed, 0);
    assert_eq!(loudness_events, 0);
    assert_eq!(fs::read(&destination).unwrap(), before);
}

#[test]
fn cancellation_marks_pending_files_and_leaves_no_partials() {
    let root = TempDir::new("cancel");
    let input = root.path.join("in");
    let output = root.path.join("out");
    fs::create_dir_all(&input).unwrap();
    fs::copy(fixture("stereo-48k-16.flac"), input.join("a.flac")).unwrap();
    fs::copy(fixture("mono-441k-16.flac"), input.join("b.flac")).unwrap();
    let plan = plan_batch(&input, &output, true).unwrap();
    let options = BatchOptions {
        jobs: 1,
        write_tags: false,
        ..BatchOptions::default()
    };
    let canceled = AtomicBool::new(true);
    let execution = execute_plan_with_options_events_cancel_and_loudness(
        &plan,
        &options,
        false,
        || canceled.load(Ordering::SeqCst),
        |_| {},
    )
    .unwrap();
    assert_eq!(execution.outcome.summary.converted, 0);
    assert_eq!(execution.outcome.summary.failed, 2);
    assert!(!output.exists() || fs::read_dir(&output).unwrap().next().is_none());
}

#[test]
fn batch_respects_dither_and_resample_options() {
    let root = TempDir::new("options");
    let input = root.path.join("in");
    let output = root.path.join("out");
    fs::create_dir_all(&input).unwrap();
    fs::copy(fixture("float-stereo-48k.wav"), input.join("float.wav")).unwrap();
    fs::copy(fixture("hires-mono-882k-24.wav"), input.join("hires.wav")).unwrap();
    let plan = plan_batch(&input, &output, true).unwrap();
    let options = BatchOptions {
        jobs: 2,
        dither: DitherMode::None,
        resample: ResampleMode::Auto,
        ..BatchOptions::default()
    };
    let execution = execute_plan_with_options_events_cancel_and_loudness(
        &plan,
        &options,
        true,
        || false,
        |_| {},
    )
    .unwrap();
    assert_eq!(execution.outcome.summary.converted, 2);
    let bytes = fs::read(output.join("hires.mpc")).unwrap();
    let info = musepack_rs::sv8::parse(&bytes).unwrap();
    assert_eq!(info.sample_rate, 44_100);
    assert_eq!(info.channels, 1);
}
