//! Command-scoped shared writes reconcile only after complete selection rows
//! return. Ordered batch commands reconcile separately before the next command.
use crate::clip_alias::Content;
use crate::{
    AliasSourceId, BeatTime, Clip, ClipCommand, ClipCommandScope, ClipEdit, ClipId, Command,
    Invalid, MidiCommand, Project, TrackCommand,
};
use std::{collections::BTreeSet, sync::Arc};

struct Write {
    source: AliasSourceId,
    clip: ClipId,
    command: Command,
    before_audio: Option<Clip>,
    prefix: BeatTime,
    stretch: Option<crate::MidiClipStretch>,
}
pub(crate) struct Plan {
    writes: Vec<Write>,
    explicit: bool,
}
fn shared(edit: &ClipEdit) -> bool {
    matches!(
        edit,
        ClipEdit::Pitch { .. }
            | ClipEdit::PitchBy { .. }
            | ClipEdit::Musical { .. }
            | ClipEdit::SampleBpm { .. }
            | ClipEdit::WarpEnabled { .. }
            | ClipEdit::WarpMode { .. }
            | ClipEdit::WarpAdjust { .. }
    )
}
#[derive(Default)]
struct MemberCheck {
    live: usize,
    detached: Vec<ClipId>,
    rebind: bool,
}

/// Visit live placements once. Missing IDs are handled by pruning; a live
/// placement that changed kind or lost its editable audio root must detach.
fn inspect_members(project: &Project, allowed: &BTreeSet<AliasSourceId>) -> MemberCheck {
    let mut members = MemberCheck::default();
    for (id, placement) in crate::clip_alias::placements(project) {
        let Some(source) = project.clip_alias(id) else {
            continue;
        };
        members.live += 1;
        if allowed.contains(&source) {
            continue;
        }
        let binding = project
            .aliases
            .sources
            .get(&source)
            .ok_or(Invalid("alias source missing"))
            .and_then(|stored| placement.needs_binding(stored));
        match binding {
            Ok(rebind) => members.rebind |= rebind,
            Err(_) => members.detached.push(id),
        }
    }
    // Preserve the registry's original allocation order for fresh note IDs.
    members.detached.sort_unstable();
    members
}

fn content(project: &Project, clip: ClipId) -> Option<Content> {
    if let Some(source) = project.midi_source(clip) {
        Some(Content::Midi(Arc::clone(&source.content)))
    } else if let Some(clip) = project.clip(clip) {
        clip.edit.as_ref().map(|edit| Content::Audio {
            asset: clip.asset,
            content: Arc::clone(&edit.domain.content),
        })
    } else {
        project
            .session
            .cells
            .iter()
            .find_map(|cell| match &cell.content {
                crate::SessionCellContent::Audio(audio) if audio.id() == clip => {
                    Some(Content::ConsoleAudio(audio.asset()))
                }
                _ => None,
            })
    }
}
fn propagate_midi(
    project: &mut Project,
    write: &Write,
    old: &Arc<crate::MidiContent>,
    next: &Arc<crate::MidiContent>,
) -> Result<(), Invalid> {
    let peer =
        |id: ClipId| id != write.clip && project.aliases.members.get(&id) == Some(&write.source);
    let update = |source: &mut Arc<crate::MidiSource>,
                  volume: &mut crate::MidiClipVolume,
                  playback_offset: &mut BeatTime,
                  clip_length: Option<BeatTime>|
     -> Result<(), Invalid> {
        if source.content != *old && source.content != *next {
            return Err(Invalid("conflicting edits to one alias source"));
        }
        let source = Arc::make_mut(source);
        if write.prefix != BeatTime::ZERO {
            let shift = |beat: BeatTime| {
                beat.raw()
                    .checked_add(write.prefix.raw())
                    .map(BeatTime::from_raw)
                    .ok_or(Invalid("alias source prefix overflow"))
            };
            source.source_start = shift(source.source_start)?;
            source.loop_start = shift(source.loop_start)?;
            source.loop_end = shift(source.loop_end)?;
            *volume = volume.shifted(write.prefix, next.source_length)?;
        }
        if let Some(stretch) = write.stretch {
            let scaled_offset = stretch.scale(*playback_offset)?;
            if let Some(length) = clip_length {
                scaled_offset
                    .raw()
                    .checked_add(length.raw())
                    .ok_or(Invalid("midi stretched playback window overflow"))?;
            }
            let source_start = stretch.scale(source.source_start)?;
            let loop_start = stretch.scale(source.loop_start)?;
            let loop_end = stretch.scale(source.loop_end)?;
            crate::midi::validate_source_boundary(
                next.source_length,
                source_start,
                loop_start,
                loop_end,
                source.looping(),
                source.one_shot_boundary(),
            )?;
            let scaled_volume = crate::MidiClipVolume::new(
                volume
                    .points()
                    .iter()
                    .map(|point| {
                        Ok(crate::MidiClipVolumePoint {
                            beat: stretch.scale(point.beat)?,
                            ..*point
                        })
                    })
                    .collect::<Result<Vec<_>, Invalid>>()?,
                next.source_length,
            )?
            .with_clip_gain(volume.clip_gain());
            source.source_start = source_start;
            source.loop_start = loop_start;
            source.loop_end = loop_end;
            *playback_offset = scaled_offset;
            *volume = scaled_volume;
        }
        source.content = Arc::clone(next);
        Ok(())
    };
    for track in &mut project.tracks {
        for index in 0..track.midi_clips().len() {
            if peer(track.midi_clips()[index].id) {
                let clip = &mut track.content.midi_clips[index];
                let length = clip.length;
                update(
                    &mut clip.source,
                    &mut clip.volume,
                    &mut clip.playback_offset,
                    Some(length),
                )?;
            }
        }
    }
    for index in 0..project.session.cells.len() {
        if let crate::SessionCellContent::Midi(clip) = &project.session.cells[index].content
            && peer(clip.id)
            && let crate::SessionCellContent::Midi(clip) = &mut project.session.cells[index].content
        {
            update(
                &mut clip.source,
                &mut clip.volume,
                &mut clip.playback_offset,
                None,
            )?;
        }
    }
    // Validate the complete aggregate once all peers have their new coordinates.
    if write.prefix != BeatTime::ZERO || write.stretch.is_some() {
        project.validate_midi_volumes()?;
    }
    Ok(())
}

impl Plan {
    pub(crate) fn capture(project: &Project, command: &mut Command) -> Result<Self, Invalid> {
        command.with_unlocked_mut(|command| {
            let inner = command.unwrap_auto_group_color();
            let explicit = matches!(
                inner.as_clip(),
                Some(
                    ClipCommand::DuplicateAliasClips(_)
                        | ClipCommand::DuplicateAliasClipsAt { .. }
                        | ClipCommand::DuplicateAliasClipToNewTrack { .. }
                        | ClipCommand::DuplicateAliasClipsToNewTracks { .. }
                        | ClipCommand::MakeClipsUnique(_)
                        | ClipCommand::ApplyClipSettingsToAliases(_)
                        | ClipCommand::DuplicateSessionCell { alias: true, .. }
                        | ClipCommand::DuplicateSessionCells { alias: true, .. }
                )
            );
            if !project.has_clip_aliases() {
                return Ok(Self {
                    writes: Vec::new(),
                    explicit,
                });
            }
            let inspect = match inner.clip_scope() {
                ClipCommandScope::Unrelated => {
                    matches!(
                        inner.as_track(),
                        Some(
                            TrackCommand::RemoveTrack(_)
                                | TrackCommand::RemoveTracks(_)
                                | TrackCommand::SetProjectTempo { .. }
                                | TrackCommand::SetTempoPoint { .. }
                        )
                    ) || matches!(
                        inner.as_clip(),
                        Some(
                            ClipCommand::ImportPreparedAudioClipWithOverwrite { .. }
                                | ClipCommand::ImportPreparedSessionAudioClip { .. }
                                | ClipCommand::CommitArrangementBounce { .. }
                                | ClipCommand::RemoveScene(_)
                                | ClipCommand::ClearSessionCell { .. }
                                | ClipCommand::ClearSessionCells { .. }
                                | ClipCommand::SetSessionStopCell { .. }
                                | ClipCommand::PlaceConsoleSelection { .. }
                                | ClipCommand::TransferSessionClips { .. }
                                | ClipCommand::MoveSessionCell { .. }
                        )
                    ) || matches!(
                        inner.as_clip(),
                        Some(ClipCommand::ImportExistingAudio { placement, .. })
                            if placement.may_replace_clips()
                    )
                }
                ClipCommandScope::Property { edit, .. } => {
                    shared(&edit) || matches!(edit, ClipEdit::Delete)
                }
                _ => true,
            } || explicit;
            if !inspect {
                return Ok(Self {
                    writes: Vec::new(),
                    explicit,
                });
            }
            let mut writes = Vec::new();
            if let Some(ClipCommand::EditClips { clips, edit }) = command.as_clip_mut()
                && shared(edit)
            {
                // Validate distinct placement IDs before coalescing peer writes.
                crate::clip_selection_edit::selection_ids(clips)?;
                let audio_source = |clip| {
                    project.clip_alias(clip).filter(|id| {
                        matches!(project.aliases.sources.get(id), Some(Content::Audio { .. }))
                    })
                };
                let mut sources = BTreeSet::new();
                clips
                    .retain(|clip| audio_source(*clip).is_none_or(|source| sources.insert(source)));
                for clip in clips.iter().copied() {
                    if let Some(source) = audio_source(clip) {
                        writes.push(Write {
                            source,
                            clip,
                            command: edit.audio_command(project, clip)?,
                            before_audio: project.clip(clip).cloned(),
                            prefix: BeatTime::ZERO,
                            stretch: None,
                        });
                    }
                }
            } else {
                let clip = match command.clip_scope() {
                    ClipCommandScope::Property { clip, edit } if shared(&edit) => Some(clip),
                    ClipCommandScope::FocusedSource { clip }
                    | ClipCommandScope::FocusedSnapshot { clip } => Some(clip),
                    ClipCommandScope::FocusedNote { note } => {
                        crate::midi::find_note_source(project, note).map(|(clip, _)| clip)
                    }
                    ClipCommandScope::Geometry { clip }
                        if matches!(
                            command.as_midi(),
                            Some(
                                MidiCommand::TrimMidiClipEdge { .. }
                                    | MidiCommand::StretchMidiClipEdge { .. }
                                    | MidiCommand::ResizeMidiClipView { .. }
                            )
                        ) || matches!(
                            command.as_clip(),
                            Some(ClipCommand::StretchAudioClipEdge { .. })
                        ) =>
                    {
                        Some(clip)
                    }
                    _ => None,
                };
                if let Some(clip) = clip
                    && let Some(source) = project.clip_alias(clip)
                {
                    let prefix = match command.as_midi() {
                        Some(MidiCommand::TrimMidiClipEdge { edge, beat, .. }) => project
                            .midi_clip(clip)
                            .ok_or(Invalid("alias trim member missing"))?
                            .preview_edge_trim(*edge, *beat)?
                            .source_prefix(),
                        Some(
                            MidiCommand::UpdateMidiNotesWithSourcePrefix { prefix, .. }
                            | MidiCommand::EditMidiNotesWithSourcePrefix { prefix, .. },
                        ) => *prefix,
                        _ => BeatTime::ZERO,
                    };
                    let stretch = match command.as_midi() {
                        Some(MidiCommand::StretchMidiClipEdge { edge, beat, .. }) => {
                            let target = project
                                .midi_clip(clip)
                                .ok_or(Invalid("alias stretch member missing"))?;
                            let preview = target.preview_edge_stretch(*edge, *beat)?;
                            (preview.length() != target.length()).then_some(preview)
                        }
                        _ => None,
                    };
                    writes.push(Write {
                        source,
                        clip,
                        command: command.clone(),
                        before_audio: project.clip(clip).cloned(),
                        prefix,
                        stretch,
                    });
                }
            }
            Ok(Self { writes, explicit })
        })
    }
    /// History supplies a validated base. Metadata edits often share every
    /// clip payload and the entire link registry with that base.
    pub(crate) fn finish_staged(
        self,
        before: &Project,
        project: &mut Project,
    ) -> Result<bool, Invalid> {
        if project.has_clip_aliases()
            && !self.explicit
            && self.writes.is_empty()
            && Arc::ptr_eq(&before.aliases, &project.aliases)
            && (Arc::ptr_eq(&before.session.0, &project.session.0)
                || (before.session.cells.is_empty() && project.session.cells.is_empty()))
            && before.tracks.len() == project.tracks.len()
            && before
                .tracks
                .iter()
                .zip(&project.tracks)
                .all(|(old, new)| Arc::ptr_eq(&old.content.0, &new.content.0))
        {
            return Ok(false);
        }
        self.finish(project)
    }

    pub(crate) fn finish(self, project: &mut Project) -> Result<bool, Invalid> {
        let mut validate = self.explicit || !self.writes.is_empty();
        // Every command reconciles membership, whatever its scope (Pulse
        // #3966): section transforms, overwriting placements and conversions
        // also remove, replace or re-kind members. The capture-time scope only
        // bounds which shared writes are recorded.
        if !project.has_clip_aliases() {
            return Ok(validate);
        }
        let original_members = project.aliases.members.len();
        let allowed: BTreeSet<_> = self.writes.iter().map(|write| write.source).collect();
        // Baking/replacing a placement is independent content. It must not edit
        // siblings merely because an old placement ID survived the operation.
        let MemberCheck {
            live,
            detached,
            rebind,
        } = inspect_members(project, &allowed);
        if detached.is_empty() {
            if live == original_members {
                crate::clip_alias_commands::prune_sources(project);
            } else {
                crate::clip_alias_commands::prune(project);
            }
            // All live placements already own their registered immutable
            // payload. Shared writes still require propagation and rebinding.
            if !rebind && self.writes.is_empty() {
                return Ok(validate || original_members != project.aliases.members.len());
            }
        } else {
            validate = true;
            crate::clip_alias_commands::unique(project, detached)?;
            if live != original_members {
                crate::clip_alias_commands::prune(project);
            }
        }
        validate |= original_members != project.aliases.members.len();
        for write in self.writes {
            let Some(previous) = project.aliases.sources.get(&write.source).cloned() else {
                continue;
            };
            let next =
                content(project, write.clip).ok_or(Invalid("shared edit lost its source"))?;
            if previous == next
                && !matches!(
                    write.command.as_clip(),
                    Some(ClipCommand::SetAudioClipMusical { .. })
                )
            {
                continue;
            }
            match &next {
                Content::Midi(content) => {
                    let Content::Midi(old) = &previous else {
                        return Err(Invalid("alias source kind changed"));
                    };
                    propagate_midi(project, &write, old, content)?;
                }
                Content::Audio {
                    asset,
                    content: payload,
                } => {
                    let before = write
                        .before_audio
                        .as_ref()
                        .ok_or(Invalid("alias audio origin missing"))?;
                    let links = &project.aliases.members;
                    for row in &mut project.tracks {
                        for index in 0..row.clips().len() {
                            let target = &row.clips()[index];
                            if target.id == write.clip
                                || links.get(&target.id) != Some(&write.source)
                            {
                                continue;
                            }
                            let placement = crate::clip_alias::Placement::Audio(target);
                            if placement.needs_binding(&previous).is_err()
                                && placement.needs_binding(&next).is_err()
                            {
                                return Err(Invalid("conflicting edits to one alias source"));
                            }
                            let replacement = crate::audio_edit::rebase_alias_content(
                                target,
                                before,
                                payload,
                                &write.command,
                                &project.tempo_map,
                            )?;
                            if replacement.asset != *asset {
                                return Err(Invalid("alias audio media changed unexpectedly"));
                            }
                            row.content.audio_clips[index] = replacement;
                        }
                    }
                }
                Content::ConsoleAudio(_) => {
                    return Err(Invalid(
                        "console source replacement requires an explicit media operation",
                    ));
                }
            }
            Arc::make_mut(&mut project.aliases)
                .sources
                .insert(write.source, next);
        }
        Arc::clone(&project.aliases).validate_and_bind(project)?;
        Ok(validate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BeatTime, Created, Editor};

    #[test]
    fn shared_classifies_shared_vs_local_clip_edits() {
        assert!(shared(&ClipEdit::Pitch { cents: 200 }));
        assert!(shared(&ClipEdit::WarpEnabled { enabled: true }));
        assert!(!shared(&ClipEdit::Gain { millidb: 0 }));
        assert!(!shared(&ClipEdit::Looping { looping: true }));
    }

    #[test]
    fn plan_capture_ignores_non_alias_commands_and_tracks_aliased_midi_writes() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "m".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Clip(first) = editor
            .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(4).unwrap(),
            }))
            .unwrap()
        else {
            panic!("clip")
        };
        editor
            .execute(Command::from(crate::ClipCommand::DuplicateAliasClips(
                vec![first],
            )))
            .unwrap();

        let mut unrelated = Command::from(crate::TrackCommand::AddTrack { name: "x".into() });
        let empty = Plan::capture(editor.project(), &mut unrelated).unwrap();
        assert!(empty.writes.is_empty());

        let mut note = Command::from(crate::MidiCommand::AddMidiNote {
            clip: first,
            start: BeatTime::ZERO,
            duration: BeatTime::from_quarters(1).unwrap(),
            pitch: 60,
            channel: 0,
            velocity: 100,
        });
        let tracked = Plan::capture(editor.project(), &mut note).unwrap();
        assert_eq!(tracked.writes.len(), 1);
    }

    #[test]
    fn propagate_midi_stretch_scales_peer_alias_playback_offset() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "m".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Clip(first) = editor
            .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(4).unwrap(),
            }))
            .unwrap()
        else {
            panic!("clip")
        };
        let Created::Clips { first: peer, .. } = editor
            .execute(Command::from(crate::ClipCommand::DuplicateAliasClips(
                vec![first],
            )))
            .unwrap()
        else {
            panic!("peer")
        };
        // Move peer out of the way of first's stretch window, then left-trim by 1 quarter
        // so it carries a non-zero playback_offset.
        editor
            .execute(Command::from(crate::MidiCommand::MoveMidiClip {
                clip: peer,
                track,
                start: BeatTime::from_quarters(12).unwrap(),
            }))
            .unwrap();
        editor
            .execute(Command::from(crate::MidiCommand::TrimMidiClipEdge {
                clip: peer,
                edge: crate::TrimEdge::Left,
                beat: BeatTime::from_quarters(13).unwrap(),
            }))
            .unwrap();
        assert_eq!(
            editor.project().midi_clip(peer).unwrap().playback_offset(),
            BeatTime::from_quarters(1).unwrap()
        );

        // Stretch the original clip to 2x length (4 -> 8 quarters).
        editor
            .execute(Command::from(crate::MidiCommand::StretchMidiClipEdge {
                clip: first,
                edge: crate::TrimEdge::Right,
                beat: BeatTime::from_quarters(8).unwrap(),
            }))
            .unwrap();
        let stretched_peer = editor.project().midi_clip(peer).unwrap();
        assert_eq!(
            stretched_peer.playback_offset(),
            BeatTime::from_quarters(2).unwrap()
        );
        assert_eq!(
            stretched_peer.source_length(),
            BeatTime::from_quarters(8).unwrap()
        );
        // Snapshot round-trip and Undo preserve invariants.
        Project::from_snapshot(editor.project().snapshot()).unwrap();
        assert!(editor.undo());
        assert_eq!(
            editor.project().midi_clip(peer).unwrap().playback_offset(),
            BeatTime::from_quarters(1).unwrap()
        );
    }
}
