//! CLI adapter for controlled prepared-revision WAV export with signal handling.
use crate::projects::{EXPORT_STACK_BYTES, ExportSignalGuard};
use hex_engine::{Audio, PreparedRevision};
use hex_export::{
    ExportControl, ExportError, ExportFormat, ExportJobSpec, ExportOptions, ExportReport,
    ExportSignal, Publication,
};
use hex_project::{AssetId, Project};
use std::{
    collections::BTreeMap,
    error::Error,
    path::Path,
    sync::{Arc, mpsc},
    time::Duration,
};

pub fn render(
    path: &Path,
    project: &Project,
    media: &BTreeMap<AssetId, Audio>,
    frames: u64,
) -> Result<(), Box<dyn Error>> {
    let signals = ExportSignalGuard::install();
    if let Some(signal) = signals.received_signal() {
        return Err(signal_abort(signal));
    }
    let revision = Arc::new(PreparedRevision::prepare(
        project,
        media,
        Arc::new(hex_devices::SineTable::new()),
        None,
    )?);
    let report = render_prepared_with_signals(path, revision, frames, &signals)?;
    if let Some(stage) = report.retained_stage {
        eprintln!(
            "staging path {} was not removed; inspect it before removing anything",
            stage.display()
        );
    }
    Ok(())
}

fn signal_abort(signal: i32) -> Box<dyn Error> {
    Box::new(crate::SignalAbortError {
        signal,
        message: format!("render cancelled by signal {signal}"),
    })
}

fn map_export_result(
    result: Result<ExportReport, ExportError>,
    received_signal: Option<i32>,
) -> Result<ExportReport, Box<dyn Error>> {
    match result {
        Ok(report) => Ok(report),
        Err(ExportError::Cancelled) => {
            if let Some(signal) = received_signal {
                Err(signal_abort(signal))
            } else {
                Err(Box::new(ExportError::Cancelled))
            }
        }
        Err(error) => Err(Box::new(error)),
    }
}

fn render_prepared_with_signals(
    path: &Path,
    revision: Arc<PreparedRevision>,
    frames: u64,
    signals: &ExportSignalGuard,
) -> Result<ExportReport, Box<dyn Error>> {
    let control = ExportControl::default();
    let render_control = control.clone();
    let destination = path.to_owned();
    let (done_tx, done_rx) = mpsc::channel();
    let worker = std::thread::Builder::new()
        .name("hex-wav-export".into())
        .stack_size(EXPORT_STACK_BYTES)
        .spawn(move || {
            let result = hex_export::render_prepared_with_options(
                ExportJobSpec {
                    path: &destination,
                    revision,
                    resources: None,
                    start: 0,
                    frames,
                    signal: ExportSignal::Main,
                    format: ExportFormat::default(),
                    control: &render_control,
                    publication: &Publication::CreateNew,
                },
                ExportOptions::default(),
                None,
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
    map_export_result(
        render_result.ok_or("export worker stopped")?,
        signals.received_signal(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_temp::TestTempDir;
    use hex_project::{Command, Created, Editor};

    #[test]
    fn render_creates_wav_through_controlled_export_and_refuses_overwrite() {
        let dir = TestTempDir::new("hex-cli-wav-controlled");
        let output = dir.join("out.wav");
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
        let track = match editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "tone".into(),
            }))
            .unwrap()
        {
            Created::Track(id) => id,
            _ => panic!("expected track"),
        };
        let asset = match editor
            .execute(Command::from(hex_project::ClipCommand::AddAsset {
                path: "generated/tone".into(),
                sample_rate: 48_000,
                frames: 256,
            }))
            .unwrap()
        {
            Created::Asset(id) => id,
            _ => panic!("expected asset"),
        };
        editor
            .execute(Command::from(hex_project::ClipCommand::PlaceClip {
                track,
                asset,
                start: 0,
                duration: 256,
                source_offset: 0,
                source_length: 256,
                looping: false,
            }))
            .unwrap();
        let media = BTreeMap::from([(asset, Audio::new(48_000, vec![[0.25; 2]; 256]).unwrap())]);
        render(&output, editor.project(), &media, 256).unwrap();
        let bytes = std::fs::read(&output).unwrap();
        assert_eq!(&bytes[..4], b"RIFF");
        assert_eq!(bytes.len(), 44 + 256 * 4);
        assert!(render(&output, editor.project(), &media, 256).is_err());
    }

    #[test]
    fn map_export_result_translates_signal_cancellation_to_signal_abort_error() {
        let err = map_export_result(Err(ExportError::Cancelled), Some(2)).unwrap_err();
        let abort = err
            .downcast_ref::<crate::SignalAbortError>()
            .expect("signal cancellation must return SignalAbortError");
        assert_eq!(abort.signal, 2);

        let plain = map_export_result(Err(ExportError::Cancelled), None).unwrap_err();
        assert!(plain.downcast_ref::<crate::SignalAbortError>().is_none());
        assert!(plain.downcast_ref::<ExportError>().is_some());
    }
}
