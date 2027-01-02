//! Transient MIDI take custody and recording orchestration.
//!
//! The audio endpoint supplies delivered events; Session pairs them and owns
//! the source-bound edit. Only its exact terminal retires notes.
//!
//! Submodules:
//! - `preview`: live take preview for Arrangement, piano roll and Console.
//! - `console_cell`: open-ended takes into empty Console cells and their launch.
//! - `lifecycle`: recording start/stop/discard/commit commands and disconnect handling.
//! - `poll`: prepared take arming and bounded callback receipt draining.
//! - `pressure_fixture` (`ui-test-support`): deterministic MIDI pressure fixture.
use super::*;
use hex_audio::midi_recording::{Receipt, Target};
use hex_engine::midi_capture::MidiCaptureBinding;
use hex_session::midi_recording::{
    CompletedMidiTake, MidiTake, MidiTakeBinding, RecordedMidiNote, RecordedNoteExpression,
};
use std::sync::{Arc, atomic::Ordering::Acquire};

#[cfg(feature = "ui-test-support")]
#[path = "midi_recording_pressure_fixture.rs"]
pub(crate) mod pressure_fixture;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Mode {
    #[default]
    Idle,
    Preparing,
    Capturing,
    Finishing,
    Ready,
    Interrupted,
    Committing,
}
#[derive(Default)]
pub(super) struct Recorder {
    mode: Mode,
    scene: Option<console_cell::scene::SceneTake>,
    #[cfg(test)]
    test_scene_input: Option<hex_audio::input_capture::SceneInputSetup>,
    serial: u64,
    commit_serial: u64,
    pending_commit: Option<u64>,
    output_identity: Option<u64>,
    prepared_audio_revision: Option<u64>,
    binding: Option<Arc<MidiTakeBinding>>,
    /// Begin the paired take only once the keyboard and its output are ready.
    pub(super) paired_audio: Option<hex_project::TrackId>,
    generation: u64,
    revision: u64,
    input: Option<Arc<hex_live_input::ComputerKeyboardInput>>,
    keys: Option<hex_live_input::MidiKeyActivation>,
    target: Option<Target>,
    take: Option<MidiTake>,
    notes: Option<Arc<[RecordedMidiNote]>>,
    author_order: Option<Arc<hex_session::midi_recording::MidiAuthorOrder>>,
    expressions: Option<Arc<[RecordedNoteExpression]>>,
    stop_frame: Option<u64>,
    commit_deferred: bool,
    last_live_preview_frame: Option<u64>,
    recorded_onsets: u64,
    next_cell: Option<(
        (hex_project::TrackId, hex_project::SceneId),
        hex_audio::sample_recording::ConsoleCut,
    )>,
    cell_start: Option<u64>,
    overview: Option<Box<overview::CellOverview>>,
}

/// Borrowed display snapshot of an in-progress or pending-commit MIDI take.
pub(super) struct LiveMidiRecordingPreview<'a> {
    pub(super) clip: Option<hex_project::ClipId>,
    pub(super) start_frame: u64,
    pub(super) end_frame: u64,
    completed: &'a [RecordedMidiNote],
    overview: Option<&'a overview::CellOverview>,
    overdub: Option<&'a MidiTakeBinding>,
    take: Option<&'a MidiTake>,
    performance: Option<u64>,
    cursor: u64,
    cell_start: Option<u64>,
}
impl Recorder {
    pub(super) fn paired_take_id(&self, track: hex_project::TrackId) -> Option<u64> {
        (self.paired_audio == Some(track) && self.mode == Mode::Capturing).then_some(self.serial)
    }

    pub(super) fn remaining_take_notes(&self, arrangement: bool) -> u64 {
        let default = if arrangement {
            hex_engine::midi_capture::MAX_ARRANGEMENT_NOTES as u64
        } else {
            hex_audio::midi_recording::MAX_TAKE_NOTES
        };
        self.target
            .map_or(default, |target| target.capture.route.note_limit() as u64)
            .saturating_sub(self.recorded_onsets)
    }
    pub(super) fn blocks_edits(&self) -> bool {
        self.mode != Mode::Idle
    }
    /// True once the audio endpoint holds the take. A device control then moves
    /// freely: its new graph takes the take over, and committing the take
    /// validates against the project as it is at that time.
    pub(super) fn permits_device_controls(&self) -> bool {
        self.mode == Mode::Capturing && self.take.is_some()
    }
    /// The binding owns whether the take can follow a saved region toggle.
    pub(super) fn permits_loop_toggle(&self) -> bool {
        self.mode == Mode::Capturing
            && self.take.is_some()
            && self
                .binding
                .as_deref()
                .is_some_and(MidiTakeBinding::permits_loop_toggle)
    }
    /// True while the audio endpoint may still hold the `MIDI` recording bit in
    /// `publication_pending`, which causes `RestoreStoppedPlayback` to fail
    /// with `"native epoch output is not current or publication is pending"`.
    pub(super) fn capture_active_on_audio(&self) -> bool {
        matches!(
            self.mode,
            Mode::Preparing | Mode::Capturing | Mode::Finishing
        )
    }
    pub(super) fn needs_poll(&self) -> bool {
        matches!(
            self.mode,
            Mode::Preparing | Mode::Capturing | Mode::Finishing | Mode::Committing
        ) || (self.mode == Mode::Ready && self.commit_deferred)
    }
    pub(super) fn accepts_commit(&self, id: u64) -> bool {
        self.mode == Mode::Ready && self.pending_commit == Some(id)
    }
    pub(super) fn preparing(&self) -> bool {
        self.mode == Mode::Preparing
    }
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn set_test_preparing(&mut self) {
        self.mode = Mode::Preparing;
    }
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn set_test_ready_deferred(&mut self) {
        self.mode = Mode::Ready;
        self.commit_deferred = true;
    }
    pub(super) fn target_track(&self) -> Option<hex_project::TrackId> {
        self.binding.as_ref().map(|binding| binding.track())
    }
    pub(super) fn label(&self) -> &'static str {
        match self.mode {
            Mode::Idle => "record midi into selected clip · start playback inside the clip first",
            Mode::Preparing => "preparing midi recording · click to cancel",
            Mode::Capturing | Mode::Finishing => "finish midi recording",
            Mode::Ready => "retry committing retained midi take",
            Mode::Interrupted => {
                "interrupted midi take retained · discard explicitly before retrying"
            }
            Mode::Committing => "committing midi take · waiting for acknowledgment",
        }
    }
    fn seal(&self) {
        if let Some((input, keys)) = self.input.as_ref().zip(self.keys) {
            let _ = input.seal_ordered_keys_on_control(keys);
        }
    }
    fn complete(&mut self, payload: CompletedMidiTake) {
        self.stop_frame = Some(payload.stop_frame);
        // Commit sorts by position and closes any remaining gates.
        self.overview = None;
        self.notes = Some(payload.notes.into());
        self.author_order = payload.author_order.map(Arc::new);
        self.expressions = Some(payload.expressions.into());
        self.mode = Mode::Ready;
    }
    fn clear(&mut self) {
        self.seal();
        if let Some((_, cut)) = self.next_cell.take() {
            cut.cancel();
        }
        let serial = self.serial;
        let commit_serial = self.commit_serial;
        *self = Self {
            serial,
            commit_serial,
            ..Self::default()
        };
    }
}

/// Keep the entire open-ended take visible without rescaling each frame.
pub(super) fn cell_preview_span(rate: u32, frames: u64) -> u64 {
    let mut span = u64::from(rate).max(1) * 2;
    while span < frames {
        span = span.saturating_mul(2);
    }
    span
}

mod console_cell;
mod lifecycle;
mod overview;
mod poll;
mod preview;

pub(super) use console_cell::{CellFeedback, CellRecording, PendingJoin};

#[cfg(all(test, feature = "ui-test-support"))]
mod arrangement_start_tests;
#[cfg(all(test, feature = "ui-test-support"))]
mod consecutive_tests;
#[cfg(all(test, feature = "ui-test-support"))]
mod console_cell_tests;
#[cfg(all(test, feature = "ui-test-support"))]
mod lifecycle_tests;
#[cfg(all(test, feature = "ui-test-support"))]
mod overdub_tests;
#[cfg(all(test, feature = "ui-test-support"))]
mod tests;
