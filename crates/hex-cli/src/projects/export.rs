//! CLI `export-project` argument parsing, stdin/signal cancellation handling,
//! and supervised offline export execution.

use super::EXPORT_STACK_BYTES;
use super::paths::refuse_protected_destination;
use super::prepare::load_and_prepare_project;
use hex_export::{ExportControl, ExportError, ExportFormat, ExportNormalization, ExportOptions};
#[cfg(unix)]
use std::sync::{Arc, atomic::Ordering};
use std::{
    collections::HashSet,
    error::Error,
    io,
    path::Path,
    sync::{atomic::AtomicBool, mpsc},
    time::Duration,
};

/// `--format=` value: dithered 16-bit PCM WAV (default), packed 24-bit PCM WAV,
/// 32-bit float WAV, or lossless 16-bit/24-bit FLAC.
pub(super) fn parse_format(name: &str) -> Result<ExportFormat, Box<dyn Error>> {
    match name {
        "pcm16" => Ok(ExportFormat::Pcm16),
        "pcm24" => Ok(ExportFormat::Pcm24),
        "float32" => Ok(ExportFormat::Float32),
        "flac16" => Ok(ExportFormat::Flac16),
        "flac24" | "flac" => Ok(ExportFormat::Flac24),
        _ => Err("unknown export format; use pcm16, pcm24, float32, flac16, flac24 or flac".into()),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ExportScopeArg {
    Tracks(Vec<u64>),
    Returns(Vec<u64>),
    Stems {
        track_ids: Vec<u64>,
        include_returns: bool,
    },
}

#[derive(Debug, PartialEq)]
pub(super) struct ParsedExportArgs {
    pub(super) start: u64,
    pub(super) end: u64,
    pub(super) frames: u64,
    pub(super) scope: Option<ExportScopeArg>,
    pub(super) overwrite: bool,
    pub(super) format: ExportFormat,
    pub(super) options: ExportOptions,
}

fn parse_scope_ids(list: &str) -> Result<Vec<u64>, Box<dyn Error>> {
    if list.is_empty() {
        return Err(crate::usage_error("export selection is empty"));
    }
    let mut ids = Vec::new();
    let mut seen = HashSet::new();
    for part in list.split(',') {
        let id = part
            .parse::<u64>()
            .map_err(|e| crate::usage_error(format!("invalid export id '{part}': {e}")))?;
        if seen.insert(id) {
            ids.push(id);
        }
    }
    if ids.is_empty() {
        return Err(crate::usage_error("export selection is empty"));
    }
    Ok(ids)
}

pub(super) fn parse_export_args(
    args: &[std::ffi::OsString],
) -> Result<ParsedExportArgs, Box<dyn Error>> {
    if !(5..=13).contains(&args.len()) {
        return Err(crate::usage_error(
            "usage: hex-cli export-project <project.hex> <destination> <start-frame> <end-frame> [--tracks=ids|--returns=ids|--stems=track-ids] [--no-returns] [--format=pcm16|pcm24|float32|flac16|flac24|flac] [--sample-rate=<hz>] [--normalize-peak=<dbfs>|--normalize-lufs=<lufs>] [--true-peak-ceiling=<dbfs>] [--overwrite]",
        ));
    }
    let start: u64 = args[3]
        .to_str()
        .ok_or_else(|| crate::usage_error("invalid start frame"))?
        .parse()
        .map_err(|e| crate::usage_error(format!("invalid start frame: {e}")))?;
    let end: u64 = args[4]
        .to_str()
        .ok_or_else(|| crate::usage_error("invalid end frame"))?
        .parse()
        .map_err(|e| crate::usage_error(format!("invalid end frame: {e}")))?;
    let frames = end
        .checked_sub(start)
        .filter(|frames| *frames > 0)
        .ok_or_else(|| crate::usage_error("export range must be nonempty and ordered"))?;
    let mut scope_raw: Option<(&str, Vec<u64>)> = None;
    let mut no_returns = false;
    let mut overwrite = false;
    let mut format = None;
    let mut target_sample_rate: Option<u32> = None;
    let mut normalize_peak: Option<f64> = None;
    let mut normalize_lufs: Option<f64> = None;
    let mut true_peak_ceiling: Option<f64> = None;
    for arg in &args[5..] {
        let text = arg
            .to_str()
            .ok_or_else(|| crate::usage_error("invalid export option"))?;
        if text == "--overwrite" && !overwrite {
            overwrite = true;
        } else if text == "--no-returns" && !no_returns {
            no_returns = true;
        } else if let Some(name) = text.strip_prefix("--format=").filter(|_| format.is_none()) {
            format = Some(parse_format(name).map_err(|e| crate::usage_error(e.to_string()))?);
        } else if let Some(rate) = text
            .strip_prefix("--sample-rate=")
            .filter(|_| target_sample_rate.is_none())
        {
            target_sample_rate = Some(
                rate.parse::<u32>()
                    .map_err(|e| crate::usage_error(format!("invalid sample rate: {e}")))?,
            );
        } else if let Some(db) = text
            .strip_prefix("--normalize-peak=")
            .filter(|_| normalize_peak.is_none() && normalize_lufs.is_none())
        {
            normalize_peak = Some(
                db.parse::<f64>()
                    .map_err(|e| crate::usage_error(format!("invalid peak target: {e}")))?,
            );
        } else if let Some(lufs) = text
            .strip_prefix("--normalize-lufs=")
            .filter(|_| normalize_lufs.is_none() && normalize_peak.is_none())
        {
            normalize_lufs = Some(
                lufs.parse::<f64>()
                    .map_err(|e| crate::usage_error(format!("invalid loudness target: {e}")))?,
            );
        } else if let Some(ceiling) = text
            .strip_prefix("--true-peak-ceiling=")
            .filter(|_| true_peak_ceiling.is_none())
        {
            true_peak_ceiling = Some(
                ceiling
                    .parse::<f64>()
                    .map_err(|e| crate::usage_error(format!("invalid true-peak ceiling: {e}")))?,
            );
        } else if scope_raw.is_none()
            && let Some(list) = text.strip_prefix("--tracks=")
        {
            scope_raw = Some(("--tracks", parse_scope_ids(list)?));
        } else if scope_raw.is_none()
            && let Some(list) = text.strip_prefix("--returns=")
        {
            scope_raw = Some(("--returns", parse_scope_ids(list)?));
        } else if scope_raw.is_none()
            && let Some(list) = text.strip_prefix("--stems=")
        {
            scope_raw = Some(("--stems", parse_scope_ids(list)?));
        } else {
            return Err(crate::usage_error("unknown or repeated export option"));
        }
    }
    if no_returns && !matches!(scope_raw, Some(("--stems", _))) {
        return Err(crate::usage_error("--no-returns requires --stems"));
    }
    let scope = scope_raw.map(|(kind, ids)| match kind {
        "--tracks" => ExportScopeArg::Tracks(ids),
        "--returns" => ExportScopeArg::Returns(ids),
        _ => ExportScopeArg::Stems {
            track_ids: ids,
            include_returns: !no_returns,
        },
    });
    if true_peak_ceiling.is_some() && normalize_lufs.is_none() {
        return Err(crate::usage_error(
            "--true-peak-ceiling requires --normalize-lufs",
        ));
    }
    let normalization = if let Some(target_dbfs) = normalize_peak {
        ExportNormalization::Peak { target_dbfs }
    } else if let Some(target_lufs) = normalize_lufs {
        ExportNormalization::Loudness {
            target_lufs,
            true_peak_ceiling_dbfs: true_peak_ceiling,
        }
    } else {
        ExportNormalization::Off
    };
    let options = ExportOptions {
        target_sample_rate,
        normalization,
    };
    options
        .validate()
        .map_err(|e| crate::usage_error(e.to_string()))?;
    Ok(ParsedExportArgs {
        start,
        end,
        frames,
        scope,
        overwrite,
        format: format.unwrap_or_default(),
        options,
    })
}

/// Continue reading lines across blank lines, whitespace, and stray input until
/// `cancel` is entered or stdin reaches EOF.
pub(super) fn listen_for_stdin_cancel(mut reader: impl io::BufRead, control: &ExportControl) {
    const MAX_LINE_BYTES: u64 = 256;
    const MAX_LINES: usize = 1024;
    let mut line = String::new();
    for _ in 0..MAX_LINES {
        if control.is_cancelled() {
            break;
        }
        line.clear();
        let mut limited = io::Read::take(&mut reader, MAX_LINE_BYTES);
        match io::BufRead::read_line(&mut limited, &mut line) {
            Ok(0) => break,
            Ok(_) => {
                if line.trim().eq_ignore_ascii_case("cancel") {
                    control.cancel();
                    break;
                }
                // Discard the rest of any overlong line so it cannot split into a
                // spurious `cancel` token on the next iteration.
                if !line.ends_with('\n') {
                    loop {
                        match reader.fill_buf() {
                            Ok([]) => return,
                            Ok(buf) => {
                                if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                                    reader.consume(pos + 1);
                                    break;
                                }
                                let len = buf.len();
                                reader.consume(len);
                            }
                            Err(_) => return,
                        }
                    }
                }
            }
            Err(_) => break,
        }
    }
}

#[cfg(unix)]
pub(crate) struct ExportSignalGuard {
    ids: Vec<signal_hook::SigId>,
    sigint: Arc<AtomicBool>,
    sigterm: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
}

#[cfg(unix)]
impl ExportSignalGuard {
    pub(crate) fn install() -> Self {
        let sigint = Arc::new(AtomicBool::new(false));
        let sigterm = Arc::new(AtomicBool::new(false));
        let cancel = Arc::new(AtomicBool::new(false));
        let mut ids = Vec::with_capacity(4);
        for (sig, flag) in [
            (signal_hook::consts::SIGINT, Arc::clone(&sigint)),
            (signal_hook::consts::SIGINT, Arc::clone(&cancel)),
            (signal_hook::consts::SIGTERM, Arc::clone(&sigterm)),
            (signal_hook::consts::SIGTERM, Arc::clone(&cancel)),
        ] {
            if let Ok(id) = signal_hook::flag::register(sig, flag) {
                ids.push(id);
            }
        }
        Self {
            ids,
            sigint,
            sigterm,
            cancel,
        }
    }

    pub(crate) fn cancel_flag(&self) -> &AtomicBool {
        &self.cancel
    }

    pub(crate) fn received_signal(&self) -> Option<i32> {
        if self.sigint.load(Ordering::Acquire) {
            Some(signal_hook::consts::SIGINT)
        } else if self.sigterm.load(Ordering::Acquire) {
            Some(signal_hook::consts::SIGTERM)
        } else {
            None
        }
    }
}

#[cfg(unix)]
impl Drop for ExportSignalGuard {
    fn drop(&mut self) {
        for id in self.ids.drain(..) {
            signal_hook::low_level::unregister(id);
        }
    }
}

#[cfg(not(unix))]
pub(crate) struct ExportSignalGuard {
    cancel: AtomicBool,
}

#[cfg(not(unix))]
impl ExportSignalGuard {
    pub(crate) fn install() -> Self {
        Self {
            cancel: AtomicBool::new(false),
        }
    }

    pub(crate) fn cancel_flag(&self) -> &AtomicBool {
        &self.cancel
    }

    pub(crate) fn received_signal(&self) -> Option<i32> {
        None
    }
}

pub(super) fn resolve_export_signal(
    project: &hex_project::Project,
    scope: Option<ExportScopeArg>,
) -> Result<hex_export::ExportSignal, Box<dyn Error>> {
    match scope {
        None => Ok(hex_export::ExportSignal::Main),
        Some(ExportScopeArg::Returns(ids)) => Ok(hex_export::ExportSignal::CapturedMix(
            ids.iter()
                .map(|id| {
                    project
                        .return_tracks()
                        .iter()
                        .find(|bus| bus.id().value() == *id)
                        .map(|bus| hex_engine::OutputCaptureId::Return(bus.id()))
                        .ok_or_else(|| crate::usage_error(format!("unknown return id {id}")))
                })
                .collect::<Result<_, _>>()?,
        )),
        Some(ExportScopeArg::Tracks(ids)) => Ok(hex_export::ExportSignal::CapturedMix(
            ids.iter()
                .map(|id| {
                    project
                        .tracks()
                        .iter()
                        .find(|track| track.id().value() == *id)
                        .map(|track| hex_engine::OutputCaptureId::Track(track.id()))
                        .ok_or_else(|| crate::usage_error(format!("unknown track id {id}")))
                })
                .collect::<Result<_, _>>()?,
        )),
        Some(ExportScopeArg::Stems {
            track_ids,
            include_returns,
        }) => {
            let mut stems = Vec::with_capacity(
                track_ids.len()
                    + if include_returns {
                        project.return_tracks().len()
                    } else {
                        0
                    },
            );
            for id in track_ids {
                let track = project
                    .tracks()
                    .iter()
                    .find(|track| track.id().value() == id)
                    .ok_or_else(|| crate::usage_error(format!("unknown track id {id}")))?;
                stems.push(hex_export::Stem {
                    id: hex_engine::OutputCaptureId::Track(track.id()),
                    name: track.name().to_owned(),
                });
            }
            if include_returns {
                stems.extend(project.return_tracks().iter().map(|bus| hex_export::Stem {
                    id: hex_engine::OutputCaptureId::Return(bus.id()),
                    name: bus.name().to_owned(),
                }));
            }
            Ok(hex_export::ExportSignal::Stems(stems))
        }
    }
}

/// Explicit offline range/scope adapter supporting streamed timeline media,
/// Sampler/device resources, WAV & FLAC containers, target SRC, and opt-in
/// peak/loudness normalization.
pub fn export_project(args: &[std::ffi::OsString]) -> Result<(), Box<dyn Error>> {
    let parsed = parse_export_args(args)?;
    let ParsedExportArgs {
        start,
        end,
        frames,
        scope,
        overwrite,
        format,
        options,
    } = parsed;

    let input_path = Path::new(&args[1]);
    let path = Path::new(&args[2]);
    let signals = ExportSignalGuard::install();
    let mut prepared =
        load_and_prepare_project(input_path, signals.cancel_flag()).map_err(|err| {
            if let Some(signal) = signals.received_signal() {
                Box::new(crate::SignalAbortError {
                    signal,
                    message: format!("export cancelled by signal {signal}"),
                }) as Box<dyn Error>
            } else {
                err
            }
        })?;
    refuse_protected_destination(input_path, &prepared.project, path)?;
    let signal = resolve_export_signal(&prepared.project, scope)?;
    // --overwrite consents to replacing an existing file; an absent target is
    // still published create-new, matching the UI's confirmed save.
    let publication = if overwrite {
        hex_export::Publication::confirmed_save(path)?
    } else {
        hex_export::Publication::CreateNew
    };
    let control = ExportControl::default();
    // Stdin cancellation is handled away from rendering. EOF is harmless; this
    // detached reader never delays completion or joins while waiting for input.
    let cancellation = control.clone();
    std::thread::Builder::new()
        .name("hex-export-cancel".into())
        .spawn(move || {
            listen_for_stdin_cancel(io::stdin().lock(), &cancellation);
        })?;
    eprintln!("exporting frames {start}..{end}; type cancel and press enter (or ctrl-c) to cancel");
    let destination = path.to_owned();
    let render_control = control.clone();
    let (done_tx, done_rx) = mpsc::channel();
    let worker = std::thread::Builder::new()
        .name("hex-export".into())
        .stack_size(EXPORT_STACK_BYTES)
        .spawn(move || {
            let pages: Option<&mut dyn hex_export::PreparedExportPages> =
                if prepared.pages.is_empty() {
                    None
                } else {
                    Some(&mut prepared.pages)
                };
            let result = hex_export::render_prepared_with_options(
                hex_export::ExportJobSpec {
                    path: &destination,
                    revision: prepared.revision,
                    resources: Some(&prepared.device_resources),
                    start,
                    frames,
                    signal,
                    format,
                    control: &render_control,
                    publication: &publication,
                },
                options,
                pages,
            );
            let _ = done_tx.send(result);
        })?;
    let mut previous = None;
    let export_result = loop {
        if signals.received_signal().is_some() {
            control.cancel();
        }
        match done_rx.recv_timeout(Duration::from_millis(50)) {
            Ok(result) => break Some(result),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if signals.received_signal().is_some() {
                    control.cancel();
                }
                let progress = control.progress();
                if previous != Some(progress) {
                    eprintln!(
                        "export {} / {} frames",
                        progress.processed_frames, progress.total_frames
                    );
                    previous = Some(progress);
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break None,
        }
    };
    let _ = worker.join();
    let result = export_result.ok_or("export worker stopped")?;
    let report = match result {
        Ok(report) => report,
        Err(ExportError::Cancelled) => {
            if let Some(signal) = signals.received_signal() {
                return Err(Box::new(crate::SignalAbortError {
                    signal,
                    message: format!("export cancelled by signal {signal}"),
                }));
            }
            return Err(Box::new(ExportError::Cancelled));
        }
        Err(error) => return Err(Box::new(error)),
    };
    println!(
        "exported {} frames ({} hz) to {}",
        report.frames,
        report.sample_rate,
        report.path.display()
    );
    if !matches!(options.normalization, ExportNormalization::Off) {
        println!(
            "applied normalization gain: {:+.4} db ({:.6}x)",
            report.applied_gain_db, report.applied_gain_linear
        );
    }
    if let Some(recovery) = report.recovery_path {
        println!("previous file preserved at {}", recovery.display());
    }
    if let Some(stage) = report.retained_stage {
        eprintln!(
            "staging path {} was not removed; inspect it before removing anything",
            stage.display()
        );
    }
    Ok(())
}
