//! Control-side, finite Arrangement range fragments; no PCM or OS clipboard.
use crate::{
    Asset, AssetId, BeatTime, Clip, ClipId, Created, Invalid, MAX_CLIPS, MAX_NOTES, MAX_TRACKS,
    MidiClip, MidiNote, MidiSource, NoteId, Project, TrackId,
};
use std::sync::Arc;
mod automation;
mod fill;
mod insert;
mod midi_expression;
mod midi_volume;
pub(crate) use automation::AutomationPolicy;
pub(crate) use fill::{
    can_extend_looping_audio_clip, match_target_tracks, paste_into, paste_into_with_policy,
    resize_looping_audio_clip, resize_looping_midi_clip, tile_capacity, trim_midi_clip_edge,
};
pub(crate) use insert::{
    insert, insert_on_source_tracks, insert_on_source_tracks_with_policy, insert_with_policy,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimeRange {
    tracks: Vec<TrackId>,
    start: u64,
    end: u64,
}
impl TimeRange {
    pub fn new(tracks: Vec<TrackId>, start: u64, end: u64) -> Result<Self, Invalid> {
        if tracks.is_empty() || tracks.len() > MAX_TRACKS || start >= end {
            return Err(Invalid(
                "time selection needs tracks and a positive interval",
            ));
        }
        // New tracks normally follow ID order. A reordered selection still
        // keeps its caller-supplied row order for later project validation.
        if !tracks.is_sorted_by(|left, right| left < right) {
            let mut ids = tracks.clone();
            ids.sort_unstable();
            if ids.windows(2).any(|pair| pair[0] == pair[1]) {
                return Err(Invalid("time selection contains duplicate tracks"));
            }
        }
        Ok(Self { tracks, start, end })
    }
    pub fn tracks(&self) -> &[TrackId] {
        &self.tracks
    }
    pub fn start(&self) -> u64 {
        self.start
    }
    pub fn end(&self) -> u64 {
        self.end
    }
    pub fn duration(&self) -> u64 {
        self.end - self.start
    }
    /// Validate that every track exists in `project` and appears in strictly
    /// ascending canonical order, allowing non-contiguous subsets (such as
    /// visible tracks under a section/tag filter or folded groups).
    pub(crate) fn validate_canonical_subset(
        &self,
        project: &Project,
    ) -> Result<Vec<usize>, Invalid> {
        let mut indices = Vec::new();
        reserve(&mut indices, self.tracks.len())?;
        let mut cursor = 0usize;
        for &id in &self.tracks {
            let Some(offset) = project.tracks()[cursor..]
                .iter()
                .position(|track| track.id() == id)
            else {
                return Err(if project.track(id).is_some() {
                    Invalid("time selection track order changed")
                } else {
                    Invalid("time selection track no longer exists")
                });
            };
            let index = cursor + offset;
            indices.push(index);
            cursor = index + 1;
        }
        Ok(indices)
    }
}

/// Opaque, bounded selected playback metadata. Scope this to one open project.
/// Partial MIDI is finite one-shot playback; gates crossing a cut retrigger.
#[derive(Debug, Clone)]
pub struct RangeClipboard {
    clock: crate::clip_clipboard::ClipboardClock,
    duration: u64,
    rows: usize,
    source_tracks: Vec<TrackId>,
    assets: Vec<(AssetId, Asset)>,
    audio: Vec<(usize, Clip)>,
    midi: Vec<MidiFragment>,
    automation: automation::CapturedTrackAutomation,
}
impl RangeClipboard {
    pub fn duration(&self) -> u64 {
        self.duration
    }
    pub fn track_count(&self) -> usize {
        self.rows
    }
    /// True when the captured time range contains at least one MIDI fragment.
    pub fn contains_midi(&self) -> bool {
        !self.midi.is_empty()
    }
}
#[derive(Debug, Clone)]
struct MidiFragment {
    lanes: midi_expression::FrameLanes,
    active: bool,
    volume: midi_volume::FrameVolume,
    name: std::sync::Arc<str>,
    flavor: crate::ClipFlavor,
    row: usize,
    start: u64,
    duration: u64,
    notes: Vec<FrameNote>,
    /// Retained looped clip metadata when captured from a looping MIDI clip,
    /// enabling continuous single-clip extension on time-selection fill paste.
    looping_clip: Option<MidiClip>,
}
#[derive(Debug, Clone)]
struct FrameNote {
    expression: crate::NoteExpression,
    curve: midi_expression::FrameCurve,
    active: bool,
    start: u64,
    duration: u64,
    pitch: u8,
    channel: u8,
    velocity: u8,
}

impl MidiFragment {
    /// Reconstruct a whole captured clip or the audible prefix of a final tile.
    fn materialize(
        &self,
        tempo: &crate::TempoMap,
        start_frame: u64,
        span: u64,
        remaining_notes: usize,
    ) -> Result<MidiClip, Invalid> {
        let end_frame = start_frame
            .checked_add(span)
            .ok_or(Invalid("paste midi end overflow"))?;
        let start = tempo.frame_to_beat(start_frame)?;
        let end = tempo.frame_to_beat(end_frame)?;
        let length = end
            .raw()
            .checked_sub(start.raw())
            .filter(|n| *n > 0)
            .map(BeatTime::from_raw)
            .ok_or(Invalid("pasted midi interval collapsed"))?;
        let mut notes = Vec::new();
        let visible = self.notes.iter().filter(|note| note.start < span);
        let count = if span == self.duration {
            self.notes.len()
        } else {
            visible.clone().count()
        };
        if count > remaining_notes {
            return Err(Invalid("midi note limit reached"));
        }
        reserve(&mut notes, count)?;
        for original in visible {
            let onset_frame = start_frame
                .checked_add(original.start)
                .ok_or(Invalid("paste note onset overflow"))?;
            let gate_frame = onset_frame
                .checked_add(original.duration.min(end_frame - onset_frame))
                .ok_or(Invalid("paste note gate overflow"))?;
            let onset = tempo.frame_to_beat(onset_frame)?;
            let gate = tempo.frame_to_beat(gate_frame)?;
            let duration = gate
                .raw()
                .checked_sub(onset.raw())
                .filter(|n| *n > 0)
                .map(BeatTime::from_raw)
                .ok_or(Invalid("pasted note gate collapsed"))?;
            let note_start = onset
                .raw()
                .checked_sub(start.raw())
                .map(BeatTime::from_raw)
                .ok_or(Invalid("pasted note is before its clip"))?;
            notes.push(MidiNote {
                id: NoteId(0),
                active: original.active,
                start: note_start,
                duration,
                pitch: original.pitch,
                channel: original.channel,
                velocity: original.velocity,
                expression: original.expression,
                expression_points: original
                    .curve
                    .paste(tempo, onset_frame, gate_frame, onset)?,
            });
        }
        let source = MidiSource {
            content: Arc::new(crate::MidiContent {
                source_length: length,
                notes,
                expression_lanes: self.lanes.paste(tempo, start_frame, end_frame, start)?,
            }),
            one_shot_boundary: crate::MidiOneShotBoundary::SourceEnd,
            source_start: BeatTime::ZERO,
            loop_start: BeatTime::ZERO,
            loop_end: length,
            looping: false,
        };
        let clip = MidiClip {
            content_view: None,
            active: self.active,
            playback_offset: crate::BeatTime::ZERO,
            volume: if span < self.duration {
                self.volume.paste_prefix(tempo, start_frame, end_frame)?
            } else {
                self.volume.paste(tempo, start_frame, end_frame)?
            },
            name: self.name.clone(),
            flavor: self.flavor,
            id: ClipId(0),
            start,
            length,
            source: Arc::new(source),
        };
        Ok(clip)
    }
}

fn reserve<T>(items: &mut Vec<T>, count: usize) -> Result<(), Invalid> {
    items
        .try_reserve(count)
        .map_err(|_| Invalid("could not reserve time selection storage"))
}

impl Project {
    /// Capture selected audible fragments on a control worker, not the UI/audio thread.
    pub fn capture_time_range(&self, range: &TimeRange) -> Result<RangeClipboard, Invalid> {
        let indices = range.validate_canonical_subset(self)?;
        let automation =
            automation::capture_range_automation(self, range.tracks(), range.start, range.end)?;
        let mut result = RangeClipboard {
            clock: crate::clip_clipboard::ClipboardClock::new(self, range.start),
            duration: range.duration(),
            rows: range.tracks.len(),
            source_tracks: range.tracks.clone(),
            assets: Vec::new(),
            audio: Vec::new(),
            midi: Vec::new(),
            automation,
        };
        let mut expanded = 0_usize;
        let mut seen_assets = std::collections::HashSet::new();
        for (row, &index) in indices.iter().enumerate() {
            let track = &self.tracks()[index];
            for clip in track.clips() {
                let clip_end = clip
                    .start()
                    .checked_add(clip.duration())
                    .ok_or(Invalid("clip end overflow"))?;
                let start = range.start.max(clip.start());
                let end = range.end.min(clip_end);
                if start >= end {
                    continue;
                }
                let mut fragment = clip.clone();
                if start > fragment.start() {
                    fragment = crate::edit::split_clip_at_tempo(
                        &fragment,
                        start,
                        fragment.id(),
                        self.tempo_map(),
                    )?
                    .1;
                }
                if end < clip_end {
                    fragment = crate::edit::split_clip_at_tempo(
                        &fragment,
                        end,
                        fragment.id(),
                        self.tempo_map(),
                    )?
                    .0;
                }
                fragment.start = start - range.start;
                self.capture_clip_assets(clip, &mut seen_assets, &mut result.assets)?;
                reserve(&mut result.audio, 1)?;
                result.audio.push((row, fragment));
            }
            for clip in track.midi_clips() {
                let clip_end = clip
                    .start()
                    .raw()
                    .checked_add(clip.length().raw())
                    .ok_or(Invalid("midi clip end overflow"))?;
                let clip_start_frame = self.tempo_map().beat_to_frame(clip.start())?;
                let clip_end_frame = self
                    .tempo_map()
                    .beat_to_frame(BeatTime::from_raw(clip_end))?;
                let start = range.start.max(clip_start_frame);
                let end = range.end.min(clip_end_frame);
                if start >= end {
                    continue;
                }
                let mut notes = Vec::new();
                let playback = clip.source_playback()?;
                let (left, right) =
                    crate::midi::midi_overwrite_frame_bounds(self.tempo_map(), start, end)?;
                let left = left.raw().saturating_sub(clip.start().raw());
                let right = right.raw().saturating_sub(clip.start().raw());
                for note in clip.notes() {
                    let occurrences = playback.note_occurrences(note.start(), note.duration())?;
                    let selected = occurrences.overlapping(left, right)?;
                    let count = selected.len();
                    expanded = expanded
                        .checked_add(count)
                        .ok_or(Invalid("midi range expansion overflow"))?;
                    if expanded > MAX_NOTES {
                        return Err(Invalid("midi range expansion exceeds note limit"));
                    }
                    for occurrence in occurrences.iter().skip(selected.start).take(count) {
                        let onset = clip
                            .start()
                            .raw()
                            .checked_add(occurrence.timeline_start().raw())
                            .ok_or(Invalid("note onset overflow"))?;
                        let gate_end = onset
                            .checked_add(occurrence.gate_duration().raw())
                            .ok_or(Invalid("note gate overflow"))?
                            .min(clip_end);
                        let note_start = self
                            .tempo_map()
                            .beat_to_frame(BeatTime::from_raw(onset))?
                            .max(start);
                        let note_end = self
                            .tempo_map()
                            .beat_to_frame(BeatTime::from_raw(gate_end))?
                            .min(end);
                        if note_start < note_end {
                            reserve(&mut notes, 1)?;
                            notes.push(FrameNote {
                                expression: note.expression(),
                                curve: midi_expression::FrameCurve::capture(
                                    self.tempo_map(),
                                    note,
                                    playback,
                                    occurrence,
                                    onset,
                                    note_start..=note_end,
                                )?,
                                active: note.active(),
                                start: note_start - start,
                                duration: note_end - note_start,
                                pitch: note.pitch(),
                                channel: note.channel(),
                                velocity: note.velocity(),
                            });
                        }
                    }
                }
                let looping_clip = if clip.looping() {
                    let start_beat = if start == clip_start_frame {
                        clip.start()
                    } else {
                        self.tempo_map().frame_to_beat(start)?
                    };
                    let end_beat = if end == clip_end_frame {
                        BeatTime::from_raw(clip_end)
                    } else {
                        self.tempo_map().frame_to_beat(end)?
                    };
                    if start_beat < end_beat {
                        let mut captured = clip.clone();
                        if start_beat > captured.start() {
                            trim_midi_clip_edge(&mut captured, crate::TrimEdge::Left, start_beat)?;
                        }
                        let current_end = captured
                            .start()
                            .raw()
                            .checked_add(captured.length().raw())
                            .ok_or(Invalid("midi clip end overflow"))?;
                        if end_beat.raw() < current_end {
                            trim_midi_clip_edge(&mut captured, crate::TrimEdge::Right, end_beat)?;
                        }
                        Some(captured)
                    } else {
                        None
                    }
                } else {
                    None
                };
                reserve(&mut result.midi, 1)?;
                result.midi.push(MidiFragment {
                    active: clip.active,
                    lanes: midi_expression::FrameLanes::capture(
                        clip,
                        self.tempo_map(),
                        start,
                        end,
                    )?,
                    volume: midi_volume::FrameVolume::capture(clip, self.tempo_map(), start, end)?,
                    name: clip.name.clone(),
                    flavor: clip.flavor,
                    row,
                    start: start - range.start,
                    duration: end - start,
                    notes,
                    looping_clip,
                });
            }
        }
        if result.audio.len().saturating_add(result.midi.len()) > MAX_CLIPS {
            return Err(Invalid("time selection exceeds clip limit"));
        }
        Ok(result)
    }
}

pub(crate) fn clear(project: &mut Project, range: &TimeRange) -> Result<Created, Invalid> {
    clear_with_policy(project, range, AutomationPolicy::Follow)
}

pub(crate) fn clear_with_policy(
    project: &mut Project,
    range: &TimeRange,
    policy: AutomationPolicy,
) -> Result<Created, Invalid> {
    range.validate_canonical_subset(project)?;
    clear_rows(project, &range.tracks, range.start, range.end, policy)?;
    Ok(Created::None)
}

fn clear_rows(
    project: &mut Project,
    rows: &[TrackId],
    start: u64,
    end: u64,
    policy: AutomationPolicy,
) -> Result<(), Invalid> {
    let mut cuts = Vec::new();
    reserve(&mut cuts, rows.len())?;
    cuts.extend(rows.iter().map(|track| (*track, start, end)));
    crate::clip_group::place_batch(project, Vec::new(), &cuts)?;
    if policy == AutomationPolicy::Follow {
        automation::clear_range_automation(project, rows, start, end)?;
    }
    Ok(())
}

pub(crate) fn paste(
    project: &mut Project,
    clipboard: &RangeClipboard,
    track: TrackId,
    frame: u64,
) -> Result<Created, Invalid> {
    paste_with_policy(project, clipboard, track, frame, AutomationPolicy::Follow)
}

pub(crate) fn paste_with_policy(
    project: &mut Project,
    clipboard: &RangeClipboard,
    track: TrackId,
    frame: u64,
    policy: AutomationPolicy,
) -> Result<Created, Invalid> {
    let rows = adjacent_rows(project, clipboard, track, "paste")?;
    paste_rows_with_policy(project, clipboard, &rows, frame, policy)
}

/// Keyboard clipboard paste keeps multi-track rows attached to their source IDs.
/// A single-row clipboard remains free to paste at the requested current track.
pub(crate) fn paste_on_source_tracks(
    project: &mut Project,
    clipboard: &RangeClipboard,
    track: TrackId,
    frame: u64,
) -> Result<Created, Invalid> {
    paste_on_source_tracks_with_policy(project, clipboard, track, frame, AutomationPolicy::Follow)
}

pub(crate) fn paste_on_source_tracks_with_policy(
    project: &mut Project,
    clipboard: &RangeClipboard,
    track: TrackId,
    frame: u64,
    policy: AutomationPolicy,
) -> Result<Created, Invalid> {
    let rows = source_rows_or_single_target(project, clipboard, track, "paste")?;
    paste_rows_with_policy(project, clipboard, &rows, frame, policy)
}

pub(crate) fn adjacent_rows(
    project: &Project,
    clipboard: &RangeClipboard,
    track: TrackId,
    operation: &str,
) -> Result<Vec<TrackId>, Invalid> {
    let first = project
        .tracks()
        .iter()
        .position(|item| item.id() == track)
        .ok_or(Invalid(if operation == "insert" {
            "insert track no longer exists"
        } else {
            "paste track no longer exists"
        }))?;
    let last = first
        .checked_add(clipboard.rows)
        .ok_or(Invalid(if operation == "insert" {
            "insert track range overflow"
        } else {
            "paste track range overflow"
        }))?;
    project
        .tracks()
        .get(first..last)
        .ok_or(Invalid(if operation == "insert" {
            "insert needs more existing tracks"
        } else {
            "paste needs more existing tracks"
        }))
        .map(|rows| rows.iter().map(|item| item.id()).collect())
}

pub(crate) fn source_rows_or_single_target(
    project: &Project,
    clipboard: &RangeClipboard,
    track: TrackId,
    operation: &str,
) -> Result<Vec<TrackId>, Invalid> {
    if clipboard.rows == 1 {
        return adjacent_rows(project, clipboard, track, operation);
    }
    if clipboard.source_tracks.len() != clipboard.rows {
        return Err(Invalid("copied source track mapping is invalid"));
    }
    for source in &clipboard.source_tracks {
        if project.track(*source).is_none() {
            return Err(Invalid("copied source track no longer exists"));
        }
    }
    Ok(clipboard.source_tracks.clone())
}

pub(crate) fn paste_rows_with_policy(
    project: &mut Project,
    clipboard: &RangeClipboard,
    rows: &[TrackId],
    frame: u64,
    policy: AutomationPolicy,
) -> Result<Created, Invalid> {
    paste_rows_with_source(project, clipboard, rows, frame, None, policy)
}

fn paste_rows_with_source(
    project: &mut Project,
    clipboard: &RangeClipboard,
    rows: &[TrackId],
    frame: u64,
    source: Option<&TimeRange>,
    policy: AutomationPolicy,
) -> Result<Created, Invalid> {
    if project.sample_rate() != clipboard.clock.sample_rate() {
        return Err(Invalid("time clipboard belongs to another sample rate"));
    }
    for (id, expected) in &clipboard.assets {
        if project.asset(*id) != Some(expected) {
            return Err(Invalid("copied media no longer matches the project"));
        }
    }
    if rows.len() != clipboard.rows || rows.iter().any(|track| project.track(*track).is_none()) {
        return Err(Invalid("paste destination track mapping is invalid"));
    }
    let end = frame
        .checked_add(clipboard.duration)
        .ok_or(Invalid("paste end overflow"))?;
    // Admit the complete rectangle, including empty cells, in one final-row plan.
    let mut cuts = Vec::new();
    reserve(&mut cuts, rows.len())?;
    cuts.extend(rows.iter().map(|track| (*track, frame, end)));
    if let Some(source) = source {
        reserve(&mut cuts, source.tracks.len())?;
        cuts.extend(
            source
                .tracks
                .iter()
                .map(|track| (*track, source.start, source.end)),
        );
    }
    let mut incoming = Vec::new();
    reserve(
        &mut incoming,
        clipboard.audio.len().saturating_add(clipboard.midi.len()),
    )?;
    for (row, original) in &clipboard.audio {
        let destination = *rows
            .get(*row)
            .ok_or(Invalid("copied track offset is invalid"))?;
        let mut clip = original.clone();
        clip.id = ClipId(0);
        let target_frame = frame
            .checked_add(original.start())
            .ok_or(Invalid("paste clip start overflow"))?;
        clipboard
            .clock
            .place_audio(&mut clip, target_frame, project)?;
        incoming.push(crate::ClipGroupPreview {
            track: destination,
            content: crate::ClipGroupContent::Audio(clip),
        });
    }
    for fragment in &clipboard.midi {
        let destination = *rows
            .get(fragment.row)
            .ok_or(Invalid("copied track offset is invalid"))?;
        let start_frame = frame
            .checked_add(fragment.start)
            .ok_or(Invalid("paste midi start overflow"))?;
        let clip = fragment.materialize(
            project.tempo_map(),
            start_frame,
            fragment.duration,
            MAX_NOTES,
        )?;
        incoming.push(crate::ClipGroupPreview {
            track: destination,
            content: crate::ClipGroupContent::Midi(clip),
        });
    }
    crate::clip_group::place_batch(project, incoming, &cuts)?;
    if policy == AutomationPolicy::Follow {
        if let Some(source) = source {
            automation::clear_range_automation(project, &source.tracks, source.start, source.end)?;
        }
        automation::overwrite_range_automation(project, &clipboard.automation, rows, frame, end)?;
    }
    // Global note/ID/source validation includes the independent Session inventory.
    crate::clip_group::validate_replacement(project)?;
    Ok(Created::None)
}

pub(crate) fn move_range(
    project: &mut Project,
    range: &TimeRange,
    track: TrackId,
    frame: u64,
) -> Result<Created, Invalid> {
    move_range_with_policy(project, range, track, frame, AutomationPolicy::Follow)
}

fn destination_rows_for_range_transfer(
    project: &Project,
    range: &TimeRange,
    indices: &[usize],
    clipboard: &RangeClipboard,
    track: TrackId,
) -> Result<Vec<TrackId>, Invalid> {
    let contiguous = indices.windows(2).all(|pair| pair[1] == pair[0] + 1);
    if contiguous {
        adjacent_rows(project, clipboard, track, "paste")
    } else if range.tracks.first() == Some(&track) {
        Ok(range.tracks.clone())
    } else {
        Err(Invalid(
            "vertical move of filtered multi-track selection requires contiguous tracks",
        ))
    }
}

pub(crate) fn move_range_with_policy(
    project: &mut Project,
    range: &TimeRange,
    track: TrackId,
    frame: u64,
    policy: AutomationPolicy,
) -> Result<Created, Invalid> {
    let indices = range.validate_canonical_subset(project)?;
    if range.tracks.first() == Some(&track) && range.start == frame {
        return Ok(Created::None);
    }
    let clipboard = project.capture_time_range(range)?;
    let rows = destination_rows_for_range_transfer(project, range, &indices, &clipboard, track)?;
    paste_rows_with_source(project, &clipboard, &rows, frame, Some(range), policy)
}

pub(crate) fn copy_range(
    project: &mut Project,
    range: &TimeRange,
    track: TrackId,
    frame: u64,
) -> Result<Created, Invalid> {
    copy_range_with_policy(project, range, track, frame, AutomationPolicy::Follow)
}

pub(crate) fn copy_range_with_policy(
    project: &mut Project,
    range: &TimeRange,
    track: TrackId,
    frame: u64,
    policy: AutomationPolicy,
) -> Result<Created, Invalid> {
    let indices = range.validate_canonical_subset(project)?;
    if range.tracks.first() == Some(&track) && range.start == frame {
        return Ok(Created::None);
    }
    let clipboard = project.capture_time_range(range)?;
    let rows = destination_rows_for_range_transfer(project, range, &indices, &clipboard, track)?;
    paste_rows_with_policy(project, &clipboard, &rows, frame, policy)
}

/// Reuse canonical ripple insertion for a complete clip clipboard's projected span.
pub(crate) fn insert_empty_with_policy(
    project: &mut Project,
    tracks: Vec<TrackId>,
    frame: u64,
    duration: u64,
    policy: AutomationPolicy,
) -> Result<Created, Invalid> {
    let first = tracks
        .first()
        .copied()
        .ok_or(Invalid("clip clipboard has no source tracks"))?;
    let clipboard = RangeClipboard {
        clock: crate::clip_clipboard::ClipboardClock::new(project, frame),
        duration,
        rows: tracks.len(),
        source_tracks: tracks,
        assets: Vec::new(),
        audio: Vec::new(),
        midi: Vec::new(),
        automation: automation::CapturedTrackAutomation::default(),
    };
    insert_on_source_tracks_with_policy(project, &clipboard, first, frame, policy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Command, Editor};

    #[test]
    fn time_range_validates_tracks_bounds_and_captures_empty_span() {
        assert!(TimeRange::new(Vec::new(), 0, 10).is_err());
        assert!(TimeRange::new(vec![TrackId(1)], 10, 10).is_err());
        assert!(TimeRange::new(vec![TrackId(1), TrackId(1)], 0, 10).is_err());

        let reordered = [TrackId(3), TrackId(1), TrackId(2)];
        assert_eq!(
            TimeRange::new(reordered.to_vec(), 0, 1).unwrap().tracks(),
            &reordered
        );
        assert!(TimeRange::new(vec![reordered[0], reordered[1], reordered[0]], 0, 1).is_err());

        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "a".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let range = TimeRange::new(vec![track], 0, 48_000).unwrap();
        assert_eq!(range.duration(), 48_000);
        let clip = editor.project().capture_time_range(&range).unwrap();
        assert_eq!(clip.duration(), 48_000);
        assert_eq!(clip.track_count(), 1);
    }

    #[test]
    fn non_contiguous_canonical_subset_edits_leave_intermediate_track_untouched() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let mut tracks = Vec::new();
        for name in ["t0", "t1", "t2"] {
            let Created::Track(track) = editor
                .execute(Command::from(crate::MidiCommand::AddMidiTrack {
                    name: name.into(),
                }))
                .unwrap()
            else {
                panic!("track")
            };
            editor
                .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
                    track,
                    start: BeatTime::ZERO,
                    length: BeatTime::from_quarters(4).unwrap(),
                }))
                .unwrap();
            tracks.push(track);
        }
        let subset = TimeRange::new(vec![tracks[0], tracks[2]], 24_000, 72_000).unwrap();
        let hidden_before = editor.project().track(tracks[1]).unwrap().clone();

        // Horizontal CopyTimeRangeTo copies [t0, t2] to [t0, t2] without mutating t1.
        editor
            .execute(Command::from(crate::ClipCommand::CopyTimeRangeTo {
                range: subset.clone(),
                track: tracks[0],
                frame: 144_000,
            }))
            .unwrap();
        assert_eq!(editor.project().track(tracks[1]).unwrap(), &hidden_before);
        assert!(
            editor
                .project()
                .track(tracks[0])
                .unwrap()
                .midi_clips()
                .len()
                > 1
        );
        assert!(
            editor
                .project()
                .track(tracks[2])
                .unwrap()
                .midi_clips()
                .len()
                > 1
        );

        // Vertical MoveTimeRange / CopyTimeRangeTo on a non-contiguous subset is rejected.
        assert!(
            editor
                .execute(Command::from(crate::ClipCommand::MoveTimeRange {
                    range: subset.clone(),
                    track: tracks[1],
                    frame: 144_000,
                }))
                .is_err()
        );
        assert_eq!(editor.project().track(tracks[1]).unwrap(), &hidden_before);

        // DeleteTimeRange clears [t0, t2] without mutating t1.
        editor
            .execute(Command::from(crate::ClipCommand::DeleteTimeRange {
                range: subset.clone(),
            }))
            .unwrap();
        assert_eq!(editor.project().track(tracks[1]).unwrap(), &hidden_before);
        assert!(
            editor
                .project()
                .track(tracks[0])
                .unwrap()
                .midi_clips()
                .iter()
                .all(|clip| clip.start() != BeatTime::from_quarters(1).unwrap())
        );
    }
}
