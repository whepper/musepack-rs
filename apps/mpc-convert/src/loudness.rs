//! Native loudness analysis and ReplayGain 2.0 APEv2 tagging.
//!
//! Analysis runs on source PCM through the validated `ebur128` 0.1.11
//! dependency (EBU R128, HISTOGRAM mode). Albums are source-parent
//! directories; every member is analyzed before any conversion publishes, so
//! the single-publication/no-rewrite guarantee holds by construction.
//!
//! - Fixed reference: **−18.0 LUFS**. Track and album gains are
//!   `−18.0 − integrated`, measured peaks verbatim.
//! - Peaks are sample peaks by default. The opt-in true-peak mode uses
//!   `ebur128`'s 4×-oversampled `TRUE_PEAK` measurement at the encoder rate.
//! - Positive-only clipping protection is applied independently to track
//!   gain (vs track peak) and album gain (vs album peak); adjusted gains
//!   never drop below `+0.00 dB`; encoded samples are never modified.
//! - Protection caps the predicted peak at −1 dB with the `+0.00 dB` floor
//!   retained (`−1 dBTP` in true-peak mode).
//! - Unmeasurable tracks (silence / below the gating threshold) and analysis
//!   failures omit loudness tags with warnings; conversion still succeeds.
//!   An album with any unanalyzable member omits album-level tags (never a
//!   subset result presented as complete) with one album-level warning.
//! - `--no-tags`, `--no-loudness`, and dry-run skip analysis (callers enforce).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, SyncSender};
use std::thread::{self, JoinHandle};

use ebur128::{Channel, EbuR128, Mode};

use crate::audio::AudioSource;
use crate::progress::LoudnessOutcome;
use crate::resample::{ResampleMode, StreamResampler};

/// Fixed reference level.
pub(crate) const REFERENCE_LUFS: f64 = -18.0;

/// APEv2 ReplayGain keys.
const TRACK_GAIN_KEY: &str = "REPLAYGAIN_TRACK_GAIN";
const TRACK_PEAK_KEY: &str = "REPLAYGAIN_TRACK_PEAK";
const ALBUM_GAIN_KEY: &str = "REPLAYGAIN_ALBUM_GAIN";
const ALBUM_PEAK_KEY: &str = "REPLAYGAIN_ALBUM_PEAK";

/// Analyzer modes: integrated + HISTOGRAM, with either sample peak (default)
/// or `TRUE_PEAK`. `TRUE_PEAK` includes the `SAMPLE_PEAK` bits in `ebur128`
/// 0.1.11, and `true_peak()` returns `max(sample peak, 4×-oversampled
/// interpolated peak)` below 96 kHz.
fn analyzer_modes(true_peak: bool) -> Mode {
    if true_peak {
        Mode::I | Mode::TRUE_PEAK | Mode::HISTOGRAM
    } else {
        Mode::I | Mode::SAMPLE_PEAK | Mode::HISTOGRAM
    }
}

/// Precomputed loudness output for one converted file.
#[derive(Debug, Clone, Default)]
pub(crate) struct FileLoudness {
    /// ReplayGain APEv2 text items (track gain/peak, album gain/peak); empty
    /// when the track is unanalyzable.
    pub tags: Vec<(String, String)>,
    /// Per-file loudness warnings, appended after tag/cover warnings.
    pub warnings: Vec<String>,
}

/// Measured loudness for one analyzable track.
#[derive(Debug, Clone, Copy)]
struct TrackMeasurement {
    /// Integrated loudness in LUFS; `None` when undefined (silence / below
    /// the gating threshold).
    integrated: Option<f64>,
    /// Maximum measured peak (linear, relative to full scale; in true-peak
    /// mode this may exceed 1.0 for inter-sample peaks above full scale).
    peak: f64,
}

/// One analysis stream: the validated source plus, when a resample target
/// applies, the same `StreamResampler` the encode path uses.
struct AnalysisStream {
    source: AudioSource,
    resampler: Option<StreamResampler>,
    /// Effective sample rate the analyzer runs at: the resample target when
    /// one applies, otherwise the source rate.
    rate: u32,
    channels: u32,
}

/// Open a source for analysis: validated properties plus a fresh track
/// analyzer.
///
/// Analysis measures the signal actually fed to the encoder. When the
/// resampling policy yields a target rate, the source PCM runs through the
/// same `StreamResampler` and the same `DitherMode::None` reduction as the
/// encode path (the `None` reduction keeps loudness atoms independent of
/// `--dither`), and the analyzer runs at the target rate. Loudness is
/// therefore **not** rate-conversion-invariant in general: ultrasonic
/// energy a Hi-Res source carries above the target Nyquist is removed by
/// the anti-aliasing filter before measurement, exactly as it is before
/// encoding. When no target applies (the native 44.1/48 kHz path), the
/// stream is the untouched source-rate `i16` reduction, byte-identical to
/// the historical analysis. In true-peak mode, oversampling is then 4× at
/// the encoder rate.
fn open_track(
    path: &Path,
    resample: ResampleMode,
    true_peak: bool,
) -> Option<(AnalysisStream, EbuR128)> {
    let source = AudioSource::open(path, resample).ok()?;
    let properties = source.properties();
    let channels = map_channels(properties.channels)?;
    let (rate, resampler) = match resample.target_rate(properties.sample_rate) {
        Some(target) => (
            target,
            Some(StreamResampler::new(properties.sample_rate, target, properties.channels).ok()?),
        ),
        None => (properties.sample_rate, None),
    };
    let mut track = EbuR128::new(properties.channels, rate, analyzer_modes(true_peak)).ok()?;
    track.set_channel_map(&channels).ok()?;
    Some((
        AnalysisStream {
            source,
            resampler,
            rate,
            channels: properties.channels,
        },
        track,
    ))
}

/// Shared album-analyzer state across one album's members.
enum AlbumState {
    /// No member has seeded the analyzer yet.
    Absent,
    /// A live analyzer seeded from the first analyzable member's layout.
    /// Boxed: the analyzer holds histogram state far larger than the other
    /// variants.
    Live(Box<EbuR128>, (u32, u32)),
    /// A later member's layout mismatched the seed: no album value may be
    /// computed from the subset (D4).
    Poisoned,
}

/// How one member relates to the shared album aggregation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JoinStatus {
    /// Fed (or seeded) the live aggregation.
    Joined,
    /// Layout mismatch while the aggregation was live: poisoned it. The
    /// member is still measured track-only, and is named as the cause.
    CausedPoison,
    /// Track-only while already poisoned, or no live aggregation without a
    /// measurement: a consequence, not a cause (measurement failures are
    /// reported via `measurement: None` instead).
    Detached,
}

/// Outcome of measuring one album member.
struct MemberResult {
    /// Track measurement (`None` when the file contributes nothing).
    measurement: Option<TrackMeasurement>,
    join: JoinStatus,
    /// Reporting category for batch progress.
    outcome: LoudnessOutcome,
}

/// Measure one album member: stream its PCM through a fresh track analyzer
/// and, when participating, the shared album analyzer.
///
/// The shared analyzer is seeded from the first analyzable member. A later
/// member whose rate/channel layout differs cannot join the aggregation: the
/// album state is poisoned so no album value can be computed from the subset
/// (D4), while the member keeps its own track measurement.
fn measure_member(
    path: &Path,
    album: &mut AlbumState,
    resample: ResampleMode,
    true_peak: bool,
) -> MemberResult {
    let (mut stream, mut track) = match open_track(path, resample, true_peak) {
        Some(opened) => opened,
        None => {
            return MemberResult {
                measurement: None,
                join: JoinStatus::Detached,
                outcome: LoudnessOutcome::Failed,
            };
        }
    };
    // Album membership is keyed on the effective (post-resample) layout: a
    // Hi-Res member resampled to 48 kHz joins a native 48 kHz member.
    let spec = (stream.rate, stream.channels);

    // Ensure a live analyzer when possible, poisoning on layout mismatch.
    let mut caused_poison = false;
    match album {
        AlbumState::Absent => {
            if let Some(map) = map_channels(stream.channels) {
                if let Ok(mut state) =
                    EbuR128::new(stream.channels, stream.rate, analyzer_modes(true_peak))
                {
                    if state.set_channel_map(&map).is_ok() {
                        *album = AlbumState::Live(Box::new(state), spec);
                    }
                }
            }
        }
        AlbumState::Live(_, album_spec) if *album_spec != spec => {
            *album = AlbumState::Poisoned;
            caused_poison = true;
        }
        AlbumState::Live(_, _) | AlbumState::Poisoned => {}
    }
    let (mut feed, join) = match album {
        AlbumState::Live(state, album_spec) if *album_spec == spec => {
            (Some(state), JoinStatus::Joined)
        }
        AlbumState::Live(_, _) => unreachable!("layout mismatch poisons above"),
        AlbumState::Absent | AlbumState::Poisoned => (
            None,
            if caused_poison {
                JoinStatus::CausedPoison
            } else {
                JoinStatus::Detached
            },
        ),
    };

    let mut wide = Vec::new();
    let mut pcm = Vec::new();
    let mut failed = false;
    'stream: loop {
        // Feed the analyzers the encoder's signal: normalized source-rate
        // samples on the passthrough path, resampled normalized samples (with
        // the filter tail flushed) when a resample target applies.
        if let Some(resampler) = stream.resampler.as_mut() {
            match stream.source.next_pcm(&mut wide) {
                Ok(true) => {
                    pcm.clear();
                    if resampler.push(&wide, &mut pcm).is_err() {
                        failed = true;
                        break 'stream;
                    }
                }
                Ok(false) => break 'stream,
                Err(_) => {
                    failed = true;
                    break 'stream;
                }
            }
        } else {
            match stream.source.next_pcm(&mut pcm) {
                Ok(true) => {}
                Ok(false) => break 'stream,
                Err(_) => {
                    failed = true;
                    break 'stream;
                }
            }
        }
        if track.add_frames_f64(&pcm).is_err() {
            failed = true;
            break;
        }
        if let Some(state) = feed.as_mut() {
            if state.add_frames_f64(&pcm).is_err() {
                failed = true;
                break;
            }
        }
    }
    if !failed {
        if let Some(resampler) = stream.resampler.as_mut() {
            pcm.clear();
            if resampler.flush(&mut pcm).is_err() || track.add_frames_f64(&pcm).is_err() {
                failed = true;
            } else if let Some(state) = feed.as_mut() {
                if state.add_frames_f64(&pcm).is_err() {
                    failed = true;
                }
            }
        }
    }
    if failed {
        return MemberResult {
            measurement: None,
            join: JoinStatus::Detached,
            outcome: LoudnessOutcome::Failed,
        };
    }

    let Some(measurement) = measure_analyzer(&track, stream.channels, true_peak) else {
        return MemberResult {
            measurement: None,
            join: JoinStatus::Detached,
            outcome: LoudnessOutcome::Failed,
        };
    };
    MemberResult {
        join,
        outcome: if measurement.integrated.is_some() {
            LoudnessOutcome::Analyzed
        } else {
            LoudnessOutcome::Unmeasurable
        },
        measurement: Some(measurement),
    }
}

/// Extract the final measurement from one analyzer, preserving the reference
/// failure semantics (non-finite peak is an analysis failure).
fn measure_analyzer(track: &EbuR128, channels: u32, true_peak: bool) -> Option<TrackMeasurement> {
    let integrated = match track.loudness_global() {
        Ok(value) if value.is_finite() => Some(value),
        Ok(_) => None,
        // The analyzer reports an error instead of a value when nothing
        // cleared the gating threshold (notably all-silence input).
        Err(_) => None,
    };
    let mut peak = 0.0f64;
    for channel in 0..channels {
        let channel_peak = if true_peak {
            track.true_peak(channel)
        } else {
            track.sample_peak(channel)
        };
        match channel_peak {
            Ok(channel_peak) => peak = peak.max(channel_peak),
            Err(_) => return None,
        }
    }
    if !peak.is_finite() {
        return None;
    }
    Some(TrackMeasurement { integrated, peak })
}

/// Streaming single-pass loudness analyzer for one file.
///
/// The caller feeds the same normalized (and, when applicable, resampled)
/// samples the encode path consumes. Final rendering matches the one-member
/// album analysis, including track/album atoms and warning order.
pub(crate) struct LiveLoudness {
    analyzer: Option<EbuR128>,
    channels: u32,
    true_peak: bool,
    failed: bool,
}

impl LiveLoudness {
    pub(crate) fn new(channels: u32, rate: u32, true_peak: bool) -> Self {
        let mut analyzer = None;
        let mut failed = true;
        if let Some(map) = map_channels(channels) {
            if let Ok(mut track) = EbuR128::new(channels, rate, analyzer_modes(true_peak)) {
                if track.set_channel_map(&map).is_ok() {
                    analyzer = Some(track);
                    failed = false;
                }
            }
        }
        Self {
            analyzer,
            channels,
            true_peak,
            failed,
        }
    }

    pub(crate) fn add_frames(&mut self, pcm: &[f64]) {
        if self.failed {
            return;
        }
        if let Some(track) = self.analyzer.as_mut() {
            if track.add_frames_f64(pcm).is_err() {
                self.analyzer = None;
                self.failed = true;
            }
        }
    }

    pub(crate) fn finish(self, relative: &Path) -> FileLoudness {
        let measurement = if self.failed {
            None
        } else {
            self.analyzer
                .as_ref()
                .and_then(|track| measure_analyzer(track, self.channels, self.true_peak))
        };
        render_single_member(relative, measurement)
    }
}

/// Largest chunk (in f64 samples) handed to the live loudness worker.
const LIVE_CHUNK_SAMPLES: usize = 64 * 1024;
/// Bounded queue of pending live chunks (~4 MiB at the default size).
const LIVE_CHUNK_QUEUE: usize = 8;

pub(crate) struct LiveLoudnessWorker {
    sender: Option<SyncSender<Vec<f64>>>,
    handle: Option<JoinHandle<FileLoudness>>,
    pending: Vec<f64>,
    relative: PathBuf,
    send_failed: bool,
}

impl LiveLoudnessWorker {
    fn start(
        channels: u32,
        rate: u32,
        true_peak: bool,
        relative: PathBuf,
    ) -> std::io::Result<Self> {
        let (sender, receiver) = mpsc::sync_channel::<Vec<f64>>(LIVE_CHUNK_QUEUE);
        let worker_relative = relative.clone();
        let handle = thread::Builder::new()
            .name("mpc-loudness".to_string())
            .spawn(move || {
                let mut live = LiveLoudness::new(channels, rate, true_peak);
                for chunk in receiver {
                    live.add_frames(&chunk);
                }
                live.finish(&worker_relative)
            })?;
        Ok(Self {
            sender: Some(sender),
            handle: Some(handle),
            pending: Vec::with_capacity(LIVE_CHUNK_SAMPLES),
            relative,
            send_failed: false,
        })
    }

    fn send_chunk(&mut self, chunk: Vec<f64>) {
        if let Some(sender) = self.sender.as_ref() {
            if sender.send(chunk).is_err() {
                self.send_failed = true;
                self.sender = None;
            }
        }
    }

    fn add_frames(&mut self, pcm: &[f64]) {
        if self.send_failed {
            return;
        }
        self.pending.extend_from_slice(pcm);
        if self.pending.len() >= LIVE_CHUNK_SAMPLES {
            let chunk = std::mem::take(&mut self.pending);
            self.pending = Vec::with_capacity(LIVE_CHUNK_SAMPLES);
            self.send_chunk(chunk);
        }
    }

    fn finish(mut self) -> FileLoudness {
        if !self.send_failed && !self.pending.is_empty() {
            let chunk = std::mem::take(&mut self.pending);
            self.send_chunk(chunk);
        }
        self.sender.take();
        let joined = self.handle.take().map(JoinHandle::join);
        match (self.send_failed, joined) {
            (false, Some(Ok(result))) => result,
            _ => render_single_member(&self.relative, None),
        }
    }
}

/// Live loudness input that overlaps analysis with decoding and encoding on a
/// worker thread when threading is available, falling back to synchronous
/// analysis on the caller thread.
pub(crate) enum LiveLoudnessHandle {
    Sequential(Box<LiveLoudness>, PathBuf),
    Worker(LiveLoudnessWorker),
}

impl LiveLoudnessHandle {
    pub(crate) fn start(channels: u32, rate: u32, true_peak: bool, relative: PathBuf) -> Self {
        let parallel = std::thread::available_parallelism().is_ok_and(|count| count.get() > 1);
        if parallel {
            if let Ok(worker) =
                LiveLoudnessWorker::start(channels, rate, true_peak, relative.clone())
            {
                return Self::Worker(worker);
            }
        }
        Self::Sequential(
            Box::new(LiveLoudness::new(channels, rate, true_peak)),
            relative,
        )
    }

    pub(crate) fn add_frames(&mut self, pcm: &[f64]) {
        match self {
            Self::Sequential(live, _) => live.add_frames(pcm),
            Self::Worker(worker) => worker.add_frames(pcm),
        }
    }

    pub(crate) fn finish(self) -> FileLoudness {
        match self {
            Self::Sequential(live, relative) => live.finish(&relative),
            Self::Worker(worker) => worker.finish(),
        }
    }
}

/// Render the single-member album result for one live measurement.
fn render_single_member(relative: &Path, measurement: Option<TrackMeasurement>) -> FileLoudness {
    let mut loudness = FileLoudness::default();
    let album_complete = measurement
        .as_ref()
        .is_some_and(|measured| measured.integrated.is_some());
    let album_warning = if album_complete {
        None
    } else {
        Some(format!(
            "loudness: album is incomplete (unanalyzable: {}): \
             omitting album-level loudness tags",
            relative.display()
        ))
    };

    let mut album_clip_warning = None;
    let album_gain = match measurement
        .as_ref()
        .and_then(|m| m.integrated.map(|i| (m, i)))
    {
        Some((measured, integrated)) => {
            let album_measured = REFERENCE_LUFS - integrated;
            let (album_written, album_adjusted) = protect_gain(album_measured, measured.peak);
            if album_adjusted {
                album_clip_warning = Some(format!(
                    "loudness: clipping protection adjusted album gain from \
                     {album_measured:.2} dB to {album_written:.2} dB"
                ));
            }
            Some((album_written, measured.peak))
        }
        None => None,
    };

    match measurement {
        Some(measured) => match measured.integrated {
            Some(integrated) => {
                let track_measured = REFERENCE_LUFS - integrated;
                let (track_written, track_adjusted) = protect_gain(track_measured, measured.peak);
                if track_adjusted {
                    loudness.warnings.push(format!(
                        "loudness: clipping protection adjusted track gain from \
                         {track_measured:.2} dB to {track_written:.2} dB"
                    ));
                }
                if let Some(warning) = album_clip_warning {
                    loudness.warnings.push(warning);
                }
                loudness.tags = track_tags(track_written, measured.peak, album_gain);
            }
            None => {
                loudness.warnings.push(
                    "loudness: no measurable signal: \
                     omitting loudness tags for this track"
                        .to_string(),
                );
            }
        },
        None => {
            loudness.warnings.push(
                "loudness: analysis failed: omitting loudness tags for this track".to_string(),
            );
        }
    }
    if let Some(warning) = album_warning {
        loudness.warnings.push(warning);
    }
    loudness
}

/// Supported channel layouts for analysis: mono/stereo only. Multichannel
/// (>2 channel) conversions deliberately skip loudness analysis entirely
/// (audio-only policy, converter D1), so this is never called for them.
fn map_channels(channels: u32) -> Option<Vec<Channel>> {
    match channels {
        1 => Some(vec![Channel::Left]),
        2 => Some(vec![Channel::Left, Channel::Right]),
        _ => None,
    }
}

/// Predicted-peak ceiling for clipping protection: **−1 dB**
/// (`10^(−1/20)` ≈ 0.891251 linear; `−1 dBTP` in true-peak mode). The 1 dB
/// of headroom absorbs inter-sample or lossy-codec overshoot beyond the
/// measured source peak.
fn peak_limit() -> f64 {
    10f64.powf(-1.0 / 20.0)
}

/// Positive-only clipping protection (Easy-mode behavior, peak cap).
///
/// Gains at or below `+0.00 dB` pass through. A positive gain whose
/// predicted peak (`peak · 10^(gain/20)`) exceeds −1 dB is reduced by the
/// excess in dB — equivalently to exactly `−1 − 20·log10(peak)` — and never
/// below `+0.00 dB` (the Easy-mode floor is retained: when it binds, the
/// written gain is `+0.00 dB` and the predicted peak remains above −1 dB).
/// Returns `(written_gain, adjusted)`.
fn protect_gain(measured_gain: f64, peak: f64) -> (f64, bool) {
    if measured_gain > 0.0 {
        let predicted = peak * 10f64.powf(measured_gain / 20.0);
        let limit = peak_limit();
        if predicted > limit {
            let adjusted = measured_gain - 20.0 * (predicted / limit).log10();
            return (adjusted.max(0.0), true);
        }
    }
    (measured_gain, false)
}

fn gain_string(gain_db: f64) -> String {
    format!("{gain_db:.2} dB")
}

fn peak_string(peak: f64) -> String {
    format!("{peak:.6}")
}

/// ReplayGain APEv2 text items for one analyzable track.
fn track_tags(
    track_gain: f64,
    track_peak: f64,
    album: Option<(f64, f64)>,
) -> Vec<(String, String)> {
    let mut tags = Vec::with_capacity(4);
    tags.push((TRACK_GAIN_KEY.to_string(), gain_string(track_gain)));
    tags.push((TRACK_PEAK_KEY.to_string(), peak_string(track_peak)));
    if let Some((album_gain, album_peak)) = album {
        tags.push((ALBUM_GAIN_KEY.to_string(), gain_string(album_gain)));
        tags.push((ALBUM_PEAK_KEY.to_string(), peak_string(album_peak)));
    }
    tags
}

/// Analyze a batch of files grouped into albums by source-parent directory,
/// with bounded cross-album concurrency and per-file progress.
///
/// `members` holds `(relative_input, absolute_input)` pairs in plan order;
/// the returned map is keyed by `relative_input` and holds an entry for every
/// member (empty atoms + warnings for unanalyzable ones). Album-level
/// omission warnings are attached to every member of an incomplete album so
/// the conversion pass emits them for each file concerned.
///
/// Albums are independent aggregations and run on separate workers. Members
/// of one album deliberately stay sequential: they share one `EbuR128`
/// aggregation whose block boundaries depend on member order, so
/// parallelising inside an album would change loudness semantics (and would
/// require either redundant decoding or cross-worker analyzer state).
///
/// `on_file(relative_input, outcome)` runs on the calling thread after each
/// member's PCM analysis finishes. Completion events may arrive in
/// album-completion order rather than plan order.
pub(crate) fn analyze_album_with_jobs_and_progress<F>(
    members: &[(PathBuf, PathBuf)],
    jobs: usize,
    resample: ResampleMode,
    true_peak: bool,
    mut on_file: F,
) -> HashMap<PathBuf, FileLoudness>
where
    F: FnMut(&Path, LoudnessOutcome),
{
    // Group member indices by album key (parent of the relative path;
    // root-level files form album `""`), preserving plan order.
    let mut albums: Vec<(&Path, Vec<usize>)> = Vec::new();
    for (index, (relative, _)) in members.iter().enumerate() {
        let key = relative.parent().unwrap_or_else(|| Path::new(""));
        match albums.iter_mut().find(|(existing, _)| *existing == key) {
            Some((_, indices)) => indices.push(index),
            None => albums.push((key, vec![index])),
        }
    }

    let measured = crate::parallel::map_indexed_with_progress(
        albums.len(),
        jobs,
        |album, sender| {
            let (_, indices) = &albums[album];
            analyze_one_album(members, indices, sender, resample, true_peak)
        },
        |(relative, outcome)| on_file(&relative, outcome),
    );
    let mut out = HashMap::with_capacity(members.len());
    // Merge in album order so the map contents are deterministic even though
    // albums completed out of order.
    for album in measured {
        out.extend(album);
    }
    out
}

/// Run the two-stage measurement for one album: per-track analysis feeding a
/// shared album analyzer, then gain/clipping/atom rendering.
///
/// Returns one entry per member in plan order. The caller merges albums; this
/// function never touches shared state, so albums can run concurrently.
fn analyze_one_album(
    members: &[(PathBuf, PathBuf)],
    indices: &[usize],
    progress: &dyn Fn((PathBuf, LoudnessOutcome)),
    resample: ResampleMode,
    true_peak: bool,
) -> Vec<(PathBuf, FileLoudness)> {
    // Stage 1: measure every member, feeding the shared album analyzer.
    // The analyzer is seeded from the first analyzable member; a later
    // member with a different rate/channel layout cannot join the
    // aggregation, which makes the album incomplete (never subset-as-complete).
    // A silent member (undefined integrated value) likewise makes the album
    // incomplete (L2 §7).
    let mut album = AlbumState::Absent;
    let mut album_complete = true;
    let mut album_peak = 0.0f64;
    let mut measurements: Vec<Option<TrackMeasurement>> = Vec::with_capacity(indices.len());
    let mut incomplete_members: Vec<PathBuf> = Vec::new();
    for &index in indices {
        let (relative, absolute) = &members[index];
        let result = measure_member(absolute, &mut album, resample, true_peak);
        // Progress observers are best-effort: a dropped receiver (cancelled
        // batch observer) must not stop analysis.
        progress((relative.clone(), result.outcome));
        // A member that poisoned the aggregation (layout mismatch) is
        // incomplete for album purposes even when its own track measurement
        // stands. Post-poison members measured track-only are consequences,
        // not causes, and are not named.
        let mut incomplete = result.join == JoinStatus::CausedPoison;
        match result.measurement {
            Some(measured) if measured.integrated.is_some() => {
                album_peak = album_peak.max(measured.peak);
            }
            // Unmeasurable (silence / below the gating threshold) or
            // unanalyzable: track atoms omitted and the album is incomplete.
            _ => incomplete = true,
        }
        if incomplete {
            album_complete = false;
            incomplete_members.push(relative.clone());
        }
        measurements.push(result.measurement);
    }

    // Stage 2: album aggregation (complete only when every member joined
    // the shared analyzer with a finite integrated value).
    let album_integrated = match &mut album {
        AlbumState::Live(state, _) => state.loudness_global().ok(),
        AlbumState::Absent | AlbumState::Poisoned => None,
    }
    .filter(|value| value.is_finite());
    let album_complete = album_complete && album_integrated.is_some();

    // One album-level notice for the whole album (D4); attached to every
    // member so the conversion pass emits it for each file concerned.
    let album_warning = if album_complete {
        None
    } else if incomplete_members.is_empty() {
        Some(
            "loudness: album analysis produced no finite integrated value: \
             omitting album-level loudness tags"
                .to_string(),
        )
    } else {
        let names = incomplete_members
            .iter()
            .map(|relative| relative.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        Some(format!(
            "loudness: album is incomplete (unanalyzable: {names}): \
             omitting album-level loudness tags"
        ))
    };

    let (album_gain, album_gain_warned) = match (album_complete, album_integrated) {
        (true, Some(integrated)) => {
            let measured = REFERENCE_LUFS - integrated;
            let (written, adjusted) = protect_gain(measured, album_peak);
            let warning = adjusted.then(|| {
                format!(
                    "loudness: clipping protection adjusted album gain from {measured:.2} dB \
                     to {written:.2} dB"
                )
            });
            (Some((written, album_peak)), warning)
        }
        _ => (None, None),
    };

    let mut measured = Vec::with_capacity(indices.len());
    for (position, &index) in indices.iter().enumerate() {
        let (relative, _) = &members[index];
        let mut loudness = FileLoudness::default();
        match measurements[position] {
            Some(measured) => match measured.integrated {
                Some(integrated) => {
                    let track_measured = REFERENCE_LUFS - integrated;
                    let (track_written, track_adjusted) =
                        protect_gain(track_measured, measured.peak);
                    if track_adjusted {
                        loudness.warnings.push(format!(
                            "loudness: clipping protection adjusted track gain from \
                             {track_measured:.2} dB to {track_written:.2} dB"
                        ));
                    }
                    if let Some(warning) = &album_gain_warned {
                        loudness.warnings.push(warning.clone());
                    }
                    loudness.tags = track_tags(track_written, measured.peak, album_gain);
                }
                None => {
                    loudness.warnings.push(
                        "loudness: no measurable signal: \
                         omitting loudness tags for this track"
                            .to_string(),
                    );
                }
            },
            None => {
                loudness.warnings.push(
                    "loudness: analysis failed: omitting loudness tags for this track".to_string(),
                );
            }
        }
        if let Some(warning) = &album_warning {
            loudness.warnings.push(warning.clone());
        }
        measured.push((relative.clone(), loudness));
    }
    measured
}
