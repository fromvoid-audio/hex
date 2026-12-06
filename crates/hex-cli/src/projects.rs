//! Headless native project import and render commands.
//!
//! Timeline audio assets stream on demand through `hex_export::PreparedExportPages`
//! backed by content-verified `hex_media::VerifiedWavReader` (WAV/RF64/AIFF/FLAC)
//! and a bounded page cache, lifting the prior 8M-frame resident decode cap.
//! Device-referenced audio assets (such as Sampler instruments) are decoded and
//! admitted into `hex_engine::native_device_resources::PreparedDeviceResources`
//! so Sampler projects render headlessly through the same canonical runtime.

mod export;
mod pages;
mod paths;
mod prepare;
#[cfg(test)]
mod tests;

pub(crate) use self::export::ExportSignalGuard;
pub use self::export::export_project;
pub(crate) use self::paths::{refuse_protected_destination, stream_reader_limits};

use self::prepare::load_and_prepare_project;
use hex_export::{ExportControl, ExportError, ExportFormat, ExportOptions};
use hex_media::VerifiedWavReader;
use hex_project::{Command, Created, Editor, Project};
use std::{error::Error, io, path::Path, sync::mpsc, time::Duration};

pub(crate) const EXPORT_STACK_BYTES: usize = 8 * 1024 * 1024;

pub fn import_project(input: &Path, output: &Path) -> Result<(), Box<dyn Error>> {
    let reader = VerifiedWavReader::open(input, stream_reader_limits())?;
    let source_path = if input.is_absolute() {
        input.to_path_buf()
    } else {
        std::env::current_dir()?.join(input)
    };
    let sample_rate = reader.sample_rate();
    let frames = reader.source_frames();
    let mut editor = Editor::new(Project::new(sample_rate)?, 1)?;
    let name = editor.project().next_default_track_name(0);
    match editor.execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
        name,
        path: source_path,
        sample_rate,
        frames,
    }))? {
        Created::Imported { .. } => {}
        _ => return Err(io::Error::other("audio import did not create a project track").into()),
    }
    hex_storage::save_new(output, editor.project())?;
    println!("created project metadata at {}", output.display());
    Ok(())
}

/// Render the whole project through the canonical automatic Main export range:
/// the causal renderer and declared-tail sizing the UI's `ExportRange` uses
/// when no explicit frame count is given. Publication is create-new only.
pub fn render_project(input: &Path, output: &Path) -> Result<(), Box<dyn Error>> {
    let signals = ExportSignalGuard::install();
    let mut prepared = load_and_prepare_project(input, signals.cancel_flag()).map_err(|err| {
        if let Some(signal) = signals.received_signal() {
            Box::new(crate::SignalAbortError {
                signal,
                message: format!("render cancelled by signal {signal}"),
            }) as Box<dyn Error>
        } else {
            err
        }
    })?;
    refuse_protected_destination(input, &prepared.project, output)?;
    let signal = hex_export::ExportSignal::Main;
    let frames =
        hex_export::controlled_frame_count(prepared.revision.arrangement(), 0, None, &signal)?;
    let control = ExportControl::default();
    let render_control = control.clone();
    let destination = output.to_owned();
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
                    start: 0,
                    frames,
                    signal,
                    format: ExportFormat::default(),
                    control: &render_control,
                    publication: &hex_export::Publication::CreateNew,
                },
                ExportOptions::default(),
                pages,
            );
            let _ = done_tx.send(result);
        })?;
    let render_result = loop {
        if signals.received_signal().is_some() {
            control.cancel();
        }
        match done_rx.recv_timeout(Duration::from_millis(50)) {
            Ok(result) => break Some(result),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if signals.received_signal().is_some() {
                    control.cancel();
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break None,
        }
    };
    let _ = worker.join();
    let report = match render_result.ok_or("export worker stopped")? {
        Ok(report) => report,
        Err(ExportError::Cancelled) => {
            if let Some(signal) = signals.received_signal() {
                return Err(Box::new(crate::SignalAbortError {
                    signal,
                    message: format!("render cancelled by signal {signal}"),
                }));
            }
            return Err(Box::new(ExportError::Cancelled));
        }
        Err(error) => return Err(Box::new(error)),
    };
    println!(
        "rendered {} frames to {}",
        report.frames,
        report.path.display()
    );
    if let Some(stage) = report.retained_stage {
        eprintln!(
            "staging path {} was not removed; inspect it before removing anything",
            stage.display()
        );
    }
    Ok(())
}
