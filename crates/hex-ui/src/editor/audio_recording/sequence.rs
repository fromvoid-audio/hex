//! A single continuous file can describe multiple Console cells. Only
//! acknowledged device cuts divide the original file into edit windows.
use super::{Binding, EditorView, Recorder};
use hex_project::{BeatTime, CapturedAudioCell, SceneId, TrackId};

#[derive(Default)]
pub(super) struct Sequence {
    pub(super) current: Option<(TrackId, SceneId)>,
    pub(super) earlier: Vec<CapturedAudioCell>,
    pub(super) frames: Option<u64>,
    pub(super) failed: bool,
}

impl Recorder {
    pub(super) fn begin_sequence(&mut self, binding: Binding) {
        if let Some((_, cut)) = self.next_cell.take() {
            cut.cancel();
        }
        self.sequence = Sequence {
            current: binding.cell.map(|scene| (binding.track, scene)),
            ..Default::default()
        };
    }

    pub(in crate::editor) fn running_cell(
        &self,
        generation: u64,
    ) -> Option<(TrackId, SceneId, u64)> {
        let binding = self.stage.running()?;
        if self.sequence.failed || binding.context.project_generation != generation {
            return None;
        }
        let (track, scene) = self.sequence.current?;
        Some((track, scene, binding.source.output_identity))
    }

    pub(in crate::editor) fn cell_waveform_start(&self) -> u64 {
        self.sequence
            .earlier
            .last()
            .map_or(0, |cell| cell.end_frame)
    }
}

impl EditorView {
    pub(in crate::editor) fn poll_next_audio_cell(&mut self) -> bool {
        let audio = &mut self.recording.audio;
        let Some(((next, scene), cut)) = &audio.next_cell else {
            return false;
        };
        if cut.pending() {
            return false;
        }
        let (next, scene) = (*next, *scene);
        let confirmed = cut.confirmed().is_some();
        let window = cut.previous_audio_window();
        audio.next_cell = None;
        if !confirmed {
            self.status = "next clip cancelled".into();
            return true;
        }
        let (Some((track, previous)), Some((end_frame, period))) = (audio.sequence.current, window)
        else {
            // Never flatten a confirmed sequence into one clip. The writer
            // can still finish and report the retained file to the user.
            audio.sequence.failed = true;
            self.error =
                Some("recording cut unavailable · finish the take to keep the file".into());
            return true;
        };
        audio.sequence.earlier.push(CapturedAudioCell {
            track,
            scene: previous,
            end_frame,
            period: period.map(BeatTime::from_raw),
        });
        audio.sequence.current = Some((next, scene));
        self.select_session_cell(next, scene);
        self.status = "recording".into();
        true
    }
}
