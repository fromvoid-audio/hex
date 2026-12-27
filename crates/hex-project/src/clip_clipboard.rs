//! Bounded whole-clip metadata copied on control; no PCM, selection or UI state.
use crate::{
    Asset, AssetId, BeatTime, Clip, ClipId, Created, Invalid, MAX_CLIPS, MidiClip, Project, TrackId,
};
use std::collections::BTreeSet;

/// Immutable material held by the Arrangement clipboard.
#[derive(Clone, Debug)]
pub enum ArrangementClipboard {
    Clips(std::sync::Arc<ClipClipboard>),
    Range(std::sync::Arc<crate::RangeClipboard>),
}

impl ArrangementClipboard {
    pub fn source_tracks(&self) -> &[TrackId] {
        match self {
            Self::Clips(clipboard) => clipboard.source_tracks(),
            Self::Range(clipboard) => clipboard.source_tracks(),
        }
    }

    pub fn contains_midi(&self) -> bool {
        match self {
            Self::Clips(clipboard) => clipboard.contains_midi(),
            Self::Range(clipboard) => clipboard.contains_midi(),
        }
    }
}

#[derive(Clone, Debug)]
enum Content {
    Audio(Clip),
    Midi(MidiClip),
}
#[derive(Clone, Debug)]
struct Captured {
    track: TrackId,
    /// Distance from the selection origin in the member's own time domain:
    /// frames for audio, raw beats for MIDI. MIDI spacing therefore survives
    /// tempo changes and never takes a whole-frame round trip.
    offset: u64,
    content: Content,
}
/// An immutable snapshot of complete Arrangement clips, scoped to one project.
/// It retains original clip/source domains rather than cutting a time rectangle.
#[derive(Clone, Debug)]
pub struct ClipClipboard {
    clock: ClipboardClock,
    origin_beat: BeatTime,
    tracks: Vec<TrackId>,
    clips: Vec<Captured>,
    assets: Vec<(AssetId, Asset)>,
}
impl ClipClipboard {
    /// True when the captured clips include at least one MIDI clip.
    pub fn contains_midi(&self) -> bool {
        self.clips
            .iter()
            .any(|captured| matches!(captured.content, Content::Midi(_)))
    }

    /// Original source tracks captured in this clip clipboard, in canonical order.
    pub fn source_tracks(&self) -> &[TrackId] {
        &self.tracks
    }

    /// Validate clipboard compatibility with `project` and return the finite
    /// rendered frame span `[start, start + span)` for a paste-bounce at `start`.
    pub fn bounce_span(&self, project: &Project, start: u64) -> Result<u64, Invalid> {
        if self.clips.is_empty() {
            return Err(Invalid("clip clipboard is empty"));
        }
        if self.clock.sample_rate() != project.sample_rate() {
            return Err(Invalid("clip clipboard belongs to another sample rate"));
        }
        for (id, expected) in &self.assets {
            if project.asset(*id) != Some(expected) {
                return Err(Invalid("copied media no longer matches the project"));
            }
        }
        let anchor_beat = if project.tempo_map().beat_to_frame(self.origin_beat) == Ok(start) {
            self.origin_beat
        } else {
            project.tempo_map().frame_to_beat(start)?
        };
        let mut end = start;
        for original in &self.clips {
            match &original.content {
                Content::Audio(clip) => {
                    let clip_start = start
                        .checked_add(original.offset)
                        .ok_or(Invalid("paste bounce start overflow"))?;
                    let clip_end = clip_start
                        .checked_add(clip.duration())
                        .ok_or(Invalid("paste bounce end overflow"))?;
                    end = end.max(clip_end);
                }
                Content::Midi(clip) => {
                    if project.track(original.track).is_none() {
                        return Err(Invalid(
                            "paste bounce refused · copied midi source track no longer exists",
                        ));
                    }
                    let raw_start = anchor_beat
                        .raw()
                        .checked_add(original.offset)
                        .ok_or(Invalid("paste bounce start overflow"))?;
                    let raw_end = raw_start
                        .checked_add(clip.length().raw())
                        .ok_or(Invalid("paste bounce end overflow"))?;
                    let clip_end = project
                        .tempo_map()
                        .beat_to_frame(BeatTime::from_raw(raw_end))?;
                    end = end.max(clip_end);
                }
            }
        }
        end.checked_sub(start)
            .filter(|&span| span > 0)
            .ok_or(Invalid("paste bounce span is empty"))
    }

    /// Materialize the captured clips onto their original source tracks inside
    /// an isolated bounce project at `start`. Audio clips whose original track
    /// was deleted since copy render on a fresh dry unity track.
    pub fn materialize_for_bounce(
        &self,
        isolated: &mut Project,
        start: u64,
    ) -> Result<(), Invalid> {
        let _ = self.bounce_span(isolated, start)?;
        let anchor_beat = if isolated.tempo_map().beat_to_frame(self.origin_beat) == Ok(start) {
            self.origin_beat
        } else {
            isolated.tempo_map().frame_to_beat(start)?
        };
        let mut fallback_tracks = std::collections::BTreeMap::new();
        let mut incoming = Vec::new();
        incoming
            .try_reserve_exact(self.clips.len())
            .map_err(|_| Invalid("could not reserve clipboard bounce placement"))?;
        for original in &self.clips {
            let track = if isolated.track(original.track).is_some() {
                original.track
            } else if matches!(original.content, Content::Audio(_)) {
                match fallback_tracks.get(&original.track).copied() {
                    Some(id) => id,
                    None => {
                        let track = crate::edit::new_track(
                            isolated,
                            "clipboard".into(),
                            crate::TrackKind::Ordinary,
                            None,
                        )?;
                        let id = track.id();
                        isolated.tracks.push(track);
                        fallback_tracks.insert(original.track, id);
                        id
                    }
                }
            } else {
                return Err(Invalid(
                    "paste bounce refused · copied midi source track no longer exists",
                ));
            };
            let content = match &original.content {
                Content::Audio(clip) => {
                    let mut placed = clip.clone();
                    let clip_start = start
                        .checked_add(original.offset)
                        .ok_or(Invalid("paste bounce start overflow"))?;
                    self.clock.place_audio(&mut placed, clip_start, isolated)?;
                    crate::ClipGroupContent::Audio(placed)
                }
                Content::Midi(clip) => {
                    let mut placed = clip.clone();
                    let raw = anchor_beat
                        .raw()
                        .checked_add(original.offset)
                        .ok_or(Invalid("paste bounce start overflow"))?;
                    placed.start = BeatTime::from_raw(raw);
                    crate::ClipGroupContent::Midi(placed)
                }
            };
            incoming.push(crate::ClipGroupPreview { track, content });
        }
        crate::clip_group::place_batch(isolated, incoming, &[])?;
        crate::clip_group::validate_replacement(isolated)?;
        Ok(())
    }
}
struct Prepared<'a> {
    track: TrackId,
    frame: u64,
    beat: BeatTime,
    content: &'a Content,
}
impl Project {
    /// Keep first-seen order while looking up each distinct media source once.
    pub(crate) fn capture_clip_assets(
        &self,
        clip: &Clip,
        seen: &mut std::collections::HashSet<AssetId>,
        assets: &mut Vec<(AssetId, Asset)>,
    ) -> Result<(), Invalid> {
        for id in clip.referenced_assets() {
            seen.try_reserve(1)
                .map_err(|_| Invalid("could not reserve clipboard media index"))?;
            if seen.insert(id) {
                let asset = self
                    .asset(id)
                    .ok_or(Invalid("selected media no longer exists"))?;
                assets
                    .try_reserve(1)
                    .map_err(|_| Invalid("could not reserve clipboard media"))?;
                assets.push((id, asset.clone()));
            }
        }
        Ok(())
    }

    pub fn capture_clips(&self, ids: &[ClipId]) -> Result<ClipClipboard, Invalid> {
        if ids.is_empty() || ids.len() > MAX_CLIPS {
            return Err(Invalid("clip selection exceeds clip limits"));
        }
        let selected = ids.iter().copied().collect::<BTreeSet<_>>();
        if selected.len() != ids.len() {
            return Err(Invalid("clip selection contains duplicate ids"));
        }
        let mut clipboard = ClipClipboard {
            clock: ClipboardClock::new(self, 0),
            origin_beat: BeatTime::from_raw(u64::MAX),
            tracks: Vec::new(),
            clips: Vec::new(),
            assets: Vec::new(),
        };
        clipboard
            .clips
            .try_reserve(ids.len())
            .map_err(|_| Invalid("could not reserve clip clipboard"))?;
        let mut origin = u64::MAX;
        let mut seen_assets = std::collections::HashSet::new();
        for track in self.tracks() {
            let before = clipboard.clips.len();
            for clip in track.clips().iter().filter(|c| selected.contains(&c.id())) {
                origin = origin.min(clip.start());
                clipboard.origin_beat = clipboard
                    .origin_beat
                    .min(self.tempo_map().frame_to_beat(clip.start())?);
                self.capture_clip_assets(clip, &mut seen_assets, &mut clipboard.assets)?;
                clipboard.clips.push(Captured {
                    track: track.id(),
                    offset: clip.start(),
                    content: Content::Audio(clip.clone()),
                });
            }
            for clip in track
                .midi_clips()
                .iter()
                .filter(|c| selected.contains(&c.id()))
            {
                origin = origin.min(self.tempo_map().beat_to_frame(clip.start())?);
                clipboard.origin_beat = clipboard.origin_beat.min(clip.start());
                clipboard.clips.push(Captured {
                    track: track.id(),
                    offset: clip.start().raw(),
                    content: Content::Midi(clip.clone()),
                });
            }
            if clipboard.clips.len() != before {
                clipboard.tracks.push(track.id());
            }
        }
        if clipboard.clips.len() != ids.len() {
            return Err(Invalid("selected arrangement clip no longer exists"));
        }
        for clip in &mut clipboard.clips {
            clip.offset -= match clip.content {
                Content::Audio(_) => origin,
                Content::Midi(_) => clipboard.origin_beat.raw(),
            };
        }
        Ok(clipboard)
    }
}
/// Whole clips carry absolute starts. Range fragments carry starts relative
/// to the captured rectangle. Both retain the authored musical timing.
#[derive(Clone, Debug)]
pub(crate) struct ClipboardClock {
    origin: u64,
    tempo: std::sync::Arc<crate::TempoMap>,
}

impl ClipboardClock {
    pub(crate) fn new(project: &Project, origin: u64) -> Self {
        Self {
            origin,
            tempo: project.tempo_map.clone(),
        }
    }

    pub(crate) fn sample_rate(&self) -> u32 {
        self.tempo.sample_rate()
    }

    pub(crate) fn place_audio(
        &self,
        clip: &mut Clip,
        frame: u64,
        project: &Project,
    ) -> Result<(), Invalid> {
        // Several beat positions round to the same frame. Retain the authored
        // beat only while both the frame and its original tempo map still match.
        if frame.checked_sub(self.origin) == Some(clip.start()) && self.tempo == project.tempo_map {
            clip.start = frame;
            return Ok(());
        }
        crate::audio_edit::move_clip(clip, frame, project.tempo_map())
    }
}

impl ClipClipboard {
    fn prepare(
        &self,
        project: &Project,
        target: TrackId,
        frame: u64,
    ) -> Result<Vec<Prepared<'_>>, Invalid> {
        if self.clock.sample_rate() != project.sample_rate() {
            return Err(Invalid("clip clipboard belongs to another sample rate"));
        }
        for (id, expected) in &self.assets {
            if project.asset(*id) != Some(expected) {
                return Err(Invalid("copied media no longer matches the project"));
            }
        }
        // Multiple beats can round to the same frame. Prefer the authored
        // anchor when it still projects there under the destination tempo.
        let anchor_beat = if project.tempo_map().beat_to_frame(self.origin_beat) == Ok(frame) {
            self.origin_beat
        } else {
            project.tempo_map().frame_to_beat(frame)?
        };
        let mut prepared = Vec::new();
        prepared
            .try_reserve(self.clips.len())
            .map_err(|_| Invalid("could not reserve clip paste"))?;
        let tracks = if self.tracks.len() == 1 {
            std::slice::from_ref(&target)
        } else {
            &self.tracks
        };
        for track in tracks {
            project
                .track(*track)
                .ok_or(Invalid("paste track no longer exists"))?;
        }
        for original in &self.clips {
            let track = if self.tracks.len() == 1 {
                target
            } else {
                original.track
            };
            let (beat, start) = match &original.content {
                Content::Audio(_) => {
                    let start = frame
                        .checked_add(original.offset)
                        .ok_or(Invalid("paste clip start overflow"))?;
                    (BeatTime::ZERO, start)
                }
                Content::Midi(_) => {
                    let raw = anchor_beat
                        .raw()
                        .checked_add(original.offset)
                        .ok_or(Invalid("paste clip start overflow"))?;
                    let beat = BeatTime::from_raw(raw);
                    (beat, project.tempo_map().beat_to_frame(beat)?)
                }
            };
            prepared.push(Prepared {
                track,
                frame: start,
                beat,
                content: &original.content,
            });
        }
        prepared.sort_by_key(|copy| (copy.track, copy.frame));
        Ok(prepared)
    }
}
pub(crate) fn paste(
    project: &mut Project,
    clipboard: &ClipClipboard,
    target: TrackId,
    frame: u64,
    insert: bool,
) -> Result<Created, Invalid> {
    paste_with_policy(
        project,
        clipboard,
        target,
        frame,
        insert,
        crate::time_range::AutomationPolicy::Follow,
    )
}

pub(crate) fn paste_with_policy(
    project: &mut Project,
    clipboard: &ClipClipboard,
    target: TrackId,
    frame: u64,
    insert: bool,
    policy: crate::time_range::AutomationPolicy,
) -> Result<Created, Invalid> {
    let prepared = clipboard.prepare(project, target, frame)?;
    // Plan all members together; gaps do not replace destination content.
    let mut incoming = Vec::new();
    incoming
        .try_reserve_exact(prepared.len())
        .map_err(|_| Invalid("could not reserve clipboard placement"))?;
    let mut end = frame;
    for copy in prepared {
        let content = match copy.content.clone() {
            Content::Audio(mut clip) => {
                clipboard
                    .clock
                    .place_audio(&mut clip, copy.frame, project)?;
                end = end.max(
                    clip.start()
                        .checked_add(clip.duration())
                        .ok_or(Invalid("paste clip end overflow"))?,
                );
                crate::ClipGroupContent::Audio(clip)
            }
            Content::Midi(mut clip) => {
                clip.start = copy.beat;
                let last = copy
                    .beat
                    .raw()
                    .checked_add(clip.length().raw())
                    .ok_or(Invalid("paste midi end overflow"))?;
                end = end.max(
                    project
                        .tempo_map()
                        .beat_to_frame(BeatTime::from_raw(last))?,
                );
                crate::ClipGroupContent::Midi(clip)
            }
        };
        incoming.push(crate::ClipGroupPreview {
            track: copy.track,
            content,
        });
    }
    // Ripple moves placements only, so the destination tempo and projections
    // computed above remain valid.
    if insert {
        let duration = end
            .checked_sub(frame)
            .filter(|n| *n > 0)
            .ok_or(Invalid("pasted clip span collapsed"))?;
        let tracks = if clipboard.tracks.len() == 1 {
            vec![target]
        } else {
            clipboard.tracks.clone()
        };
        crate::time_range::insert_empty_with_policy(project, tracks, frame, duration, policy)?;
    }
    let created = crate::clip_group::place_batch(project, incoming, &[])?;
    crate::clip_group::validate_replacement(project)?;
    // `first..=last` names only pasted clips: overwrite fragments (and ripple
    // splits from `insert`) take their IDs before the first pasted clip, and
    // the pasted MIDI note IDs inside the range are not clip IDs.
    Ok(match created {
        Created::Clips { first, last } if first == last => Created::Clip(first),
        other => other,
    })
}

/// Fill `target` with `clipboard`, aligning multi-track copies to their
/// original source tracks (single-track copies may paste onto any single target
/// track), extending continuous looped-only single-clip rows directly, and
/// tiling non-looping or multi-clip/gapped patterns until `target` is filled.
pub(crate) fn paste_into(
    project: &mut Project,
    clipboard: &ClipClipboard,
    target: &crate::TimeRange,
) -> Result<Created, Invalid> {
    validate_fill(project, clipboard)?;
    target.validate_canonical_subset(project)?;

    let matched = crate::time_range::match_target_tracks(&clipboard.tracks, target.tracks());
    if matched.is_empty() {
        return Ok(Created::None);
    }

    let incoming = build_fill(project, clipboard, target, &matched)?;
    let mut cuts = Vec::new();
    cuts.try_reserve_exact(matched.len())
        .map_err(|_| Invalid("could not reserve clip fill cuts"))?;
    cuts.extend(
        matched
            .iter()
            .map(|&(_, dst)| (dst, target.start(), target.end())),
    );

    let created = crate::clip_group::place_batch(project, incoming, &cuts)?;
    crate::clip_group::validate_replacement(project)?;
    Ok(match created {
        Created::Clips { first, last } if first == last => Created::Clip(first),
        other => other,
    })
}

pub(crate) fn validate_fill(project: &Project, clipboard: &ClipClipboard) -> Result<(), Invalid> {
    if clipboard.clock.sample_rate() != project.sample_rate() {
        return Err(Invalid("clip clipboard belongs to another sample rate"));
    }
    for (id, expected) in &clipboard.assets {
        if project.asset(*id) != Some(expected) {
            return Err(Invalid("copied media no longer matches the project"));
        }
    }
    Ok(())
}

pub(crate) fn build_fill(
    project: &Project,
    clipboard: &ClipClipboard,
    target: &crate::TimeRange,
    matched: &[(usize, TrackId)],
) -> Result<Vec<crate::ClipGroupPreview>, Invalid> {
    let mut matched_clips: Vec<(TrackId, &Captured)> = Vec::new();
    for captured in &clipboard.clips {
        if let Some((_, dst)) = matched
            .iter()
            .find(|(row, _)| clipboard.tracks.get(*row) == Some(&captured.track))
        {
            matched_clips
                .try_reserve(1)
                .map_err(|_| Invalid("could not reserve clip fill clipboard"))?;
            matched_clips.push((*dst, captured));
        }
    }
    if matched_clips.is_empty() {
        return Ok(Vec::new());
    }

    if can_extend_clips_as_looped(project, target, &matched_clips)? {
        build_looped_clip_fill(project, clipboard, target, &matched_clips)
    } else {
        build_tiled_clip_fill(project, clipboard, target, &matched_clips)
    }
}

fn is_captured_looping(captured: &Captured) -> bool {
    match &captured.content {
        Content::Audio(clip) => crate::time_range::can_extend_looping_audio_clip(clip),
        Content::Midi(clip) => clip.looping(),
    }
}

fn can_extend_clips_as_looped(
    project: &Project,
    target: &crate::TimeRange,
    matched_clips: &[(TrackId, &Captured)],
) -> Result<bool, Invalid> {
    if matched_clips.is_empty() {
        return Ok(false);
    }
    let mut seen_tracks = BTreeSet::new();
    for &(dst, captured) in matched_clips {
        if !is_captured_looping(captured) || !seen_tracks.insert(dst) {
            return Ok(false);
        }
    }
    if matched_clips.len() == 1 {
        return Ok(true);
    }
    if matched_clips
        .iter()
        .all(|(_, c)| matches!(c.content, Content::Midi(_)))
    {
        let first = matched_clips[0].1.offset;
        return Ok(matched_clips.iter().all(|(_, c)| c.offset == first));
    }
    let anchor_beat = project.tempo_map().frame_to_beat(target.start())?;
    let mut first_start = None;
    for &(_, captured) in matched_clips {
        let start = match &captured.content {
            Content::Audio(_) => target
                .start()
                .checked_add(captured.offset)
                .ok_or(Invalid("paste clip start overflow"))?,
            Content::Midi(_) => {
                let beat = anchor_beat
                    .raw()
                    .checked_add(captured.offset)
                    .ok_or(Invalid("paste clip start overflow"))?;
                project
                    .tempo_map()
                    .beat_to_frame(BeatTime::from_raw(beat))?
            }
        };
        match first_start {
            None => first_start = Some(start),
            Some(expected) if expected != start => return Ok(false),
            Some(_) => {}
        }
    }
    Ok(true)
}

fn build_looped_clip_fill(
    project: &Project,
    clipboard: &ClipClipboard,
    target: &crate::TimeRange,
    matched_clips: &[(TrackId, &Captured)],
) -> Result<Vec<crate::ClipGroupPreview>, Invalid> {
    let mut incoming = Vec::new();
    incoming
        .try_reserve_exact(matched_clips.len())
        .map_err(|_| Invalid("could not reserve looped clip fill"))?;
    let target_start_beat = project.tempo_map().frame_to_beat(target.start())?;
    let target_end_beat = project.tempo_map().frame_to_beat(target.end())?;

    for &(dst, captured) in matched_clips {
        match &captured.content {
            Content::Audio(original) => {
                let mut clip = original.clone();
                clip.id = ClipId(0);
                clipboard
                    .clock
                    .place_audio(&mut clip, target.start(), project)?;
                let resized =
                    crate::time_range::resize_looping_audio_clip(&clip, target.end(), project)?;
                incoming.push(crate::ClipGroupPreview {
                    track: dst,
                    content: crate::ClipGroupContent::Audio(resized),
                });
            }
            Content::Midi(original) => {
                if target_end_beat <= target_start_beat {
                    return Err(Invalid("pasted midi interval collapsed"));
                }
                let mut clip = original.clone();
                clip.id = ClipId(0);
                clip.start = target_start_beat;
                let resized = crate::time_range::resize_looping_midi_clip(&clip, target_end_beat)?;
                incoming.push(crate::ClipGroupPreview {
                    track: dst,
                    content: crate::ClipGroupContent::Midi(resized),
                });
            }
        }
    }
    Ok(incoming)
}

fn build_tiled_clip_fill(
    project: &Project,
    clipboard: &ClipClipboard,
    target: &crate::TimeRange,
    matched_clips: &[(TrackId, &Captured)],
) -> Result<Vec<crate::ClipGroupPreview>, Invalid> {
    if matched_clips
        .iter()
        .all(|(_, c)| matches!(c.content, Content::Midi(_)))
    {
        return build_tiled_midi_clip_fill(project, target, matched_clips);
    }

    let anchor_beat = project.tempo_map().frame_to_beat(target.start())?;
    let mut base_entries = Vec::new();
    base_entries
        .try_reserve_exact(matched_clips.len())
        .map_err(|_| Invalid("could not reserve clip fill entries"))?;
    let mut min_base_start = u64::MAX;
    let mut max_base_end = 0_u64;

    for &(dst, captured) in matched_clips {
        match &captured.content {
            Content::Audio(clip) => {
                let start = target
                    .start()
                    .checked_add(captured.offset)
                    .ok_or(Invalid("paste clip start overflow"))?;
                let mut projected = clip.clone();
                clipboard
                    .clock
                    .place_audio(&mut projected, start, project)?;
                let end = start
                    .checked_add(projected.duration())
                    .ok_or(Invalid("paste clip end overflow"))?;
                min_base_start = min_base_start.min(start);
                max_base_end = max_base_end.max(end);
                base_entries.push((dst, captured, start, BeatTime::ZERO));
            }
            Content::Midi(clip) => {
                let beat_raw = anchor_beat
                    .raw()
                    .checked_add(captured.offset)
                    .ok_or(Invalid("paste clip start overflow"))?;
                let end_raw = beat_raw
                    .checked_add(clip.length().raw())
                    .ok_or(Invalid("paste midi end overflow"))?;
                let beat = BeatTime::from_raw(beat_raw);
                let start = project.tempo_map().beat_to_frame(beat)?;
                let end = project
                    .tempo_map()
                    .beat_to_frame(BeatTime::from_raw(end_raw))?;
                min_base_start = min_base_start.min(start);
                max_base_end = max_base_end.max(end);
                base_entries.push((dst, captured, start, beat));
            }
        }
    }

    let period_frames = max_base_end
        .checked_sub(min_base_start)
        .filter(|n| *n > 0)
        .ok_or(Invalid("pasted clip span collapsed"))?;
    let min_base_beat = project.tempo_map().frame_to_beat(min_base_start)?;
    // In a mixed fill the tempo map can move MIDI onsets out of a
    // frame tile. Only audio placements are guaranteed in advance.
    let offsets = base_entries
        .iter()
        .filter(|(_, captured, _, _)| matches!(captured.content, Content::Audio(_)))
        .map(|(_, _, start, _)| start - min_base_start);
    let count =
        crate::time_range::tile_capacity(target.end() - target.start(), period_frames, offsets)?;
    let mut incoming = Vec::new();
    incoming
        .try_reserve_exact(count)
        .map_err(|_| Invalid("could not reserve tiled clip paste"))?;
    let mut tile_start = target.start();

    while tile_start < target.end() {
        let next_tile_start = tile_start.saturating_add(period_frames).min(target.end());
        let tile_beat = project.tempo_map().frame_to_beat(tile_start)?;
        let next_tile_beat = project.tempo_map().frame_to_beat(next_tile_start)?;

        for &(dst, captured, base_start, base_beat) in &base_entries {
            match &captured.content {
                Content::Audio(original) => {
                    let rel_frame = base_start - min_base_start;
                    let clip_start = tile_start
                        .checked_add(rel_frame)
                        .ok_or(Invalid("paste clip start overflow"))?;
                    if clip_start >= next_tile_start {
                        continue;
                    }
                    if incoming.len() >= MAX_CLIPS {
                        return Err(Invalid("clip limit reached"));
                    }
                    let mut clip = original.clone();
                    clip.id = ClipId(0);
                    clipboard
                        .clock
                        .place_audio(&mut clip, clip_start, project)?;
                    let clip_end = clip
                        .start
                        .checked_add(clip.duration)
                        .ok_or(Invalid("paste clip end overflow"))?;
                    if clip_end > next_tile_start {
                        if !project.tempo_map().keep_frame_fragment(
                            clip.start,
                            next_tile_start,
                            clip.duration,
                        )? {
                            continue;
                        }
                        clip = crate::edit::split_clip_at_tempo(
                            &clip,
                            next_tile_start,
                            ClipId(0),
                            project.tempo_map(),
                        )?
                        .0;
                    }
                    incoming
                        .try_reserve(1)
                        .map_err(|_| Invalid("could not reserve tiled clip paste"))?;
                    incoming.push(crate::ClipGroupPreview {
                        track: dst,
                        content: crate::ClipGroupContent::Audio(clip),
                    });
                }
                Content::Midi(original) => {
                    let rel_beat = base_beat.raw().saturating_sub(min_base_beat.raw());
                    let clip_start_raw = tile_beat
                        .raw()
                        .checked_add(rel_beat)
                        .ok_or(Invalid("paste clip start overflow"))?;
                    if clip_start_raw >= next_tile_beat.raw() {
                        continue;
                    }
                    if incoming.len() >= MAX_CLIPS {
                        return Err(Invalid("clip limit reached"));
                    }
                    let mut clip = original.clone();
                    clip.id = ClipId(0);
                    clip.start = BeatTime::from_raw(clip_start_raw);
                    let clip_end_raw = clip_start_raw
                        .checked_add(clip.length.raw())
                        .ok_or(Invalid("paste midi end overflow"))?;
                    if clip_end_raw > next_tile_beat.raw() {
                        if !crate::clip_length::keep_beat_fragment(
                            clip_start_raw,
                            next_tile_beat.raw(),
                            original.length(),
                        ) {
                            continue;
                        }
                        crate::time_range::trim_midi_clip_edge(
                            &mut clip,
                            crate::TrimEdge::Right,
                            next_tile_beat,
                        )?;
                    }
                    incoming
                        .try_reserve(1)
                        .map_err(|_| Invalid("could not reserve tiled clip paste"))?;
                    incoming.push(crate::ClipGroupPreview {
                        track: dst,
                        content: crate::ClipGroupContent::Midi(clip),
                    });
                }
            }
        }

        let Some(next) = tile_start.checked_add(period_frames) else {
            break;
        };
        tile_start = next;
    }

    Ok(incoming)
}

fn build_tiled_midi_clip_fill(
    project: &Project,
    target: &crate::TimeRange,
    matched_clips: &[(TrackId, &Captured)],
) -> Result<Vec<crate::ClipGroupPreview>, Invalid> {
    let min_offset = matched_clips
        .iter()
        .map(|(_, c)| c.offset)
        .min()
        .unwrap_or(0);
    let mut period_beats = 0_u64;
    for &(_, captured) in matched_clips {
        if let Content::Midi(clip) = &captured.content {
            let rel = captured.offset - min_offset;
            let end = rel
                .checked_add(clip.length().raw())
                .ok_or(Invalid("paste midi end overflow"))?;
            period_beats = period_beats.max(end);
        }
    }
    if period_beats == 0 {
        return Err(Invalid("pasted clip span collapsed"));
    }

    let target_start_beat = project.tempo_map().frame_to_beat(target.start())?;
    let target_end_beat = project.tempo_map().frame_to_beat(target.end())?;
    if target_end_beat <= target_start_beat {
        return Err(Invalid("pasted midi interval collapsed"));
    }

    let count = crate::time_range::tile_capacity(
        target_end_beat.raw() - target_start_beat.raw(),
        period_beats,
        matched_clips
            .iter()
            .map(|(_, clip)| clip.offset - min_offset),
    )?;
    let mut incoming = Vec::new();
    incoming
        .try_reserve_exact(count)
        .map_err(|_| Invalid("could not reserve tiled clip paste"))?;
    let mut tile_offset = 0_u64;
    while let Some(tile_start_raw) = target_start_beat.raw().checked_add(tile_offset)
        && tile_start_raw < target_end_beat.raw()
    {
        let next_tile_beat = BeatTime::from_raw(
            tile_start_raw
                .saturating_add(period_beats)
                .min(target_end_beat.raw()),
        );
        for &(dst, captured) in matched_clips {
            let Content::Midi(original) = &captured.content else {
                continue;
            };
            let rel = captured.offset - min_offset;
            let clip_start_raw = tile_start_raw
                .checked_add(rel)
                .ok_or(Invalid("paste clip start overflow"))?;
            if clip_start_raw >= next_tile_beat.raw() {
                continue;
            }
            if incoming.len() >= MAX_CLIPS {
                return Err(Invalid("clip limit reached"));
            }
            let mut clip = original.clone();
            clip.id = ClipId(0);
            clip.start = BeatTime::from_raw(clip_start_raw);
            let clip_end_raw = clip_start_raw
                .checked_add(clip.length.raw())
                .ok_or(Invalid("paste midi end overflow"))?;
            if clip_end_raw > next_tile_beat.raw() {
                if !crate::clip_length::keep_beat_fragment(
                    clip_start_raw,
                    next_tile_beat.raw(),
                    original.length(),
                ) {
                    continue;
                }
                crate::time_range::trim_midi_clip_edge(
                    &mut clip,
                    crate::TrimEdge::Right,
                    next_tile_beat,
                )?;
            }
            incoming
                .try_reserve(1)
                .map_err(|_| Invalid("could not reserve tiled clip paste"))?;
            incoming.push(crate::ClipGroupPreview {
                track: dst,
                content: crate::ClipGroupContent::Midi(clip),
            });
        }
        let Some(next) = tile_offset.checked_add(period_beats) else {
            break;
        };
        tile_offset = next;
    }

    Ok(incoming)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Command, Editor, NoteId};
    use std::sync::Arc;
    fn beat(value: u64) -> BeatTime {
        BeatTime::from_quarters(value).unwrap()
    }
    fn fixture() -> (Editor, TrackId, TrackId, ClipId, ClipId, ClipId) {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
        let Created::Imported {
            track,
            asset,
            clip: imported,
        } = editor
            .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
                name: "source".into(),
                path: "clip.wav".into(),
                sample_rate: 48_000,
                frames: 96_000,
            }))
            .unwrap()
        else {
            panic!("import")
        };
        editor
            .execute(Command::from(crate::ClipCommand::RemoveClip(imported)))
            .unwrap();
        let Created::Clip(audio) = editor
            .execute(Command::from(crate::ClipCommand::PlaceClip {
                track,
                asset,
                start: 0,
                duration: 48_000,
                source_offset: 100,
                source_length: 12_000,
                looping: true,
            }))
            .unwrap()
        else {
            panic!("audio")
        };
        editor
            .execute(Command::from(crate::ClipCommand::SetClipSourcePhase {
                clip: audio,
                phase: 701,
            }))
            .unwrap();
        editor
            .execute(Command::from(crate::ClipCommand::SetClipFades {
                clip: audio,
                fade_in: 1000,
                fade_out: 2000,
            }))
            .unwrap();
        let Created::Clip(midi) = editor
            .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
                track,
                start: beat(4),
                length: beat(2),
            }))
            .unwrap()
        else {
            panic!("midi")
        };
        editor
            .execute(Command::from(crate::MidiCommand::SetMidiClipSource {
                clip: midi,
                source_length: beat(4),
                source_start: beat(1),
                loop_start: beat(1),
                loop_end: beat(3),
                looping: true,
                length: beat(2),
            }))
            .unwrap();
        for start in [BeatTime::ZERO, beat(1), beat(3)] {
            editor
                .execute(Command::from(crate::MidiCommand::AddMidiNote {
                    clip: midi,
                    start,
                    duration: beat(1),
                    pitch: 60,
                    channel: 0,
                    velocity: 100,
                }))
                .unwrap();
        }
        let Created::Track(target) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "target".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Clip(gap) = editor
            .execute(Command::from(crate::ClipCommand::PlaceClip {
                track: target,
                asset,
                start: 300_000,
                duration: 12_000,
                source_offset: 0,
                source_length: 12_000,
                looping: false,
            }))
            .unwrap()
        else {
            panic!("gap")
        };
        (editor, track, target, audio, midi, gap)
    }
    fn equal_audio_content(original: &Clip, copy: &Clip) {
        assert_ne!(original.id(), copy.id());
        let mut normalized = copy.clone();
        normalized.id = original.id;
        normalized.start = original.start;
        assert_eq!(&normalized, original);
    }
    fn equal_midi_content(original: &MidiClip, copy: &MidiClip) {
        assert_ne!(original.id(), copy.id());
        let mut normalized = copy.clone();
        normalized.id = original.id;
        normalized.start = original.start;
        let source = Arc::make_mut(&mut normalized.source);
        assert_eq!(source.notes.len(), original.notes().len());
        for (note, old) in source.notes.iter_mut().zip(original.notes()) {
            assert_ne!(note.id(), old.id());
            note.id = old.id();
        }
        assert_eq!(&normalized, original);
    }
    #[test]
    fn whole_copy_survives_source_removal_preserves_domains_gaps_fresh_ids_and_one_undo() {
        let (mut editor, _, target, audio, midi, gap) = fixture();
        let original_audio = editor.project().clip(audio).unwrap().clone();
        let original_midi = editor.project().midi_clip(midi).unwrap().clone();
        let gap_clip = editor.project().clip(gap).unwrap().clone();
        assert!(editor.project().capture_clips(&[]).is_err());
        assert!(editor.project().capture_clips(&[audio, audio]).is_err());
        let clipboard = Arc::new(editor.project().capture_clips(&[midi, audio]).unwrap());
        editor
            .execute(Command::from(crate::ClipCommand::RemoveClip(audio)))
            .unwrap();
        editor
            .execute(Command::from(crate::MidiCommand::RemoveMidiClip(midi)))
            .unwrap();
        let mut before = editor.project().snapshot();
        editor
            .execute(Command::from(crate::ClipCommand::PasteClips {
                clipboard: Arc::clone(&clipboard),
                track: target,
                frame: 240_000,
                insert: false,
            }))
            .unwrap();
        let destination = editor.project().track(target).unwrap();
        let copy_audio = destination
            .clips()
            .iter()
            .find(|c| c.start() == 240_000)
            .unwrap();
        let copy_midi = destination
            .midi_clips()
            .iter()
            .find(|c| c.start() == beat(14))
            .unwrap();
        equal_audio_content(&original_audio, copy_audio);
        equal_midi_content(&original_midi, copy_midi);
        assert_eq!(
            editor.project().clip(gap),
            Some(&gap_clip),
            "whole clips retain empty gaps"
        );
        let first_audio = copy_audio.id();
        let first_notes = copy_midi
            .notes()
            .iter()
            .map(|n| n.id())
            .collect::<BTreeSet<NoteId>>();
        let after = editor.project().snapshot();
        assert!(editor.undo());
        before.next_id = after.next_id;
        assert_eq!(editor.project().snapshot(), before);
        assert!(editor.redo());
        assert_eq!(editor.project().snapshot(), after);
        editor
            .execute(Command::from(crate::ClipCommand::PasteClips {
                clipboard,
                track: target,
                frame: 480_000,
                insert: false,
            }))
            .unwrap();
        let destination = editor.project().track(target).unwrap();
        let second_audio = destination
            .clips()
            .iter()
            .find(|c| c.start() == 480_000)
            .unwrap();
        let second_midi = destination
            .midi_clips()
            .iter()
            .find(|c| c.start() == beat(24))
            .unwrap();
        assert_ne!(second_audio.id(), first_audio);
        assert!(
            second_midi
                .notes()
                .iter()
                .all(|n| !first_notes.contains(&n.id()))
        );
        equal_audio_content(&original_audio, second_audio);
        equal_midi_content(&original_midi, second_midi);
    }
    #[test]
    fn disjoint_whole_members_preserve_their_gap_and_source_content() {
        let (editor, _, target, audio, midi, _) = fixture();
        let project = editor.project().clone();
        let original_audio = project.clip(audio).unwrap().clone();
        let original_midi = project.midi_clip(midi).unwrap().clone();
        let clipboard = Arc::new(project.capture_clips(&[audio, midi]).unwrap());
        let mut editor = Editor::new(project, 8).unwrap();
        editor
            .execute(Command::from(crate::ClipCommand::PasteClips {
                clipboard,
                track: target,
                frame: 240_000,
                insert: false,
            }))
            .unwrap();
        let destination = editor.project().track(target).unwrap();
        let a = destination
            .clips()
            .iter()
            .find(|c| c.start() == 240_000)
            .unwrap();
        let m = destination
            .midi_clips()
            .iter()
            .find(|c| c.start() == beat(14))
            .unwrap();
        equal_audio_content(&original_audio, a);
        equal_midi_content(&original_midi, m);
    }

    /// Copy an audio clip at frame 0 and MIDI clips at `starts`, then paste
    /// at the frame of beat 16; returns the anchor beat and pasted MIDI starts.
    fn paste_midi_spacing(tempo_change: bool, starts: &[u64]) -> (BeatTime, Vec<BeatTime>) {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        editor
            .execute(Command::from(crate::TrackCommand::SetTempoPoint {
                beat: BeatTime::ZERO,
                tempo: crate::Tempo::new(117_000_000).unwrap(),
            }))
            .unwrap();
        if tempo_change {
            editor
                .execute(Command::from(crate::TrackCommand::SetTempoPoint {
                    beat: beat(18),
                    tempo: crate::Tempo::new(61_000_000).unwrap(),
                }))
                .unwrap();
        }
        let Created::Imported { track, clip, .. } = editor
            .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
                name: "source".into(),
                path: "clip.wav".into(),
                sample_rate: 48_000,
                frames: 4_800,
            }))
            .unwrap()
        else {
            panic!("import")
        };
        let mut ids = vec![clip];
        for start in starts {
            let Created::Clip(midi) = editor
                .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
                    track,
                    start: beat(*start),
                    length: beat(1),
                }))
                .unwrap()
            else {
                panic!("midi")
            };
            ids.push(midi);
        }
        let clipboard = Arc::new(editor.project().capture_clips(&ids).unwrap());
        let Created::Track(target) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "target".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let frame = editor
            .project()
            .tempo_map()
            .beat_to_frame(beat(16))
            .unwrap();
        editor
            .execute(Command::from(crate::ClipCommand::PasteClips {
                clipboard,
                track: target,
                frame,
                insert: false,
            }))
            .unwrap();
        let project = editor.project();
        let anchor = project.tempo_map().frame_to_beat(frame).unwrap();
        let destination = project.track(target).unwrap();
        assert_eq!(destination.clips()[0].start(), frame);
        let pasted = destination.midi_clips().iter().map(|c| c.start()).collect();
        (anchor, pasted)
    }

    #[test]
    fn midi_paste_at_the_original_frame_keeps_the_authored_beat() {
        let (mut editor, _, target, _, midi, _) = fixture();
        editor
            .execute(Command::from(crate::TrackCommand::SetTempoPoint {
                beat: BeatTime::ZERO,
                tempo: crate::Tempo::new(143_000_000).unwrap(),
            }))
            .unwrap();
        let clipboard = Arc::new(editor.project().capture_clips(&[midi]).unwrap());
        let Content::Midi(original) = &clipboard.clips[0].content else {
            panic!("MIDI")
        };
        let beat = original.start();
        let frame = editor.project().tempo_map().beat_to_frame(beat).unwrap();
        assert_ne!(
            editor.project().tempo_map().frame_to_beat(frame).unwrap(),
            beat
        );
        editor
            .execute(Command::from(crate::ClipCommand::PasteClips {
                clipboard,
                track: target,
                frame,
                insert: false,
            }))
            .unwrap();
        assert!(
            editor
                .project()
                .track(target)
                .unwrap()
                .midi_clips()
                .iter()
                .any(|clip| clip.start() == beat)
        );
    }

    #[test]
    fn pasted_midi_keeps_exact_beat_offsets_at_non_integer_frame_tempo() {
        let (anchor, pasted) = paste_midi_spacing(false, &[4]);
        assert_eq!(pasted, [BeatTime::from_raw(anchor.raw() + beat(4).raw())]);
    }

    #[test]
    fn pasted_midi_keeps_beat_spacing_across_a_tempo_change() {
        let (anchor, pasted) = paste_midi_spacing(true, &[1, 5]);
        let expected = [1, 5].map(|b| BeatTime::from_raw(anchor.raw() + beat(b).raw()));
        assert_eq!(pasted, expected);
    }

    #[test]
    fn multi_track_normal_and_ripple_keep_original_track_ids_and_refuse_overflow_atomically() {
        for insert in [false, true] {
            let (mut editor, source, target, audio, midi, _) = fixture();
            let Created::Track(other) = editor
                .execute(Command::from(crate::TrackCommand::AddTrack {
                    name: "other".into(),
                }))
                .unwrap()
            else {
                panic!("track")
            };
            editor
                .execute(Command::from(crate::MidiCommand::MoveMidiClip {
                    clip: midi,
                    track: other,
                    start: beat(4),
                }))
                .unwrap();
            let clipboard = Arc::new(editor.project().capture_clips(&[audio, midi]).unwrap());
            let target_before = editor.project().track(target).unwrap().clone();
            let mut before = editor.project().snapshot();
            editor
                .execute(Command::from(crate::ClipCommand::PasteClips {
                    clipboard: Arc::clone(&clipboard),
                    track: target,
                    frame: if insert { 0 } else { 240_000 },
                    insert,
                }))
                .unwrap();
            assert_eq!(editor.project().track(target), Some(&target_before));
            assert_eq!(editor.project().track(source).unwrap().clips().len(), 2);
            assert_eq!(editor.project().track(other).unwrap().midi_clips().len(), 2);
            if insert {
                assert_eq!(editor.project().clip(audio).unwrap().start(), 144_000);
                assert_eq!(editor.project().midi_clip(midi).unwrap().start(), beat(10));
            }
            let after = editor.project().snapshot();
            assert!(
                editor
                    .execute(Command::from(crate::ClipCommand::PasteClips {
                        clipboard,
                        track: target,
                        frame: u64::MAX,
                        insert
                    }))
                    .is_err()
            );
            assert_eq!(editor.project().snapshot(), after);
            assert!(editor.undo());
            before.next_id = after.next_id;
            assert_eq!(editor.project().snapshot(), before);
            assert!(editor.redo());
            assert_eq!(editor.project().snapshot(), after);
        }
    }

    fn clips_in(project: &Project, first: ClipId, last: ClipId) -> BTreeSet<ClipId> {
        project
            .tracks()
            .iter()
            .flat_map(|t| {
                t.clips()
                    .iter()
                    .map(|c| c.id())
                    .chain(t.midi_clips().iter().map(|c| c.id()))
            })
            .filter(|id| *id >= first && *id <= last)
            .collect()
    }
    #[test]
    fn paste_reports_exactly_the_pasted_clips_and_never_overwrite_fragments() {
        let (mut editor, _, target, audio, midi, gap) = fixture();
        let several = Arc::new(editor.project().capture_clips(&[audio, midi]).unwrap());
        let Created::Clips { first, last } = editor
            .execute(Command::from(crate::ClipCommand::PasteClips {
                clipboard: several,
                track: target,
                frame: 240_000,
                insert: false,
            }))
            .unwrap()
        else {
            panic!("several pasted clips report a clip range")
        };
        let destination = editor.project().track(target).unwrap();
        let pasted = BTreeSet::from([
            destination
                .clips()
                .iter()
                .find(|c| c.start() == 240_000)
                .unwrap()
                .id(),
            destination
                .midi_clips()
                .iter()
                .find(|c| c.start() == beat(14))
                .unwrap()
                .id(),
        ]);
        assert_eq!(
            clips_in(editor.project(), first, last),
            pasted,
            "pasted note IDs inside the range are not clips"
        );

        // A ripple insert inside the gap clip splits it; that fragment is
        // born before the pasted clip and stays outside the reported result.
        let one = Arc::new(editor.project().capture_clips(&[audio]).unwrap());
        let before: BTreeSet<ClipId> = editor
            .project()
            .track(target)
            .unwrap()
            .clips()
            .iter()
            .map(|c| c.id())
            .collect();
        let Created::Clip(clip) = editor
            .execute(Command::from(crate::ClipCommand::PasteClips {
                clipboard: one,
                track: target,
                frame: 306_000,
                insert: true,
            }))
            .unwrap()
        else {
            panic!("one pasted clip reports Created::Clip")
        };
        let destination = editor.project().track(target).unwrap();
        assert_eq!(
            destination
                .clips()
                .iter()
                .find(|c| c.start() == 306_000)
                .map(|c| c.id()),
            Some(clip)
        );
        let fragments: Vec<ClipId> = destination
            .clips()
            .iter()
            .map(|c| c.id())
            .filter(|id| !before.contains(id) && *id != clip)
            .collect();
        assert!(!fragments.is_empty(), "insert split the gap clip");
        assert!(fragments.iter().all(|id| *id < clip));
        assert!(editor.project().clip(gap).is_some());
        assert_eq!(
            clips_in(editor.project(), clip, clip),
            BTreeSet::from([clip])
        );
    }
}
