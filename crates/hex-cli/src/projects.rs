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

pub use self::export::export_project;

use self::paths::{refuse_protected_destination, stream_reader_limits};
use self::prepare::load_and_prepare_project;
use hex_export::{ExportControl, ExportFormat, ExportOptions};
use hex_media::VerifiedWavReader;
use hex_project::{Command, Created, Editor, Project};
use std::{error::Error, io, path::Path};

const EXPORT_STACK_BYTES: usize = 8 * 1024 * 1024;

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
    match editor.execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
        name: "imported audio".into(),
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
    let mut prepared = load_and_prepare_project(input)?;
    refuse_protected_destination(input, &prepared.project, output)?;
    let signal = hex_export::ExportSignal::Main;
    let frames =
        hex_export::controlled_frame_count(prepared.revision.arrangement(), 0, None, &signal)?;
    let destination = output.to_owned();
    let report = std::thread::Builder::new()
        .name("hex-export".into())
        .stack_size(EXPORT_STACK_BYTES)
        .spawn(move || {
            let pages: Option<&mut dyn hex_export::PreparedExportPages> =
                if prepared.pages.is_empty() {
                    None
                } else {
                    Some(&mut prepared.pages)
                };
            hex_export::render_prepared_with_options(
                hex_export::ExportJobSpec {
                    path: &destination,
                    revision: prepared.revision,
                    resources: Some(&prepared.device_resources),
                    start: 0,
                    frames,
                    signal,
                    format: ExportFormat::default(),
                    control: &ExportControl::default(),
                    publication: &hex_export::Publication::CreateNew,
                },
                ExportOptions::default(),
                pages,
            )
        })?
        .join()
        .map_err(|_| "export worker stopped")??;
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
