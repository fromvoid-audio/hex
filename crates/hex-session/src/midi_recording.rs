//! Control-side admission and construction of one finite Arrangement MIDI take.
//!
//! The input/audio owners supply completed note spans in the delivered output's
//! scheduled content-frame clock and a source-bound output-latency correction.
//! Take assembly maps confirmed notes and the final boundary to the audible
//! Arrangement clock, clipping any pre-roll before the clip start. These scalars
//! do not prove delivery or mint native audio
//! ownership. The captured canonical binding refuses source/timing substitution;
//! the ordinary service still owns prepare-before-commit and one history edit.
//! Input journals, live monitoring and transport have other owners. A frozen
//! input grid quantizes take onsets here, preserving musical lengths at commit.
mod take;
pub use take::MidiTake;

mod binding;
pub use binding::SessionClipCapture;
mod finish;
mod passes;
pub use passes::MidiOverdub;
mod quantization;
mod segments;
#[cfg(test)]
pub(crate) use finish::finish_ordered_take;
pub(crate) use finish::{MidiRecordingBatch, MidiTakeEdit, finish_worker_take};
pub use finish::{finish_take, finish_take_with_expression};
use hex_project::{
    BeatTime, ClipId, Command, DeviceId, LoopRegion, MidiNoteInsert, MidiSourceIdentity, Project,
    SceneId, TempoMap, TrackId,
};

/// One take is bounded independently of the project's existing global note cap.
/// The caller keeps its original spans until the canonical edit acknowledges.
pub const MAX_MIDI_TAKE_NOTES: usize = 16_384;

/// Indices in accepted onset order. Only take assembly can construct this
/// permutation of the content-sorted notes after a loop wrap.
#[derive(Debug)]
pub struct MidiAuthorOrder(Vec<u16>);

/// Validated, transferable notes. Plain takes omit the empty curves.
pub struct CompletedMidiTake {
    pub stop_frame: u64,
    pub notes: Vec<RecordedMidiNote>,
    pub author_order: Option<MidiAuthorOrder>,
    pub expressions: Vec<RecordedNoteExpression>,
}

/// MIDI delivered at the same performance edge as a set of audio files.
/// The caller keeps the original buffers until the entire scene is acknowledged.
#[derive(Clone, Debug)]
pub struct SceneMidiTake {
    pub binding: std::sync::Arc<MidiTakeBinding>,
    pub notes: std::sync::Arc<[RecordedMidiNote]>,
    pub expressions: std::sync::Arc<[RecordedNoteExpression]>,
    pub stop_frame: u64,
}

impl SceneMidiTake {
    pub(crate) fn command(
        &self,
        project: &Project,
        row: SceneId,
        frames: u64,
        repeat: hex_project::SessionAudioRepeat,
    ) -> Result<Option<Command>, &'static str> {
        let MidiTakeTarget::NewSession {
            scene,
            start,
            cuts,
            scheduled_end,
            ..
        } = &self.binding.target
        else {
            return Err("scene recording needs a new midi cell");
        };
        if *scene != row
            || !cuts.is_empty()
            || self.stop_frame.checked_sub(self.binding.first_frame()) != Some(frames)
        {
            return Err("midi recording differs from the scene window");
        }
        let end = match repeat {
            hex_project::SessionAudioRepeat::Musical(period) => BeatTime::from_raw(
                start
                    .raw()
                    .checked_add(period.raw())
                    .ok_or("scene period too long")?,
            ),
            hex_project::SessionAudioRepeat::Source => self.binding.grid_beat(self.stop_frame)?,
            hex_project::SessionAudioRepeat::Once => return Err("scene recording needs a loop"),
        };
        if scheduled_end.is_some_and(|beat| beat != end) {
            return Err("midi recording differs from the scene period");
        }
        let mut binding = (*self.binding).clone();
        binding.set_session_end(end)?;
        finish_take_with_expression(
            project,
            &binding,
            &self.notes,
            &self.expressions,
            self.stop_frame,
        )
    }
}

/// One time-varying per-note expression sample in the audible content-frame clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordedExpressionSample {
    pub frame: u64,
    pub pitch_offset_cents: i16,
    pub timbre: u8,
    pub pressure: u8,
}

impl RecordedExpressionSample {
    fn expression(&self) -> hex_project::NoteExpression {
        hex_project::NoteExpression {
            pitch_offset_cents: self.pitch_offset_cents,
            timbre: self.timbre,
            pressure: self.pressure,
        }
    }
}

/// Bounded per-note expression captured for one recorded note occurrence,
/// index-aligned with `MidiTake::notes()`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecordedNoteExpression {
    pub initial: hex_project::NoteExpression,
    pub points: Vec<RecordedExpressionSample>,
}

impl RecordedNoteExpression {
    pub fn is_empty(&self) -> bool {
        self.initial.is_default() && self.points.is_empty()
    }
}

/// Completed physical note in the project-frame clock.
/// Channel is zero based; velocity zero is an input note-off, never a new note.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordedMidiNote {
    pub start_frame: u64,
    pub end_frame: u64,
    pub pitch: u8,
    pub channel: u8,
    pub velocity: u8,
}

#[derive(Clone, Copy, Debug)]
struct ConsoleMidiCut {
    track: TrackId,
    instrument: DeviceId,
    scene: SceneId,
    frame: u64,
    beat: BeatTime,
}

#[derive(Clone, Debug)]
enum MidiTakeTarget {
    ExistingClip {
        clip: ClipId,
        source: MidiSourceIdentity,
        start: BeatTime,
        length: BeatTime,
        source_start: BeatTime,
        playback_offset: BeatTime,
        audible_end: BeatTime,
        clip_end_frame: u64,
        extend: bool,
    },
    /// One explicitly supported finite pass on an existing active Console
    /// (Session) MIDI clip. Overdubs via `Command::AddMidiNotes` with
    /// canonical same-pitch overwrite; stops cleanly at `pass_source_end`
    /// (the clip's `effective_end` if non-looping, or `loop_end` for one
    /// finite loop pass if looping). Uses the anchored performance clock,
    /// never Arrangement frame coordinates.
    ExistingSession {
        clip: ClipId,
        source: MidiSourceIdentity,
        origin: hex_engine::SessionMidiOrigin,
        clock_anchor: Option<hex_engine::SessionClockAnchor>,
        source_start: BeatTime,
        playback_offset: BeatTime,
        loop_start: BeatTime,
        loop_end: BeatTime,
        looping: bool,
        audible_end: BeatTime,
        anchor_perf_beat: BeatTime,
        pass_end_perf_beat: BeatTime,
        anchor_source_beat: BeatTime,
        pass_source_end: BeatTime,
        overdub: bool,
    },
    AutoCreateClip {
        start: BeatTime,
        overdub: bool,
    },
    /// An open-ended take that becomes a new looping clip in an empty Console
    /// cell. `start` is the whole performance beat at or before the punch-in.
    NewSession {
        scene: SceneId,
        cuts: Vec<ConsoleMidiCut>,
        scheduled_end: Option<BeatTime>,
        clock_anchor: Option<hex_engine::SessionClockAnchor>,
        start: BeatTime,
    },
}

fn anchored_beat_to_frame(
    tempo: &TempoMap,
    anchor: Option<hex_engine::SessionClockAnchor>,
    beat: BeatTime,
) -> Result<u64, &'static str> {
    let base_beat = match anchor {
        Some(anchor) => {
            let raw = i128::from(anchor.new_beat.raw()) + i128::from(beat.raw())
                - i128::from(anchor.old_beat.raw());
            let raw = u64::try_from(raw)
                .map_err(|_| "console midi recording beat exceeds beat domain")?;
            BeatTime::from_raw(raw)
        }
        None => beat,
    };
    tempo
        .beat_to_frame(base_beat)
        .map_err(|_| "console midi recording beat cannot be projected")
}

fn anchored_frame_to_beat(
    tempo: &TempoMap,
    anchor: Option<hex_engine::SessionClockAnchor>,
    frame: u64,
) -> Result<BeatTime, &'static str> {
    let base = tempo
        .frame_to_beat(frame)
        .map_err(|_| "console midi recording frame cannot be projected")?;
    match anchor {
        Some(anchor) => {
            let shift = i128::from(anchor.old_beat.raw()) - i128::from(anchor.new_beat.raw());
            let raw = i128::from(base.raw())
                .checked_add(shift)
                .ok_or("console midi recording anchored beat overflow")?;
            let raw = u64::try_from(raw)
                .map_err(|_| "console midi recording frame precedes beat domain")?;
            Ok(BeatTime::from_raw(raw))
        }
        None => Ok(base),
    }
}

/// A retained source/timing binding, not an audio admission or playback receipt.
/// The source token retains actual canonical backing; one active take owns one
/// bounded token and tempo map. Arming is transient capture state, not a saved
/// project field. No source, note, device or clip identity is allocated here.
#[derive(Clone, Debug)]
pub struct MidiTakeBinding {
    track: TrackId,
    instrument: DeviceId,
    sample_rate: u32,
    tempo: TempoMap,
    first_frame: u64,
    end_frame: u64,
    loop_region: Option<LoopRegion>,
    input_grid: hex_project::ResolvedInputGrid,
    target: MidiTakeTarget,
}

#[cfg(test)]
mod tests;
