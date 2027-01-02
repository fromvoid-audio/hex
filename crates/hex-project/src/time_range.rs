//! Control-side, finite Arrangement range fragments; no PCM or OS clipboard.
use crate::{
    Asset, AssetId, BeatTime, Clip, ClipId, Created, Invalid, MAX_CLIPS, MAX_TRACKS, MidiClip,
    MidiNote, MidiSource, NoteId, Project, TrackId, midi_note_capacity,
};
use std::sync::Arc;
mod automation;
pub(crate) mod comp;
mod fill;
mod insert;
mod midi_expression;
mod midi_volume;
pub(crate) use automation::AutomationPolicy;
pub(crate) use fill::{
    can_extend_looping_audio_clip, match_target_tracks, paste_into, paste_into_with_policy,
    paste_over_clips, resize_looping_audio_clip, resize_looping_midi_clip, tile_capacity,
    trim_midi_clip_edge,
};
pub(crate) use insert::{
    insert, insert_on_source_tracks, insert_on_source_tracks_with_policy, insert_with_policy,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimeRange {
    tracks: Vec<TrackId>,
    start: u64,
    end: u64,
    transfer_fade_ms: Option<u16>,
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
        Ok(Self {
            tracks,
            start,
            end,
            transfer_fade_ms: None,
        })
    }

    /// Capture the editor preference at drag release, before asynchronous admission.
    pub fn with_transfer_fade(mut self, milliseconds: Option<u16>) -> Self {
        self.transfer_fade_ms = milliseconds;
        self
    }

    /// Compare selection geometry independently of the transfer preference.
    pub fn same_selection(&self, other: &Self) -> bool {
        self.start == other.start && self.end == other.end && self.tracks == other.tracks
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
    cut_fade_frames: Option<u64>,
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
    /// Original source tracks captured in this range clipboard.
    pub fn source_tracks(&self) -> &[TrackId] {
        &self.source_tracks
    }
    /// Validate clipboard compatibility with `project` and return its finite
    /// rendered frame span for a paste-bounce at `start`.
    pub fn bounce_span(&self, project: &Project, start: u64) -> Result<u64, Invalid> {
        if self.duration == 0 || self.rows == 0 {
            return Err(Invalid("time clipboard is empty"));
        }
        if self.clock.sample_rate() != project.sample_rate() {
            return Err(Invalid("time clipboard belongs to another sample rate"));
        }
        for (id, expected) in &self.assets {
            if project.asset(*id) != Some(expected) {
                return Err(Invalid("copied media no longer matches the project"));
            }
        }
        start
            .checked_add(self.duration)
            .ok_or(Invalid("paste bounce end overflow"))?;
        for fragment in &self.midi {
            let source_track = self
                .source_tracks
                .get(fragment.row)
                .copied()
                .ok_or(Invalid("copied midi source track no longer exists"))?;
            if project.track(source_track).is_none() {
                return Err(Invalid(
                    "paste bounce refused · copied midi source track no longer exists",
                ));
            }
        }
        Ok(self.duration)
    }
    /// Materialize the captured range (audio clips, MIDI fragments, and
    /// automation) onto its original source tracks inside an isolated bounce
    /// project at `start`. Audio-only rows whose original track was deleted
    /// render on a fresh dry unity track.
    pub fn materialize_for_bounce(
        &self,
        isolated: &mut Project,
        start: u64,
    ) -> Result<(), Invalid> {
        let _ = self.bounce_span(isolated, start)?;
        let mut rows = Vec::with_capacity(self.rows);
        for row in 0..self.rows {
            let source_track = self.source_tracks.get(row).copied();
            let target = match source_track {
                Some(id) if isolated.track(id).is_some() => id,
                _ => {
                    if self.midi.iter().any(|fragment| fragment.row == row) {
                        return Err(Invalid(
                            "paste bounce refused · copied midi source track no longer exists",
                        ));
                    }
                    let track = crate::edit::new_track(
                        isolated,
                        "clipboard".into(),
                        crate::TrackKind::Ordinary,
                        None,
                    )?;
                    let id = track.id();
                    isolated.tracks.push(track);
                    id
                }
            };
            rows.push(target);
        }
        paste_rows_with_policy(isolated, self, &rows, start, AutomationPolicy::Follow)?;
        Ok(())
    }
}
#[derive(Debug, Clone)]
struct MidiFragment {
    pattern_mode: bool,
    pattern_lengths: Vec<(u8, u16)>,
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
            pattern_mode: self.pattern_mode,
            generator: None,
            pattern_lengths: self.pattern_lengths.clone(),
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
            cut_fade_frames: range
                .transfer_fade_ms
                .map(|ms| crate::clip_fade_split::milliseconds_to_frames(ms, self.sample_rate()))
                .transpose()?,
            duration: range.duration(),
            rows: range.tracks.len(),
            source_tracks: range.tracks.clone(),
            assets: Vec::new(),
            audio: Vec::new(),
            midi: Vec::new(),
            automation,
        };
        let mut omitted_fragment = false;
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
                if !self
                    .tempo_map()
                    .keep_frame_fragment(start, end, clip.duration())?
                {
                    omitted_fragment |= start < end;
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
                if let Some(frames) = result.cut_fade_frames {
                    fragment = crate::clip_fade_split::fade_cut_edges(
                        fragment,
                        start > clip.start(),
                        end < clip_end,
                        frames,
                        self.tempo_map(),
                    )?;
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
                if !self.tempo_map().keep_frame_fragment(
                    start,
                    end,
                    clip_end_frame.saturating_sub(clip_start_frame),
                )? {
                    omitted_fragment |= start < end;
                    continue;
                }
                let mut notes = Vec::new();
                clip.require_baked()?;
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
                    if expanded > midi_note_capacity() {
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
                    pattern_mode: clip.source.pattern_mode,
                    pattern_lengths: clip.source.pattern_lengths.clone(),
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
        // A tiny move must not clear its source and paste only silence.
        if omitted_fragment
            && result.audio.is_empty()
            && result.midi.is_empty()
            && range.end
                < self
                    .tempo_map()
                    .minimum_clip_end_frame(self.tempo_map().frame_to_beat(range.start)?)?
        {
            return Err(Invalid("selected clip fragment is shorter than 1/128"));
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
    let rows = range.validate_canonical_subset(project)?;
    let mutes = affected_group_mutes(project, range, &rows)?;
    clear_rows(project, &range.tracks, range.start, range.end, policy)?;
    // Cuts preserve the track hierarchy. Check the complete subtree, including
    // folded or filtered siblings, before unmuting any part of the selection.
    for MuteCut { group, mute, cut } in mutes {
        if group_has_content(project, group, cut)? {
            continue;
        }
        let remove = if cut != mute && group_has_content(project, group, mute)? {
            cut
        } else {
            mute
        };
        project.remove_group_output_mute(group.id(), remove)?;
    }
    Ok(Created::None)
}

struct MuteCut {
    group: crate::TrackHierarchyRow,
    mute: crate::GroupOutputMuteRange,
    cut: crate::GroupOutputMuteRange,
}

fn affected_group_mutes(
    project: &Project,
    range: &TimeRange,
    rows: &[usize],
) -> Result<Vec<MuteCut>, Invalid> {
    let mut affected = Vec::new();
    if !project
        .tracks()
        .iter()
        .any(|t| !t.group_output_mutes().is_empty())
    {
        return Ok(affected);
    }
    for &group in project.track_hierarchy()?.rows() {
        let subtree = group.subtree_range();
        let mutes = project.tracks()[subtree.start].group_output_mutes();
        if mutes.is_empty()
            || rows
                .get(rows.partition_point(|&row| row < subtree.start))
                .is_none_or(|&row| row >= subtree.end)
        {
            continue;
        }
        for &mute in mutes {
            let start = mute.start().max(range.start);
            let end = mute.end().min(range.end);
            if start >= end {
                continue;
            }
            let cut = crate::GroupOutputMuteRange::new(start, end)?;
            // An explicitly authored mute over an already empty span is unrelated.
            if group_has_content(project, group, cut)? {
                reserve(&mut affected, 1)?;
                affected.push(MuteCut { group, mute, cut });
            }
        }
    }
    Ok(affected)
}

fn group_has_content(
    project: &Project,
    group: crate::TrackHierarchyRow,
    span: crate::GroupOutputMuteRange,
) -> Result<bool, Invalid> {
    for track in &project.tracks()[group.subtree_range()] {
        if track.clips().iter().any(|clip| {
            clip.start() < span.end() && span.start() < clip.start().saturating_add(clip.duration())
        }) || (!track.midi_clips().is_empty()
            && track
                .midi_clips_in_audio_overwrite(project.tempo_map(), span.start(), span.end())?
                .next()
                .is_some())
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A bounce replaces the cleared material within the same command. Preserve
/// parent mutes and automation across that temporary gap.
pub(crate) fn clear_before_bounce(
    project: &mut Project,
    track: TrackId,
    start: u64,
    end: u64,
) -> Result<(), Invalid> {
    let range = TimeRange::new(vec![track], start, end)?;
    range.validate_canonical_subset(project)?;
    clear_rows(project, &range.tracks, start, end, AutomationPolicy::Locked)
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
    crate::clip_group::place_batch_with_fades(project, Vec::new(), &[], &cuts, None)?;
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
    let incoming = materialize_rows(project, clipboard, rows, frame)?;
    let (targets, clears) = cuts.split_at(rows.len());
    crate::clip_group::place_batch_with_fades(
        project,
        incoming,
        targets,
        clears,
        clipboard.cut_fade_frames,
    )?;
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

/// Rebuild the captured audio intervals and finite MIDI gates for either workspace.
pub(crate) fn materialize_rows(
    project: &Project,
    clipboard: &RangeClipboard,
    rows: &[TrackId],
    frame: u64,
) -> Result<Vec<crate::ClipGroupPreview>, Invalid> {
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
            midi_note_capacity(),
        )?;
        incoming.push(crate::ClipGroupPreview {
            track: destination,
            content: crate::ClipGroupContent::Midi(clip),
        });
    }
    Ok(incoming)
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

pub(crate) fn move_range_to_new_tracks(
    project: &mut Project,
    range: &TimeRange,
    before_track: Option<TrackId>,
    frame: u64,
    initial_gain: Option<f32>,
) -> Result<Created, Invalid> {
    move_range_to_new_tracks_with_policy(
        project,
        range,
        before_track,
        frame,
        initial_gain,
        AutomationPolicy::Follow,
    )
}

pub(crate) fn move_range_to_new_tracks_with_policy(
    project: &mut Project,
    range: &TimeRange,
    before_track: Option<TrackId>,
    frame: u64,
    initial_gain: Option<f32>,
    policy: AutomationPolicy,
) -> Result<Created, Invalid> {
    transfer_range_to_new_tracks(
        project,
        range,
        before_track,
        frame,
        initial_gain,
        Some(range),
        policy,
    )
}

pub(crate) fn copy_range_to_new_tracks(
    project: &mut Project,
    range: &TimeRange,
    before_track: Option<TrackId>,
    frame: u64,
    initial_gain: Option<f32>,
) -> Result<Created, Invalid> {
    copy_range_to_new_tracks_with_policy(
        project,
        range,
        before_track,
        frame,
        initial_gain,
        AutomationPolicy::Follow,
    )
}

pub(crate) fn copy_range_to_new_tracks_with_policy(
    project: &mut Project,
    range: &TimeRange,
    before_track: Option<TrackId>,
    frame: u64,
    initial_gain: Option<f32>,
    policy: AutomationPolicy,
) -> Result<Created, Invalid> {
    transfer_range_to_new_tracks(
        project,
        range,
        before_track,
        frame,
        initial_gain,
        None,
        policy,
    )
}

fn transfer_range_to_new_tracks(
    project: &mut Project,
    range: &TimeRange,
    before_track: Option<TrackId>,
    frame: u64,
    initial_gain: Option<f32>,
    source: Option<&TimeRange>,
    policy: AutomationPolicy,
) -> Result<Created, Invalid> {
    range.validate_canonical_subset(project)?;
    let target_count = project
        .tracks
        .len()
        .checked_add(range.tracks.len())
        .ok_or(Invalid("track limit reached"))?;
    if target_count > crate::MAX_TRACKS {
        return Err(Invalid("track limit reached"));
    }
    let clipboard = project.capture_time_range(range)?;
    frame
        .checked_add(clipboard.duration)
        .ok_or(Invalid("paste end overflow"))?;
    let base_count = project.tracks.len();
    let mut new_tracks = Vec::new();
    reserve(&mut new_tracks, range.tracks.len())?;
    for offset in 0..range.tracks.len() {
        let name = format!("track {}", base_count + offset + 1);
        let id =
            crate::edit::insert_track_before_with_gain(project, name, before_track, initial_gain)?;
        new_tracks.push(id);
    }
    paste_rows_with_source(project, &clipboard, &new_tracks, frame, source, policy)?;
    match new_tracks.as_slice() {
        [only] => Ok(Created::Track(*only)),
        [first, .., last] => Ok(Created::Tracks {
            first: *first,
            last: *last,
        }),
        [] => Err(Invalid("time range must include at least one track")),
    }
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
        cut_fade_frames: None,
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
    fn deleting_last_group_content_clears_only_its_mute_in_one_edit() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let mut tracks = Vec::new();
        for name in ["a", "b"] {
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
        let Created::Track(group) = editor
            .execute(Command::from(crate::TrackCommand::GroupTracks {
                tracks: crate::TrackSelectionIds::new(&tracks).unwrap(),
                name: "group".into(),
            }))
            .unwrap()
        else {
            panic!("group")
        };
        let end = editor
            .project()
            .tempo_map()
            .beat_to_frame(BeatTime::from_quarters(4).unwrap())
            .unwrap();
        for start in [0, 2 * end] {
            editor
                .execute(Command::from(crate::ClipCommand::SetTimeRangeActive {
                    range: TimeRange::new(vec![group], start, start + end).unwrap(),
                    active: false,
                }))
                .unwrap();
        }
        let delete = |rows| {
            Command::from(crate::ClipCommand::DeleteTimeRange {
                range: TimeRange::new(rows, 0, end).unwrap(),
            })
        };
        editor.execute(delete(vec![tracks[0]])).unwrap();
        let muted = editor.project().snapshot();
        assert_eq!(
            editor
                .project()
                .track(group)
                .unwrap()
                .group_output_mutes()
                .len(),
            2
        );
        editor.execute(delete(vec![tracks[1]])).unwrap();
        assert!(
            editor
                .project()
                .track(tracks[1])
                .unwrap()
                .midi_clips()
                .is_empty()
        );
        let other = crate::GroupOutputMuteRange::new(2 * end, 3 * end).unwrap();
        assert_eq!(
            editor.project().track(group).unwrap().group_output_mutes(),
            &[other]
        );
        let cleared = editor.project().snapshot();
        assert!(editor.undo());
        assert_eq!(editor.project().snapshot(), muted);
        assert!(editor.redo());
        assert_eq!(editor.project().snapshot(), cleared);
        editor
            .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
                track: tracks[0],
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(4).unwrap(),
            }))
            .unwrap();
        assert_eq!(
            editor.project().track(group).unwrap().group_output_mutes(),
            &[other]
        );
    }

    #[test]
    fn deleting_group_audio_with_locked_automation_trims_empty_mutes_at_each_depth() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Imported { track, .. } = editor
            .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
                name: "child".into(),
                path: "audio.wav".into(),
                sample_rate: 48_000,
                frames: 96_000,
            }))
            .unwrap()
        else {
            panic!("import")
        };
        let mut rows = vec![track];
        for name in ["inner", "outer"] {
            let Created::Track(group) = editor
                .execute(Command::from(crate::TrackCommand::GroupTracks {
                    tracks: crate::TrackSelectionIds::new(&[rows[0]]).unwrap(),
                    name: name.into(),
                }))
                .unwrap()
            else {
                panic!("group")
            };
            rows.insert(0, group);
            editor
                .execute(Command::from(crate::ClipCommand::SetTimeRangeActive {
                    range: TimeRange::new(vec![group], 0, 96_000).unwrap(),
                    active: false,
                }))
                .unwrap();
        }
        let delete = |start, end| {
            Command::from(crate::ClipCommand::DeleteTimeRange {
                range: TimeRange::new(rows.clone(), start, end).unwrap(),
            })
            .with_locked_automation(true)
        };
        editor.execute(delete(0, 48_000)).unwrap();
        for &group in &rows[..2] {
            assert_eq!(
                editor.project().track(group).unwrap().group_output_mutes(),
                &[crate::GroupOutputMuteRange::new(48_000, 96_000).unwrap()]
            );
        }
        editor.execute(delete(48_000, 96_000)).unwrap();
        assert!(editor.project().track(track).unwrap().clips().is_empty());
        for &group in &rows[..2] {
            assert!(
                editor
                    .project()
                    .track(group)
                    .unwrap()
                    .group_output_mutes()
                    .is_empty()
            );
        }
    }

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

    #[test]
    fn move_and_copy_time_range_to_new_tracks_handle_single_multi_group_automation_and_undo() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Asset(asset) = editor
            .execute(Command::from(crate::ClipCommand::AddAsset {
                path: "loop.wav".into(),
                sample_rate: 48_000,
                frames: 192_000,
            }))
            .unwrap()
        else {
            panic!("asset")
        };
        let Created::Track(t0) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "audio".into(),
            }))
            .unwrap()
        else {
            panic!("t0")
        };
        editor
            .execute(Command::from(crate::ClipCommand::PlaceClip {
                track: t0,
                asset,
                start: 0,
                duration: 96_000,
                source_offset: 0,
                source_length: 96_000,
                looping: false,
            }))
            .unwrap();
        let Created::Track(t1) = editor
            .execute(Command::from(crate::MidiCommand::AddMidiTrack {
                name: "midi".into(),
            }))
            .unwrap()
        else {
            panic!("t1")
        };
        editor
            .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
                track: t1,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(4).unwrap(),
            }))
            .unwrap();

        // Add track gain automation on t0 to test follow vs locked policy.
        editor
            .execute(Command::from(
                crate::AutomationCommand::UpsertTrackGainPoint {
                    track: t0,
                    point: crate::GainPoint {
                        incoming_gain: None,
                        beat: BeatTime::from_quarters(1).unwrap(),
                        gain: 0.5,
                        outgoing: crate::GainInterpolation::Linear,
                    },
                },
            ))
            .unwrap();

        let before_tracks = editor.project().tracks().to_vec();
        // Single-track move of [24_000, 72_000) from t0 into a new track between t0 and t1.
        let single_range = TimeRange::new(vec![t0], 24_000, 72_000).unwrap();
        let Created::Track(created) = editor
            .execute(Command::from(
                crate::ClipCommand::MoveTimeRangeToNewTracks {
                    range: single_range.clone(),
                    before_track: Some(t1),
                    frame: 48_000,
                    initial_gain: Some(0.75),
                },
            ))
            .unwrap()
        else {
            panic!("single Created::Track")
        };
        let ids: Vec<_> = editor
            .project()
            .tracks()
            .iter()
            .map(crate::Track::id)
            .collect();
        assert_eq!(ids, vec![t0, created, t1]);
        let new_track = editor.project().track(created).unwrap();
        assert_eq!(new_track.gain(), 0.75);
        assert_eq!(new_track.clips().len(), 1);
        assert_eq!(new_track.clips()[0].start(), 48_000);
        assert_eq!(new_track.clips()[0].duration(), 48_000);
        // Source t0 was split around [24_000, 72_000): two residual pieces remain.
        let source_clips = editor.project().track(t0).unwrap().clips();
        assert_eq!(source_clips.len(), 2);
        assert_eq!(
            (source_clips[0].start(), source_clips[0].duration()),
            (0, 24_000)
        );
        assert_eq!(
            (source_clips[1].start(), source_clips[1].duration()),
            (72_000, 24_000)
        );
        // Automation followed to the newly created track.
        assert!(!new_track.gain_envelope().is_empty());

        // Single undo restores the exact pre-move project; redo reapplies atomically.
        assert!(editor.undo());
        assert_eq!(editor.project().tracks(), before_tracks.as_slice());
        assert!(editor.redo());
        assert_eq!(
            editor
                .project()
                .tracks()
                .iter()
                .map(crate::Track::id)
                .collect::<Vec<_>>(),
            vec![t0, created, t1]
        );
        assert!(editor.undo());

        // Locked automation copy keeps source intact and does not copy automation.
        let Created::Track(copied) = editor
            .execute(
                Command::from(crate::ClipCommand::CopyTimeRangeToNewTracks {
                    range: single_range,
                    before_track: Some(t0),
                    frame: 0,
                    initial_gain: None,
                })
                .with_locked_automation(true),
            )
            .unwrap()
        else {
            panic!("single copy Created::Track")
        };
        assert_eq!(
            editor
                .project()
                .tracks()
                .iter()
                .map(crate::Track::id)
                .collect::<Vec<_>>(),
            vec![copied, t0, t1]
        );
        assert_eq!(editor.project().track(t0).unwrap().clips().len(), 1);
        assert_eq!(editor.project().track(copied).unwrap().clips().len(), 1);
        assert!(
            editor
                .project()
                .track(copied)
                .unwrap()
                .gain_envelope()
                .is_empty()
        );
        assert!(editor.undo());

        // Multi-track copy to the end (`before_track: None`) creates 2 tracks in source order.
        let multi_range = TimeRange::new(vec![t0, t1], 0, 48_000).unwrap();
        let Created::Tracks { first, last } = editor
            .execute(Command::from(
                crate::ClipCommand::CopyTimeRangeToNewTracks {
                    range: multi_range.clone(),
                    before_track: None,
                    frame: 24_000,
                    initial_gain: Some(0.5),
                },
            ))
            .unwrap()
        else {
            panic!("multi Created::Tracks")
        };
        assert_ne!(first, last);
        assert_eq!(
            editor
                .project()
                .tracks()
                .iter()
                .map(crate::Track::id)
                .collect::<Vec<_>>(),
            vec![t0, t1, first, last]
        );
        assert_eq!(editor.project().track(first).unwrap().clips().len(), 1);
        assert_eq!(editor.project().track(last).unwrap().midi_clips().len(), 1);
        assert_eq!(editor.project().track(first).unwrap().gain(), 0.5);
        assert_eq!(editor.project().track(last).unwrap().gain(), 0.5);
        assert!(editor.undo());
        assert_eq!(editor.project().tracks(), before_tracks.as_slice());

        // Inserting before a track inside a group inherits that parent_group.
        let Created::Track(group) = editor
            .execute(Command::from(crate::TrackCommand::GroupTracks {
                tracks: crate::TrackSelectionIds::new(&[t1]).unwrap(),
                name: "grp".into(),
            }))
            .unwrap()
        else {
            panic!("group")
        };
        let Created::Track(grouped) = editor
            .execute(Command::from(
                crate::ClipCommand::CopyTimeRangeToNewTracks {
                    range: TimeRange::new(vec![t0], 0, 24_000).unwrap(),
                    before_track: Some(t1),
                    frame: 0,
                    initial_gain: None,
                },
            ))
            .unwrap()
        else {
            panic!("grouped track")
        };
        assert_eq!(
            editor.project().track(grouped).unwrap().parent_group(),
            Some(group)
        );

        // Invalid inputs fail atomically without mutating the project.
        let snapshot_before_errors = editor.project().snapshot();
        assert!(
            editor
                .execute(Command::from(
                    crate::ClipCommand::MoveTimeRangeToNewTracks {
                        range: multi_range.clone(),
                        before_track: Some(TrackId(99_999)),
                        frame: 0,
                        initial_gain: None,
                    }
                ))
                .is_err()
        );
        assert!(
            editor
                .execute(Command::from(
                    crate::ClipCommand::CopyTimeRangeToNewTracks {
                        range: multi_range.clone(),
                        before_track: None,
                        frame: u64::MAX,
                        initial_gain: None,
                    }
                ))
                .is_err()
        );
        assert!(
            editor
                .execute(Command::from(
                    crate::ClipCommand::CopyTimeRangeToNewTracks {
                        range: multi_range,
                        before_track: None,
                        frame: 0,
                        initial_gain: Some(f32::NAN),
                    }
                ))
                .is_err()
        );
        assert_eq!(editor.project().snapshot(), snapshot_before_errors);
    }

    #[test]
    fn time_range_to_new_tracks_refuses_max_tracks_overflow() {
        let mut project = Project::new(48_000).unwrap();
        let mut tracks = Vec::new();
        for idx in 0..crate::MAX_TRACKS {
            let Created::Track(id) = project
                .apply(Command::from(crate::TrackCommand::AddTrack {
                    name: format!("t{idx}"),
                }))
                .unwrap()
            else {
                panic!("track")
            };
            tracks.push(id);
        }
        let range = TimeRange::new(vec![tracks[0]], 0, 48_000).unwrap();
        let before = project.snapshot();
        assert!(
            project
                .apply(Command::from(
                    crate::ClipCommand::CopyTimeRangeToNewTracks {
                        range,
                        before_track: None,
                        frame: 0,
                        initial_gain: None,
                    }
                ))
                .is_err()
        );
        assert_eq!(project.snapshot(), before);
    }
}
