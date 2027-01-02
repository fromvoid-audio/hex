//! Capture the applied stereo sources of an armed track. The ordinary sample
//! writer owns the WAV. The same Arrangement import and history path commits
//! both physical and internal takes.
use super::{Binding, EditorView, Stage};
use hex_audio::sample_recording::{
    End, OutputCaptureId, Phase, Source, Take, TakeWriteError, TakeWriteJob, Takes,
    spawn_take_writer,
};
use hex_project::{LoopRegion, Project, RoutingOwner, TrackId};
use hex_session::service::text::verbatim;
use std::{
    path::PathBuf,
    sync::mpsc::TryRecvError,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub(in crate::editor) fn inputs(project: &Project, track: TrackId) -> Vec<(OutputCaptureId, f32)> {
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
    pub(super) binding: Binding,
    job: TakeWriteJob,
    input_offset: u64,
    started: bool,
    stopping: bool,
    invalidated: bool,
}

#[cfg(all(test, feature = "ui-test-support"))]
impl super::Recorder {
    pub(in crate::editor) fn waiting_for_routed_writer(&self) -> bool {
        matches!(&self.stage, Stage::Routed(take) if take.job.waiting_for_sink())
    }
}

impl RoutedTake {
    pub(super) fn running(&self) -> bool {
        self.started && !self.stopping && !self.invalidated
    }

    pub(super) fn preparing(&self) -> bool {
        !self.started && !self.stopping
    }

    pub(super) fn waveform(&self) -> Option<std::sync::Arc<super::TakeWaveform>> {
        self.job.waveform()
    }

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

// The writer appends every cycle to one file. Only a jump from the
// captured loop end to its start begins a new visible pass. Tempo splits
// within a pass are contiguous and must not move its left trim.
fn placement(take: &Take, region: Option<LoopRegion>, input_offset: u64) -> Option<(u64, u64)> {
    let mut start = take.timing.first()?.timeline_start;
    let mut offset = input_offset;
    let mut next = 0;
    let mut timeline = start;
    for span in take.timing.iter() {
        if span.take_start != next || span.take_end <= next {
            return None;
        }
        if span.timeline_start != timeline {
            let region = region?;
            if !region.enabled()
                || timeline != region.end()
                || span.timeline_start != region.start()
            {
                return None;
            }
            // Don't move the trim until the new cycle actually reaches the tap.
            let seam = next.checked_add(input_offset)?;
            if seam < take.frames {
                start = region.start();
                offset = seam;
            }
        }
        timeline = span.timeline_start.checked_add(span.take_end - next)?;
        next = span.take_end;
    }
    (next == take.frames && offset < next).then_some((start, offset))
}

fn completed(
    result: Result<Takes, TakeWriteError>,
    binding: Binding,
    invalidated: bool,
    region: Option<LoopRegion>,
    input_offset: u64,
) -> Result<(PathBuf, u64, u64), String> {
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
    if invalidated || take.source != Source::Track(binding.track.value()) {
        return Err(failed("recording target changed"));
    }
    if let Some(error) = batch.write_error {
        return Err(failed(&error.to_string()));
    }
    if batch.end != End::Stopped {
        return Err(failed("routed audio recording interrupted"));
    }
    if binding.cell.is_some() {
        // The clip starts and ends with the take, wherever the Arrangement was.
        return Ok((take.path.clone(), 0, 0));
    }
    if input_offset >= take.frames && input_offset != 0 {
        return Err(failed(
            "recording ended before the instrument delay elapsed",
        ));
    }
    let (timeline_start, source_offset) = placement(take, region, input_offset)
        .ok_or_else(|| failed("recorded audio needs a continuous arrangement range"))?;
    Ok((take.path.clone(), timeline_start, source_offset))
}

impl EditorView {
    pub(super) fn start_routed_take(
        &mut self,
        binding: Binding,
        inputs: &[(OutputCaptureId, f32)],
        document: Option<PathBuf>,
    ) {
        let console_start = self.console_recording_start();
        let Some(audio) = self.audio.as_mut() else {
            return;
        };
        let Ok(stamp) = SystemTime::now().duration_since(UNIX_EPOCH) else {
            self.error = Some("recording clock unavailable".into());
            return;
        };
        let mut reader = match audio.control.start_bound_input_recording(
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
        if let Some(scene) = binding.cell
            && let Err(error) = audio.control.arm_console_audio(
                binding.track.value(),
                scene.value(),
                &mut reader,
                console_start,
            )
        {
            reader.stop();
            self.error = Some(error.to_string().into());
            return;
        }
        let mut input_offset = 0;
        if let [(OutputCaptureId::Track(source), _)] = inputs
            && self.midi_editor.recorder.target_track() == Some(*source)
            && let Some(observation) = self
                .audio_pub
                .audible_playback
                .as_ref()
                .filter(|candidate| {
                    candidate.audio_revision == binding.source.audio_revision
                        && candidate.project_generation == binding.context.project_generation
                })
                .and_then(|candidate| candidate.observation.as_deref())
        {
            input_offset =
                reader.align_live_instrument(observation, OutputCaptureId::Track(*source));
        }
        let name = format!("track-take-{}-{}", stamp.as_nanos(), std::process::id());
        let clock = super::loop_switch::TakeClock::new(
            &reader,
            self.state
                .as_ref()
                .and_then(|state| state.project.loop_region()),
        );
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
        self.recording.audio.clock = clock;
        self.recording.audio.stage = Stage::Routed(RoutedTake {
            binding,
            job,
            input_offset,
            started: false,
            stopping: false,
            invalidated: false,
        });
        self.status = "preparing track recording".into();
        self.error = None;
    }

    pub(super) fn poll_routed_take(&mut self, mut take: RoutedTake) -> bool {
        let binding = take.binding;
        if !(self.record_target_is_current(binding)
            || (take.stopping && self.stopped_before_edit(binding)))
        {
            take.invalidated = true;
            take.stop();
        }
        let mut changed = take.invalidated && self.recording.audio.preview.take().is_some();
        let audio = self
            .audio
            .as_mut()
            .filter(|a| a.control.output_identity() == Some(binding.source.output_identity));
        let result = take.job.try_recv();
        if binding.cell.is_some()
            && let Ok(Ok(batch)) = &result
            && let [take] = batch.takes.as_slice()
        {
            self.recording.audio.sequence.frames = Some(take.frames);
        }
        if !take.invalidated
            && let Some(wave) = take.waveform()
        {
            changed |= self.recording.audio.show_preview(binding, wave);
        }
        let result = match result {
            Err(TryRecvError::Empty) => {
                let began = !take.started
                    && !take.stopping
                    && audio.is_some_and(|a| {
                        a.control.sample_recording_phase() == Some(Phase::Capturing)
                            && (binding.cell.is_none() || a.control.console_punch().is_some())
                    });
                if began {
                    self.status = if binding.cell.is_some() {
                        format!(
                            "recording track input · {} s loop limit",
                            hex_audio::sample_recording::AUDIO_LOOP_SECONDS
                        )
                    } else {
                        "recording track input · click to stop".into()
                    };
                    take.started = true;
                }
                self.recording.audio.stage = Stage::Routed(take);
                return began || changed;
            }
            Err(TryRecvError::Disconnected) => {
                Err("track recording ended without a result".to_owned())
            }
            Ok(result) => completed(
                result,
                binding,
                take.invalidated,
                self.recording
                    .audio
                    .clock
                    .as_ref()
                    .and_then(|clock| clock.region),
                take.input_offset,
            ),
        };
        if let Some(audio) = audio {
            audio.control.reclaim_sample_recording();
        }
        if std::mem::take(&mut self.recording.audio.stop_transport_after) {
            self.stop();
        }
        match result {
            Ok((path, start, offset)) => {
                self.commit_or_defer_audio_take(binding, path, start, offset)
            }
            Err(error) => {
                self.disarm_failed_audio_take(binding);
                self.error = Some(error.into());
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_audio::sample_recording::TimingSpan;

    #[test]
    fn only_a_complete_clock_and_exact_loop_seam_can_move_the_take_trim() {
        let raw_placement = |take: &Take, region| placement(take, region, 0);
        let map = hex_engine::PreparedTempoMap::prepare(
            Project::new(44_100).unwrap().tempo_map().clone(),
            44_100,
        )
        .unwrap();
        let tempo = map.capture_tempo(0).unwrap().0;
        let span = |take_start, take_end, timeline_start| TimingSpan {
            take_start,
            take_end,
            timeline_start,
            tempo,
        };
        let audio = |timing: &[TimingSpan]| Take {
            source: Source::Track(1),
            path: PathBuf::new(),
            frames: 151_552,
            sample_rate: 44_100,
            timing: timing.into(),
        };
        let region = LoopRegion::new(0, 148_028, true).unwrap();
        // The user stopped 5,188 frames into the next pass. A clock
        // segment boundary partway through the first pass is not a wrap.
        let first = span(0, 146_364, 1_664);
        let last = span(146_364, 151_552, 0);
        let take = audio(&[span(0, 100, 1_664), span(100, 146_364, 1_764), last]);
        assert_eq!(raw_placement(&take, Some(region)), Some((0, 146_364)));
        assert_eq!(placement(&take, Some(region), 1024), Some((0, 147_388)));
        // A wrap exactly at the delayed end has no audible samples yet.
        assert_eq!(placement(&take, Some(region), 5188), Some((1664, 5188)));
        assert_eq!(placement(&take, Some(region), take.frames), None);
        assert_eq!(raw_placement(&take, None), None);
        assert_eq!(
            raw_placement(&take, LoopRegion::new(0, 148_028, false).ok()),
            None
        );
        assert_eq!(
            raw_placement(&audio(&[first, span(146_364, 151_552, 1)]), Some(region)),
            None
        );
        assert_eq!(
            raw_placement(&audio(&[first, span(146_365, 151_552, 0)]), Some(region)),
            None
        );
        assert_eq!(raw_placement(&audio(&[first]), Some(region)), None);
        assert_eq!(
            raw_placement(&audio(&[span(0, 151_552, 10)]), None),
            Some((10, 0))
        );
    }
}
