//! Private, nonowning provenance for one canonical MIDI command in global history.
use crate::{
    BeatTime, ClipCommand, ClipId, Command, Created, GainLane, Invalid, MidiClip, MidiCommand,
    MidiSource, NoteId, Project, SceneId, SessionCellContent, TrackContent, TrackId,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Location {
    Arrange {
        track: TrackId,
        clip: ClipId,
    },
    Console {
        track: TrackId,
        scene: SceneId,
        clip: ClipId,
    },
}
impl Location {
    fn clip(self) -> ClipId {
        match self {
            Self::Arrange { clip, .. } | Self::Console { clip, .. } => clip,
        }
    }
    fn find(project: &Project, clip: ClipId) -> Option<Self> {
        midi_placements(project)
            .find_map(|(location, _)| (location.clip() == clip).then_some(location))
    }
}
#[derive(Clone, Copy, Debug)]
enum Notes {
    Activation {
        active: bool,
        changed: usize,
    },
    /// Existing identities only, with the exact collateral retirement count.
    /// A group may retire selected members after deterministic author priority;
    /// a single update additionally proves every victim's exact left prefix.
    OverwriteUpdate {
        only: Option<NoteId>,
        removed: usize,
    },
    /// One canonical composite authoring edge. Only existing positive prefixes
    /// and an exact new-ID range survive; counts bind all collateral retirement
    /// and truncation. Original input footprints can outlive an erased author,
    /// so a multi-author edge cannot be rederived from final authors alone.
    AuthorEdit {
        first: u64,
        inserted: usize,
        removed: usize,
        truncated: usize,
        single: bool,
    },
    Edit {
        first: u64,
        inserted: usize,
        removed: usize,
        only_removed: Option<NoteId>,
    },
}
impl Notes {
    fn authoring(first: u64, inserted: usize, removed: usize) -> Self {
        if inserted == 0 {
            Self::Edit {
                first,
                inserted,
                removed,
                only_removed: None,
            }
        } else {
            Self::AuthorEdit {
                first,
                inserted,
                removed: 0,
                truncated: 0,
                single: inserted == 1 && removed == 0,
            }
        }
    }
}
#[derive(Clone, Copy, Debug)]
enum Kind {
    AppendScene {
        scene: SceneId,
    },
    ArrangeBirth {
        track: TrackId,
        clip: ClipId,
        start: BeatTime,
        length: BeatTime,
        copied: Option<ClipId>,
    },
    ArrangeDeath {
        track: TrackId,
        clip: ClipId,
    },
    ConsoleBirth {
        track: TrackId,
        scene: SceneId,
        clip: ClipId,
        copied: Option<ClipId>,
        length: BeatTime,
    },
    ConsoleDeath {
        track: TrackId,
        scene: SceneId,
        clip: ClipId,
    },
    Notes {
        location: Location,
        edit: Notes,
        source_length: Option<BeatTime>,
        volume_range: Option<(BeatTime, BeatTime)>,
    },
    Source {
        location: Location,
    },
    Volume {
        location: Location,
    },
}
/// Inseparable fixed metadata of a canonical forward edge. No caller can mint it
/// or install it in history, and it retains no source, command vector or audio owner.
#[derive(Clone, Copy, Debug)]
pub struct MidiHistoryEffect {
    kind: Kind,
    alias_source: Option<crate::AliasSourceId>,
}
#[derive(Clone, Copy)]
pub(crate) struct Plan {
    kind: Kind,
    alias_source: Option<crate::AliasSourceId>,
}

impl Plan {
    pub(crate) fn capture(command: &Command, source: &Project) -> Result<Option<Self>, Invalid> {
        const MISSING: Invalid = Invalid("midi edit target is unavailable");
        let location = |clip| Location::find(source, clip).ok_or(MISSING);
        let kind = match command {
            Command::Clip(clip_cmd) => match clip_cmd.as_ref() {
                ClipCommand::AddScene { .. } => Kind::AppendScene { scene: SceneId(0) },
                ClipCommand::CreateSessionMidiClip {
                    track,
                    scene,
                    source_length,
                    ..
                } => Kind::ConsoleBirth {
                    track: *track,
                    scene: *scene,
                    clip: ClipId(0),
                    copied: None,
                    length: *source_length,
                },
                ClipCommand::CopyArrangementMidiToSession {
                    source: clip,
                    scene,
                } => {
                    let Location::Arrange { track, .. } = location(*clip)? else {
                        return Err(MISSING);
                    };
                    Kind::ConsoleBirth {
                        track,
                        scene: *scene,
                        clip: ClipId(0),
                        copied: Some(*clip),
                        length: source.midi_clip(*clip).ok_or(MISSING)?.source_length(),
                    }
                }
                ClipCommand::ClearSessionCell { track, scene } => {
                    let Some(SessionCellContent::Midi(c)) = source.session_cell(*track, *scene)
                    else {
                        return Err(Invalid("sampler midi clear requires a midi cell"));
                    };
                    Kind::ConsoleDeath {
                        track: *track,
                        scene: *scene,
                        clip: c.id,
                    }
                }
                ClipCommand::SetSessionMidiClipSource { clip, .. } => Kind::Source {
                    location: location(*clip)?,
                },
                _ => return Ok(None),
            },
            Command::Midi(midi_cmd) => match midi_cmd.as_ref() {
                MidiCommand::PlaceMidiClip {
                    track,
                    start,
                    length,
                }
                | MidiCommand::PlaceMidiClipWithOverwrite {
                    track,
                    start,
                    length,
                } => {
                    let t = source.track(*track).ok_or(MISSING)?;
                    if matches!(
                        midi_cmd.as_ref(),
                        MidiCommand::PlaceMidiClipWithOverwrite { .. }
                    ) {
                        let end = start
                            .raw()
                            .checked_add(length.raw())
                            .ok_or(Invalid("midi placement overflow"))?;
                        if t.midi_clips().iter().any(|c| {
                            c.start.raw() < end
                                && c.start.raw().saturating_add(c.length.raw()) > start.raw()
                        }) || t.clips().iter().any(|c| {
                            let a = source.tempo_map().frame_to_beat(c.start()).ok();
                            let b = c
                                .start()
                                .checked_add(c.duration())
                                .and_then(|f| source.tempo_map().frame_to_beat(f).ok());
                            a.zip(b).is_none_or(|(a, b)| a.raw() < end && b > *start)
                        }) {
                            return Err(Invalid("sampler midi paint requires an empty interval"));
                        }
                    }
                    Kind::ArrangeBirth {
                        track: *track,
                        clip: ClipId(0),
                        start: *start,
                        length: *length,
                        copied: None,
                    }
                }
                MidiCommand::DuplicateMidiClip(clip) => {
                    let Location::Arrange { track, .. } = location(*clip)? else {
                        return Err(MISSING);
                    };
                    let c = source.midi_clip(*clip).ok_or(MISSING)?;
                    Kind::ArrangeBirth {
                        track,
                        clip: ClipId(0),
                        start: BeatTime::from_raw(
                            c.start
                                .raw()
                                .checked_add(c.length.raw())
                                .ok_or(Invalid("midi placement overflow"))?,
                        ),
                        length: c.length,
                        copied: Some(*clip),
                    }
                }
                MidiCommand::RemoveMidiClip(clip) => {
                    let Location::Arrange { track, .. } = location(*clip)? else {
                        return Err(MISSING);
                    };
                    Kind::ArrangeDeath { track, clip: *clip }
                }
                MidiCommand::AddMidiNote { clip, .. } => Kind::Notes {
                    volume_range: None,
                    location: location(*clip)?,
                    source_length: None,
                    edit: Notes::authoring(source.next_id, 1, 0),
                },
                MidiCommand::AddMidiNotes { clip, notes } => Kind::Notes {
                    volume_range: None,
                    location: location(*clip)?,
                    source_length: None,
                    edit: Notes::authoring(source.next_id, notes.len(), 0),
                },
                MidiCommand::AddMidiNotesWithExpression { clip, notes } => Kind::Notes {
                    volume_range: None,
                    location: location(*clip)?,
                    source_length: None,
                    edit: Notes::authoring(source.next_id, notes.len(), 0),
                },
                MidiCommand::EditMidiNotesWithExpression {
                    clip,
                    remove,
                    insert,
                } => Kind::Notes {
                    volume_range: None,
                    location: location(*clip)?,
                    source_length: None,
                    edit: Notes::authoring(source.next_id, insert.len(), remove.len()),
                },
                MidiCommand::EditMidiNotesWithSourceExtent {
                    clip,
                    remove,
                    insert,
                } => Kind::Notes {
                    volume_range: None,
                    location: location(*clip)?,
                    source_length: Some(crate::midi_batch::extended_source_length(
                        source.midi_source(*clip).ok_or(MISSING)?.source_length(),
                        insert,
                    )?),
                    edit: Notes::authoring(source.next_id, insert.len(), remove.len()),
                },
                MidiCommand::EditMidiNotes {
                    clip,
                    insert,
                    remove,
                } => Kind::Notes {
                    volume_range: None,
                    location: location(*clip)?,
                    source_length: None,
                    edit: Notes::authoring(source.next_id, insert.len(), remove.len()),
                },
                MidiCommand::DuplicateMidiSourceRange { clip, start, end } => {
                    let range = crate::midi_source_range::Range::capture(
                        source.midi_source(*clip).ok_or(MISSING)?,
                        *start,
                        *end,
                    )?;
                    Kind::Notes {
                        volume_range: Some((*start, *end)),
                        location: location(*clip)?,
                        source_length: Some(range.source_length),
                        edit: Notes::authoring(source.next_id, range.count, 0),
                    }
                }
                MidiCommand::RemoveMidiNotes { clip, notes } => Kind::Notes {
                    volume_range: None,
                    location: location(*clip)?,
                    source_length: None,
                    edit: Notes::authoring(source.next_id, 0, notes.len()),
                },
                MidiCommand::SetMidiNotesActive {
                    clip,
                    notes,
                    active,
                } => {
                    let source_notes = source.midi_source(*clip).ok_or(MISSING)?;
                    let indices = crate::midi::note_indices(source_notes, notes.iter().copied())?;
                    let changed = indices.iter().try_fold(0usize, |count, &index| {
                        let note = source_notes.notes.get(index).ok_or(MISSING)?;
                        Ok::<_, Invalid>(count + usize::from(note.active != *active))
                    })?;
                    Kind::Notes {
                        location: location(*clip)?,
                        source_length: None,
                        volume_range: None,
                        edit: Notes::Activation {
                            active: *active,
                            changed,
                        },
                    }
                }
                MidiCommand::UpdateMidiNotesWithSourceExtent { clip, notes } => Kind::Notes {
                    volume_range: None,
                    location: location(*clip)?,
                    source_length: Some(crate::midi::extended_update_source_length(
                        source.midi_source(*clip).ok_or(MISSING)?.source_length(),
                        notes,
                    )?),
                    edit: Notes::OverwriteUpdate {
                        only: None,
                        removed: 0,
                    },
                },
                MidiCommand::UpdateMidiNotes { clip, .. } => Kind::Notes {
                    volume_range: None,
                    location: location(*clip)?,
                    source_length: None,
                    edit: Notes::OverwriteUpdate {
                        only: None,
                        removed: 0,
                    },
                },
                MidiCommand::UpdateMidiNote { note, .. } | MidiCommand::RemoveMidiNote(note) => {
                    let (clip, _) = crate::midi::find_note_source(source, *note).ok_or(MISSING)?;
                    Kind::Notes {
                        volume_range: None,
                        location: location(clip)?,
                        source_length: None,
                        edit: if matches!(midi_cmd.as_ref(), MidiCommand::UpdateMidiNote { .. }) {
                            Notes::OverwriteUpdate {
                                only: Some(*note),
                                removed: 0,
                            }
                        } else {
                            Notes::Edit {
                                first: source.next_id,
                                inserted: 0,
                                removed: 1,
                                only_removed: Some(*note),
                            }
                        },
                    }
                }
                MidiCommand::ReplaceMidiClipVolume { clip, .. }
                | MidiCommand::SetMidiClipGain { clip, .. } => Kind::Volume {
                    location: location(*clip)?,
                },
                MidiCommand::SetMidiClipSource { clip, .. } => Kind::Source {
                    location: location(*clip)?,
                },
                _ => return Ok(None),
            },
            _ => return Ok(None),
        };
        let alias_source = match kind {
            Kind::Notes { location, .. } | Kind::Source { location } => {
                source.clip_alias(location.clip())
            }
            Kind::ArrangeDeath { clip, .. } | Kind::ConsoleDeath { clip, .. } => {
                source.clip_alias(clip)
            }
            _ => None,
        };
        Ok(Some(Self { kind, alias_source }))
    }
    pub(crate) fn finish(
        mut self,
        created: Created,
        source: &Project,
        target: &Project,
    ) -> Option<MidiHistoryEffect> {
        match (&mut self.kind, created) {
            (Kind::AppendScene { scene }, Created::Scene(id)) => *scene = id,
            (Kind::ArrangeBirth { clip, .. }, Created::Clip(id))
            | (Kind::ConsoleBirth { clip, .. }, Created::SessionClip(id)) => *clip = id,
            (
                Kind::AppendScene { .. } | Kind::ArrangeBirth { .. } | Kind::ConsoleBirth { .. },
                _,
            ) => return None,
            _ => {}
        }
        if let Kind::Notes {
            location,
            edit: Notes::OverwriteUpdate { removed, .. },
            ..
        } = &mut self.kind
        {
            *removed = source
                .midi_source(location.clip())?
                .notes
                .len()
                .checked_sub(target.midi_source(location.clip())?.notes.len())?;
        }
        if let Kind::Notes {
            location,
            edit:
                Notes::Edit {
                    first, inserted, ..
                }
                | Notes::AuthorEdit {
                    first, inserted, ..
                },
            ..
        } = &mut self.kind
        {
            let count = match created {
                Created::None if *inserted == 0 => 0,
                Created::Note(id) if *inserted == 1 && id.value() == *first => 1,
                Created::Notes {
                    clip,
                    first: a,
                    last: b,
                } if clip == location.clip() && a.value() == *first => {
                    usize::try_from(b.value().checked_sub(a.value())?.checked_add(1)?).ok()?
                }
                _ => return None,
            };
            if count > *inserted || (*inserted > 0 && count == 0) {
                return None;
            }
            // Allocate only actual surviving authors; input members erased by
            // later members consume neither IDs nor capacity.
            *inserted = count;
        }
        if let Kind::Notes {
            location,
            edit:
                Notes::AuthorEdit {
                    first,
                    inserted,
                    removed,
                    truncated,
                    ..
                },
            ..
        } = &mut self.kind
        {
            let (_, retired, shortened) = author_counts(
                source.midi_source(location.clip())?,
                target.midi_source(location.clip())?,
                *first,
                *inserted,
            )?;
            *removed = retired;
            *truncated = shortened;
        }
        let effect = MidiHistoryEffect {
            kind: self.kind,
            alias_source: self.alias_source,
        };
        effect.validates_forward(source, target).then_some(effect)
    }
}

impl MidiHistoryEffect {
    /// Validate the original forward direction. Undo supplies (target,current),
    /// Redo supplies (current,target); canonical ID/epoch normalization is ignored.
    pub fn validates_forward(self, source: &Project, target: &Project) -> bool {
        if !same_shell(source, target, self.alias_source, self.kind) {
            return false;
        }
        let (arrange, console) = match self.kind {
            Kind::ArrangeBirth { track, clip, .. } | Kind::ArrangeDeath { track, clip } => {
                (Some((track, clip)), None)
            }
            Kind::ConsoleBirth { track, scene, .. } | Kind::ConsoleDeath { track, scene, .. } => {
                (None, Some((track, scene)))
            }
            Kind::Notes { location, .. }
            | Kind::Source { location }
            | Kind::Volume { location } => match location {
                Location::Arrange { track, clip } => (Some((track, clip)), None),
                Location::Console { track, scene, .. } => (None, Some((track, scene))),
            },
            Kind::AppendScene { .. } => (None, None),
        };
        if let Some(group) = self.alias_source {
            let initiating = match self.kind {
                Kind::Notes { location, .. } | Kind::Source { location } => location.clip(),
                Kind::ArrangeDeath { clip, .. } | Kind::ConsoleDeath { clip, .. } => clip,
                _ => return false,
            };
            if !linked_peers_match(source, target, group, initiating) {
                return false;
            }
        }
        // A shared row or grid has identical placements. The filters also
        // depend on alias membership when this is a linked edit.
        let same_filter =
            self.alias_source.is_none() || std::sync::Arc::ptr_eq(&source.aliases, &target.aliases);
        for (a, b) in source.tracks.iter().zip(&target.tracks) {
            if same_filter && std::sync::Arc::ptr_eq(&a.content.0, &b.content.0) {
                continue;
            }
            if a.content
                .midi_clips
                .iter()
                .filter(|c| {
                    arrange != Some((a.id, c.id))
                        && self
                            .alias_source
                            .is_none_or(|group| source.clip_alias(c.id) != Some(group))
                })
                .ne(b.content.midi_clips.iter().filter(|c| {
                    arrange != Some((b.id, c.id))
                        && self
                            .alias_source
                            .is_none_or(|group| target.clip_alias(c.id) != Some(group))
                }))
            {
                return false;
            }
        }
        let same_grid = std::sync::Arc::ptr_eq(&source.session.0, &target.session.0);
        if !(same_grid && same_filter) && source
            .session
            .cells
            .iter()
            .filter(|c| console != Some((c.track, c.scene)) && !self.alias_source.is_some_and(|group| matches!(&c.content, SessionCellContent::Midi(clip) if source.clip_alias(clip.id) == Some(group))))
            .ne(target
                .session
                .cells
                .iter()
                .filter(|c| console != Some((c.track, c.scene)) && !self.alias_source.is_some_and(|group| matches!(&c.content, SessionCellContent::Midi(clip) if target.clip_alias(clip.id) == Some(group)))))
        {
            return false;
        }
        match self.kind {
            Kind::AppendScene { scene } => {
                source.session.scenes.len().checked_add(1) == Some(target.session.scenes.len())
                    && target.session.scenes.last().is_some_and(|s| s.id == scene)
                    && source.session.scenes == target.session.scenes[..source.session.scenes.len()]
                    && !source.session.scenes.iter().any(|s| s.id == scene)
                    && !target.session.cells.iter().any(|c| c.scene == scene)
            }
            kind => {
                if !same_grid && source.session.scenes != target.session.scenes {
                    return false;
                }
                match kind {
                    Kind::ArrangeBirth {
                        track,
                        clip,
                        start,
                        length,
                        copied,
                    } => {
                        if source.midi_source(clip).is_some() {
                            return false;
                        }
                        target
                            .track(track)
                            .and_then(|t| t.midi_clips().last())
                            .is_some_and(|c| {
                                c.id == clip
                                    && (copied.is_some() || c.name() == "clip")
                                    && c.start == start
                                    && c.length == length
                                    && birth_volume(source, copied, &c.volume)
                                    && birth_source(
                                        source,
                                        c.name(),
                                        c.flavor,
                                        &c.source,
                                        clip,
                                        copied,
                                        length,
                                    )
                                    && (copied.is_some() || !c.source.looping)
                            })
                    }
                    Kind::ArrangeDeath { track, clip } => {
                        source
                            .track(track)
                            .is_some_and(|t| t.midi_clips().iter().any(|c| c.id == clip))
                            && target.midi_source(clip).is_none()
                    }
                    Kind::ConsoleBirth {
                        track,
                        scene,
                        clip,
                        copied,
                        length,
                    } => {
                        source.session_cell(track, scene).is_none()
                            && matches!(target.session_cell(track,scene), Some(SessionCellContent::Midi(c)) if c.id == clip && birth_volume(source,copied,&c.volume) && birth_source(source,&c.name,c.flavor,&c.source,clip,copied,length) && (copied.is_some() || c.source.looping))
                    }
                    Kind::ConsoleDeath { track, scene, clip } => {
                        matches!(source.session_cell(track,scene),Some(SessionCellContent::Midi(c)) if c.id == clip)
                            && target.session_cell(track, scene).is_none()
                    }
                    Kind::Notes {
                        location,
                        edit,
                        source_length,
                        volume_range,
                    } => {
                        matching_clip_shell(source, target, location, false, volume_range.is_some())
                            && volume_range.is_none_or(|(start, end)| {
                                source
                                    .midi_clip_volume(location.clip())
                                    .zip(target.midi_clip_volume(location.clip()))
                                    .zip(source_length)
                                    .is_some_and(|((a, b), length)| {
                                        a.duplicated_range(start, end, length)
                                            .is_ok_and(|v| &v == b)
                                    })
                            })
                            && source
                                .midi_source(location.clip())
                                .zip(target.midi_source(location.clip()))
                                .is_some_and(|(a, b)| {
                                    source_shell_with_extent(a, b, source_length)
                                        && notes_match(a, b, edit)
                                })
                    }
                    Kind::Source { location } => {
                        matching_clip_shell(source, target, location, true, false)
                            && source
                                .midi_source(location.clip())
                                .zip(target.midi_source(location.clip()))
                                .is_some_and(|(a, b)| {
                                    a.notes == b.notes && a.one_shot_boundary == b.one_shot_boundary
                                })
                    }
                    Kind::Volume { location } => {
                        matching_clip_shell(source, target, location, false, true)
                            && source.midi_source(location.clip())
                                == target.midi_source(location.clip())
                    }
                    Kind::AppendScene { .. } => false,
                }
            }
        }
    }
}
mod verification;
use verification::*;
mod preflight;
#[cfg(test)]
mod tests;
