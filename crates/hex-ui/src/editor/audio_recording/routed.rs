//! Capture the applied stereo sources of an armed track. The ordinary sample
//! writer owns the WAV. The same Arrangement import and history path commits
//! both physical and internal takes.
use super::{Binding, EditorView, Stage};
use hex_audio::sample_recording::{
    End, OutputCaptureId, Phase, Source, Take, TakeWriteError, TakeWriteJob, Takes,
    spawn_take_writer,
};
use hex_project::{Project, RoutingOwner, TrackId};
use hex_session::service::text::verbatim;
use std::{
    path::PathBuf,
    sync::mpsc::TryRecvError,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub(super) fn inputs(project: &Project, track: TrackId) -> Vec<(OutputCaptureId, f32)> {
    super::super::track_io::audio_inputs(project, track)
        .filter_map(|(source, gain)| {
            let output = match source {
                RoutingOwner::Track(id) => OutputCaptureId::Track(id),
                RoutingOwner::Return(id) => OutputCaptureId::Return(id),
                // Project routing forbids feedback from Main.
                RoutingOwner::Main => return None,
            };
            Some((output, gain))
        })
        .collect()
}

pub(super) struct RoutedTake {
    binding: Binding,
    job: TakeWriteJob,
    started: bool,
    stopping: bool,
    invalidated: bool,
}

impl RoutedTake {
    pub(super) fn label(&self) -> &'static str {
        if self.stopping {
            "finishing track recording"
        } else if self.started {
            "stop track recording"
        } else {
            "cancel track recording preparation"
        }
    }

    pub(super) fn stop(&mut self) {
        self.job.request_stop();
        self.stopping = true;
    }

    pub(super) fn shutdown(&mut self, timeout: Duration) -> bool {
        self.stop();
        self.job.shutdown(timeout)
    }
}

fn placement(take: &Take) -> Option<u64> {
    let start = take.timing.first()?.timeline_start;
    let mut next = 0;
    for span in take.timing.iter() {
        if span.take_start != next
            || span.take_end <= next
            || start.checked_add(next) != Some(span.timeline_start)
        {
            return None;
        }
        next = span.take_end;
    }
    (next == take.frames && next > 0).then_some(start)
}

fn completed(
    result: Result<Takes, TakeWriteError>,
    destination: TrackId,
    invalidated: bool,
) -> Result<(PathBuf, u64), String> {
    let batch = result.map_err(|error| match error {
        TakeWriteError::Storage(message) => message,
        TakeWriteError::Io { directory, error } => {
            format!("{error} · take folder {}", verbatim(directory.display()))
        }
    })?;
    let [take] = batch.takes.as_slice() else {
        return Err("no complete routed audio take".into());
    };
    let failed = |reason: &str| format!("{reason} · take path {}", verbatim(take.path.display()));
    if invalidated || take.source != Source::Track(destination.value()) {
        return Err(failed("recording target changed"));
    }
    if let Some(error) = batch.write_error {
        return Err(failed(&error.to_string()));
    }
    if batch.end != End::Stopped {
        return Err(failed("routed audio recording interrupted"));
    }
    let timeline_start = placement(take)
        .ok_or_else(|| failed("recorded audio needs a continuous arrangement range"))?;
    Ok((take.path.clone(), timeline_start))
}

impl EditorView {
    pub(super) fn start_routed_take(
        &mut self,
        binding: Binding,
        inputs: &[(OutputCaptureId, f32)],
        document: Option<PathBuf>,
    ) {
        let Some(audio) = self.audio.as_mut() else {
            return;
        };
        let Ok(stamp) = SystemTime::now().duration_since(UNIX_EPOCH) else {
            self.error = Some("recording clock unavailable".into());
            return;
        };
        let reader = match audio.control.start_bound_input_recording(
            binding.source,
            OutputCaptureId::Track(binding.track),
            inputs,
        ) {
            Ok(reader) => reader,
            Err(error) => {
                self.error = Some(error.to_string().into());
                return;
            }
        };
        let name = format!("track-take-{}-{}", stamp.as_nanos(), std::process::id());
        let job = match spawn_take_writer(
            reader,
            move || hex_session::service::sample_take_root(document.as_deref()),
            name,
        ) {
            Ok(job) => job,
            Err(error) => {
                self.error = Some(format!("track recording setup failed · {error}").into());
                return;
            }
        };
        self.recording.audio.stage = Stage::Routed(RoutedTake {
            binding,
            job,
            started: false,
            stopping: false,
            invalidated: false,
        });
        self.status = "preparing track recording".into();
        self.error = None;
    }

    pub(super) fn poll_routed_take(&mut self, mut take: RoutedTake) -> bool {
        let binding = take.binding;
        if !self.record_target_is_current(binding) {
            take.invalidated = true;
            take.stop();
        }
        let audio = self
            .audio
            .as_mut()
            .filter(|a| a.control.output_identity() == Some(binding.source.output_identity));
        let result = match take.job.try_recv() {
            Err(TryRecvError::Empty) => {
                let began = !take.started
                    && !take.stopping
                    && audio.is_some_and(|a| {
                        a.control.sample_recording_phase() == Some(Phase::Capturing)
                    });
                if began {
                    self.status = "recording track input · click to stop".into();
                    take.started = true;
                }
                self.recording.audio.stage = Stage::Routed(take);
                return began;
            }
            Err(TryRecvError::Disconnected) => {
                Err("track recording ended without a result".to_owned())
            }
            Ok(result) => completed(result, binding.track, take.invalidated),
        };
        if let Some(audio) = audio {
            audio.control.reclaim_sample_recording();
        }
        if std::mem::take(&mut self.recording.audio.stop_transport_after) {
            self.stop();
        }
        match result {
            Ok((path, start)) => self.commit_or_defer_audio_take(binding, path, start),
            Err(error) => {
                self.disarm_failed_audio_take(binding);
                self.error = Some(error.into());
            }
        }
        true
    }
}
