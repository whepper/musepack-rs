//! Directory batch conversion with deterministic planning, bounded
//! concurrency, album artwork preparation, loudness pre-analysis, and
//! cooperative file-boundary cancellation.

use std::collections::{BTreeMap, HashMap};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::artwork::{self, ArtworkFormat};
use crate::loudness;
use crate::parallel;
use crate::progress::{ArtworkSource, ProgressEvent};
use crate::{
    AudioProperties, ConvertError, CoverArtAction, CoverArtMode, CoverArtReport, DitherMode,
    ResampleMode, ResolvedCover, TagDiagnostics, convert_file_resolved, publish_cover_file,
};

pub use crate::progress::BatchProgress;

pub(crate) const SYMLINKED_DIR_REASON: &str = "symlinked dir, not followed";
pub(crate) const UNSUPPORTED_EXTENSION_REASON: &str = "unsupported extension";
pub(crate) const NON_ALAC_MP4_REASON: &str = "non-ALAC MP4, not converted";
pub(crate) const NON_REGULAR_FILE_REASON: &str = "not a regular file";
pub(crate) const NON_RECURSIVE_REASON: &str = "excluded by --no-recursive";

/// Stable per-file failure category.
pub(crate) fn category_for(error: &ConvertError) -> &'static str {
    match error {
        ConvertError::InputOpen(..) => "InputOpen",
        ConvertError::InputNotFile(..) => "InputNotFile",
        ConvertError::UnsupportedInput(..) => "UnsupportedInput",
        ConvertError::MissingAudioTrack => "MissingAudioTrack",
        ConvertError::MissingAudioProperties => "MissingAudioProperties",
        ConvertError::UnsupportedSampleRate(..) => "UnsupportedSampleRate",
        ConvertError::UnsupportedChannels(..) => "UnsupportedChannels",
        ConvertError::UnsupportedBitDepth(..) => "UnsupportedBitDepth",
        ConvertError::InvalidQuality(..) => "InvalidQuality",
        ConvertError::ResampleFailed(..) => "ResampleFailed",
        ConvertError::DecodeFailed => "DecodeFailed",
        ConvertError::SamePath(..) => "SamePath",
        ConvertError::OutputExists(..) => "OutputExists",
        ConvertError::OutputDirectoryMissing(..) => "OutputDirectoryMissing",
        ConvertError::OutputInspect(..) => "OutputInspect",
        ConvertError::TempCreate(..) => "TempCreate",
        ConvertError::TempWrite(..) => "TempWrite",
        ConvertError::EncoderConfig(..) => "EncoderConfig",
        ConvertError::Encoder(..) => "Encoder",
        ConvertError::Metadata(..) => "Metadata",
        ConvertError::Finalize(..) => "Finalize",
        ConvertError::Publish(..) => "Publish",
    }
}

/// Fatal batch setup error: nothing was converted.
#[derive(Debug)]
#[non_exhaustive]
pub enum BatchError {
    /// The input path does not exist.
    MissingInput(PathBuf),
    /// The input is neither a regular file nor a directory.
    InputNotFileOrDir(PathBuf),
    /// The input root directory could not be listed.
    InputUnreadable(PathBuf, io::Error),
    /// The input directory yielded no convertible input.
    NoEligibleFiles {
        /// Canonical input root.
        root: PathBuf,
        /// True when the directory had no entries at all.
        empty: bool,
    },
    /// Two planned inputs map to the same destination.
    DuplicateDestination {
        /// First input relative to the input root.
        first: PathBuf,
        /// Second input relative to the input root.
        second: PathBuf,
        /// Conflicting destination relative to the output root.
        destination: PathBuf,
    },
    /// The output root could not be created.
    OutputRootCreate(PathBuf, io::Error),
    /// Canonical input and output roots are the same directory.
    SameRoot(PathBuf),
}

impl fmt::Display for BatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingInput(path) => {
                write!(f, "input path does not exist: {}", path.display())
            }
            Self::InputNotFileOrDir(path) => write!(
                f,
                "input is neither a regular file nor a directory: {}",
                path.display()
            ),
            Self::InputUnreadable(path, err) => {
                write!(
                    f,
                    "could not read input directory: {} ({err})",
                    path.display()
                )
            }
            Self::NoEligibleFiles { root, empty: true } => {
                write!(f, "input directory is empty: {}", root.display())
            }
            Self::NoEligibleFiles { root, empty: false } => write!(
                f,
                "no supported input files found in input directory: {}",
                root.display()
            ),
            Self::DuplicateDestination {
                first,
                second,
                destination,
            } => write!(
                f,
                "duplicate output destination: {} (from {} and {}); refusing to convert anything",
                destination.display(),
                first.display(),
                second.display()
            ),
            Self::OutputRootCreate(path, err) => {
                write!(
                    f,
                    "could not create output directory: {} ({err})",
                    path.display()
                )
            }
            Self::SameRoot(path) => {
                write!(
                    f,
                    "input and output directories are the same: {}",
                    path.display()
                )
            }
        }
    }
}

impl std::error::Error for BatchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InputUnreadable(_, err) | Self::OutputRootCreate(_, err) => Some(err),
            _ => None,
        }
    }
}

/// One planned conversion: absolute input with mapped destination.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct BatchPlanEntry {
    /// Absolute canonical input file.
    pub input: PathBuf,
    /// Input path relative to the canonical input root.
    pub relative_input: PathBuf,
    /// Destination path relative to the output root.
    pub relative_output: PathBuf,
    /// Absolute destination.
    pub output: PathBuf,
}

/// A skipped tree entry tallied, never a failure.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct IgnoredEntry {
    /// Path relative to the canonical input root.
    pub relative: PathBuf,
    /// Verbose-only reason, if any.
    pub reason: Option<&'static str>,
}

/// A discovery-time problem reported as a per-file failure.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct DiscoveryFailure {
    /// Path relative to the canonical input root.
    pub relative: PathBuf,
    /// Stable failure category.
    pub category: &'static str,
    /// User-facing detail.
    pub message: String,
}

/// Deterministic, sorted batch plan. Planning writes nothing.
#[derive(Debug, Clone)]
pub struct BatchPlan {
    /// Canonical input root.
    pub input_root: PathBuf,
    /// Absolute output root (may not exist yet for dry runs).
    pub output_root: PathBuf,
    /// Planned conversions in byte-sorted relative-path order.
    pub entries: Vec<BatchPlanEntry>,
    /// Skipped entries in byte-sorted relative-path order.
    pub ignored: Vec<IgnoredEntry>,
    /// Discovery failures in byte-sorted relative-path order.
    pub discovery_failures: Vec<DiscoveryFailure>,
}

/// Stable category for canceled files.
pub const CANCELED_CATEGORY: &str = "Canceled";

/// Outcome of one work item.
#[derive(Debug, Clone)]
pub enum BatchFileOutcome {
    /// Converted and published.
    Converted {
        /// Target-rate PCM frames encoded.
        frames: u64,
        /// Output bytes written.
        bytes: u64,
        /// Properties used for encoding.
        properties: AudioProperties,
        /// Metadata diagnostics.
        tags: TagDiagnostics,
    },
    /// Dry run: destination free and input would convert.
    Planned,
    /// Dry run: destination free and input would be resampled.
    PlannedResample {
        /// Source sample rate in Hz.
        source_rate: u32,
        /// Resample target rate in Hz.
        target_rate: u32,
    },
    /// Skipped under `skip_existing`.
    Skipped,
    /// The file was not converted.
    Failed {
        /// Stable category.
        category: &'static str,
        /// User-facing detail.
        message: String,
    },
}

/// Prediction for one input from probing its header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlannedInput {
    /// Converts at its own rate.
    Passthrough {
        /// Source sample rate in Hz.
        sample_rate: u32,
    },
    /// Converts after resampling.
    Resample {
        /// Source sample rate in Hz.
        source_rate: u32,
        /// Resample target rate in Hz.
        target_rate: u32,
    },
    /// Would be rejected before encoding.
    Unsupported {
        /// Stable failure category.
        category: &'static str,
        /// User-facing detail.
        message: String,
    },
}

/// Probe one input file for planning without decoding audio.
pub fn probe_planned_input(path: &Path, resample: ResampleMode) -> PlannedInput {
    match crate::audio::probe_input(path, resample) {
        Ok((properties, None)) => PlannedInput::Passthrough {
            sample_rate: properties.sample_rate,
        },
        Ok((properties, Some(target_rate))) => PlannedInput::Resample {
            source_rate: properties.sample_rate,
            target_rate,
        },
        Err(err) => PlannedInput::Unsupported {
            category: category_for(&err),
            message: err.to_string(),
        },
    }
}

/// Result for one work item.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct BatchFileResult {
    /// Input path relative to the input root.
    pub relative_input: PathBuf,
    /// Destination relative to the output root (`None` for discovery failures).
    pub relative_output: Option<PathBuf>,
    /// What happened.
    pub outcome: BatchFileOutcome,
}

impl BatchFileResult {
    /// True when this item counts as `existing`.
    pub fn is_existing(&self) -> bool {
        matches!(
            &self.outcome,
            BatchFileOutcome::Failed {
                category: "OutputExists",
                ..
            }
        )
    }

    /// True when this item was skipped under `skip_existing`.
    pub fn is_skipped(&self) -> bool {
        matches!(&self.outcome, BatchFileOutcome::Skipped)
    }
}

/// Final batch tallies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct BatchSummary {
    /// Files converted or planned.
    pub converted: u64,
    /// Files failed.
    pub failed: u64,
    /// Destinations that already existed without skip-existing.
    pub existing: u64,
    /// Skipped non-eligible entries.
    pub ignored: u64,
    /// Files skipped under skip-existing.
    pub skipped: u64,
}

/// Ordered results plus tallies.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct BatchOutcome {
    /// One item per work unit in deterministic input order.
    pub results: Vec<BatchFileResult>,
    /// Final tallies.
    pub summary: BatchSummary,
}

/// Default worker count: available logical CPUs, at least one.
pub fn default_jobs() -> usize {
    std::thread::available_parallelism().map_or(1, |count| count.get())
}

/// Batch output extension.
pub fn batch_extension() -> &'static str {
    crate::MSEPACK_EXTENSION
}

/// Map one standalone input file to its output path under `output_root`.
pub fn standalone_output_path(input: &Path, output_root: &Path) -> PathBuf {
    let name = input
        .file_name()
        .map(|name| map_relative_output(Path::new(name)))
        .unwrap_or_else(|| PathBuf::from("output.mpc"));
    output_root.join(name)
}

/// Whether `path` has an admitted input extension (case-insensitive).
pub fn is_supported_input(path: &Path) -> bool {
    path.file_name().is_some_and(is_supported_input_name)
}

/// Options for one batch execution.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BatchOptions {
    /// Plan only: create nothing, decode nothing, read no metadata.
    pub dry_run: bool,
    /// Treat existing destinations as skips.
    pub skip_existing: bool,
    /// Write metadata into APEv2 tags.
    pub write_tags: bool,
    /// Cover-art handling.
    pub cover_art: CoverArtMode,
    /// Global worker limit.
    pub jobs: usize,
    /// Musepack quality.
    pub quality: f32,
    /// Dither policy.
    pub dither: DitherMode,
    /// Resampling policy.
    pub resample: ResampleMode,
    /// Measure 4×-oversampled true peaks for ReplayGain peak tags and
    /// clipping protection instead of sample peaks (default `false`).
    pub true_peak: bool,
}

impl Default for BatchOptions {
    fn default() -> Self {
        Self {
            dry_run: false,
            skip_existing: false,
            write_tags: true,
            cover_art: CoverArtMode::Embedded,
            jobs: default_jobs(),
            quality: crate::DEFAULT_QUALITY,
            dither: DitherMode::default(),
            resample: ResampleMode::default(),
            true_peak: false,
        }
    }
}

/// Outcome of one batch execution including external cover reports.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct BatchExecution {
    /// Per-file results and tallies.
    pub outcome: BatchOutcome,
    /// External cover-art outcomes in output-directory order.
    pub cover_art: Vec<CoverArtReport>,
}

/// Discover, map, and validate a directory batch without writing anything.
pub fn plan_batch(
    input: &Path,
    output_root: &Path,
    recursive: bool,
) -> Result<BatchPlan, BatchError> {
    let input_root = input
        .canonicalize()
        .map_err(|_| BatchError::MissingInput(input.to_path_buf()))?;
    if !input_root.is_dir() {
        return Err(BatchError::InputNotFileOrDir(input.to_path_buf()));
    }
    let output_abs = absolutize(output_root);

    let (candidates, ignored, discovery_failures) = discover(&input_root, recursive)
        .map_err(|(root, err)| BatchError::InputUnreadable(root, err))?;
    if candidates.is_empty() && discovery_failures.is_empty() {
        return Err(BatchError::NoEligibleFiles {
            root: input_root,
            empty: is_empty_dir(&candidates, &ignored),
        });
    }

    if output_abs == input_root {
        return Err(BatchError::SameRoot(input_root));
    }
    if let Ok(canonical_output) = output_abs.canonicalize() {
        if canonical_output == input_root {
            return Err(BatchError::SameRoot(input_root));
        }
    }

    let mut entries = Vec::with_capacity(candidates.len());
    for relative_input in &candidates {
        let relative_output = map_relative_output(relative_input);
        let output = output_abs.join(&relative_output);
        debug_assert!(output.starts_with(&output_abs));
        entries.push(BatchPlanEntry {
            input: input_root.join(relative_input),
            relative_input: relative_input.clone(),
            relative_output,
            output,
        });
    }
    entries.sort_by_key(|entry| sort_key(&entry.relative_input));
    find_duplicate(&entries)?;

    Ok(BatchPlan {
        input_root,
        output_root: output_abs,
        entries,
        ignored,
        discovery_failures,
    })
}

/// Execute a plan with full options, progress events, and cancellation.
pub fn execute_plan_with_options_events_cancel<F, C>(
    plan: &BatchPlan,
    options: &BatchOptions,
    canceled: C,
    progress: F,
) -> Result<BatchExecution, BatchError>
where
    F: FnMut(ProgressEvent),
    C: Fn() -> bool + Sync,
{
    execute_plan_with_options_events_cancel_and_loudness(plan, options, true, canceled, progress)
}

/// Execute a plan with explicit loudness control.
#[allow(clippy::too_many_arguments)]
pub fn execute_plan_with_options_events_cancel_and_loudness<F, C>(
    plan: &BatchPlan,
    options: &BatchOptions,
    write_loudness: bool,
    canceled: C,
    mut progress: F,
) -> Result<BatchExecution, BatchError>
where
    F: FnMut(ProgressEvent),
    C: Fn() -> bool + Sync,
{
    let jobs = options.jobs.max(1);
    let total_entries = plan.entries.len();
    let albums = album_groups(plan);

    progress(ProgressEvent::BatchStarted {
        files: total_entries,
        albums: albums.len(),
    });

    let output_root = &plan.output_root;
    if !options.dry_run {
        fs::create_dir_all(output_root)
            .map_err(|err| BatchError::OutputRootCreate(output_root.to_path_buf(), err))?;
    }

    let known_skips: Vec<bool> = plan
        .entries
        .iter()
        .map(|entry| is_entry_known_skip(entry, output_root, options))
        .collect();

    let embed_cover = options.write_tags && options.cover_art.embeds();
    let extract_cover = options.write_tags && options.cover_art.extracts();
    let preparation = !options.dry_run && options.write_tags;
    let mut loudness_map: Option<HashMap<PathBuf, loudness::FileLoudness>> = None;
    let mut artwork_map: Option<BTreeMap<PathBuf, MemberArt>> = None;
    let mut prepared = 0usize;
    let preparation_failed = 0usize;
    let mut preparation_skipped = 0usize;
    let mut loudness_completed = 0usize;
    let mut loudness_total = 0usize;

    if preparation {
        let want_loudness = write_loudness;
        progress(ProgressEvent::PreparationStarted {
            files: total_entries,
            albums: albums.len(),
            loudness: want_loudness,
            artwork: true,
            external_artwork: extract_cover,
        });

        // Album artwork discovery / per-member selection.
        let album_results = parallel::map_indexed(albums.len(), jobs, |album_index| {
            let (dir, indices) = &albums[album_index];
            let members: Vec<&BatchPlanEntry> =
                indices.iter().map(|&index| &plan.entries[index]).collect();
            let has_converting = indices.iter().any(|&index| !known_skips[index]);
            let existing = artwork::discover(&plan.input_root.join(dir));
            let source = if existing.is_some() {
                ArtworkSource::ExistingFile
            } else if has_converting {
                ArtworkSource::Embedded
            } else {
                ArtworkSource::None
            };
            let existing_for_album = existing.as_ref();
            let mut members_out = BTreeMap::new();
            let mut used_embedded_external = false;
            if options.write_tags {
                for entry in &members {
                    let (art, external) = select_member_art(
                        &entry.input,
                        existing_for_album,
                        embed_cover,
                        extract_cover,
                        options.cover_art,
                    );
                    if existing_for_album.is_none() && extract_cover && external.is_some() {
                        used_embedded_external = true;
                    }
                    members_out.insert(entry.relative_input.clone(), MemberArt { art, external });
                }
            }
            let effective_source = if existing.is_some() {
                ArtworkSource::ExistingFile
            } else if used_embedded_external {
                ArtworkSource::Embedded
            } else {
                ArtworkSource::None
            };
            let _ = source;
            (
                dir.clone(),
                existing.as_ref().map(|f| f.path.clone()),
                effective_source,
                members_out,
            )
        });
        // Emit artwork progress events in deterministic album order.
        let album_dirs: Vec<PathBuf> = albums.iter().map(|(dir, _)| dir.clone()).collect();
        let mut art_map = BTreeMap::new();
        let mut reused = 0usize;
        let mut extracted = 0usize;
        for (index, (dir, source_path, source, members)) in album_results.into_iter().enumerate() {
            progress(ProgressEvent::ArtworkStarted {
                album: index + 1,
                albums: albums.len(),
                directory: dir.clone(),
            });
            let is_reused = source == ArtworkSource::ExistingFile;
            if is_reused {
                reused += 1;
            }
            if source == ArtworkSource::Embedded {
                extracted += 1;
            }
            progress(ProgressEvent::ArtworkFinished {
                album: index + 1,
                albums: albums.len(),
                directory: dir.clone(),
                source,
                source_path: source_path.clone(),
                reused_albums: reused,
                extracted_albums: extracted,
                completed_albums: index + 1,
            });
            art_map.extend(members);
            let _ = dir;
        }
        let _ = album_dirs;
        let artwork_totals = (albums.len(), reused, extracted);
        artwork_map = Some(art_map);

        // Album loudness analysis for albums with at least one converting entry.
        if want_loudness {
            let mut members: Vec<(PathBuf, PathBuf)> = Vec::new();
            for (_, indices) in &albums {
                if indices.iter().any(|&index| !known_skips[index]) {
                    for &index in indices {
                        let entry = &plan.entries[index];
                        members.push((entry.relative_input.clone(), entry.input.clone()));
                    }
                }
            }
            loudness_total = members.len();
            let map = loudness::analyze_album_with_jobs_and_progress(
                &members,
                jobs,
                options.resample,
                options.true_peak,
                |relative, outcome| {
                    loudness_completed += 1;
                    progress(ProgressEvent::LoudnessFinished {
                        completed: loudness_completed,
                        total: loudness_total,
                        relative_input: relative.to_path_buf(),
                        outcome,
                    });
                },
            );
            loudness_map = Some(map);
        }

        for (index, entry) in plan.entries.iter().enumerate() {
            if known_skips[index] {
                preparation_skipped += 1;
            } else {
                prepared += 1;
            }
            let _ = entry;
        }
        progress(ProgressEvent::PreparationFinished {
            prepared,
            failed: preparation_failed,
            skipped: preparation_skipped,
            loudness_completed,
            loudness_total,
            artwork_completed: artwork_totals.0,
            artwork_total: albums.len(),
            artwork_reused: artwork_totals.1,
            artwork_extracted: artwork_totals.2,
        });
    }
    let _ = preparation_failed;

    // Work list: discovery failures interleaved in plan order? Keep entries
    // followed by discovery failures, with results separate-ish. We build one
    // list sorted by relative input for deterministic reporting.
    enum Work<'a> {
        Entry(&'a BatchPlanEntry, usize),
        Discovery(&'a DiscoveryFailure),
    }
    let mut work: Vec<Work<'_>> = Vec::new();
    for (index, entry) in plan.entries.iter().enumerate() {
        work.push(Work::Entry(entry, index));
    }
    for failure in &plan.discovery_failures {
        work.push(Work::Discovery(failure));
    }
    work.sort_by_key(|item| match item {
        Work::Entry(entry, _) => sort_key(&entry.relative_input),
        Work::Discovery(failure) => sort_key(&failure.relative),
    });
    let total = work.len();
    if !options.dry_run {
        progress(ProgressEvent::EncodingStarted { total });
    }

    let artwork_ref = artwork_map.as_ref();
    let loudness_ref = loudness_map.as_ref();
    let results = parallel::map_indexed_with_events(
        work.len(),
        jobs,
        |index| {
            if options.dry_run {
                return true;
            }
            match &work[index] {
                Work::Entry(_, plan_index) => !known_skips[*plan_index] && !canceled(),
                Work::Discovery(_) => !canceled(),
            }
        },
        |index| match &work[index] {
            Work::Entry(entry, plan_index) => {
                if !options.dry_run && canceled() {
                    return canceled_result(
                        entry.relative_input.clone(),
                        Some(entry.relative_output.clone()),
                    );
                }
                if known_skips[*plan_index] {
                    return BatchFileResult {
                        relative_input: entry.relative_input.clone(),
                        relative_output: Some(entry.relative_output.clone()),
                        outcome: BatchFileOutcome::Skipped,
                    };
                }
                if options.dry_run {
                    return dry_run_entry(entry, options.resample);
                }
                let resolved = artwork_ref
                    .and_then(|map| map.get(&entry.relative_input))
                    .and_then(|member| member.art.clone());
                let loudness = loudness_ref.and_then(|map| map.get(&entry.relative_input));
                execute_entry(
                    entry,
                    output_root,
                    options,
                    write_loudness,
                    embed_cover,
                    resolved,
                    loudness,
                )
            }
            Work::Discovery(failure) => BatchFileResult {
                relative_input: failure.relative.clone(),
                relative_output: None,
                outcome: BatchFileOutcome::Failed {
                    category: failure.category,
                    message: failure.message.clone(),
                },
            },
        },
        |event| match event {
            parallel::IndexEvent::Started(index) => {
                let progress_item = match &work[index] {
                    Work::Entry(entry, _) => BatchProgress {
                        index: index + 1,
                        total,
                        relative_input: entry.relative_input.clone(),
                        relative_output: Some(entry.relative_output.clone()),
                    },
                    Work::Discovery(failure) => BatchProgress {
                        index: index + 1,
                        total,
                        relative_input: failure.relative.clone(),
                        relative_output: None,
                    },
                };
                progress(ProgressEvent::FileStarted(progress_item));
            }
            parallel::IndexEvent::Finished(index, result) => {
                emit_terminal_progress(result, index + 1, total, &mut progress);
            }
        },
    );

    let summary = summarize(&results, plan.ignored.len() as u64);
    let cover_art = if extract_cover && !options.dry_run {
        match artwork_ref {
            Some(map) => publish_external_covers(&plan.output_root, map, &results),
            None => Vec::new(),
        }
    } else {
        Vec::new()
    };

    Ok(BatchExecution {
        outcome: BatchOutcome { results, summary },
        cover_art,
    })
}

#[derive(Debug, Clone)]
struct MemberArt {
    art: Option<ResolvedCover>,
    external: Option<(String, Vec<u8>)>,
}

fn select_member_art(
    input: &Path,
    existing: Option<&artwork::ExistingArtwork>,
    embed: bool,
    extract: bool,
    mode: CoverArtMode,
) -> (Option<ResolvedCover>, Option<(String, Vec<u8>)>) {
    let existing_cover = existing.and_then(|found| match found.format {
        ArtworkFormat::Jpeg | ArtworkFormat::Png => Some(crate::meta::CoverArt {
            format: if found.format == ArtworkFormat::Jpeg {
                crate::meta::CoverFormat::Jpeg
            } else {
                crate::meta::CoverFormat::Png
            },
            data: found.data.clone(),
        }),
        ArtworkFormat::Webp => None,
    });
    let source_pixels = existing_cover
        .as_ref()
        .and_then(|cover| crate::meta::cover_pixel_count(cover.format, &cover.data));
    let embedded = crate::meta::read_cover(input).ok();

    if let Some(found) = existing {
        match found.format {
            ArtworkFormat::Jpeg | ArtworkFormat::Png => {
                let source = existing_cover.as_ref().expect("jpeg/png candidate");
                let embedded_wins = embedded.as_ref().and_then(|(cover, warnings)| {
                    cover.as_ref().and_then(|cover| {
                        source_pixels.and_then(|sp| {
                            crate::meta::cover_pixel_count(cover.format, &cover.data)
                                .filter(|pixels| *pixels > sp)
                                .map(|_| (cover.clone(), warnings.clone()))
                        })
                    })
                });
                if let Some((cover, warnings)) = embedded_wins {
                    let external = extract.then(|| (cover.file_name(), cover.data.clone()));
                    let art = Some(ResolvedCover {
                        cover: embed.then_some(cover),
                        warnings,
                    });
                    return (art, external);
                }
                let external = extract.then(|| (source.file_name(), source.data.clone()));
                let art = Some(ResolvedCover {
                    cover: embed.then_some(source.clone()),
                    warnings: Vec::new(),
                });
                return (art, external);
            }
            ArtworkFormat::Webp => {
                let external = extract.then(|| {
                    (
                        ArtworkFormat::Webp.external_file_name().to_string(),
                        found.data.clone(),
                    )
                });
                let art = if !embed && mode == CoverArtMode::External {
                    Some(ResolvedCover {
                        cover: None,
                        warnings: Vec::new(),
                    })
                } else {
                    // Embedding a WebP is unsupported; fall back to embedded
                    // artwork selection when embed is requested.
                    embedded.as_ref().map(|(cover, warnings)| ResolvedCover {
                        cover: if embed { cover.clone() } else { None },
                        warnings: warnings.clone(),
                    })
                };
                return (art, external);
            }
        }
    }

    match embedded {
        Some((cover, warnings)) => {
            let external = extract
                .then(|| cover.as_ref().map(|c| (c.file_name(), c.data.clone())))
                .flatten();
            (
                Some(ResolvedCover {
                    cover: if embed { cover } else { None },
                    warnings,
                }),
                external,
            )
        }
        None => (None, None),
    }
}

fn is_entry_known_skip(entry: &BatchPlanEntry, output_root: &Path, options: &BatchOptions) -> bool {
    !options.dry_run
        && options.skip_existing
        && fs::symlink_metadata(output_root.join(&entry.relative_output)).is_ok()
}

fn canceled_result(relative_input: PathBuf, relative_output: Option<PathBuf>) -> BatchFileResult {
    BatchFileResult {
        relative_input,
        relative_output,
        outcome: BatchFileOutcome::Failed {
            category: CANCELED_CATEGORY,
            message: "canceled before this file started".to_string(),
        },
    }
}

fn dry_run_entry(entry: &BatchPlanEntry, resample: ResampleMode) -> BatchFileResult {
    let relative_output = Some(entry.relative_output.clone());
    match fs::symlink_metadata(&entry.output) {
        Ok(_) => BatchFileResult {
            relative_input: entry.relative_input.clone(),
            relative_output,
            outcome: BatchFileOutcome::Failed {
                category: "OutputExists",
                message: format!(
                    "output file already exists: {} (overwriting is not supported)",
                    entry.relative_output.display()
                ),
            },
        },
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let outcome = match probe_planned_input(&entry.input, resample) {
                PlannedInput::Passthrough { .. } => BatchFileOutcome::Planned,
                PlannedInput::Resample {
                    source_rate,
                    target_rate,
                } => BatchFileOutcome::PlannedResample {
                    source_rate,
                    target_rate,
                },
                PlannedInput::Unsupported { category, message } => {
                    BatchFileOutcome::Failed { category, message }
                }
            };
            BatchFileResult {
                relative_input: entry.relative_input.clone(),
                relative_output,
                outcome,
            }
        }
        Err(_) => BatchFileResult {
            relative_input: entry.relative_input.clone(),
            relative_output,
            outcome: BatchFileOutcome::Failed {
                category: "OutputInspect",
                message: format!(
                    "could not inspect output path: {}",
                    entry.relative_output.display()
                ),
            },
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_entry(
    entry: &BatchPlanEntry,
    output_root: &Path,
    options: &BatchOptions,
    write_loudness: bool,
    embed_cover: bool,
    resolved_cover: Option<ResolvedCover>,
    loudness: Option<&loudness::FileLoudness>,
) -> BatchFileResult {
    let destination = output_root.join(&entry.relative_output);
    let relative_output = || Some(entry.relative_output.clone());
    if options.skip_existing && fs::symlink_metadata(&destination).is_ok() {
        return BatchFileResult {
            relative_input: entry.relative_input.clone(),
            relative_output: relative_output(),
            outcome: BatchFileOutcome::Skipped,
        };
    }
    if let Some(parent) = destination.parent() {
        if let Err(err) = fs::create_dir_all(parent) {
            if err.kind() != io::ErrorKind::AlreadyExists {
                return BatchFileResult {
                    relative_input: entry.relative_input.clone(),
                    relative_output: relative_output(),
                    outcome: BatchFileOutcome::Failed {
                        category: "OutputDirCreate",
                        message: format!(
                            "could not create output subdirectory for {}",
                            entry.relative_input.display()
                        ),
                    },
                };
            }
        }
    }
    match convert_file_resolved(
        &entry.input,
        &destination,
        options.write_tags,
        write_loudness,
        options.write_tags && embed_cover,
        resolved_cover,
        loudness,
        options.quality,
        options.dither,
        options.resample,
        options.true_peak,
    ) {
        Ok((summary, tags)) => BatchFileResult {
            relative_input: entry.relative_input.clone(),
            relative_output: relative_output(),
            outcome: BatchFileOutcome::Converted {
                frames: summary.encoded_frames,
                bytes: summary.output_bytes,
                properties: summary.properties,
                tags,
            },
        },
        Err(err) => {
            let category = category_for(&err);
            if category == "OutputExists" && options.skip_existing {
                BatchFileResult {
                    relative_input: entry.relative_input.clone(),
                    relative_output: relative_output(),
                    outcome: BatchFileOutcome::Skipped,
                }
            } else {
                BatchFileResult {
                    relative_input: entry.relative_input.clone(),
                    relative_output: relative_output(),
                    outcome: BatchFileOutcome::Failed {
                        category,
                        message: err.to_string(),
                    },
                }
            }
        }
    }
}

fn emit_terminal_progress<F>(result: &BatchFileResult, index: usize, total: usize, progress: &mut F)
where
    F: FnMut(ProgressEvent),
{
    let item = BatchProgress {
        index,
        total,
        relative_input: result.relative_input.clone(),
        relative_output: result.relative_output.clone(),
    };
    match &result.outcome {
        BatchFileOutcome::Converted { tags, .. } => progress(ProgressEvent::FileConverted {
            item,
            tags: tags.clone(),
        }),
        BatchFileOutcome::Planned | BatchFileOutcome::PlannedResample { .. } => {
            progress(ProgressEvent::FilePlanned(item))
        }
        BatchFileOutcome::Skipped => progress(ProgressEvent::FileSkipped(item)),
        BatchFileOutcome::Failed { category, message } => progress(ProgressEvent::FileFailed {
            item,
            category,
            message: message.clone(),
        }),
    }
}

fn summarize(results: &[BatchFileResult], ignored: u64) -> BatchSummary {
    let mut summary = BatchSummary {
        converted: 0,
        failed: 0,
        existing: 0,
        ignored,
        skipped: 0,
    };
    for result in results {
        match &result.outcome {
            BatchFileOutcome::Converted { .. }
            | BatchFileOutcome::Planned
            | BatchFileOutcome::PlannedResample { .. } => summary.converted += 1,
            BatchFileOutcome::Skipped => summary.skipped += 1,
            BatchFileOutcome::Failed { category, .. } => {
                summary.failed += 1;
                if *category == "OutputExists" {
                    summary.existing += 1;
                }
            }
        }
    }
    summary
}

fn publish_external_covers(
    output_root: &Path,
    artwork_map: &BTreeMap<PathBuf, MemberArt>,
    results: &[BatchFileResult],
) -> Vec<CoverArtReport> {
    // Only converted files contribute artwork.
    let mut by_dir: BTreeMap<PathBuf, Vec<(&str, &[u8])>> = BTreeMap::new();
    for result in results {
        if !matches!(result.outcome, BatchFileOutcome::Converted { .. }) {
            continue;
        }
        let Some(relative_output) = &result.relative_output else {
            continue;
        };
        let Some(member) = artwork_map.get(&result.relative_input) else {
            continue;
        };
        let Some((name, bytes)) = &member.external else {
            continue;
        };
        let dir = relative_output
            .parent()
            .unwrap_or_else(|| Path::new(""))
            .to_path_buf();
        by_dir
            .entry(dir)
            .or_default()
            .push((name.as_str(), bytes.as_slice()));
    }
    let mut reports = Vec::new();
    for (relative_dir, covers) in by_dir {
        let directory = if relative_dir.as_os_str().is_empty() {
            output_root.to_path_buf()
        } else {
            output_root.join(&relative_dir)
        };
        let first = covers[0];
        let conflicted = covers
            .iter()
            .any(|(name, bytes)| *name != first.0 || *bytes != first.1);
        if conflicted {
            reports.push(CoverArtReport {
                directory,
                file_name: None,
                action: CoverArtAction::Conflicted,
            });
            continue;
        }
        let destination = directory.join(first.0);
        let action = publish_cover_file(&destination, first.1);
        reports.push(CoverArtReport {
            directory,
            file_name: Some(first.0.to_string()),
            action,
        });
    }
    reports
}

fn album_groups(plan: &BatchPlan) -> Vec<(PathBuf, Vec<usize>)> {
    let mut groups: Vec<(PathBuf, Vec<usize>)> = Vec::new();
    for (index, entry) in plan.entries.iter().enumerate() {
        let key = entry
            .relative_input
            .parent()
            .unwrap_or_else(|| Path::new(""))
            .to_path_buf();
        match groups.iter_mut().find(|(existing, _)| *existing == key) {
            Some((_, indices)) => indices.push(index),
            None => groups.push((key, vec![index])),
        }
    }
    groups
}

fn map_relative_output(relative_input: &Path) -> PathBuf {
    let file_name = relative_input
        .file_name()
        .expect("planned inputs always have a file name");
    let stem = Path::new(file_name)
        .file_stem()
        .expect("a supported input file name always has a stem");
    let mut name = OsString::from(stem);
    name.push(".");
    name.push(batch_extension());
    match relative_input.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(name),
        _ => PathBuf::from(name),
    }
}

fn is_supported_input_name(file_name: &OsStr) -> bool {
    Path::new(file_name).extension().is_some_and(|extension| {
        let bytes = extension.as_encoded_bytes();
        bytes.eq_ignore_ascii_case(b"flac")
            || bytes.eq_ignore_ascii_case(b"wav")
            || bytes.eq_ignore_ascii_case(b"aiff")
            || bytes.eq_ignore_ascii_case(b"aif")
            || is_mp4_container_name(file_name)
    })
}

fn is_mp4_container_name(file_name: &OsStr) -> bool {
    Path::new(file_name).extension().is_some_and(|extension| {
        let bytes = extension.as_encoded_bytes();
        bytes.eq_ignore_ascii_case(b"m4a") || bytes.eq_ignore_ascii_case(b"alac")
    })
}

fn mp4_codec_admits(absolute_path: &Path) -> bool {
    match crate::audio::probe_audio_codec(absolute_path) {
        Some(codec) => crate::audio::is_alac_codec(codec),
        None => true,
    }
}

fn sort_key(path: &Path) -> Vec<u8> {
    path.as_os_str().as_encoded_bytes().to_vec()
}

fn ascii_fold(path: &Path) -> Vec<u8> {
    path.as_os_str()
        .as_encoded_bytes()
        .iter()
        .map(|byte| byte.to_ascii_lowercase())
        .collect()
}

fn absolutize(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    }
}

fn is_empty_dir(candidates: &[PathBuf], ignored: &[IgnoredEntry]) -> bool {
    candidates.is_empty() && ignored.is_empty()
}

fn find_duplicate(entries: &[BatchPlanEntry]) -> Result<(), BatchError> {
    let mut exact_keys: HashMap<Vec<u8>, &BatchPlanEntry> = HashMap::new();
    let mut folded: HashMap<Vec<u8>, &BatchPlanEntry> = HashMap::new();
    for entry in entries {
        let key = sort_key(&entry.relative_output);
        if let Some(prior) = exact_keys.get(&key) {
            return Err(BatchError::DuplicateDestination {
                first: prior.relative_input.clone(),
                second: entry.relative_input.clone(),
                destination: entry.relative_output.clone(),
            });
        }
        exact_keys.insert(key, entry);
        let fold_key = ascii_fold(&entry.relative_output);
        if let Some(prior) = folded.get(&fold_key) {
            if prior.relative_output != entry.relative_output {
                return Err(BatchError::DuplicateDestination {
                    first: prior.relative_input.clone(),
                    second: entry.relative_input.clone(),
                    destination: entry.relative_output.clone(),
                });
            }
        } else {
            folded.insert(fold_key, entry);
        }
    }
    Ok(())
}

#[allow(clippy::type_complexity)]
fn discover(
    input_root: &Path,
    recursive: bool,
) -> Result<(Vec<PathBuf>, Vec<IgnoredEntry>, Vec<DiscoveryFailure>), (PathBuf, io::Error)> {
    let mut candidates = Vec::new();
    let mut ignored = Vec::new();
    let mut failures = Vec::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(relative_dir) = stack.pop() {
        let absolute_dir = input_root.join(&relative_dir);
        let listing = match fs::read_dir(&absolute_dir) {
            Ok(listing) => listing,
            Err(err) => {
                if relative_dir.as_os_str().is_empty() {
                    return Err((input_root.to_path_buf(), err));
                }
                failures.push(DiscoveryFailure {
                    relative: relative_dir,
                    category: "UnreadableEntry",
                    message: String::from("could not read subdirectory"),
                });
                continue;
            }
        };
        let depth = relative_dir.components().count();
        for entry in listing {
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => {
                    failures.push(DiscoveryFailure {
                        relative: relative_dir.clone(),
                        category: "UnreadableEntry",
                        message: String::from("could not read directory entry"),
                    });
                    continue;
                }
            };
            let relative = relative_dir.join(entry.file_name());
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(_) => {
                    failures.push(DiscoveryFailure {
                        relative,
                        category: "UnreadableEntry",
                        message: String::from("could not inspect directory entry"),
                    });
                    continue;
                }
            };
            let below_top = !recursive && depth > 0;
            if file_type.is_dir() {
                stack.push(relative);
            } else if file_type.is_symlink() {
                if !is_supported_input_name(&entry.file_name()) {
                    let reason = match fs::metadata(entry.path()) {
                        Ok(target) if target.is_dir() => SYMLINKED_DIR_REASON,
                        _ => UNSUPPORTED_EXTENSION_REASON,
                    };
                    ignored.push(IgnoredEntry {
                        relative,
                        reason: Some(reason),
                    });
                    continue;
                }
                match fs::metadata(entry.path()) {
                    Ok(target) if target.is_dir() => ignored.push(IgnoredEntry {
                        relative,
                        reason: Some(SYMLINKED_DIR_REASON),
                    }),
                    Ok(target) if target.is_file() => {
                        if below_top {
                            ignored.push(IgnoredEntry {
                                relative,
                                reason: Some(NON_RECURSIVE_REASON),
                            });
                        } else if is_mp4_container_name(&entry.file_name())
                            && !mp4_codec_admits(&input_root.join(&relative))
                        {
                            ignored.push(IgnoredEntry {
                                relative,
                                reason: Some(NON_ALAC_MP4_REASON),
                            });
                        } else {
                            candidates.push(relative);
                        }
                    }
                    Ok(_) => failures.push(DiscoveryFailure {
                        relative,
                        category: "InputNotFile",
                        message: String::from("input is not a regular file"),
                    }),
                    Err(_) => failures.push(DiscoveryFailure {
                        relative,
                        category: "InputOpen",
                        message: String::from("could not open input file"),
                    }),
                }
            } else if file_type.is_file() {
                if !is_supported_input_name(&entry.file_name()) {
                    ignored.push(IgnoredEntry {
                        relative,
                        reason: Some(UNSUPPORTED_EXTENSION_REASON),
                    });
                } else if below_top {
                    ignored.push(IgnoredEntry {
                        relative,
                        reason: Some(NON_RECURSIVE_REASON),
                    });
                } else if is_mp4_container_name(&entry.file_name())
                    && !mp4_codec_admits(&input_root.join(&relative))
                {
                    ignored.push(IgnoredEntry {
                        relative,
                        reason: Some(NON_ALAC_MP4_REASON),
                    });
                } else {
                    candidates.push(relative);
                }
            } else {
                ignored.push(IgnoredEntry {
                    relative,
                    reason: Some(NON_REGULAR_FILE_REASON),
                });
            }
        }
    }
    candidates.sort_by_key(|a| sort_key(a));
    ignored.sort_by_key(|a| sort_key(&a.relative));
    failures.sort_by_key(|a| sort_key(&a.relative));
    Ok((candidates, ignored, failures))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_mapping_replaces_extension_with_mpc() {
        assert_eq!(
            map_relative_output(Path::new("a/b/Track.FLAC")),
            PathBuf::from("a/b/Track.mpc")
        );
        assert!(is_supported_input_name(OsStr::new("song.WAV")));
        assert!(!is_supported_input_name(OsStr::new("song.mp3")));
    }

    #[test]
    fn worker_default_is_positive() {
        assert!(default_jobs() >= 1);
    }
}
