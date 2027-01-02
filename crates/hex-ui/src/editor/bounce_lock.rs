//! Active-bounce element locking and request conflict enforcement.
//!
//! While an Arrangement bounce is in flight, its targeted clips, time range,
//! and owning tracks stay locked until the bounce's terminal event retires the
//! active job. Read-only navigation, selection changes, and `Escape`
//! cancellation remain available; mutations that would remove or alter locked
//! elements are rejected before entering the worker queue.
use super::EditorView;
use hex_project::{
    BounceTarget, BounceTrack, ClipCommand, ClipId, Command, MidiCommand, NoteId, Project,
    TimeRange, Track, TrackCommand, TrackId,
};
use hex_session::service::Request;
use std::collections::{BTreeMap, BTreeSet};

pub(in crate::editor) const BOUNCE_ALREADY_ACTIVE_ERROR: &str =
    "a bounce is already in progress · wait for it to finish";
pub(in crate::editor) const BOUNCE_LOCKED_CLIP_ERROR: &str =
    "clip is bouncing · wait for bounce to finish";
pub(in crate::editor) const BOUNCE_LOCKED_RANGE_ERROR: &str =
    "bouncing time selection is locked · wait for bounce to finish";
pub(in crate::editor) const BOUNCE_LOCKED_TRACK_ERROR: &str =
    "track is bouncing · wait for bounce to finish";
const BOUNCE_LOCKED_HISTORY_ERROR: &str = "wait for bounce to finish before undoing or redoing";
const BOUNCE_LOCKED_TIMELINE_ERROR: &str = "wait for bounce to finish before changing timeline";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::editor) struct LockedBounceRange {
    pub(in crate::editor) tracks: BTreeSet<TrackId>,
    pub(in crate::editor) start: u64,
    pub(in crate::editor) end: u64,
}

#[derive(Clone, Debug)]
pub(in crate::editor) struct BounceLock {
    pub(in crate::editor) project_generation: u64,
    pub(in crate::editor) clips: BTreeSet<ClipId>,
    pub(in crate::editor) range: Option<LockedBounceRange>,
    /// Tracks whose removal would delete a locked clip, range, or whole-track bounce.
    pub(in crate::editor) owner_tracks: BTreeSet<TrackId>,
    /// Tracks undergoing a whole-track in-place bounce (including collapsed group descendants).
    pub(in crate::editor) whole_tracks: BTreeSet<TrackId>,
    /// Frame intervals `(start, end)` locked per track for overlap checks.
    pub(in crate::editor) track_spans: BTreeMap<TrackId, Vec<(u64, u64)>>,
}

impl BounceLock {
    /// Capture locked clips, time range, and tracks from a validated bounce plan.
    pub(in crate::editor) fn from_plan(
        project_generation: u64,
        project: &Project,
        target: &BounceTarget,
        in_place: bool,
        plan: &[BounceTrack],
    ) -> Self {
        let mut lock = Self {
            project_generation,
            clips: BTreeSet::new(),
            range: None,
            owner_tracks: BTreeSet::new(),
            whole_tracks: BTreeSet::new(),
            track_spans: BTreeMap::new(),
        };

        for item in plan {
            lock.add_owner_with_ancestors(project, item.track);
            for &clip_id in &item.clips {
                lock.lock_clip(project, clip_id);
            }
        }

        match target {
            BounceTarget::Clips(ids)
            | BounceTarget::Consolidate {
                clips: ids,
                range: None,
            }
            | BounceTarget::AudioGroup {
                clips: ids,
                range: None,
            } => {
                for &clip_id in ids {
                    lock.lock_clip(project, clip_id);
                }
            }
            BounceTarget::ConsoleScene { range, .. }
            | BounceTarget::Range(range)
            | BounceTarget::Consolidate {
                range: Some(range), ..
            }
            | BounceTarget::AudioGroup {
                range: Some(range), ..
            } => {
                lock.lock_time_range(project, range, true);
            }
            BounceTarget::MergedRange {
                range,
                expand_groups,
            } => {
                lock.lock_time_range(project, range, *expand_groups);
            }
            BounceTarget::Track(id) => {
                lock.lock_whole_track(project, *id, in_place);
            }
            BounceTarget::Tracks(ids) | BounceTarget::MergedTracks(ids) => {
                for &id in ids {
                    lock.lock_whole_track(project, id, in_place);
                }
            }
            BounceTarget::MergeInto { source, target } => {
                lock.lock_whole_track(project, *target, true);
                match source {
                    hex_project::BounceMergeSource::Clips { clips, .. } => {
                        for &clip_id in clips {
                            lock.lock_clip(project, clip_id);
                        }
                    }
                    hex_project::BounceMergeSource::Range {
                        range,
                        expand_groups,
                        ..
                    } => {
                        lock.lock_time_range(project, range, *expand_groups);
                    }
                }
            }
            BounceTarget::PasteClipboard { track, .. } => {
                lock.add_owner_with_ancestors(project, *track);
            }
        }

        lock
    }

    /// Lock the target ordinary track (and its enclosing groups) while a
    /// `Shift+V` paste bounce is rendering.
    pub(in crate::editor) fn for_paste_target(
        project_generation: u64,
        project: &Project,
        track: TrackId,
    ) -> Self {
        let mut lock = Self {
            project_generation,
            clips: BTreeSet::new(),
            range: None,
            owner_tracks: BTreeSet::new(),
            whole_tracks: BTreeSet::new(),
            track_spans: BTreeMap::new(),
        };
        lock.add_owner_with_ancestors(project, track);
        lock.whole_tracks.insert(track);
        lock
    }

    fn add_owner_with_ancestors(&mut self, project: &Project, track_id: TrackId) {
        self.owner_tracks.insert(track_id);
        let mut parent = project.track(track_id).and_then(Track::parent_group);
        while let Some(group) = parent {
            if !self.owner_tracks.insert(group) {
                break;
            }
            parent = project.track(group).and_then(Track::parent_group);
        }
    }

    fn lock_clip(&mut self, project: &Project, clip_id: ClipId) {
        self.clips.insert(clip_id);
        if let Some((track_id, start, end)) = clip_track_and_span(project, clip_id) {
            self.add_owner_with_ancestors(project, track_id);
            if end > start {
                self.track_spans
                    .entry(track_id)
                    .or_default()
                    .push((start, end));
            }
        }
    }

    fn lock_time_range(&mut self, project: &Project, range: &TimeRange, expand_groups: bool) {
        let mut tracks = BTreeSet::new();
        for &tid in range.tracks() {
            tracks.insert(tid);
            if expand_groups
                && project.track(tid).is_some_and(Track::is_group)
                && let Ok(members) = project.group_bounce_tracks(tid)
            {
                tracks.extend(members.iter().map(Track::id));
            }
        }
        let start = range.start();
        let end = range.end();
        for &tid in &tracks {
            self.add_owner_with_ancestors(project, tid);
            if end > start {
                self.track_spans.entry(tid).or_default().push((start, end));
            }
            if let Some(track) = project.track(tid) {
                for clip in track.clips() {
                    let clip_end = clip.start().saturating_add(clip.duration());
                    if intervals_overlap(clip.start(), clip_end, start, end) {
                        self.lock_clip(project, clip.id());
                    }
                }
                for clip in track.midi_clips() {
                    if let Some((cs, ce)) = midi_clip_frame_span(project, clip)
                        && intervals_overlap(cs, ce, start, end)
                    {
                        self.lock_clip(project, clip.id());
                    }
                }
            }
        }
        self.range = Some(LockedBounceRange { tracks, start, end });
    }

    fn lock_whole_track(&mut self, project: &Project, track_id: TrackId, in_place: bool) {
        let mut members = vec![track_id];
        if project.track(track_id).is_some_and(Track::is_group)
            && let Ok(group_members) = project.group_bounce_tracks(track_id)
        {
            members.extend(group_members.iter().map(Track::id));
        }
        for tid in members {
            self.add_owner_with_ancestors(project, tid);
            if in_place {
                self.whole_tracks.insert(tid);
            }
            if let Some(track) = project.track(tid) {
                for clip in track.clips() {
                    self.lock_clip(project, clip.id());
                }
                for clip in track.midi_clips() {
                    self.lock_clip(project, clip.id());
                }
            }
        }
    }

    pub(in crate::editor) fn locks_clip(&self, clip_id: ClipId) -> bool {
        self.clips.contains(&clip_id)
    }

    pub(in crate::editor) fn locks_track_structurally(&self, track_id: TrackId) -> bool {
        self.owner_tracks.contains(&track_id) || self.whole_tracks.contains(&track_id)
    }

    pub(in crate::editor) fn overlaps_time_range(
        &self,
        project: &Project,
        range: &TimeRange,
    ) -> bool {
        let start = range.start();
        let end = range.end();
        for &tid in range.tracks() {
            if self.overlaps_track_subtree_span(project, tid, start, end) {
                return true;
            }
        }
        false
    }

    fn overlaps_track_subtree_span(
        &self,
        project: &Project,
        track_id: TrackId,
        start: u64,
        end: u64,
    ) -> bool {
        if self.whole_tracks.contains(&track_id) || self.overlaps_track_span(track_id, start, end) {
            return true;
        }
        if project.track(track_id).is_some_and(Track::is_group)
            && let Ok(members) = project.group_bounce_tracks(track_id)
        {
            for member in members {
                let id = member.id();
                if self.whole_tracks.contains(&id) || self.overlaps_track_span(id, start, end) {
                    return true;
                }
            }
        }
        false
    }

    pub(in crate::editor) fn overlaps_track_span(
        &self,
        track_id: TrackId,
        start: u64,
        end: u64,
    ) -> bool {
        if self.whole_tracks.contains(&track_id) {
            return true;
        }
        self.track_spans.get(&track_id).is_some_and(|spans| {
            spans
                .iter()
                .any(|&(ls, le)| intervals_overlap(ls, le, start, end))
        })
    }

    // A containing loop can extend beyond the selected time.
    fn conflict_for_loop_range(&self, range: &hex_project::TimeRange) -> Option<&'static str> {
        range
            .tracks()
            .iter()
            .any(|id| self.track_has_span_at_or_after(*id, range.start()))
            .then_some(BOUNCE_LOCKED_RANGE_ERROR)
    }

    fn track_has_span_at_or_after(&self, track_id: TrackId, frame: u64) -> bool {
        self.whole_tracks.contains(&track_id)
            || self
                .track_spans
                .get(&track_id)
                .is_some_and(|spans| spans.iter().any(|&(_, le)| le > frame))
    }

    fn track_contains_frame(&self, track_id: TrackId, frame: u64) -> bool {
        self.whole_tracks.contains(&track_id)
            || self
                .track_spans
                .get(&track_id)
                .is_some_and(|spans| spans.iter().any(|&(ls, le)| frame > ls && frame < le))
    }

    fn track_error(&self, track_id: TrackId) -> &'static str {
        if self.whole_tracks.contains(&track_id) {
            BOUNCE_LOCKED_TRACK_ERROR
        } else if self
            .range
            .as_ref()
            .is_some_and(|range| range.tracks.contains(&track_id))
        {
            BOUNCE_LOCKED_RANGE_ERROR
        } else {
            BOUNCE_LOCKED_CLIP_ERROR
        }
    }

    fn locks_midi_note(&self, project: &Project, note_id: NoteId) -> bool {
        self.clips.iter().any(|&clip_id| {
            project
                .midi_source(clip_id)
                .is_some_and(|src| src.notes().iter().any(|note| note.id() == note_id))
        })
    }

    fn locks_asset(&self, project: &Project, asset: hex_project::AssetId) -> bool {
        self.clips.iter().any(|&clip_id| {
            project
                .clip(clip_id)
                .is_some_and(|clip| clip.asset() == asset)
        })
    }

    fn conflict_for_move_destination(
        &self,
        project: &Project,
        clip_id: ClipId,
        target_track: TrackId,
        dest_start: u64,
    ) -> Option<&'static str> {
        if self.whole_tracks.contains(&target_track) {
            return Some(BOUNCE_LOCKED_TRACK_ERROR);
        }
        let duration =
            clip_track_and_span(project, clip_id).map_or(1, |(_, s, e)| e.saturating_sub(s).max(1));
        let dest_end = dest_start.saturating_add(duration);
        self.overlaps_track_span(target_track, dest_start, dest_end)
            .then(|| self.track_error(target_track))
    }

    /// Return a user-facing lowercase reason if `request` would mutate or remove
    /// any element locked by this active bounce.
    pub(in crate::editor) fn conflict_for_request(
        &self,
        project: &Project,
        request: &Request,
    ) -> Option<&'static str> {
        match request {
            Request::BounceArrangement { .. } | Request::PasteBounce { .. } => {
                Some(BOUNCE_ALREADY_ACTIVE_ERROR)
            }
            Request::Undo | Request::Redo => Some(BOUNCE_LOCKED_HISTORY_ERROR),
            Request::ChangeProjectSampleRate { .. } => Some(BOUNCE_LOCKED_TIMELINE_ERROR),
            Request::EditArrangementSection { .. } => Some(BOUNCE_LOCKED_TIMELINE_ERROR),
            Request::Edit(command) | Request::MoveExistingClips { command, .. } => {
                self.conflict_for_command(project, command)
            }
            Request::CutClips(clips)
            | Request::PasteOverClips(clips)
            | Request::GroupClips { clips, .. } => clips
                .iter()
                .any(|id| self.locks_clip(*id))
                .then_some(BOUNCE_LOCKED_CLIP_ERROR),
            Request::GroupTimeRange {
                range,
                mode: hex_project::TimeRangeGrouping::LoopDuplicate { .. },
                ..
            } => self.conflict_for_loop_range(range),
            Request::CutTimeRange(range)
            | Request::PasteTimeRangeInto(range)
            | Request::GroupTimeRange { range, .. } => self
                .overlaps_time_range(project, range)
                .then_some(BOUNCE_LOCKED_RANGE_ERROR),
            Request::PasteTimeRange { track, frame }
            | Request::PasteInPlace { track, frame, .. }
            | Request::InsertTimeRange { track, frame } => self
                .track_has_span_at_or_after(*track, *frame)
                .then(|| self.track_error(*track)),
            Request::PaintMidiClip(intent) => {
                let end = hex_project::BeatTime::from_raw(
                    intent.start.raw().saturating_add(intent.length.raw()),
                );
                let span = project
                    .tempo_map()
                    .beat_to_frame(intent.start)
                    .ok()
                    .zip(project.tempo_map().beat_to_frame(end).ok());
                match span {
                    Some((start, end)) if self.overlaps_track_span(intent.track, start, end) => {
                        Some(self.track_error(intent.track))
                    }
                    None if self.whole_tracks.contains(&intent.track) => {
                        Some(BOUNCE_LOCKED_TRACK_ERROR)
                    }
                    _ => None,
                }
            }
            Request::NormalizeAudio { targets, .. } => targets
                .iter()
                .any(|target| self.locks_clip(target.clip))
                .then_some(BOUNCE_LOCKED_CLIP_ERROR),
            Request::ConvertClip { clip, .. } | Request::GroupAudioEvents { clip, .. } => {
                self.locks_clip(*clip).then_some(BOUNCE_LOCKED_CLIP_ERROR)
            }
            Request::RemoveClipSilence { clips, .. } => clips
                .iter()
                .any(|id| self.locks_clip(*id))
                .then_some(BOUNCE_LOCKED_CLIP_ERROR),
            Request::ImportToTrack { track, start, .. }
            | Request::ImportToTrackWithOverwrite { track, start, .. } => self
                .track_has_span_at_or_after(*track, *start)
                .then(|| self.track_error(*track)),
            Request::TrackClipboard { action, .. } => match action {
                hex_session::service::TrackClipboardAction::Cut(tracks)
                    if tracks
                        .ids()
                        .iter()
                        .any(|id| self.locks_track_structurally(*id)) =>
                {
                    Some(BOUNCE_LOCKED_TRACK_ERROR)
                }
                _ => None,
            },
            Request::AddNativeDevice { track, .. }
            | Request::LoadTrackCatalogDevice { track, .. } => self
                .whole_tracks
                .contains(track)
                .then_some(BOUNCE_LOCKED_TRACK_ERROR),
            Request::DropNativeDevice { track, .. } => self
                .whole_tracks
                .contains(track)
                .then_some(BOUNCE_LOCKED_TRACK_ERROR),
            Request::ReplaceNativeDevice { device, .. } => device_owner_track(project, *device)
                .is_some_and(|track| self.whole_tracks.contains(&track))
                .then_some(BOUNCE_LOCKED_TRACK_ERROR),
            Request::MoveTrackDevices {
                source,
                destination,
                ..
            } => (self.whole_tracks.contains(source) || self.whole_tracks.contains(destination))
                .then_some(BOUNCE_LOCKED_TRACK_ERROR),
            Request::InsertPluginEffect(intent) => match intent.destination {
                hex_session::service::PluginEffectDestination::Track(track)
                | hex_session::service::PluginEffectDestination::TrackOut(track)
                | hex_session::service::PluginEffectDestination::ReplaceTrackEffect {
                    track, ..
                }
                | hex_session::service::PluginEffectDestination::Instrument(track)
                | hex_session::service::PluginEffectDestination::NewDrumPad {
                    rack: track, ..
                }
                | hex_session::service::PluginEffectDestination::ReplaceInstrument {
                    track, ..
                } if self.whole_tracks.contains(&track) => Some(BOUNCE_LOCKED_TRACK_ERROR),
                _ => None,
            },
            _ => None,
        }
    }

    pub(in crate::editor) fn conflict_for_command(
        &self,
        project: &Project,
        command: &Command,
    ) -> Option<&'static str> {
        match command {
            Command::Clip(clip_cmd) => self.conflict_for_clip_command(project, clip_cmd),
            Command::Midi(midi_cmd) => self.conflict_for_midi_command(project, midi_cmd),
            Command::Track(track_cmd) => self.conflict_for_track_command(project, track_cmd),
            Command::Automation(auto_cmd) => match auto_cmd.as_ref() {
                hex_project::AutomationCommand::WithLockedAutomation(inner) => {
                    self.conflict_for_command(project, inner)
                }
                _ => None,
            },
            Command::Section(_) => Some(BOUNCE_LOCKED_TIMELINE_ERROR),
            Command::Device(dev_cmd) => self.conflict_for_device_command(project, dev_cmd),
            _ => None,
        }
    }

    fn conflict_for_clip_command(
        &self,
        project: &Project,
        command: &ClipCommand,
    ) -> Option<&'static str> {
        match command {
            ClipCommand::PaintClipDynamics { audio, velocities } => audio
                .iter()
                .map(|p| p.0)
                .chain(velocities.iter().map(|p| p.0))
                .any(|id| self.locks_clip(id))
                .then_some(BOUNCE_LOCKED_CLIP_ERROR),
            ClipCommand::RemoveClip(id)
            | ClipCommand::TrimClipEdge { clip: id, .. }
            | ClipCommand::TrimClipFadeEdge { clip: id, .. }
            | ClipCommand::TrimClip { clip: id, .. }
            | ClipCommand::SplitClip { clip: id, .. }
            | ClipCommand::SplitWithAutoFade {
                target: hex_project::SplitTarget::Clip { clip: id, .. },
                ..
            }
            | ClipCommand::SetClipActive { clip: id, .. }
            | ClipCommand::RenameClip { clip: id, .. }
            | ClipCommand::SetClipFlavor { clip: id, .. }
            | ClipCommand::SetClipFades { clip: id, .. }
            | ClipCommand::SetClipFadeEnvelope { clip: id, .. }
            | ClipCommand::SetAudioClipGain { clip: id, .. }
            | ClipCommand::SetAudioClipPitch { clip: id, .. }
            | ClipCommand::SetAudioClipMusical { clip: id, .. }
            | ClipCommand::ApplyAudioBeatGrid { clip: id, .. }
            | ClipCommand::SetAudioClipSampleBpm { clip: id, .. }
            | ClipCommand::StretchAudioClipEdge { clip: id, .. }
            | ClipCommand::ResizeAudioClipView { clip: id, .. }
            | ClipCommand::SetAudioClipWarp { clip: id, .. }
            | ClipCommand::SetAudioClipSourceGain { clip: id, .. }
            | ClipCommand::SetClipLooping { clip: id, .. }
            | ClipCommand::SetClipSourcePhase { clip: id, .. }
            | ClipCommand::NudgeClip { clip: id, .. }
            | ClipCommand::TrimClipEndBy { clip: id, .. }
            | ClipCommand::EditAudioEvents { clip: id, .. }
            | ClipCommand::GroupAudioEventRange { clip: id, .. }
            | ClipCommand::CreateAudioEventFades { clip: id, .. }
            | ClipCommand::ConvertAudioClipToMidi(id)
            | ClipCommand::ConvertMidiClipToAudio { clip: id, .. }
            | ClipCommand::ApplyClipSettingsToAliases(id)
            | ClipCommand::MoveClipWithChain { clip: id, .. }
            | ClipCommand::MoveClipToNewTrack { clip: id, .. } => {
                self.locks_clip(*id).then_some(BOUNCE_LOCKED_CLIP_ERROR)
            }
            ClipCommand::MoveClip { clip, track, start }
            | ClipCommand::MoveClipWithOverwrite { clip, track, start } => {
                if self.locks_clip(*clip) {
                    Some(BOUNCE_LOCKED_CLIP_ERROR)
                } else {
                    self.conflict_for_move_destination(project, *clip, *track, *start)
                }
            }
            ClipCommand::CopyClipTo { clip, track, start } => {
                self.conflict_for_move_destination(project, *clip, *track, *start)
            }
            ClipCommand::MoveClipsWithOverwrite {
                clips, track, copy, ..
            } => {
                if !copy && clips.iter().any(|id| self.locks_clip(*id)) {
                    Some(BOUNCE_LOCKED_CLIP_ERROR)
                } else if self.whole_tracks.contains(track) || self.owner_tracks.contains(track) {
                    Some(self.track_error(*track))
                } else {
                    None
                }
            }
            ClipCommand::MoveClipsToNewTracks { clips, copy, .. } => (!copy
                && clips.iter().any(|id| self.locks_clip(*id)))
            .then_some(BOUNCE_LOCKED_CLIP_ERROR),
            ClipCommand::DuplicateAliasClipsAt { track, .. } => self
                .whole_tracks
                .contains(track)
                .then_some(BOUNCE_LOCKED_TRACK_ERROR),
            ClipCommand::PasteOverClips { clips, .. }
            | ClipCommand::EditClips { clips, .. }
            | ClipCommand::MakeClipsUnique(clips)
            | ClipCommand::GroupClips(clips)
            | ClipCommand::FadeUnfadedClips { clips, .. }
            | ClipCommand::ReverseClips(clips) => clips
                .iter()
                .any(|id| self.locks_clip(*id))
                .then_some(BOUNCE_LOCKED_CLIP_ERROR),
            ClipCommand::SplitWithoutShortPieces(split) => {
                self.conflict_for_command(project, split)
            }
            ClipCommand::RemoveClipSilence { clips, .. } => clips
                .iter()
                .any(|plan| self.locks_clip(plan.clip))
                .then_some(BOUNCE_LOCKED_CLIP_ERROR),
            ClipCommand::LoopTimeRange { range, .. } => self.conflict_for_loop_range(range),
            ClipCommand::DeleteTimeRange { range }
            | ClipCommand::SetTimeRangeActive { range, .. }
            | ClipCommand::RegroupAudioLoop(range)
            | ClipCommand::GroupTimeRange(range)
            | ClipCommand::GroupTimeRangeOrCreate(range)
            | ClipCommand::ReverseTimeRange { range }
            | ClipCommand::SplitTimeRange { range }
            | ClipCommand::SplitWithAutoFade {
                target: hex_project::SplitTarget::Range(range),
                ..
            }
            | ClipCommand::CreateArrangementFades { range }
            | ClipCommand::MoveTimeRangeToNewTracks { range, .. } => self
                .overlaps_time_range(project, range)
                .then_some(BOUNCE_LOCKED_RANGE_ERROR),
            ClipCommand::MoveTimeRange {
                range,
                track,
                frame,
            } => {
                if self.overlaps_time_range(project, range) {
                    Some(BOUNCE_LOCKED_RANGE_ERROR)
                } else {
                    let dest_end = frame.saturating_add(range.end().saturating_sub(range.start()));
                    self.overlaps_track_span(*track, *frame, dest_end)
                        .then(|| self.track_error(*track))
                }
            }
            ClipCommand::CopyTimeRangeTo {
                range,
                track,
                frame,
            } => {
                let dest_end = frame.saturating_add(range.end().saturating_sub(range.start()));
                self.overlaps_track_span(*track, *frame, dest_end)
                    .then(|| self.track_error(*track))
            }
            ClipCommand::PasteClipsInto { target, .. }
            | ClipCommand::PasteTimeRangeInto { target, .. } => self
                .overlaps_time_range(project, target)
                .then_some(BOUNCE_LOCKED_RANGE_ERROR),
            ClipCommand::PasteTimeRange { track, frame, .. }
            | ClipCommand::PasteTimeRangeOnSourceTracks { track, frame, .. }
            | ClipCommand::PasteClips { track, frame, .. }
            | ClipCommand::InsertTimeRange { track, frame, .. }
            | ClipCommand::InsertTimeRangeOnSourceTracks { track, frame, .. } => self
                .track_has_span_at_or_after(*track, *frame)
                .then(|| self.track_error(*track)),
            ClipCommand::SplitTracksAtFrame { tracks, frame }
            | ClipCommand::SplitWithAutoFade {
                target: hex_project::SplitTarget::Tracks { tracks, frame },
                ..
            } => tracks
                .iter()
                .find(|&&tid| self.track_contains_frame(tid, *frame))
                .map(|&tid| self.track_error(tid)),
            ClipCommand::PlaceClip {
                track,
                start,
                duration,
                ..
            } => self
                .overlaps_track_span(*track, *start, start.saturating_add(*duration))
                .then(|| self.track_error(*track)),
            ClipCommand::PlaceConsolePerformance(takes) => takes
                .iter()
                .find(|take| self.overlaps_track_span(take.track, take.start, take.end))
                .map(|take| self.track_error(take.track)),
            ClipCommand::ImportPreparedAudioClip {
                track,
                start,
                playback_frames,
                ..
            }
            | ClipCommand::ImportPreparedAudioClipWithOverwrite {
                track,
                start,
                playback_frames,
                ..
            } => self
                .overlaps_track_span(*track, *start, start.saturating_add(*playback_frames))
                .then(|| self.track_error(*track)),
            ClipCommand::ClearMutedClips { tracks, .. } => tracks
                .ids()
                .iter()
                .any(|id| self.locks_track_structurally(*id))
                .then_some(BOUNCE_LOCKED_TRACK_ERROR),
            ClipCommand::RemoveAsset(asset) => self
                .locks_asset(project, *asset)
                .then_some(BOUNCE_LOCKED_CLIP_ERROR),
            _ => None,
        }
    }

    fn conflict_for_midi_command(
        &self,
        project: &Project,
        command: &MidiCommand,
    ) -> Option<&'static str> {
        match command {
            MidiCommand::RemoveMidiClip(id)
            | MidiCommand::ExtendMidiClipWithNotes { clip: id, .. }
            | MidiCommand::ExtendMidiClipWithExpressiveNotes { clip: id, .. }
            | MidiCommand::TrimMidiClipEdge { clip: id, .. }
            | MidiCommand::StretchMidiClipEdge { clip: id, .. }
            | MidiCommand::SplitMidiClip { clip: id, .. }
            | MidiCommand::SetMidiClipSource { clip: id, .. }
            | MidiCommand::ResizeMidiClipView { clip: id, .. }
            | MidiCommand::ReplaceMidiClipVolume { clip: id, .. }
            | MidiCommand::SetMidiClipGain { clip: id, .. }
            | MidiCommand::SetMidiExpressionLane { clip: id, .. }
            | MidiCommand::SetMidiNoteExpression { clip: id, .. }
            | MidiCommand::AddMidiNote { clip: id, .. }
            | MidiCommand::AddMidiNotes { clip: id, .. }
            | MidiCommand::AddMidiNotesWithExpression { clip: id, .. }
            | MidiCommand::SetMidiGenerator { clip: id, .. }
            | MidiCommand::BakeMidiGenerator { clip: id }
            | MidiCommand::SetMidiPatternMode { clip: id, .. }
            | MidiCommand::SetMidiPatternLength { clip: id, .. }
            | MidiCommand::EditMidiNotesWithExpression { clip: id, .. }
            | MidiCommand::EditMidiNotes { clip: id, .. }
            | MidiCommand::EditMidiNotesWithSourceExtent { clip: id, .. }
            | MidiCommand::EditMidiNotesWithSourcePrefix { clip: id, .. }
            | MidiCommand::DuplicateMidiSourceRange { clip: id, .. }
            | MidiCommand::UpdateMidiNotes { clip: id, .. }
            | MidiCommand::UpdateMidiNotesWithSourceExtent { clip: id, .. }
            | MidiCommand::UpdateMidiNotesWithSourcePrefix { clip: id, .. }
            | MidiCommand::SetMidiNotesActive { clip: id, .. }
            | MidiCommand::RemoveMidiNotes { clip: id, .. }
            | MidiCommand::MoveMidiClipToNewTrack { clip: id, .. } => {
                self.locks_clip(*id).then_some(BOUNCE_LOCKED_CLIP_ERROR)
            }
            MidiCommand::MoveMidiClip { clip, track, start }
            | MidiCommand::MoveMidiClipWithOverwrite { clip, track, start } => {
                if self.locks_clip(*clip) {
                    Some(BOUNCE_LOCKED_CLIP_ERROR)
                } else {
                    let frame = project.tempo_map().beat_to_frame(*start).unwrap_or(0);
                    self.conflict_for_move_destination(project, *clip, *track, frame)
                }
            }
            MidiCommand::CopyMidiClipTo { clip, track, start } => {
                let frame = project.tempo_map().beat_to_frame(*start).unwrap_or(0);
                self.conflict_for_move_destination(project, *clip, *track, frame)
            }
            MidiCommand::UpdateMidiNote { note, .. } | MidiCommand::RemoveMidiNote(note) => self
                .locks_midi_note(project, *note)
                .then_some(BOUNCE_LOCKED_CLIP_ERROR),
            MidiCommand::PlaceMidiClip {
                track,
                start,
                length,
            }
            | MidiCommand::PlaceMidiClipWithOverwrite {
                track,
                start,
                length,
            }
            | MidiCommand::PlaceMidiClipWithNotes {
                track,
                start,
                length,
                ..
            }
            | MidiCommand::PlaceMidiClipWithExpressiveNotes {
                track,
                start,
                length,
                ..
            }
            | MidiCommand::PlaceMidiClipWithSourceWindow {
                track,
                start,
                length,
                ..
            } => {
                let end_beat =
                    hex_project::BeatTime::from_raw(start.raw().saturating_add(length.raw()));
                let span = project
                    .tempo_map()
                    .beat_to_frame(*start)
                    .ok()
                    .zip(project.tempo_map().beat_to_frame(end_beat).ok());
                match span {
                    Some((s, e)) if self.overlaps_track_span(*track, s, e) => {
                        Some(self.track_error(*track))
                    }
                    None if self.whole_tracks.contains(track) => Some(BOUNCE_LOCKED_TRACK_ERROR),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn conflict_for_track_command(
        &self,
        project: &Project,
        command: &TrackCommand,
    ) -> Option<&'static str> {
        match command {
            TrackCommand::WithAutoGroupColor(inner) => self.conflict_for_command(project, inner),
            TrackCommand::RetrospectiveCapture { commands, .. } => commands
                .iter()
                .find_map(|command| self.conflict_for_command(project, command)),
            TrackCommand::RemoveTrack(track)
            | TrackCommand::FreezeTrack { track, .. }
            | TrackCommand::FreezeTrackWithAsset { track, .. }
            | TrackCommand::UnfreezeTrack { track } => self
                .locks_track_structurally(*track)
                .then_some(BOUNCE_LOCKED_TRACK_ERROR),
            TrackCommand::RemoveTracks(tracks) => tracks
                .iter()
                .any(|id| self.locks_track_structurally(*id))
                .then_some(BOUNCE_LOCKED_TRACK_ERROR),
            TrackCommand::UngroupTrack(track) => self
                .whole_tracks
                .contains(track)
                .then_some(BOUNCE_LOCKED_TRACK_ERROR),
            TrackCommand::SetProjectTempo { .. } | TrackCommand::SetTempoPoint { .. } => {
                Some(BOUNCE_LOCKED_TIMELINE_ERROR)
            }
            _ => None,
        }
    }

    fn conflict_for_device_command(
        &self,
        project: &Project,
        command: &hex_project::DeviceCommand,
    ) -> Option<&'static str> {
        if self.whole_tracks.is_empty() {
            return None;
        }
        let target_track = match command {
            hex_project::DeviceCommand::InsertInstrument { track, .. }
            | hex_project::DeviceCommand::LoadInstrument { track, .. }
            | hex_project::DeviceCommand::RemoveInstrument { track }
            | hex_project::DeviceCommand::ReplaceTrackInstrument { track, .. }
            | hex_project::DeviceCommand::InsertDevice { track, .. }
            | hex_project::DeviceCommand::ReplaceTrackDevice { track, .. }
            | hex_project::DeviceCommand::InsertMidiProcessor { track, .. }
            | hex_project::DeviceCommand::RemoveMidiProcessor { track }
            | hex_project::DeviceCommand::ReplaceTrackMidiProcessor { track, .. } => Some(*track),
            hex_project::DeviceCommand::MoveDevice { device, track, .. }
            | hex_project::DeviceCommand::MoveTrackDevice { device, track, .. } => {
                if self.whole_tracks.contains(track) {
                    return Some(BOUNCE_LOCKED_TRACK_ERROR);
                }
                device_owner_track(project, *device)
            }
            hex_project::DeviceCommand::MoveTrackDevices {
                source,
                destination,
                ..
            } => {
                if self.whole_tracks.contains(source) || self.whole_tracks.contains(destination) {
                    return Some(BOUNCE_LOCKED_TRACK_ERROR);
                }
                None
            }
            hex_project::DeviceCommand::RecallTrackSound { track, .. }
            | hex_project::DeviceCommand::CaptureTrackSound { track, .. } => Some(*track),
            hex_project::DeviceCommand::ReorderDevices { owner, .. }
            | hex_project::DeviceCommand::InsertDeviceInSection { owner, .. }
            | hex_project::DeviceCommand::ReorderDevicesInSection { owner, .. }
            | hex_project::DeviceCommand::PasteDevicesInSection { owner, .. }
            | hex_project::DeviceCommand::RemoveDevices { owner, .. }
            | hex_project::DeviceCommand::PasteDevices { owner, .. } => match owner {
                hex_project::DeviceChainOwner::Track(track) => Some(*track),
                _ => None,
            },
            hex_project::DeviceCommand::SetDevicesBypass { devices, .. } => {
                return devices
                    .iter()
                    .filter_map(|device| device_owner_track(project, *device))
                    .any(|track| self.whole_tracks.contains(&track))
                    .then_some(BOUNCE_LOCKED_TRACK_ERROR);
            }
            hex_project::DeviceCommand::RemoveDevice(device)
            | hex_project::DeviceCommand::ReplaceDeviceState { device, .. }
            | hex_project::DeviceCommand::ReplaceDeviceStateWithIdentityReservation {
                device,
                ..
            }
            | hex_project::DeviceCommand::ManualDeviceEdit { device, .. }
            | hex_project::DeviceCommand::SetDeviceBypass { device, .. }
            | hex_project::DeviceCommand::ToggleDeviceBypass { device }
            | hex_project::DeviceCommand::CompareDevice { device, .. }
            | hex_project::DeviceCommand::ReplaceDeviceComparison { device, .. }
            | hex_project::DeviceCommand::ReplaceDeviceModulation { device, .. }
            | hex_project::DeviceCommand::ReparentDevice { device, .. } => {
                device_owner_track(project, *device)
            }
            hex_project::DeviceCommand::GroupDevices { selected, .. } => selected
                .ids()
                .first()
                .and_then(|id| device_owner_track(project, *id)),
            hex_project::DeviceCommand::InsertNestedDevice { parent, .. } => {
                device_owner_track(project, *parent)
            }
            _ => None,
        };
        target_track
            .is_some_and(|track| self.whole_tracks.contains(&track))
            .then_some(BOUNCE_LOCKED_TRACK_ERROR)
    }
}

fn device_owner_track(project: &Project, device: hex_project::DeviceId) -> Option<TrackId> {
    match project.device_location(device)?.owner {
        hex_project::DeviceOwner::Track(track) => Some(track),
        _ => None,
    }
}

pub(in crate::editor) fn clip_track_and_span(
    project: &Project,
    clip_id: ClipId,
) -> Option<(TrackId, u64, u64)> {
    for track in project.tracks() {
        if let Some(clip) = track.clips().iter().find(|c| c.id() == clip_id) {
            return Some((
                track.id(),
                clip.start(),
                clip.start().saturating_add(clip.duration()),
            ));
        }
        if let Some(clip) = track.midi_clips().iter().find(|c| c.id() == clip_id) {
            let (start, end) = midi_clip_frame_span(project, clip)?;
            return Some((track.id(), start, end));
        }
    }
    None
}

pub(in crate::editor) fn midi_clip_frame_span(
    project: &Project,
    clip: &hex_project::MidiClip,
) -> Option<(u64, u64)> {
    let start = project.tempo_map().beat_to_frame(clip.start()).ok()?;
    let end_beat =
        hex_project::BeatTime::from_raw(clip.start().raw().saturating_add(clip.length().raw()));
    let end = project.tempo_map().beat_to_frame(end_beat).ok()?;
    Some((start, end))
}

fn intervals_overlap(a_start: u64, a_end: u64, b_start: u64, b_end: u64) -> bool {
    a_start < b_end && b_start < a_end
}

impl EditorView {
    pub(in crate::editor) fn active_bounce_lock(&self) -> Option<&BounceLock> {
        self.persistence.bounce_control.as_ref()?;
        self.persistence
            .bounce_lock
            .as_ref()
            .filter(|lock| lock.project_generation == self.project_generation)
    }

    pub(in crate::editor) fn is_clip_locked_by_bounce(&self, clip_id: ClipId) -> bool {
        self.active_bounce_lock()
            .is_some_and(|lock| lock.locks_clip(clip_id))
    }

    pub(in crate::editor) fn is_time_range_locked_by_bounce(&self, range: &TimeRange) -> bool {
        let Some(lock) = self.active_bounce_lock() else {
            return false;
        };
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        lock.overlaps_time_range(&state.project, range)
    }

    pub(in crate::editor) fn bounce_lock_conflict(
        &self,
        request: &Request,
    ) -> Option<&'static str> {
        let lock = self.active_bounce_lock()?;
        let state = self.state.as_ref()?;
        lock.conflict_for_request(&state.project, request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_project::{BeatTime, Editor};

    fn two_track_midi_project() -> (Project, TrackId, TrackId, ClipId, ClipId) {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        editor
            .execute(Command::from(TrackCommand::AddTrack {
                name: "track 1".into(),
            }))
            .unwrap();
        editor
            .execute(Command::from(TrackCommand::AddTrack {
                name: "track 2".into(),
            }))
            .unwrap();
        let t0 = editor.project().tracks()[0].id();
        let t1 = editor.project().tracks()[1].id();
        editor
            .execute(Command::from(MidiCommand::PlaceMidiClip {
                track: t0,
                start: BeatTime::from_quarters(0).unwrap(),
                length: BeatTime::from_quarters(4).unwrap(),
            }))
            .unwrap();
        editor
            .execute(Command::from(MidiCommand::PlaceMidiClip {
                track: t1,
                start: BeatTime::from_quarters(0).unwrap(),
                length: BeatTime::from_quarters(4).unwrap(),
            }))
            .unwrap();
        let c0 = editor.project().track(t0).unwrap().midi_clips()[0].id();
        let c1 = editor.project().track(t1).unwrap().midi_clips()[0].id();
        (editor.project().clone(), t0, t1, c0, c1)
    }

    #[test]
    fn clip_bounce_lock_blocks_bouncing_clip_and_owner_track_but_allows_other_clip() {
        let (project, t0, t1, c0, c1) = two_track_midi_project();
        let target = BounceTarget::Clips(vec![c0]);
        let plan = project.plan_arrangement_bounce(&target, false).unwrap();
        let lock = BounceLock::from_plan(1, &project, &target, false, &plan);

        assert!(lock.locks_clip(c0));
        assert!(!lock.locks_clip(c1));
        assert!(lock.locks_track_structurally(t0));
        assert!(!lock.locks_track_structurally(t1));

        // A locked member anywhere in a normalization batch refuses it all.
        let normalize = |clips: &[ClipId]| Request::NormalizeAudio {
            project_generation: 1,
            revision: 0,
            targets: clips
                .iter()
                .map(|&clip| hex_project::NormalizeTarget { clip, event: None })
                .collect(),
        };
        assert_eq!(
            lock.conflict_for_request(&project, &normalize(&[c1, c0])),
            Some(BOUNCE_LOCKED_CLIP_ERROR)
        );
        assert_eq!(lock.conflict_for_request(&project, &normalize(&[c1])), None);

        // Removing or modifying the bouncing clip is blocked.
        assert_eq!(
            lock.conflict_for_request(
                &project,
                &Request::MoveExistingClips {
                    project_generation: 1,
                    revision: 0,
                    command: Command::from(ClipCommand::MoveClipWithChain {
                        clip: c0,
                        source: t0,
                        before_track: None,
                        position: hex_project::ClipGroupPosition::Midi(hex_project::BeatTime::ZERO),
                        setup: None
                    })
                }
            ),
            Some(BOUNCE_LOCKED_CLIP_ERROR)
        );
        assert_eq!(
            lock.conflict_for_request(
                &project,
                &Request::Edit(Command::from(MidiCommand::RemoveMidiClip(c0)))
            ),
            Some(BOUNCE_LOCKED_CLIP_ERROR)
        );
        assert_eq!(
            lock.conflict_for_request(
                &project,
                &Request::Edit(Command::from(ClipCommand::RenameClip {
                    clip: c0,
                    name: "renamed".into(),
                }))
            ),
            Some(BOUNCE_LOCKED_CLIP_ERROR)
        );
        // Removing the track hosting the bouncing clip is blocked.
        assert_eq!(
            lock.conflict_for_request(
                &project,
                &Request::Edit(Command::from(TrackCommand::RemoveTrack(t0)))
            ),
            Some(BOUNCE_LOCKED_TRACK_ERROR)
        );
        // Dropping another clip onto the bouncing clip's span is blocked.
        assert_eq!(
            lock.conflict_for_request(
                &project,
                &Request::Edit(Command::from(MidiCommand::MoveMidiClip {
                    clip: c1,
                    track: t0,
                    start: BeatTime::from_quarters(0).unwrap(),
                }))
            ),
            Some(BOUNCE_LOCKED_CLIP_ERROR)
        );
        // Undo/Redo and triggering another bounce are blocked.
        assert_eq!(
            lock.conflict_for_request(&project, &Request::Undo),
            Some(BOUNCE_LOCKED_HISTORY_ERROR)
        );
        // Unrelated edits on an uninvolved clip/track are permitted by the element lock.
        assert_eq!(
            lock.conflict_for_request(
                &project,
                &Request::Edit(Command::from(ClipCommand::RenameClip {
                    clip: c1,
                    name: "other".into(),
                }))
            ),
            None
        );
    }

    #[test]
    fn time_range_bounce_lock_blocks_intersecting_clips_and_overlapping_range_edits() {
        let (project, t0, t1, c0, c1) = two_track_midi_project();
        let range = TimeRange::new(vec![t0], 0, 48_000).unwrap();
        let target = BounceTarget::Range(range.clone());
        let plan = project.plan_arrangement_bounce(&target, false).unwrap();
        let lock = BounceLock::from_plan(1, &project, &target, false, &plan);

        assert!(lock.locks_clip(c0));
        assert!(!lock.locks_clip(c1));
        assert!(lock.overlaps_time_range(&project, &range));
        let non_overlapping = TimeRange::new(vec![t1], 0, 48_000).unwrap();
        assert!(!lock.overlaps_time_range(&project, &non_overlapping));

        assert_eq!(
            lock.conflict_for_request(&project, &Request::CutTimeRange(range.clone())),
            Some(BOUNCE_LOCKED_RANGE_ERROR)
        );
        for command in [
            ClipCommand::DeleteTimeRange {
                range: range.clone(),
            },
            ClipCommand::ReverseTimeRange {
                range: range.clone(),
            },
        ] {
            assert_eq!(
                lock.conflict_for_request(&project, &Request::Edit(Command::from(command))),
                Some(BOUNCE_LOCKED_RANGE_ERROR)
            );
        }
        assert_eq!(
            lock.conflict_for_request(
                &project,
                &Request::Edit(Command::from(MidiCommand::RemoveMidiClip(c0)))
            ),
            Some(BOUNCE_LOCKED_CLIP_ERROR)
        );
        assert_eq!(
            lock.conflict_for_request(
                &project,
                &Request::Edit(
                    Command::from(ClipCommand::MoveTimeRangeToNewTracks {
                        range: range.clone(),
                        before_track: Some(t1),
                        frame: 0,
                        initial_gain: None,
                    })
                    .with_auto_group_color(true)
                    .with_locked_automation(true)
                )
            ),
            Some(BOUNCE_LOCKED_RANGE_ERROR)
        );
    }
}
