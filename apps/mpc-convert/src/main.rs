use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use mpc_convert::batch::{
    BatchFileOutcome, BatchOptions, PlannedInput, default_jobs,
    execute_plan_with_options_events_cancel_and_loudness, plan_batch,
};
use mpc_convert::settings::validate_jobs;
use mpc_convert::{
    ConvertOptions, CoverArtAction, CoverArtMode, CoverArtReport, DitherMode, ResampleMode,
    convert_file_with_options_and_loudness,
};

mod cli_progress;

const APP_NAME: &str = "mpc-convert";
const VERSION: &str = env!("CARGO_PKG_VERSION");

const USAGE: &str = "\
Usage: mpc-convert [--quality <0..10>] [--dither tpdf|none]
                   [--resample off|auto|32000|37800|44100|48000]
                   [--cover-art embedded|external|both] [--true-peak]
                   [--no-tags] [--no-loudness]
                   <input> <output.mpc>
       mpc-convert [options] [--recursive|--no-recursive] [--dry-run]
                   [--skip-existing] [--jobs N] [-v|--verbose] [-q|--quiet]
                   <input-dir> <output-root>
       mpc-convert [options] -o <output> <input>
                   (-o - writes encoded audio to stdout; input - reads stdin)

Convert FLAC, WAV, AIFF, or ALAC-in-M4A files (mono or stereo, 16/24/32-bit
integer or 32-bit float) to Musepack SV8 (.mpc) using the native Rust
Musepack encoder. Sample rates 32000, 37800, 44100, and 48000 Hz pass through
untouched. Other input rates are resampled under --resample (default auto:
88.2/176.4 kHz map to 44.1 kHz, other rates above 48 kHz map to 48 kHz; low
non-native rates are rejected unless a fixed target is selected).

Quality:
  --quality <q>        Musepack encoder quality 0.0..=10.0 (default: 5.0).

Sample handling:
  --dither tpdf|none   Dither policy for 32-bit float and resampled samples
                       (default: tpdf). Integer 16/24/32-bit passthrough uses
                       the encoder's native wide PCM path with no reduction.
  --resample off|auto|32000|37800|44100|48000
                       Sample-rate policy (default: auto).

Metadata and artwork:
  --no-tags            Omit user metadata, cover art, and loudness; keep only
                       the technical ENCODER APEv2 item.
  --no-loudness        Skip ReplayGain analysis while keeping other tags.
  --true-peak          Measure 4x-oversampled true peaks for ReplayGain peak
                       tags and clipping protection (default: sample peak).
  --cover-art embedded|external|both
                       Embed APEv2 Cover Art (Front), write cover.jpg/png/webp
                       beside the audio, or both (default: embedded).

Output and batch:
  -o <output>, --output <output>
                       Output path; -o - writes encoded audio to stdout.
  --recursive          Recurse into subdirectories (default).
  --no-recursive       Convert only the top level of a directory input.
  --dry-run            Probe and print the plan without writing anything.
  --skip-existing      Skip destinations that already exist.
  --jobs <N>           Batch workers (default: available logical CPUs).
  -v, --verbose        Verbose batch progress and per-file details.
  -q, --quiet          Suppress banners, progress, and per-file result lines.
  -h, --help           Show this help.
  -V, --version        Show version.

Existing output files are never overwritten. Directory batch mode mirrors the
input tree and writes lowercase .mpc files.
";

fn usage_text() -> String {
    format!("{APP_NAME} {VERSION}\n\n{USAGE}")
}

enum CliError {
    Usage(String),
    Failure(String),
    Setup(String),
}

impl From<io::Error> for CliError {
    fn from(err: io::Error) -> Self {
        Self::Failure(err.to_string())
    }
}

struct Cli {
    input: PathBuf,
    output: Option<PathBuf>,
    output_stdout: bool,
    quality: f32,
    dither: DitherMode,
    resample: ResampleMode,
    cover_art: CoverArtMode,
    write_tags: bool,
    write_loudness: bool,
    true_peak: bool,
    recursive: bool,
    dry_run: bool,
    skip_existing: bool,
    jobs: Option<usize>,
    verbose: bool,
    quiet: bool,
}

fn parse_value(
    args: &[OsString],
    index: &mut usize,
    flag: &str,
    inline: Option<&str>,
) -> Result<String, CliError> {
    if let Some(value) = inline {
        return Ok(value.to_string());
    }
    *index += 1;
    args.get(*index)
        .and_then(|value| value.to_str())
        .map(str::to_string)
        .ok_or_else(|| CliError::Usage(format!("{flag} requires a value")))
}

fn parse_num<T: std::str::FromStr>(value: &str, flag: &str) -> Result<T, CliError> {
    value
        .parse()
        .map_err(|_| CliError::Usage(format!("invalid {flag} value: {value}")))
}

fn parse_cli() -> Result<Option<Cli>, CliError> {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let mut quality = mpc_convert::DEFAULT_QUALITY;
    let mut dither = DitherMode::default();
    let mut resample = ResampleMode::default();
    let mut cover_art = CoverArtMode::default();
    let mut write_tags = true;
    let mut write_loudness = true;
    let mut true_peak = false;
    let mut recursive = true;
    let mut dry_run = false;
    let mut skip_existing = false;
    let mut jobs: Option<usize> = None;
    let mut verbose = false;
    let mut quiet = false;
    let mut output_opt: Option<PathBuf> = None;
    let mut positionals: Vec<PathBuf> = Vec::new();
    let mut options_done = false;
    let mut index = 0usize;

    while index < args.len() {
        let arg = &args[index];
        let text = arg.to_str();
        if options_done {
            positionals.push(PathBuf::from(arg));
            index += 1;
            continue;
        }
        if arg == "--" {
            options_done = true;
            index += 1;
            continue;
        }
        if arg == "-" {
            positionals.push(PathBuf::from("-"));
            index += 1;
            continue;
        }
        let Some(text) = text else {
            positionals.push(PathBuf::from(arg));
            index += 1;
            continue;
        };
        if text.starts_with("--") {
            let (flag, inline) = match text.split_once('=') {
                Some((flag, value)) => (flag, Some(value)),
                None => (text, None),
            };
            match flag {
                "--help" => {
                    print!("{}", usage_text());
                    return Ok(None);
                }
                "--version" => {
                    println!("{APP_NAME} {VERSION}");
                    return Ok(None);
                }
                "--quality" => {
                    let value = parse_value(&args, &mut index, flag, inline)?;
                    quality = parse_num::<f32>(&value, flag)?;
                }
                "--dither" => {
                    let value = parse_value(&args, &mut index, flag, inline)?;
                    dither = value
                        .parse()
                        .map_err(|_| CliError::Usage(format!("invalid --dither value: {value}")))?;
                }
                "--resample" => {
                    let value = parse_value(&args, &mut index, flag, inline)?;
                    resample = value.parse().map_err(|_| {
                        CliError::Usage(format!("invalid --resample value: {value}"))
                    })?;
                }
                "--cover-art" => {
                    let value = parse_value(&args, &mut index, flag, inline)?;
                    cover_art = value.parse().map_err(|_| {
                        CliError::Usage(format!("invalid --cover-art value: {value}"))
                    })?;
                }
                "--output" => {
                    let value = parse_value(&args, &mut index, flag, inline)?;
                    if value.is_empty() {
                        return Err(CliError::Usage("--output requires a non-empty path".into()));
                    }
                    output_opt = Some(PathBuf::from(value));
                }
                "--jobs" => {
                    let value = parse_value(&args, &mut index, flag, inline)?;
                    jobs = Some(parse_num::<usize>(&value, flag)?);
                }
                "--no-tags" => write_tags = false,
                "--no-loudness" => write_loudness = false,
                "--true-peak" => true_peak = true,
                "--recursive" => recursive = true,
                "--no-recursive" => recursive = false,
                "--dry-run" => dry_run = true,
                "--skip-existing" => skip_existing = true,
                "--verbose" => verbose = true,
                "--quiet" => quiet = true,
                _ => return Err(CliError::Usage(format!("unknown option: {text}"))),
            }
            index += 1;
            continue;
        }
        if text.starts_with('-') {
            match text {
                "-o" => {
                    index += 1;
                    let value = args
                        .get(index)
                        .and_then(|value| value.to_str())
                        .ok_or_else(|| CliError::Usage("-o requires a value".into()))?;
                    if value.is_empty() {
                        return Err(CliError::Usage("-o requires a non-empty path".into()));
                    }
                    output_opt = Some(PathBuf::from(value));
                }
                "-v" => verbose = true,
                "-q" => quiet = true,
                "-h" => {
                    print!("{}", usage_text());
                    return Ok(None);
                }
                "-V" => {
                    println!("{APP_NAME} {VERSION}");
                    return Ok(None);
                }
                _ if text.starts_with("-o") && text.len() > 2 => {
                    output_opt = Some(PathBuf::from(&text[2..]));
                }
                _ => return Err(CliError::Usage(format!("unknown option: {text}"))),
            }
            index += 1;
            continue;
        }
        positionals.push(PathBuf::from(arg));
        index += 1;
    }

    if verbose && quiet {
        return Err(CliError::Usage(
            "--verbose and --quiet conflict; choose one".into(),
        ));
    }
    if let Some(jobs) = jobs {
        validate_jobs(jobs).map_err(|err| CliError::Usage(err.to_string()))?;
    }
    mpc_convert::settings::validate_quality(quality)
        .map_err(|err| CliError::Usage(err.to_string()))?;

    let (input, output) = if let Some(output) = output_opt {
        if positionals.len() != 1 {
            return Err(CliError::Usage(
                "with -o/--output pass exactly one input path".into(),
            ));
        }
        (positionals.remove(0), output)
    } else {
        if positionals.len() != 2 {
            return Err(CliError::Usage(
                "expected <input> <output> (or -o <output> <input>)".into(),
            ));
        }
        let output = positionals.pop().unwrap();
        let input = positionals.pop().unwrap();
        (input, output)
    };
    let input_is_stdin = input.as_os_str() == "-";
    let output_stdout = output.as_os_str() == "-";
    if input_is_stdin && output.as_os_str() == "" {
        return Err(CliError::Usage("input - requires an output".into()));
    }
    if input_is_stdin
        && (!recursive || dry_run || skip_existing || jobs.is_some() || verbose || quiet)
    {
        return Err(CliError::Usage(
            "batch-only flags cannot be used with stdin input -".into(),
        ));
    }
    if output_stdout && (dry_run || skip_existing || jobs.is_some() || verbose || quiet) {
        return Err(CliError::Usage(
            "batch-only flags cannot be used with stdout output -o -".into(),
        ));
    }
    if output_stdout && matches!(cover_art, CoverArtMode::External | CoverArtMode::Both) {
        return Err(CliError::Usage(
            "--cover-art external/both cannot write an external cover file when audio output is stdout (-o -)"
                .into(),
        ));
    }

    Ok(Some(Cli {
        input,
        output: (!output_stdout).then_some(output),
        output_stdout,
        quality,
        dither,
        resample,
        cover_art,
        write_tags,
        write_loudness,
        true_peak,
        recursive,
        dry_run,
        skip_existing,
        jobs,
        verbose,
        quiet,
    }))
}

fn main() -> ExitCode {
    match parse_cli() {
        Ok(None) => ExitCode::SUCCESS,
        Ok(Some(cli)) => run(cli),
        Err(CliError::Usage(message)) => {
            eprintln!("error: {message}");
            eprintln!("try '{APP_NAME} --help' for usage");
            ExitCode::from(2)
        }
        Err(CliError::Failure(message)) | Err(CliError::Setup(message)) => {
            eprintln!("error: {message}");
            ExitCode::from(1)
        }
    }
}

fn run(cli: Cli) -> ExitCode {
    let result = if cli.input.as_os_str() == "-" {
        run_single(&cli)
    } else {
        match fs::metadata(&cli.input) {
            Ok(metadata) if metadata.is_dir() => run_batch(&cli),
            Ok(metadata) if metadata.is_file() => run_single(&cli),
            Ok(_) => Err(CliError::Failure(format!(
                "input is not a regular file or directory: {}",
                cli.input.display()
            ))),
            Err(err) => Err(CliError::Failure(format!(
                "could not inspect input {}: {err}",
                cli.input.display()
            ))),
        }
    };
    match result {
        Ok(code) => code,
        Err(CliError::Usage(message)) => {
            eprintln!("error: {message}");
            ExitCode::from(2)
        }
        Err(CliError::Failure(message)) => {
            eprintln!("error: {message}");
            ExitCode::from(1)
        }
        Err(CliError::Setup(message)) => {
            eprintln!("error: {message}");
            ExitCode::from(3)
        }
    }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> io::Result<Self> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        for _ in 0..64 {
            let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("mpc-convert-{label}-{}-{seq}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "temporary directory name space exhausted",
        ))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn sniff_extension(prefix: &[u8]) -> &'static str {
    if prefix.starts_with(b"fLaC") {
        "flac"
    } else if prefix.len() >= 12 && &prefix[0..4] == b"RIFF" && &prefix[8..12] == b"WAVE" {
        "wav"
    } else if prefix.len() >= 12 && &prefix[0..4] == b"FORM" && &prefix[8..12] == b"AIFF" {
        "aiff"
    } else if prefix.len() >= 12 && &prefix[4..8] == b"ftyp" {
        "m4a"
    } else {
        "bin"
    }
}

fn run_single(cli: &Cli) -> Result<ExitCode, CliError> {
    if !cli.input.as_os_str().eq(OsStr::new("-")) {
        if cli.dry_run {
            return Err(CliError::Usage(
                "--dry-run requires a directory input".into(),
            ));
        }
        if cli.skip_existing {
            return Err(CliError::Usage(
                "--skip-existing requires a directory input".into(),
            ));
        }
        if cli.jobs.is_some() {
            return Err(CliError::Usage("--jobs requires a directory input".into()));
        }
        if cli.verbose || cli.quiet {
            return Err(CliError::Usage(
                "--verbose/--quiet requires a directory input".into(),
            ));
        }
        if !cli.recursive {
            return Err(CliError::Usage(
                "--recursive/--no-recursive requires a directory input".into(),
            ));
        }
    } else if !cli.recursive {
        return Err(CliError::Usage(
            "--no-recursive requires a directory input".into(),
        ));
    }

    let output_path = cli.output.clone().unwrap_or_else(|| PathBuf::from("-"));
    let temp_in = if cli.input.as_os_str() == "-" {
        let dir = TempDir::new("stdin").map_err(|err| CliError::Failure(err.to_string()))?;
        let mut data = Vec::new();
        io::stdin()
            .read_to_end(&mut data)
            .map_err(|err| CliError::Failure(format!("could not read stdin: {err}")))?;
        let path = dir.path.join(format!("stdin.{}", sniff_extension(&data)));
        fs::write(&path, data).map_err(|err| CliError::Failure(err.to_string()))?;
        Some((dir, path))
    } else {
        None
    };
    let input_path = match &temp_in {
        Some((_, path)) => path.clone(),
        None => cli.input.clone(),
    };

    let temp_out = cli
        .output_stdout
        .then(|| {
            let dir = TempDir::new("stdout").map_err(|err| CliError::Failure(err.to_string()))?;
            let path = dir.path.join("output.mpc");
            Ok::<_, CliError>((dir, path))
        })
        .transpose()?;
    let write_path = match &temp_out {
        Some((_, path)) => path.clone(),
        None => output_path.clone(),
    };

    let options = ConvertOptions {
        write_tags: cli.write_tags,
        cover_art: cli.cover_art,
        quality: cli.quality,
        dither: cli.dither,
        resample: cli.resample,
        true_peak: cli.true_peak,
    };
    let result = convert_file_with_options_and_loudness(
        &input_path,
        &write_path,
        &options,
        cli.write_loudness,
    );
    let (summary, diagnostics, cover_reports) = match result {
        Ok(value) => value,
        Err(err) => {
            return Err(CliError::Failure(format!(
                "{}: {err}",
                if cli.input.as_os_str() == "-" {
                    "<stdin>".to_string()
                } else {
                    cli.input.display().to_string()
                }
            )));
        }
    };

    if let Some((_, path)) = &temp_out {
        let mut file = fs::File::open(path).map_err(|err| CliError::Failure(err.to_string()))?;
        let mut stdout = io::stdout().lock();
        io::copy(&mut file, &mut stdout).map_err(|err| CliError::Failure(err.to_string()))?;
        stdout
            .flush()
            .map_err(|err| CliError::Failure(err.to_string()))?;
    }

    let log_stdout = !cli.output_stdout;
    for warning in &diagnostics.warnings {
        eprintln!("warning: {warning}");
    }
    for report in &cover_reports {
        print_cover_report(report, log_stdout);
    }
    let display_input = if cli.input.as_os_str() == "-" {
        "<stdin>".to_string()
    } else {
        cli.input.display().to_string()
    };
    let display_output = if cli.output_stdout {
        "<stdout>".to_string()
    } else {
        output_path.display().to_string()
    };
    let line = format!(
        "converted {display_input} -> {display_output} ({} frames, {} bytes, MPC quality {}, {} Hz, {} channel{})",
        summary.encoded_frames,
        summary.output_bytes,
        format_quality(summary.quality),
        summary.properties.sample_rate,
        summary.properties.channels,
        if summary.properties.channels == 1 {
            ""
        } else {
            "s"
        }
    );
    if log_stdout {
        println!("{line}");
    } else {
        eprintln!("{line}");
    }
    Ok(ExitCode::SUCCESS)
}

fn format_quality(quality: f32) -> String {
    quality.to_string()
}

fn print_cover_report(report: &CoverArtReport, to_stdout: bool) {
    let file = report
        .file_name
        .clone()
        .unwrap_or_else(|| "<conflict>".to_string());
    let text = match &report.action {
        CoverArtAction::Written => {
            format!("cover: wrote {} in {}", file, report.directory.display())
        }
        CoverArtAction::Existing => format!(
            "cover: {} already exists in {}",
            file,
            report.directory.display()
        ),
        CoverArtAction::Conflicted => format!(
            "cover: conflicting embedded artwork for {}; external publication skipped",
            report.directory.display()
        ),
        CoverArtAction::Failed { message } => {
            format!("cover: could not publish {}: {message}", file)
        }
        _ => format!("cover: unknown outcome for {file}"),
    };
    if to_stdout {
        println!("{text}");
    } else {
        eprintln!("{text}");
    }
}

fn reject_batch_flags(cli: &Cli) -> Result<(), CliError> {
    if cli.output_stdout {
        return Err(CliError::Usage(
            "directory batch conversion cannot write to stdout (-o -)".into(),
        ));
    }
    if cli.input.as_os_str() == "-" {
        return Err(CliError::Usage(
            "directory batch conversion cannot read from stdin (-)".into(),
        ));
    }
    Ok(())
}

fn run_batch(cli: &Cli) -> Result<ExitCode, CliError> {
    reject_batch_flags(cli)?;
    if cli.input.as_os_str() == "-" {
        return Err(CliError::Usage(
            "directory batch conversion cannot read from stdin".into(),
        ));
    }
    let output_root = cli
        .output
        .clone()
        .ok_or_else(|| CliError::Usage("missing output root".into()))?;
    let jobs = cli.jobs.unwrap_or_else(default_jobs);
    validate_jobs(jobs).map_err(|err| CliError::Usage(err.to_string()))?;
    let started = Instant::now();

    if !cli.quiet {
        eprintln!("{APP_NAME} {VERSION}");
    }
    let plan = plan_batch(&cli.input, &output_root, cli.recursive)
        .map_err(|err| CliError::Setup(err.to_string()))?;

    if cli.dry_run {
        for entry in &plan.entries {
            match mpc_convert::batch::probe_planned_input(&entry.input, cli.resample) {
                PlannedInput::Passthrough { sample_rate } => println!(
                    "plan {} -> {} ({} Hz)",
                    entry.relative_input.display(),
                    entry.relative_output.display(),
                    sample_rate
                ),
                PlannedInput::Resample {
                    source_rate,
                    target_rate,
                } => println!(
                    "plan {} -> {} ({} Hz \u{2192} {} Hz, resampled)",
                    entry.relative_input.display(),
                    entry.relative_output.display(),
                    source_rate,
                    target_rate
                ),
                PlannedInput::Unsupported { category, message } => {
                    println!(
                        "plan-fail {}: {category} ({message})",
                        entry.relative_input.display()
                    );
                }
            }
        }
        let options = BatchOptions {
            dry_run: true,
            skip_existing: cli.skip_existing,
            write_tags: cli.write_tags,
            cover_art: cli.cover_art,
            jobs,
            quality: cli.quality,
            dither: cli.dither,
            resample: cli.resample,
            true_peak: cli.true_peak,
        };
        let execution = execute_plan_with_options_events_cancel_and_loudness(
            &plan,
            &options,
            cli.write_loudness,
            || false,
            |_| {},
        )
        .map_err(|err| CliError::Setup(err.to_string()))?;
        let summary = execution.outcome.summary;
        let failed = summary.failed;
        if !cli.quiet {
            println!(
                "dry-run: {} converted, {} failed, {} existing, {} ignored ({}s)",
                summary.converted,
                summary.failed,
                summary.existing,
                summary.ignored,
                started.elapsed().as_secs_f64()
            );
        }
        return Ok(if failed > 0 {
            ExitCode::from(1)
        } else {
            ExitCode::SUCCESS
        });
    }

    let options = BatchOptions {
        dry_run: false,
        skip_existing: cli.skip_existing,
        write_tags: cli.write_tags,
        cover_art: cli.cover_art,
        jobs,
        quality: cli.quality,
        dither: cli.dither,
        resample: cli.resample,
        true_peak: cli.true_peak,
    };
    let mut display = cli_progress::ProgressDisplay::new(cli.quiet, cli.verbose);
    let execution = execute_plan_with_options_events_cancel_and_loudness(
        &plan,
        &options,
        cli.write_loudness,
        || false,
        |event| display.handle(&event),
    )
    .map_err(|err| CliError::Setup(err.to_string()))?;
    display.finish();
    let outcome = execution.outcome;

    if !cli.quiet {
        for result in &outcome.results {
            match &result.outcome {
                BatchFileOutcome::Converted {
                    frames,
                    bytes,
                    tags,
                    ..
                } => {
                    println!(
                        "ok {} -> {} ({} frames, {} bytes)",
                        result.relative_input.display(),
                        result
                            .relative_output
                            .as_deref()
                            .map(Path::display)
                            .map(|d| d.to_string())
                            .unwrap_or_default(),
                        frames,
                        bytes
                    );
                    for warning in &tags.warnings {
                        eprintln!("warning: {}: {warning}", result.relative_input.display());
                    }
                    if cli.verbose {
                        println!(
                            "tags {}: {} mapped, {} unmapped",
                            result.relative_input.display(),
                            tags.mapped,
                            tags.unmapped.len()
                        );
                        for key in &tags.unmapped {
                            println!("unmapped {}: {key}", result.relative_input.display());
                        }
                        for key in &tags.freeform {
                            println!("extra {}: {key}", result.relative_input.display());
                        }
                    }
                }
                BatchFileOutcome::Skipped => println!(
                    "skip {} -> {} (exists)",
                    result.relative_input.display(),
                    result
                        .relative_output
                        .as_deref()
                        .map(Path::display)
                        .map(|d| d.to_string())
                        .unwrap_or_default()
                ),
                BatchFileOutcome::Failed { category, message } => {
                    println!("fail {}: {category}", result.relative_input.display());
                    eprintln!("error: {}: {message}", result.relative_input.display());
                }
                BatchFileOutcome::Planned | BatchFileOutcome::PlannedResample { .. } => {}
            }
        }
    } else {
        for result in &outcome.results {
            if let BatchFileOutcome::Failed { message, .. } = &result.outcome {
                eprintln!("error: {}: {message}", result.relative_input.display());
            }
        }
    }
    for report in &execution.cover_art {
        print_cover_report(report, !cli.quiet);
    }
    let summary = outcome.summary;
    println!(
        "summary: {} converted, {} failed, {} existing, {} ignored{} ({}s)",
        summary.converted,
        summary.failed,
        summary.existing,
        summary.ignored,
        if cli.skip_existing {
            format!(", {} skipped", summary.skipped)
        } else {
            String::new()
        },
        started.elapsed().as_secs_f64()
    );
    Ok(if summary.failed > 0 {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    })
}
