//! MIDI track, MIDI clip, note, and MPE/CC expression commands.
use super::{MidiExpressiveNoteInsert, MidiNoteInsert, MidiNoteUpdate};
use crate::{ClipId, NoteId, TrackId, TrimEdge};

#[derive(Debug, Clone)]
pub enum MidiCommand {
    AddMidiTrack {
        name: String,
    },
    PlaceMidiClip {
        track: TrackId,
        start: crate::BeatTime,
        length: crate::BeatTime,
    },
    /// Paint an empty MIDI clip, cutting existing audio/MIDI at its boundaries.
    PlaceMidiClipWithOverwrite {
        track: TrackId,
        start: crate::BeatTime,
        length: crate::BeatTime,
    },
    /// Atomically place a new Arrangement MIDI clip and author its recorded notes
    /// in one history step, cutting any overlapped clips on the target track.
    PlaceMidiClipWithNotes {
        track: TrackId,
        start: crate::BeatTime,
        length: crate::BeatTime,
        notes: Vec<MidiNoteInsert>,
    },
    /// Atomically place a new Arrangement MIDI clip and author expressive recorded
    /// notes (with per-note `NoteExpression` and bounded `NoteExpressionPoint`s)
    /// in one history step, cutting any overlapped clips on the target track.
    PlaceMidiClipWithExpressiveNotes {
        track: TrackId,
        start: crate::BeatTime,
        length: crate::BeatTime,
        notes: Vec<MidiExpressiveNoteInsert>,
    },
    /// Atomically place a new one-shot Arrangement MIDI clip with an explicit
    /// source window (`source_start..source_length`) and authored notes in one
    /// history step, cutting any overlapped clips on the target track. Earlier
    /// notes before `source_start` remain preserved in the clip source and can
    /// be revealed by extending the clip's left edge.
    PlaceMidiClipWithSourceWindow {
        track: TrackId,
        start: crate::BeatTime,
        length: crate::BeatTime,
        source_length: crate::BeatTime,
        source_start: crate::BeatTime,
        notes: crate::CapturedNoteBatch,
    },
    /// Atomically extend a non-looping forward MIDI clip (and its source extent if
    /// needed) and author recorded notes in one history step.
    ExtendMidiClipWithNotes {
        clip: ClipId,
        length: crate::BeatTime,
        notes: Vec<MidiNoteInsert>,
    },
    /// Atomically extend a non-looping forward MIDI clip (and its source extent if
    /// needed) and author expressive recorded notes in one history step.
    ExtendMidiClipWithExpressiveNotes {
        clip: ClipId,
        length: crate::BeatTime,
        notes: Vec<MidiExpressiveNoteInsert>,
    },
    /// Resize a MIDI Arrangement edge without deleting authored source notes.
    TrimMidiClipEdge {
        clip: ClipId,
        edge: TrimEdge,
        beat: crate::BeatTime,
    },
    /// Scale retained MIDI source timing around the opposite Arrangement edge.
    /// Collapsed notes/volume boundaries and overflow refuse the complete edit.
    StretchMidiClipEdge {
        clip: ClipId,
        edge: TrimEdge,
        beat: crate::BeatTime,
    },
    /// Split a finite MIDI Arrangement clip at an absolute musical beat.
    SplitMidiClip {
        clip: ClipId,
        beat: crate::BeatTime,
    },
    /// Atomically replace the finite source and arrangement region for a MIDI clip.
    SetMidiClipSource {
        clip: ClipId,
        source_length: crate::BeatTime,
        source_start: crate::BeatTime,
        loop_start: crate::BeatTime,
        loop_end: crate::BeatTime,
        looping: bool,
        length: crate::BeatTime,
    },
    /// Recompute a clip-local MIDI loop edit from its current source/window.
    /// Outer growth uses the common occupancy planner; cycle edits keep length.
    ResizeMidiClipView {
        clip: ClipId,
        operation: crate::MidiViewResizeOperation,
    },
    /// Replace one clip-owned source-beat volume curve in either MIDI domain.
    ReplaceMidiClipVolume {
        clip: ClipId,
        volume: crate::MidiClipVolume,
    },
    /// Replace the clip-local scalar independently of its source-beat curve.
    SetMidiClipGain {
        clip: ClipId,
        gain: crate::ClipGain,
    },
    /// Replace, add, or clear (when `points` is empty) one clip-local MIDI CC
    /// or Pitch Bend expression lane in source-local beat coordinates.
    SetMidiExpressionLane {
        clip: ClipId,
        kind: crate::MidiLaneKind,
        points: Vec<crate::MidiLanePoint>,
    },
    /// Set static and/or time-varying per-note MPE expression (pitch offset in
    /// cents, timbre/CC74, pressure) for one note inside a MIDI clip.
    SetMidiNoteExpression {
        clip: ClipId,
        note: NoteId,
        expression: crate::NoteExpression,
        points: Vec<crate::NoteExpressionPoint>,
    },
    /// Author one note using the same source/pitch overwrite rule as `AddMidiNotes`.
    AddMidiNote {
        clip: ClipId,
        start: crate::BeatTime,
        duration: crate::BeatTime,
        pitch: u8,
        channel: u8,
        velocity: u8,
    },
    /// Atomically author several notes in one MIDI source as one history step.
    /// Later input wins on the same pitch across channels, retaining only an
    /// older positive left prefix. Only surviving authors receive new IDs.
    AddMidiNotes {
        clip: ClipId,
        notes: Vec<MidiNoteInsert>,
    },
    /// Author a bounded batch of MIDI notes with per-note expression and
    /// expression-curve points into an existing Arrangement or Console MIDI clip
    /// in one atomic history step.
    AddMidiNotesWithExpression {
        clip: ClipId,
        notes: Vec<MidiExpressiveNoteInsert>,
    },
    /// Apply removals and expressive insertions as one reversible source edit.
    EditMidiNotesWithExpression {
        clip: ClipId,
        remove: Vec<NoteId>,
        insert: Vec<MidiExpressiveNoteInsert>,
    },
    /// Replace the live clip-local layer without changing authored notes.
    SetMidiGenerator {
        clip: ClipId,
        generator: Option<crate::generator::Generator>,
    },
    /// Commit the projected layer as ordinary notes and detach the generator.
    BakeMidiGenerator {
        clip: ClipId,
    },
    /// Remember the editor mode without changing any gates or lane lengths.
    SetMidiPatternMode {
        clip: ClipId,
        enabled: bool,
    },
    /// Change one pad's cycle and its expanded gates in one history step.
    /// Both note lists may be empty, including for a silent pad.
    SetMidiPatternLength {
        clip: ClipId,
        pitch: u8,
        trigs: u16,
        remove: Vec<NoteId>,
        insert: Vec<MidiNoteInsert>,
    },
    /// Atomically remove and author notes in one MIDI source as one history step.
    /// Insertions use the same destructive same-pitch rule as `AddMidiNotes`.
    EditMidiNotes {
        clip: ClipId,
        remove: Vec<NoteId>,
        insert: Vec<MidiNoteInsert>,
    },
    /// Author notes beyond the current source extent in one atomic edit/history step.
    /// Only source length may grow, exactly to the furthest inserted note end;
    /// Arrangement placement, source start and loop markers remain unchanged.
    /// Existing strict note commands continue to refuse notes outside the source.
    EditMidiNotesWithSourceExtent {
        clip: ClipId,
        remove: Vec<NoteId>,
        insert: Vec<MidiNoteInsert>,
    },
    /// Insert in translated source coordinates, shifting existing material and
    /// markers by the same prefix without changing the playback window.
    EditMidiNotesWithSourcePrefix {
        clip: ClipId,
        prefix: crate::BeatTime,
        remove: Vec<NoteId>,
        insert: Vec<MidiNoteInsert>,
    },
    /// Duplicate positive intersections with a source-local half-open time range
    /// immediately after that range. Stored note order determines fresh-ID order;
    /// canonical same-pitch overwrite applies at the destination. Source length
    /// grows through the complete destination range, including trailing silence.
    /// Playback start, loop markers and Arrangement placement remain unchanged.
    /// The clip volume interval follows the same copy/overwrite in that one edit.
    /// Empty notes are a no-op only when neither extent nor volume changes.
    DuplicateMidiSourceRange {
        clip: ClipId,
        start: crate::BeatTime,
        end: crate::BeatTime,
    },
    /// Move/resize one stable note, overwriting older same-pitch intersections.
    UpdateMidiNote {
        note: NoteId,
        start: crate::BeatTime,
        duration: crate::BeatTime,
        pitch: u8,
        channel: u8,
        velocity: u8,
    },
    /// Atomically update several notes in one MIDI clip as one history step.
    /// Exclude all selected originals together, then resolve authored geometry
    /// in input order using the same overwrite rule as `AddMidiNotes`.
    /// Surviving notes keep their original IDs and source order.
    UpdateMidiNotes {
        clip: ClipId,
        notes: Vec<MidiNoteUpdate>,
    },
    /// Update stable note identities, growing only the source extent to their
    /// requested ends. Arrangement placement and playback/loop markers stay
    /// fixed; ordinary UpdateMidiNotes retains its strict source boundary.
    UpdateMidiNotesWithSourceExtent {
        clip: ClipId,
        notes: Vec<MidiNoteUpdate>,
    },
    /// Translate a MIDI source by a positive prefix, then apply
    /// stable note updates in the rebased storage coordinates. At least one
    /// requested onset must be inside the new prefix. Placement, direction and
    /// elapsed windows stay fixed, including those of linked clips.
    UpdateMidiNotesWithSourcePrefix {
        clip: ClipId,
        prefix: crate::BeatTime,
        notes: Vec<MidiNoteUpdate>,
    },
    /// Atomically enable or disable existing notes without changing their geometry.
    SetMidiNotesActive {
        clip: ClipId,
        notes: Vec<NoteId>,
        active: bool,
    },
    RemoveMidiNote(NoteId),
    /// Atomically remove several notes in one MIDI clip as one history step.
    RemoveMidiNotes {
        clip: ClipId,
        notes: Vec<NoteId>,
    },
    MoveMidiClip {
        clip: ClipId,
        track: TrackId,
        start: crate::BeatTime,
    },
    /// Drop-specific MIDI move that carves the destination beat interval out
    /// of both Arrangement clip collections before placing this MIDI clip.
    MoveMidiClipWithOverwrite {
        clip: ClipId,
        track: TrackId,
        start: crate::BeatTime,
    },
    /// Atomically insert a hybrid track before a stable anchor/end and move an
    /// existing MIDI clip there, preserving its ID and note/source data.
    MoveMidiClipToNewTrack {
        clip: ClipId,
        name: String,
        before_track: Option<TrackId>,
        start: crate::BeatTime,
        /// Optional finite linear gain in `0..=2`; `None` retains the normal track default.
        initial_gain: Option<f32>,
    },
    /// Copy an Arrangement MIDI clip to a destination, replacing overlap atomically.
    CopyMidiClipTo {
        clip: ClipId,
        track: TrackId,
        start: crate::BeatTime,
    },
    /// Copy an Arrangement MIDI clip onto a newly inserted hybrid track.
    CopyMidiClipToNewTrack {
        clip: ClipId,
        name: String,
        before_track: Option<TrackId>,
        start: crate::BeatTime,
        /// Optional finite linear gain in `0..=2`; `None` retains the normal track default.
        initial_gain: Option<f32>,
    },
    RemoveMidiClip(ClipId),
    DuplicateMidiClip(ClipId),
}
