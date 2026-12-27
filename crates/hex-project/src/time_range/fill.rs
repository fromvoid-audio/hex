//! Time-selection fill paste for range and clip clipboards.
//!
//! Pasting into an active target `TimeRange` aligns multi-track clipboards to
//! their original source tracks (allowing single-track clipboards to paste onto
//! any single target track), extends continuous single looped clips directly
//! across the target span, and tiles non-looping or multi-clip/gapped patterns
//! until the target selection is filled.
use super::{RangeClipboard, TimeRange, reserve};
use crate::{
    AudioViewResizeOperation, BeatTime, Clip, ClipGroupContent, ClipGroupPreview, ClipId, Created,
    Invalid, MAX_CLIPS, MidiClip, MidiOneShotBoundary, MidiViewResizeOperation, Project, TrackId,
    TrimEdge, midi_note_capacity,
};
use std::sync::Arc;

/// Resolve `(source_row_index, destination_track_id)` pairs for pasting into
/// `target_tracks`.
///
/// - A single-track source pasted into a single-track target may paste onto any
///   track (same or different).
/// - In all other cases, only tracks present in both `source_tracks` and
///   `target_tracks` receive pasted content, preserving track alignment.
///   An empty result means nothing aligns and the paste is a no-op.
pub(crate) fn match_target_tracks(
    source_tracks: &[TrackId],
    target_tracks: &[TrackId],
) -> Vec<(usize, TrackId)> {
    if source_tracks.len() == 1 && target_tracks.len() == 1 {
        return vec![(0, target_tracks[0])];
    }
    target_tracks
        .iter()
        .filter_map(|&dst| {
            source_tracks
                .iter()
                .position(|&src| src == dst)
                .map(|row| (row, dst))
        })
        .collect()
}

/// Whether an audio clip repeats across its outer Arrangement span and can be
/// resized directly to fill a target time selection as one looping clip.
pub(crate) fn can_extend_looping_audio_clip(clip: &Clip) -> bool {
    clip.repeats()
        && !clip
            .audio_edit()
            .is_some_and(|edit| edit.processing_projection.is_some() && edit.placement.is_none())
}

/// Resize an already-positioned looping audio clip so its outer end lands on
/// `target_end`, preserving its loop cycle, phase, domain, and instance fades.
pub(crate) fn resize_looping_audio_clip(
    clip: &Clip,
    target_end: u64,
    project: &Project,
) -> Result<Clip, Invalid> {
    if target_end <= clip.start {
        return Err(Invalid("loop outer end must follow clip start"));
    }
    let current_end = clip
        .start
        .checked_add(clip.duration)
        .ok_or(Invalid("audio clip end overflow"))?;
    if current_end == target_end {
        return Ok(clip.clone());
    }
    if !project
        .tempo_map()
        .keep_frame_fragment(clip.start, target_end, clip.duration)?
    {
        return Err(Invalid("loop fill would create a clip shorter than 1/128"));
    }
    let asset_frames = project
        .asset(clip.asset())
        .ok_or(Invalid("copied media no longer exists"))?
        .playback_frames();
    if clip
        .audio_edit()
        .is_some_and(|edit| edit.processing_projection.is_none())
    {
        crate::audio_edit::preview_audio_view_resize(
            clip,
            project.tempo_map(),
            asset_frames,
            AudioViewResizeOperation::OuterEnd {
                project_frame: target_end,
            },
        )
    } else {
        clip.preview_edge_trim_with_tempo(
            TrimEdge::Right,
            target_end,
            asset_frames,
            project.tempo_map(),
        )
    }
}

/// Resize an already-positioned looping MIDI clip so its outer end lands on
/// `target_end`, preserving its loop cycle, phase, content window, and notes.
pub(crate) fn resize_looping_midi_clip(
    clip: &MidiClip,
    target_end: BeatTime,
) -> Result<MidiClip, Invalid> {
    if target_end <= clip.start {
        return Err(Invalid("loop boundary must follow clip start"));
    }
    let current_end = clip
        .start
        .raw()
        .checked_add(clip.length.raw())
        .ok_or(Invalid("midi clip end overflow"))?;
    if current_end == target_end.raw() {
        return Ok(clip.clone());
    }
    if !crate::clip_length::keep_beat_fragment(clip.start.raw(), target_end.raw(), clip.length()) {
        return Err(Invalid("loop fill would create a clip shorter than 1/128"));
    }
    let next =
        clip.preview_loop_resize(MidiViewResizeOperation::RepeatOuterEnd { beat: target_end })?;
    let mut candidate = clip.clone();
    candidate.content_view = next.content_view;
    candidate.length = next.length();
    candidate.playback_offset = next.playback_offset();
    let source = Arc::make_mut(&mut candidate.source);
    if source.source_length != next.source_length() {
        source.source_length = next.source_length();
    }
    source.source_start = next.source_start();
    source.loop_start = next.loop_start();
    source.loop_end = next.loop_end();
    source.looping = true;
    source.one_shot_boundary = MidiOneShotBoundary::LoopEnd;
    Ok(candidate)
}

/// Apply a canonical left or right edge trim to a standalone `MidiClip` value.
pub(crate) fn trim_midi_clip_edge(
    clip: &mut MidiClip,
    edge: TrimEdge,
    beat: BeatTime,
) -> Result<(), Invalid> {
    let preview = clip.preview_edge_trim(edge, beat)?;
    clip.apply_edge_trim(preview)
}

/// Fill `target` with `clipboard`, tiling the captured range pattern across
/// `target.start()..target.end()` on matched tracks (or extending full-span
/// looped clips continuously when every matched clip is a full-span loop).
pub(crate) fn paste_into(
    project: &mut Project,
    clipboard: &RangeClipboard,
    target: &TimeRange,
) -> Result<Created, Invalid> {
    paste_into_with_policy(project, clipboard, target, super::AutomationPolicy::Follow)
}

pub(crate) fn paste_into_with_policy(
    project: &mut Project,
    clipboard: &RangeClipboard,
    target: &TimeRange,
    policy: super::AutomationPolicy,
) -> Result<Created, Invalid> {
    validate_range_fill(project, clipboard)?;
    target.validate_canonical_subset(project)?;

    let matched = match_target_tracks(&clipboard.source_tracks, target.tracks());
    if matched.is_empty() {
        return Ok(Created::None);
    }

    let mut cuts = Vec::new();
    reserve(&mut cuts, matched.len())?;
    cuts.extend(
        matched
            .iter()
            .map(|&(_, dst)| (dst, target.start(), target.end())),
    );

    let incoming = build_range_fill(project, clipboard, target, &matched)?;
    crate::clip_group::place_batch(project, incoming, &cuts)?;
    if policy == super::AutomationPolicy::Follow {
        super::automation::overwrite_tiled_range_automation(
            project,
            &clipboard.automation,
            &matched,
            clipboard.duration,
            target.start(),
            target.end(),
        )?;
    }
    crate::clip_group::validate_replacement(project)?;
    Ok(Created::None)
}

fn validate_range_fill(project: &Project, clipboard: &RangeClipboard) -> Result<(), Invalid> {
    if project.sample_rate() != clipboard.clock.sample_rate() {
        return Err(Invalid("time clipboard belongs to another sample rate"));
    }
    for (id, expected) in &clipboard.assets {
        if project.asset(*id) != Some(expected) {
            return Err(Invalid("copied media no longer matches the project"));
        }
    }
    if clipboard.source_tracks.len() != clipboard.rows {
        return Err(Invalid("copied source track mapping is invalid"));
    }
    Ok(())
}

fn build_range_fill(
    project: &Project,
    clipboard: &RangeClipboard,
    target: &TimeRange,
    matched: &[(usize, TrackId)],
) -> Result<Vec<ClipGroupPreview>, Invalid> {
    // Capture appends fragments in source-row order. Empty rows still cut
    // their destinations, but need no work per repetition.
    let mut rows = Vec::new();
    reserve(&mut rows, matched.len())?;
    for &(row, dst) in matched {
        let audio = &clipboard.audio;
        let midi = &clipboard.midi;
        let audio = &audio
            [audio.partition_point(|(r, _)| *r < row)..audio.partition_point(|(r, _)| *r <= row)];
        let midi =
            &midi[midi.partition_point(|f| f.row < row)..midi.partition_point(|f| f.row <= row)];
        if !audio.is_empty() || !midi.is_empty() {
            rows.push(FillRow { dst, audio, midi });
        }
    }
    if rows.is_empty() {
        Ok(Vec::new())
    } else if rows.iter().all(|row| row.full_loop(clipboard.duration)) {
        build_looped_fill(project, clipboard, target, &rows)
    } else {
        build_tiled_fill(project, clipboard, target, &rows)
    }
}

/// Plan all destinations against the same project. Keep even adjacent clips
/// separate so a cropped tile or loop never supplies the next clip's phase.
pub(crate) fn paste_over_clips(
    project: &mut Project,
    clipboard: &crate::ArrangementClipboard,
    clips: &[ClipId],
    policy: super::AutomationPolicy,
) -> Result<Created, Invalid> {
    use crate::ArrangementClipboard;
    let mut remaining = crate::clip_selection_edit::selection_ids(clips)?;
    match clipboard {
        ArrangementClipboard::Clips(c) => crate::clip_clipboard::validate_fill(project, c)?,
        ArrangementClipboard::Range(c) => validate_range_fill(project, c)?,
    }
    let mut replaced = std::collections::BTreeSet::new();
    let mut incoming = Vec::new();
    let mut automation = Vec::new();
    for track in project.tracks() {
        let matched = match_target_tracks(clipboard.source_tracks(), &[track.id()]);
        let mut fill = |id, start, end| -> Result<(), Invalid> {
            let Some(&row) = matched.first() else {
                return Ok(());
            };
            let target = TimeRange::new(vec![track.id()], start, end)?;
            let members = match clipboard {
                ArrangementClipboard::Clips(c) => {
                    crate::clip_clipboard::build_fill(project, c, &target, &matched)?
                }
                ArrangementClipboard::Range(c) => {
                    if policy == super::AutomationPolicy::Follow {
                        reserve(&mut automation, 1)?;
                        automation.push((row, start, end));
                    }
                    build_range_fill(project, c, &target, &matched)?
                }
            };
            if members.len() > MAX_CLIPS - incoming.len() {
                return Err(Invalid("clip limit reached"));
            }
            reserve(&mut incoming, members.len())?;
            incoming.extend(members);
            replaced.insert(id);
            Ok(())
        };
        for clip in track.clips() {
            if remaining.remove(&clip.id()) {
                let end = clip
                    .start()
                    .checked_add(clip.duration())
                    .ok_or(Invalid("clip end overflow"))?;
                fill(clip.id(), clip.start(), end)?;
            }
        }
        for clip in track.midi_clips() {
            if remaining.remove(&clip.id()) {
                let end = clip
                    .start()
                    .raw()
                    .checked_add(clip.length().raw())
                    .ok_or(Invalid("midi clip end overflow"))?;
                let tempo = project.tempo_map();
                fill(
                    clip.id(),
                    tempo.beat_to_frame(clip.start())?,
                    tempo.beat_to_frame(BeatTime::from_raw(end))?,
                )?;
            }
        }
    }
    if !remaining.is_empty() {
        return Err(Invalid("selected arrangement clip no longer exists"));
    }
    if replaced.is_empty() {
        return Ok(Created::None);
    }
    let created = crate::clip_group::replace_selected(project, incoming, &replaced)?;
    if let ArrangementClipboard::Range(c) = clipboard {
        for (row, start, end) in automation {
            super::automation::overwrite_tiled_range_automation(
                project,
                &c.automation,
                &[row],
                c.duration,
                start,
                end,
            )?;
        }
    }
    crate::clip_group::validate_replacement(project)?;
    Ok(match (clipboard, created) {
        (ArrangementClipboard::Range(_), _) => Created::None,
        (_, Created::Clips { first, last }) if first == last => Created::Clip(first),
        (_, other) => other,
    })
}

struct FillRow<'a> {
    dst: TrackId,
    audio: &'a [(usize, Clip)],
    midi: &'a [super::MidiFragment],
}

impl FillRow<'_> {
    fn full_loop(&self, duration: u64) -> bool {
        match (self.audio, self.midi) {
            ([(_, clip)], []) => {
                can_extend_looping_audio_clip(clip)
                    && clip.start() == 0
                    && clip.duration() == duration
            }
            ([], [fragment]) => {
                fragment.looping_clip.is_some()
                    && fragment.start == 0
                    && fragment.duration == duration
            }
            _ => false,
        }
    }
}

fn build_looped_fill(
    project: &Project,
    clipboard: &RangeClipboard,
    target: &TimeRange,
    rows: &[FillRow<'_>],
) -> Result<Vec<ClipGroupPreview>, Invalid> {
    let mut incoming = Vec::new();
    reserve(&mut incoming, rows.len())?;
    let target_start_beat = project.tempo_map().frame_to_beat(target.start())?;
    let target_end_beat = project.tempo_map().frame_to_beat(target.end())?;

    for &FillRow { dst, audio, midi } in rows {
        if let Some((_, original)) = audio.first() {
            let mut clip = original.clone();
            clip.id = ClipId(0);
            clipboard
                .clock
                .place_audio(&mut clip, target.start(), project)?;
            let resized = resize_looping_audio_clip(&clip, target.end(), project)?;
            incoming.push(ClipGroupPreview {
                track: dst,
                content: ClipGroupContent::Audio(resized),
            });
        } else if let Some(fragment) = midi.first()
            && let Some(looping_clip) = &fragment.looping_clip
        {
            if target_end_beat <= target_start_beat {
                return Err(Invalid("pasted midi interval collapsed"));
            }
            let mut clip = looping_clip.clone();
            clip.id = ClipId(0);
            clip.start = target_start_beat;
            let resized = resize_looping_midi_clip(&clip, target_end_beat)?;
            incoming.push(ClipGroupPreview {
                track: dst,
                content: ClipGroupContent::Midi(resized),
            });
        }
    }
    Ok(incoming)
}

/// Count placements whose offsets use the tile clock. A partial last tile
/// includes only onsets strictly before its end.
pub(crate) fn tile_capacity(
    span: u64,
    period: u64,
    offsets: impl Iterator<Item = u64>,
) -> Result<usize, Invalid> {
    let full = span
        .checked_div(period)
        .ok_or(Invalid("tile duration must be positive"))?;
    let tail = span % period;
    let mut count = 0_u64;
    for offset in offsets.filter(|offset| *offset < period) {
        count = count
            .saturating_add(full)
            .saturating_add(u64::from(offset < tail));
        if count > MAX_CLIPS as u64 {
            return Err(Invalid("clip limit reached"));
        }
    }
    Ok(count as usize)
}

fn build_tiled_fill(
    project: &Project,
    clipboard: &RangeClipboard,
    target: &TimeRange,
    rows: &[FillRow<'_>],
) -> Result<Vec<ClipGroupPreview>, Invalid> {
    let period = clipboard.duration;
    let offsets = rows.iter().flat_map(|row| {
        row.audio
            .iter()
            .map(|(_, clip)| clip.start())
            .chain(row.midi.iter().map(|fragment| fragment.start))
    });
    let count = tile_capacity(target.end() - target.start(), period, offsets)?;
    let mut incoming = Vec::new();
    reserve(&mut incoming, count)?;
    let mut remaining_notes = midi_note_capacity();
    let mut tile_start = target.start();

    while tile_start < target.end() {
        let next_tile_start = tile_start.saturating_add(period).min(target.end());
        let tile_limit = next_tile_start - tile_start;

        for &FillRow { dst, audio, midi } in rows {
            for (_, original) in audio {
                if original.start() >= tile_limit {
                    continue;
                }
                if incoming.len() >= MAX_CLIPS {
                    return Err(Invalid("clip limit reached"));
                }
                let clip_start = tile_start
                    .checked_add(original.start())
                    .ok_or(Invalid("paste clip start overflow"))?;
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
                reserve(&mut incoming, 1)?;
                incoming.push(ClipGroupPreview {
                    track: dst,
                    content: ClipGroupContent::Audio(clip),
                });
            }

            for fragment in midi {
                if fragment.start >= tile_limit {
                    continue;
                }
                let start_frame = tile_start
                    .checked_add(fragment.start)
                    .ok_or(Invalid("paste midi start overflow"))?;
                let span = fragment.duration.min(next_tile_start - start_frame);
                if !project.tempo_map().keep_frame_fragment(
                    start_frame,
                    start_frame + span,
                    fragment.duration,
                )? {
                    continue;
                }
                let clip = fragment.materialize(
                    project.tempo_map(),
                    start_frame,
                    span,
                    remaining_notes,
                )?;
                remaining_notes -= clip.notes().len();
                reserve(&mut incoming, 1)?;
                incoming.push(ClipGroupPreview {
                    track: dst,
                    content: ClipGroupContent::Midi(clip),
                });
            }
        }

        let Some(next) = tile_start.checked_add(period) else {
            break;
        };
        tile_start = next;
    }

    Ok(incoming)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Command, Editor};

    fn beat(quarters: u64) -> BeatTime {
        BeatTime::from_quarters(quarters).unwrap()
    }

    fn setup_three_tracks() -> (Editor, TrackId, TrackId, TrackId, crate::AssetId) {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
        let Created::Imported {
            track: t1,
            asset,
            clip,
        } = editor
            .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
                name: "t1".into(),
                path: "loop.wav".into(),
                sample_rate: 48_000,
                frames: 192_000,
            }))
            .unwrap()
        else {
            panic!("import")
        };
        editor
            .execute(Command::from(crate::ClipCommand::RemoveClip(clip)))
            .unwrap();
        let Created::Track(t2) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "t2".into(),
            }))
            .unwrap()
        else {
            panic!("t2")
        };
        let Created::Track(t3) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "t3".into(),
            }))
            .unwrap()
        else {
            panic!("t3")
        };
        (editor, t1, t2, t3, asset)
    }

    fn place_audio(
        editor: &mut Editor,
        track: TrackId,
        asset: crate::AssetId,
        start: u64,
        duration: u64,
        looping: bool,
    ) -> ClipId {
        let Created::Clip(id) = editor
            .execute(Command::from(crate::ClipCommand::PlaceClip {
                track,
                asset,
                start,
                duration,
                source_offset: 0,
                source_length: duration,
                looping,
            }))
            .unwrap()
        else {
            panic!("audio clip")
        };
        id
    }

    #[test]
    fn only_empty_rows_match_a_long_fill() {
        let (mut editor, first, second, _, asset) = setup_three_tracks();
        let retained = place_audio(&mut editor, first, asset, 0, 1, false);
        let removed = place_audio(&mut editor, second, asset, 24_000, 24_000, false);
        let range = TimeRange::new(vec![first, second], 0, 1).unwrap();
        let clipboard = Arc::new(editor.project().capture_time_range(&range).unwrap());
        editor
            .execute(Command::from(crate::ClipCommand::PasteTimeRangeInto {
                clipboard,
                target: TimeRange::new(vec![second], 24_000, 1_024_000).unwrap(),
            }))
            .unwrap();
        assert!(editor.project().clip(removed).is_none());
        assert!(editor.project().clip(retained).is_some());
        assert!(editor.undo());
        assert!(editor.project().clip(removed).is_some());
    }

    fn place_midi(
        editor: &mut Editor,
        track: TrackId,
        start: BeatTime,
        length: BeatTime,
        looping: bool,
        pitch: u8,
    ) -> ClipId {
        let Created::Clip(id) = editor
            .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
                track,
                start,
                length,
            }))
            .unwrap()
        else {
            panic!("midi clip")
        };
        if looping {
            editor
                .execute(Command::from(crate::MidiCommand::SetMidiClipSource {
                    clip: id,
                    source_length: length,
                    source_start: BeatTime::ZERO,
                    loop_start: BeatTime::ZERO,
                    loop_end: length,
                    looping: true,
                    length,
                }))
                .unwrap();
        }
        editor
            .execute(Command::from(crate::MidiCommand::AddMidiNote {
                clip: id,
                start: BeatTime::ZERO,
                duration: beat(1).min(length),
                pitch,
                channel: 0,
                velocity: 100,
            }))
            .unwrap();
        id
    }

    #[test]
    fn paste_over_clips_restarts_each_span_and_preserves_surrounding_material() {
        for range in [false, true] {
            let (mut editor, a, b, c, asset) = setup_three_tracks();
            let src = place_audio(&mut editor, a, asset, 0, 24_000, false);
            let first = place_audio(&mut editor, b, asset, 0, 36_000, false);
            let next = place_audio(&mut editor, b, asset, 36_000, 12_000, false);
            let keep = place_audio(&mut editor, b, asset, 60_000, 12_000, false);
            let unchanged = editor.project().clip(keep).unwrap().clone();
            let last = place_audio(&mut editor, b, asset, 96_000, 24_000, false);
            let midi = place_midi(&mut editor, c, beat(1), beat(2), false, 67);
            let before = editor.project().snapshot();
            let clipboard = if range {
                let time = TimeRange::new(vec![a], 0, 24_000).unwrap();
                crate::ArrangementClipboard::Range(Arc::new(
                    editor.project().capture_time_range(&time).unwrap(),
                ))
            } else {
                crate::ArrangementClipboard::Clips(Arc::new(
                    editor.project().capture_clips(&[src]).unwrap(),
                ))
            };
            let command = |clips| {
                Command::from(crate::ClipCommand::PasteOverClips {
                    clipboard: clipboard.clone(),
                    clips,
                })
            };
            assert!(editor.execute(command(vec![first, first])).is_err());
            assert_eq!(editor.project().snapshot(), before);
            editor
                .execute(command(vec![midi, last, first, next]))
                .unwrap();
            let track = editor.project().track(b).unwrap();
            let mut spans: Vec<_> = track
                .clips()
                .iter()
                .map(|clip| (clip.start(), clip.duration(), clip.source_offset()))
                .collect();
            spans.sort_unstable();
            assert_eq!(
                spans,
                [
                    (0, 24_000, 0),
                    (24_000, 12_000, 0),
                    (36_000, 12_000, 0),
                    (60_000, 12_000, 0),
                    (96_000, 24_000, 0)
                ]
            );
            assert_eq!(editor.project().clip(keep), Some(&unchanged));
            let other = editor.project().track(c).unwrap();
            assert!(other.midi_clips().is_empty());
            assert_eq!(
                other
                    .clips()
                    .iter()
                    .map(|clip| (clip.start(), clip.duration()))
                    .collect::<Vec<_>>(),
                [(24_000, 24_000), (48_000, 24_000)]
            );
            let after = editor.project().snapshot();
            assert!(editor.undo());
            let mut expected = before;
            expected.next_id = editor.project().snapshot().next_id;
            assert_eq!(editor.project().snapshot(), expected);
            assert!(editor.redo());
            assert_eq!(editor.project().snapshot(), after);
        }
    }

    #[test]
    fn non_looping_clip_tiles_to_fill_target_and_crops_final_tile() {
        let (mut editor, t1, t2, _, asset) = setup_three_tracks();
        let src = place_audio(&mut editor, t1, asset, 0, 24_000, false);
        let clipboard = Arc::new(editor.project().capture_clips(&[src]).unwrap());
        let before = editor.project().snapshot();

        // Single-track source may paste onto another single track (t2).
        // Target spans 60_000 frames: two full 24_000 tiles + one cropped 12_000 tile.
        let target = TimeRange::new(vec![t2], 48_000, 108_000).unwrap();
        let created = editor
            .execute(Command::from(crate::ClipCommand::PasteClipsInto {
                clipboard: Arc::clone(&clipboard),
                target,
            }))
            .unwrap();
        assert!(matches!(created, Created::Clips { .. }));

        let spans: Vec<(u64, u64, bool)> = editor
            .project()
            .track(t2)
            .unwrap()
            .clips()
            .iter()
            .map(|c| (c.start(), c.duration(), c.looping()))
            .collect();
        assert_eq!(
            spans,
            vec![
                (48_000, 24_000, false),
                (72_000, 24_000, false),
                (96_000, 12_000, false),
            ]
        );

        // One atomic undo restores the exact prior state.
        assert!(editor.undo());
        let mut expected = before;
        expected.next_id = editor.project().snapshot().next_id;
        assert_eq!(editor.project().snapshot(), expected);

        // Shorter target selection crops the single tile cleanly.
        let short_target = TimeRange::new(vec![t2], 48_000, 60_000).unwrap();
        editor
            .execute(Command::from(crate::ClipCommand::PasteClipsInto {
                clipboard,
                target: short_target,
            }))
            .unwrap();
        let short_spans: Vec<(u64, u64)> = editor
            .project()
            .track(t2)
            .unwrap()
            .clips()
            .iter()
            .map(|c| (c.start(), c.duration()))
            .collect();
        assert_eq!(short_spans, vec![(48_000, 12_000)]);
    }

    #[test]
    fn single_looped_audio_and_midi_clips_extend_as_single_looped_clips() {
        let (mut editor, t1, t2, _, asset) = setup_three_tracks();
        let looped_audio = place_audio(&mut editor, t1, asset, 0, 24_000, true);
        let audio_cb = Arc::new(editor.project().capture_clips(&[looped_audio]).unwrap());

        // Single looped audio clip pasted onto t2 fills 48_000..168_000 as ONE looped clip.
        let target = TimeRange::new(vec![t2], 48_000, 168_000).unwrap();
        let created = editor
            .execute(Command::from(crate::ClipCommand::PasteClipsInto {
                clipboard: Arc::clone(&audio_cb),
                target,
            }))
            .unwrap();
        assert!(matches!(created, Created::Clip(_)));
        let clips = editor.project().track(t2).unwrap().clips();
        assert_eq!(clips.len(), 1);
        assert_eq!((clips[0].start(), clips[0].duration()), (48_000, 120_000));
        assert!(clips[0].looping());
        assert_eq!(clips[0].source_length(), 24_000);

        // Single looped MIDI clip copied via RangeClipboard AND ClipClipboard extends as ONE looped clip.
        let looped_midi = place_midi(&mut editor, t1, BeatTime::ZERO, beat(2), true, 64);
        let midi_clip_cb = Arc::new(editor.project().capture_clips(&[looped_midi]).unwrap());
        // 120 BPM @ 48kHz -> 24_000 frames/beat; 2 beats = 48_000 frames.
        let midi_range = TimeRange::new(vec![t1], 0, 48_000).unwrap();
        let midi_range_cb = Arc::new(editor.project().capture_time_range(&midi_range).unwrap());

        let fill_target = TimeRange::new(vec![t2], 96_000, 288_000).unwrap();
        editor
            .execute(Command::from(crate::ClipCommand::PasteClipsInto {
                clipboard: midi_clip_cb,
                target: fill_target.clone(),
            }))
            .unwrap();
        let midi_clips = editor.project().track(t2).unwrap().midi_clips();
        assert_eq!(midi_clips.len(), 1);
        assert_eq!(midi_clips[0].start(), beat(4));
        assert_eq!(midi_clips[0].length(), beat(8));
        assert!(midi_clips[0].looping());

        // RangeClipboard full-span looped MIDI clip also fills as ONE looped clip.
        editor
            .execute(Command::from(crate::ClipCommand::PasteTimeRangeInto {
                clipboard: midi_range_cb,
                target: fill_target,
            }))
            .unwrap();
        let midi_clips = editor.project().track(t2).unwrap().midi_clips();
        assert_eq!(midi_clips.len(), 1);
        assert_eq!(midi_clips[0].start(), beat(4));
        assert_eq!(midi_clips[0].length(), beat(8));
        assert!(midi_clips[0].looping());
    }

    #[test]
    fn range_pattern_with_holes_tiles_and_clears_existing_content_in_holes() {
        let (mut editor, t1, t2, _, asset) = setup_three_tracks();
        // 1 beat clip + 1 beat hole in a 2-beat (48_000 frame) time selection, even if clip is looped.
        place_audio(&mut editor, t1, asset, 0, 24_000, true);
        let copied_range = TimeRange::new(vec![t1], 0, 48_000).unwrap();
        let clipboard = Arc::new(editor.project().capture_time_range(&copied_range).unwrap());

        // Pre-populate t2 across the target range so we verify holes clear existing audio.
        place_audio(&mut editor, t2, asset, 96_000, 120_000, false);

        // Fill 96_000..216_000 (2.5 periods: clips at 96k..120k, 144k..168k, 192k..216k).
        let target = TimeRange::new(vec![t2], 96_000, 216_000).unwrap();
        editor
            .execute(Command::from(crate::ClipCommand::PasteTimeRangeInto {
                clipboard,
                target,
            }))
            .unwrap();

        let spans: Vec<(u64, u64)> = editor
            .project()
            .track(t2)
            .unwrap()
            .clips()
            .iter()
            .map(|c| (c.start(), c.duration()))
            .collect();
        assert_eq!(
            spans,
            vec![(96_000, 24_000), (144_000, 24_000), (192_000, 24_000)]
        );
    }

    #[test]
    fn multitrack_respects_source_tracks_and_allows_single_track_subset_or_noop() {
        let (mut editor, t1, t2, t3, asset) = setup_three_tracks();
        let c1 = place_audio(&mut editor, t1, asset, 0, 24_000, false);
        let c2 = place_midi(&mut editor, t2, BeatTime::ZERO, beat(1), false, 72);
        let multi_cb = Arc::new(editor.project().capture_clips(&[c1, c2]).unwrap());

        // 1) Multi-track copied [t1, t2], pasted onto unaligned [t3]: NO-OP, no undo step.
        let before_noop = editor.project().snapshot();
        let undo_before = editor.can_undo();
        let created = editor
            .execute(Command::from(crate::ClipCommand::PasteClipsInto {
                clipboard: Arc::clone(&multi_cb),
                target: TimeRange::new(vec![t3], 48_000, 144_000).unwrap(),
            }))
            .unwrap();
        assert_eq!(created, Created::None);
        assert_eq!(editor.project().snapshot(), before_noop);
        assert_eq!(editor.can_undo(), undo_before);
        assert!(editor.project().track(t3).unwrap().clips().is_empty());

        // 2) Multi-track copied [t1, t2], pasted onto single track [t1]: fills ONLY t1 with t1's clip.
        editor
            .execute(Command::from(crate::ClipCommand::PasteClipsInto {
                clipboard: Arc::clone(&multi_cb),
                target: TimeRange::new(vec![t1], 48_000, 96_000).unwrap(),
            }))
            .unwrap();
        let t1_spans: Vec<(u64, u64)> = editor
            .project()
            .track(t1)
            .unwrap()
            .clips()
            .iter()
            .map(|c| (c.start(), c.duration()))
            .collect();
        assert_eq!(
            t1_spans,
            vec![(0, 24_000), (48_000, 24_000), (72_000, 24_000)]
        );
        assert_eq!(editor.project().track(t2).unwrap().midi_clips().len(), 1);

        // 3) Multi-track copied [t1, t2], pasted onto [t1, t2, t3]: fills t1 and t2, leaves t3 untouched.
        editor
            .execute(Command::from(crate::ClipCommand::PasteClipsInto {
                clipboard: multi_cb,
                target: TimeRange::new(vec![t1, t2, t3], 144_000, 192_000).unwrap(),
            }))
            .unwrap();
        let t1_new: Vec<(u64, u64)> = editor
            .project()
            .track(t1)
            .unwrap()
            .clips()
            .iter()
            .filter(|c| c.start() >= 144_000)
            .map(|c| (c.start(), c.duration()))
            .collect();
        assert_eq!(t1_new, vec![(144_000, 24_000), (168_000, 24_000)]);
        let t2_new: Vec<(BeatTime, BeatTime)> = editor
            .project()
            .track(t2)
            .unwrap()
            .midi_clips()
            .iter()
            .filter(|c| c.start() >= beat(6))
            .map(|c| (c.start(), c.length()))
            .collect();
        assert_eq!(t2_new, vec![(beat(6), beat(1)), (beat(7), beat(1))]);
        assert!(editor.project().track(t3).unwrap().clips().is_empty());
        assert!(editor.project().track(t3).unwrap().midi_clips().is_empty());
    }

    #[test]
    fn multitrack_looped_only_extends_each_track_and_mixed_tiles() {
        let (mut editor, t1, t2, _, asset) = setup_three_tracks();
        let a_loop = place_audio(&mut editor, t1, asset, 0, 24_000, true);
        let m_loop = place_midi(&mut editor, t2, BeatTime::ZERO, beat(1), true, 60);
        let looped_cb = Arc::new(editor.project().capture_clips(&[a_loop, m_loop]).unwrap());

        editor
            .execute(Command::from(crate::ClipCommand::PasteClipsInto {
                clipboard: looped_cb,
                target: TimeRange::new(vec![t1, t2], 48_000, 144_000).unwrap(),
            }))
            .unwrap();
        let t1_pasted: Vec<_> = editor
            .project()
            .track(t1)
            .unwrap()
            .clips()
            .iter()
            .filter(|c| c.start() >= 48_000)
            .collect();
        assert_eq!(t1_pasted.len(), 1);
        assert_eq!(
            (t1_pasted[0].start(), t1_pasted[0].duration()),
            (48_000, 96_000)
        );
        assert!(t1_pasted[0].looping());

        let t2_pasted: Vec<_> = editor
            .project()
            .track(t2)
            .unwrap()
            .midi_clips()
            .iter()
            .filter(|c| c.start() >= beat(2))
            .collect();
        assert_eq!(t2_pasted.len(), 1);
        assert_eq!(
            (t2_pasted[0].start(), t2_pasted[0].length()),
            (beat(2), beat(4))
        );
        assert!(t2_pasted[0].looping());

        // Now mix looped audio on t1 with non-looped MIDI on t2: pasting onto both tiles both.
        let m_once = place_midi(&mut editor, t2, beat(10), beat(1), false, 67);
        let a_loop2 = place_audio(&mut editor, t1, asset, 240_000, 24_000, true);
        let mixed_cb = Arc::new(editor.project().capture_clips(&[a_loop2, m_once]).unwrap());
        editor
            .execute(Command::from(crate::ClipCommand::PasteClipsInto {
                clipboard: Arc::clone(&mixed_cb),
                target: TimeRange::new(vec![t1, t2], 360_000, 408_000).unwrap(),
            }))
            .unwrap();
        let t1_mixed: Vec<(u64, u64)> = editor
            .project()
            .track(t1)
            .unwrap()
            .clips()
            .iter()
            .filter(|c| c.start() >= 360_000)
            .map(|c| (c.start(), c.duration()))
            .collect();
        assert_eq!(t1_mixed, vec![(360_000, 24_000), (384_000, 24_000)]);

        // Pasting that same mixed clipboard onto ONLY t1 (whose matched clip is 1 looped clip)
        // extends t1's clip as a single looped clip.
        editor
            .execute(Command::from(crate::ClipCommand::PasteClipsInto {
                clipboard: mixed_cb,
                target: TimeRange::new(vec![t1], 480_000, 576_000).unwrap(),
            }))
            .unwrap();
        let t1_single_loop: Vec<_> = editor
            .project()
            .track(t1)
            .unwrap()
            .clips()
            .iter()
            .filter(|c| c.start() >= 480_000)
            .collect();
        assert_eq!(t1_single_loop.len(), 1);
        assert_eq!(
            (t1_single_loop[0].start(), t1_single_loop[0].duration()),
            (480_000, 96_000)
        );
        assert!(t1_single_loop[0].looping());
    }

    #[test]
    fn single_track_copy_onto_unaligned_multitrack_target_is_noop() {
        let (mut editor, t1, t2, t3, asset) = setup_three_tracks();
        let src = place_audio(&mut editor, t1, asset, 0, 24_000, false);
        let cb = Arc::new(editor.project().capture_clips(&[src]).unwrap());
        let before = editor.project().snapshot();

        // Single-track copy from t1 pasted into multi-track [t2, t3] does nothing.
        editor
            .execute(Command::from(crate::ClipCommand::PasteClipsInto {
                clipboard: Arc::clone(&cb),
                target: TimeRange::new(vec![t2, t3], 48_000, 96_000).unwrap(),
            }))
            .unwrap();
        assert_eq!(editor.project().snapshot(), before);

        // Single-track copy from t1 pasted into multi-track [t1, t2] fills only t1.
        editor
            .execute(Command::from(crate::ClipCommand::PasteClipsInto {
                clipboard: cb,
                target: TimeRange::new(vec![t1, t2], 48_000, 96_000).unwrap(),
            }))
            .unwrap();
        assert_eq!(editor.project().track(t1).unwrap().clips().len(), 3);
        assert!(editor.project().track(t2).unwrap().clips().is_empty());
    }

    #[test]
    fn tile_capacity_counts_partial_onsets_and_checks_overflow() {
        let count = |span| tile_capacity(span, 10, [0, 5].into_iter());
        assert_eq!(count(25), Ok(5));
        assert_eq!(count(26), Ok(6));
        assert_eq!(count(5 * MAX_CLIPS as u64), Ok(MAX_CLIPS));
        assert!(count(5 * MAX_CLIPS as u64 + 1).is_err());
        assert!(tile_capacity(u64::MAX, 1, [0].into_iter()).is_err());
    }

    #[test]
    fn audio_view_repeat_clip_extends_as_single_looped_clip_and_once_view_tiles() {
        let (mut editor, t1, t2, _, asset) = setup_three_tracks();
        // Create an ordinary non-looping audio clip (24_000 frames) and loop-extend it
        // through the Arrangement loop handle (`RepeatOuterEnd`), which sets
        // `edit.placement.mode == AudioViewMode::Repeat` while `clip.looping() == false`.
        let src = place_audio(&mut editor, t1, asset, 0, 24_000, false);
        editor
            .execute(Command::from(crate::ClipCommand::ResizeAudioClipView {
                clip: src,
                operation: AudioViewResizeOperation::RepeatOuterEnd {
                    project_frame: 48_000,
                },
            }))
            .unwrap();
        let looped_src = editor.project().clip(src).unwrap();
        assert!(!looped_src.looping());
        assert!(looped_src.repeats());

        // 1) ClipClipboard (`PasteClipsInto`) into a longer target paints ONE looping clip.
        let clip_cb = Arc::new(editor.project().capture_clips(&[src]).unwrap());
        let longer = TimeRange::new(vec![t2], 48_000, 168_000).unwrap();
        let created = editor
            .execute(Command::from(crate::ClipCommand::PasteClipsInto {
                clipboard: Arc::clone(&clip_cb),
                target: longer.clone(),
            }))
            .unwrap();
        assert!(matches!(created, Created::Clip(_)));
        let clips = editor.project().track(t2).unwrap().clips();
        assert_eq!(clips.len(), 1);
        assert_eq!((clips[0].start(), clips[0].duration()), (48_000, 120_000));
        assert!(clips[0].repeats());
        let placement = clips[0].audio_edit().unwrap().placement.unwrap();
        assert_eq!(placement.mode, crate::AudioViewMode::Repeat);
        assert_eq!(
            placement.outer_length,
            crate::AudioDomainClock::Frames(120_000)
        );

        // 2) ClipClipboard (`PasteClipsInto`) into a shorter target paints ONE shortened looping clip.
        assert!(editor.undo());
        let shorter = TimeRange::new(vec![t2], 48_000, 60_000).unwrap();
        editor
            .execute(Command::from(crate::ClipCommand::PasteClipsInto {
                clipboard: Arc::clone(&clip_cb),
                target: shorter,
            }))
            .unwrap();
        let clips = editor.project().track(t2).unwrap().clips();
        assert_eq!(clips.len(), 1);
        assert_eq!((clips[0].start(), clips[0].duration()), (48_000, 12_000));
        assert!(clips[0].repeats());

        // 3) RangeClipboard (`PasteTimeRangeInto`) full-span AND sub-range copy paint ONE looping clip.
        assert!(editor.undo());
        let full_range = TimeRange::new(vec![t1], 0, 48_000).unwrap();
        let range_cb = Arc::new(editor.project().capture_time_range(&full_range).unwrap());
        editor
            .execute(Command::from(crate::ClipCommand::PasteTimeRangeInto {
                clipboard: range_cb,
                target: longer,
            }))
            .unwrap();
        let clips = editor.project().track(t2).unwrap().clips();
        assert_eq!(clips.len(), 1);
        assert_eq!((clips[0].start(), clips[0].duration()), (48_000, 120_000));
        assert!(clips[0].repeats());

        assert!(editor.undo());
        let sub_range = TimeRange::new(vec![t1], 6_000, 30_000).unwrap();
        let sub_cb = Arc::new(editor.project().capture_time_range(&sub_range).unwrap());
        editor
            .execute(Command::from(crate::ClipCommand::PasteTimeRangeInto {
                clipboard: sub_cb,
                target: TimeRange::new(vec![t2], 48_000, 144_000).unwrap(),
            }))
            .unwrap();
        let clips = editor.project().track(t2).unwrap().clips();
        assert_eq!(clips.len(), 1);
        assert_eq!((clips[0].start(), clips[0].duration()), (48_000, 96_000));
        assert!(clips[0].repeats());
        assert_eq!(
            clips[0]
                .audio_edit()
                .unwrap()
                .placement
                .unwrap()
                .cycle_phase,
            6_000
        );

        // 4) Disabling repetition on a source-looping clip with an outer placement
        // sets `placement.mode = Once` while `clip.looping()` stays true -> MUST tile, not extend.
        let src_loop = place_audio(&mut editor, t1, asset, 96_000, 24_000, true);
        editor
            .execute(Command::from(crate::ClipCommand::ResizeAudioClipView {
                clip: src_loop,
                operation: AudioViewResizeOperation::RepeatOuterEnd {
                    project_frame: 120_000,
                },
            }))
            .unwrap();
        editor
            .execute(Command::from(crate::ClipCommand::SetClipLooping {
                clip: src_loop,
                looping: false,
            }))
            .unwrap();
        let once_clip = editor.project().clip(src_loop).unwrap();
        assert!(once_clip.looping());
        assert!(!once_clip.repeats());
        let once_cb = Arc::new(editor.project().capture_clips(&[src_loop]).unwrap());
        editor
            .execute(Command::from(crate::ClipCommand::PasteClipsInto {
                clipboard: once_cb,
                target: TimeRange::new(vec![t2], 240_000, 300_000).unwrap(),
            }))
            .unwrap();
        let tiled: Vec<(u64, u64, bool)> = editor
            .project()
            .track(t2)
            .unwrap()
            .clips()
            .iter()
            .filter(|c| c.start() >= 240_000)
            .map(|c| (c.start(), c.duration(), c.repeats()))
            .collect();
        assert_eq!(
            tiled,
            vec![
                (240_000, 24_000, false),
                (264_000, 24_000, false),
                (288_000, 12_000, false),
            ]
        );
    }

    #[test]
    fn warped_and_grouped_repeat_audio_clips_extend_as_single_looped_clips() {
        let (mut editor, t1, t2, t3, asset) = setup_three_tracks();
        // 1) Warped (musical-clock) audio clip looped via RepeatOuterEnd.
        let warped = place_audio(&mut editor, t1, asset, 48_000, 48_000, false);
        let settings = crate::audio_edit::default_audio_warp(
            editor.project().clip(warped).unwrap(),
            editor.project().tempo_map(),
            crate::WarpMode::Tones { grain_ms: 40 },
        )
        .unwrap();
        editor
            .execute(Command::from(crate::ClipCommand::SetAudioClipWarp {
                clip: warped,
                settings: Some(settings),
            }))
            .unwrap();
        editor
            .execute(Command::from(crate::ClipCommand::ResizeAudioClipView {
                clip: warped,
                operation: AudioViewResizeOperation::RepeatOuterEnd {
                    project_frame: 144_000,
                },
            }))
            .unwrap();
        assert!(editor.project().clip(warped).unwrap().repeats());

        let warped_cb = Arc::new(editor.project().capture_clips(&[warped]).unwrap());
        editor
            .execute(Command::from(crate::ClipCommand::PasteClipsInto {
                clipboard: warped_cb,
                target: TimeRange::new(vec![t2], 96_000, 336_000).unwrap(),
            }))
            .unwrap();
        let clips = editor.project().track(t2).unwrap().clips();
        assert_eq!(clips.len(), 1);
        assert_eq!((clips[0].start(), clips[0].duration()), (96_000, 240_000));
        assert!(clips[0].repeats());

        assert!(editor.undo());
        let warped_range = TimeRange::new(vec![t1], 48_000, 144_000).unwrap();
        let warped_range_cb = Arc::new(editor.project().capture_time_range(&warped_range).unwrap());
        editor
            .execute(Command::from(crate::ClipCommand::PasteTimeRangeInto {
                clipboard: warped_range_cb,
                target: TimeRange::new(vec![t2], 96_000, 288_000).unwrap(),
            }))
            .unwrap();
        let clips = editor.project().track(t2).unwrap().clips();
        assert_eq!(clips.len(), 1);
        assert_eq!((clips[0].start(), clips[0].duration()), (96_000, 192_000));
        assert!(clips[0].repeats());

        // 2) Grouped audio clip looped via RepeatOuterEnd.
        let g1 = place_audio(&mut editor, t3, asset, 0, 12_000, false);
        let g2 = place_audio(&mut editor, t3, asset, 12_000, 12_000, false);
        let Created::Clip(grouped) = editor
            .execute(Command::from(crate::ClipCommand::GroupClips(vec![g1, g2])))
            .unwrap()
        else {
            panic!("grouped clip")
        };
        editor
            .execute(Command::from(crate::ClipCommand::ResizeAudioClipView {
                clip: grouped,
                operation: AudioViewResizeOperation::RepeatOuterEnd {
                    project_frame: 48_000,
                },
            }))
            .unwrap();
        assert!(!editor.project().clip(grouped).unwrap().looping());
        assert!(editor.project().clip(grouped).unwrap().repeats());

        let grouped_cb = Arc::new(editor.project().capture_clips(&[grouped]).unwrap());
        editor
            .execute(Command::from(crate::ClipCommand::PasteClipsInto {
                clipboard: grouped_cb,
                target: TimeRange::new(vec![t2], 384_000, 528_000).unwrap(),
            }))
            .unwrap();
        let pasted_grouped: Vec<_> = editor
            .project()
            .track(t2)
            .unwrap()
            .clips()
            .iter()
            .filter(|c| c.start() >= 384_000)
            .collect();
        assert_eq!(pasted_grouped.len(), 1);
        assert_eq!(
            (pasted_grouped[0].start(), pasted_grouped[0].duration()),
            (384_000, 144_000)
        );
        assert!(pasted_grouped[0].repeats());
    }

    #[test]
    fn fill_refuses_clip_limit_overflow_atomically() {
        let (mut editor, t1, t2, _, asset) = setup_three_tracks();
        let tiny = place_audio(&mut editor, t1, asset, 0, 10, false);
        let cb = Arc::new(editor.project().capture_clips(&[tiny]).unwrap());
        let before = editor.project().snapshot();

        let huge = TimeRange::new(vec![t2], 0, (MAX_CLIPS as u64 + 10) * 10).unwrap();
        assert!(
            editor
                .execute(Command::from(crate::ClipCommand::PasteClipsInto {
                    clipboard: cb,
                    target: huge,
                }))
                .is_err()
        );
        assert_eq!(editor.project().snapshot(), before);
    }
}
