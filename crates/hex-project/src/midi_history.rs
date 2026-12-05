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
                            && matches!(target.session_cell(track,scene), Some(SessionCellContent::Midi(c)) if c.id == clip && birth_volume(source,copied,&c.volume) && birth_source(source,&c.name,c.flavor,&c.source,clip,copied,length))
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
fn birth_volume(source: &Project, copied: Option<ClipId>, volume: &crate::MidiClipVolume) -> bool {
    match copied {
        Some(clip) => source.midi_clip_volume(clip) == Some(volume),
        None => volume.is_unity(),
    }
}
fn source_shell_with_extent(a: &MidiSource, b: &MidiSource, length: Option<BeatTime>) -> bool {
    match length {
        None => source_shell(a, b),
        Some(length) => {
            a.source_length() <= length
                && b.source_length() == length
                && source_window_matches(a, b)
        }
    }
}
fn source_shell(a: &MidiSource, b: &MidiSource) -> bool {
    a.source_length == b.source_length && source_window_matches(a, b)
}
fn source_window_matches(a: &MidiSource, b: &MidiSource) -> bool {
    let MidiSource {
        content: _,
        source_start,
        loop_start,
        loop_end,
        looping,
        one_shot_boundary,
    } = a;
    (
        *source_start,
        *loop_start,
        *loop_end,
        *looping,
        *one_shot_boundary,
    ) == (
        b.source_start,
        b.loop_start,
        b.loop_end,
        b.looping,
        b.one_shot_boundary,
    )
}
fn notes_match(a: &MidiSource, b: &MidiSource, edit: Notes) -> bool {
    match edit {
        Notes::Activation { active, changed } => {
            if a.notes.len() != b.notes.len() {
                return false;
            }
            let mut observed = 0usize;
            for (old, new) in a.notes.iter().zip(&b.notes) {
                if old.id != new.id
                    || old.start != new.start
                    || old.duration != new.duration
                    || old.pitch != new.pitch
                    || old.channel != new.channel
                    || old.velocity != new.velocity
                {
                    return false;
                }
                if old.active != new.active {
                    if new.active != active {
                        return false;
                    }
                    observed += 1;
                }
            }
            observed == changed
        }
        Notes::AuthorEdit {
            first,
            inserted,
            removed,
            truncated,
            single,
        } => {
            let Some((split, retired, shortened)) = author_counts(a, b, first, inserted) else {
                return false;
            };
            retired == removed
                && shortened == truncated
                && (!single || exact_prefixes(a, &b.notes[..split], &b.notes[split..], 0))
        }
        Notes::OverwriteUpdate { only, removed } => {
            if b.notes.len().checked_add(removed) != Some(a.notes.len()) {
                return false;
            }
            let gates = if let Some(id) = only {
                let Some(author) = b.notes.iter().find(|note| note.id == id) else {
                    return false;
                };
                let Ok(gates) =
                    crate::midi_note_overwrite::prefixes(&a.notes, std::slice::from_ref(author))
                else {
                    return false;
                };
                Some(gates)
            } else {
                None
            };
            let mut current = b.notes.iter().peekable();
            for (index, old) in a.notes.iter().enumerate() {
                if let Some(new) = current.peek().filter(|new| new.id == old.id) {
                    if let Some(id) = only
                        && old.id != id
                        && !prefix_matches(
                            old,
                            new,
                            gates.as_ref().and_then(|g| g.get(index)).copied().flatten(),
                        )
                    {
                        return false;
                    }
                    current.next();
                } else if let Some(id) = only
                    && (old.id == id
                        || gates
                            .as_ref()
                            .and_then(|g| g.get(index))
                            .is_some_and(Option::is_some))
                {
                    return false;
                }
            }
            // Group authoring can retire selected members, but cannot introduce
            // identities, reorder survivors or touch any other source/owner.
            current.next().is_none()
        }
        Notes::Edit {
            first,
            inserted,
            removed,
            only_removed,
        } => {
            let Some(end) = u64::try_from(inserted)
                .ok()
                .and_then(|n| first.checked_add(n))
            else {
                return false;
            };
            let split = b.notes.partition_point(|n| n.id.value() < first);
            if b.notes[split..].len() != inserted
                || b.notes[split..]
                    .iter()
                    .enumerate()
                    .any(|(i, n)| n.id.value() != first + i as u64 || n.id.value() >= end)
            {
                return false;
            }
            if a.notes
                .len()
                .checked_sub(split)
                .is_none_or(|missing| missing < removed)
                || only_removed.is_some_and(|id| {
                    removed != 1
                        || !a.notes.iter().any(|n| n.id == id)
                        || b.notes[..split].iter().any(|n| n.id == id)
                })
            {
                return false;
            }
            exact_prefixes(a, &b.notes[..split], &b.notes[split..], removed)
        }
    }
}
fn author_counts(
    a: &MidiSource,
    b: &MidiSource,
    first: u64,
    inserted: usize,
) -> Option<(usize, usize, usize)> {
    first.checked_add(u64::try_from(inserted).ok()?)?;
    let split = b.notes.partition_point(|note| note.id.value() < first);
    if b.notes.len().checked_sub(split)? != inserted
        || b.notes[split..]
            .iter()
            .enumerate()
            .any(|(index, note)| note.id.value() != first + index as u64)
    {
        return None;
    }
    let mut old = a.notes.iter();
    let mut truncated = 0;
    for note in &b.notes[..split] {
        let previous = old.find(|previous| previous.id == note.id)?;
        if note.duration == BeatTime::ZERO
            || note.duration > previous.duration
            || !prefix_matches(previous, note, Some(note.duration))
        {
            return None;
        }
        truncated += usize::from(note.duration != previous.duration);
    }
    Some((split, a.notes.len().checked_sub(split)?, truncated))
}

fn exact_prefixes(
    a: &MidiSource,
    retained: &[crate::MidiNote],
    authored: &[crate::MidiNote],
    removed: usize,
) -> bool {
    let Ok(gates) = crate::midi_note_overwrite::prefixes(&a.notes, authored) else {
        return false;
    };
    let mut kept = retained.iter().peekable();
    let mut explicit_removals = 0;
    for (old, gate) in a.notes.iter().zip(gates) {
        if let Some(new) = kept.peek().filter(|new| new.id == old.id) {
            if !prefix_matches(old, new, gate) {
                return false;
            }
            kept.next();
        } else if gate.is_some() {
            explicit_removals += 1;
        }
    }
    kept.next().is_none() && explicit_removals <= removed
}

fn prefix_matches(old: &crate::MidiNote, new: &crate::MidiNote, gate: Option<BeatTime>) -> bool {
    gate == Some(new.duration)
        && old.id == new.id
        && old.start == new.start
        && old.pitch == new.pitch
        && old.channel == new.channel
        && old.velocity == new.velocity
        && old.active == new.active
}
fn birth_source(
    project: &Project,
    name: &str,
    flavor: crate::ClipFlavor,
    source: &MidiSource,
    id: ClipId,
    copied: Option<ClipId>,
    length: BeatTime,
) -> bool {
    if let Some(original) = copied.and_then(|id| project.midi_clip(id)) {
        name == original.name()
            && flavor == original.flavor
            && source_shell(source, &original.source)
            && source.notes.len() == original.notes().len()
            && source
                .notes
                .iter()
                .zip(original.notes())
                .enumerate()
                .all(|(i, (a, b))| {
                    id.value()
                        .checked_add(1)
                        .and_then(|n| n.checked_add(i as u64))
                        == Some(a.id.value())
                        && (
                            a.start, a.duration, a.pitch, a.channel, a.velocity, a.active,
                        ) == (
                            b.start, b.duration, b.pitch, b.channel, b.velocity, b.active,
                        )
                })
    } else {
        copied.is_none()
            && flavor == crate::ClipFlavor::default()
            && source.notes.is_empty()
            && source.source_length == length
            && source.source_start == BeatTime::ZERO
            && source.loop_start == BeatTime::ZERO
            && source.loop_end == length
            && !source.looping
            && source.one_shot_boundary == crate::MidiOneShotBoundary::SourceEnd
    }
}
fn matching_clip_shell(
    a: &Project,
    b: &Project,
    location: Location,
    source_edit: bool,
    volume_edit: bool,
) -> bool {
    MidiPlacement::at(a, location)
        .zip(MidiPlacement::at(b, location))
        .is_some_and(|(old, new)| old.matches_shell(new, source_edit, volume_edit))
}

#[derive(Clone, Copy)]
enum MidiPlacement<'a> {
    Arrange(&'a MidiClip),
    Console(&'a crate::SessionMidiClip),
}

impl<'a> MidiPlacement<'a> {
    fn at(project: &'a Project, location: Location) -> Option<Self> {
        match location {
            Location::Arrange { track, clip } => project
                .track(track)?
                .midi_clips()
                .iter()
                .find(|c| c.id == clip)
                .map(Self::Arrange),
            Location::Console { track, scene, clip } => match project.session_cell(track, scene)? {
                SessionCellContent::Midi(c) if c.id == clip => Some(Self::Console(c)),
                _ => None,
            },
        }
    }

    fn source(self) -> &'a MidiSource {
        match self {
            Self::Arrange(c) => &c.source,
            Self::Console(c) => &c.source,
        }
    }

    fn matches_shell(self, other: Self, source_edit: bool, volume_edit: bool) -> bool {
        match (self, other) {
            (Self::Arrange(a), Self::Arrange(b)) => {
                let MidiClip {
                    content_view,
                    active,
                    playback_offset,
                    name,
                    flavor,
                    id,
                    start,
                    length,
                    source: _,
                    volume,
                } = a;
                content_view == &b.content_view
                    && active == &b.active
                    && playback_offset == &b.playback_offset
                    && name == &b.name
                    && flavor == &b.flavor
                    && (volume_edit || volume == &b.volume)
                    && id == &b.id
                    && start == &b.start
                    && (source_edit || length == &b.length)
            }
            (Self::Console(a), Self::Console(b)) => {
                let crate::SessionMidiClip {
                    active,
                    playback_offset,
                    id,
                    name,
                    flavor,
                    source: _,
                    volume,
                } = a;
                *active == b.active
                    && *playback_offset == b.playback_offset
                    && *id == b.id
                    && *name == b.name
                    && *flavor == b.flavor
                    && (volume_edit || volume == &b.volume)
            }
            _ => false,
        }
    }
}

fn midi_placements(project: &Project) -> impl Iterator<Item = (Location, MidiPlacement<'_>)> {
    let arrangement = project.tracks.iter().flat_map(|t| {
        t.midi_clips().iter().map(|c| {
            (
                Location::Arrange {
                    track: t.id,
                    clip: c.id,
                },
                MidiPlacement::Arrange(c),
            )
        })
    });
    let console = project.session.cells.iter().filter_map(|cell| {
        let SessionCellContent::Midi(c) = &cell.content else {
            return None;
        };
        Some((
            Location::Console {
                track: cell.track,
                scene: cell.scene,
                clip: c.id,
            },
            MidiPlacement::Console(c),
        ))
    });
    arrangement.chain(console)
}

fn linked_peers_match(
    source: &Project,
    target: &Project,
    group: crate::AliasSourceId,
    initiating: ClipId,
) -> bool {
    // same_shell has verified membership, including any permitted deletion.
    let expected = target
        .aliases
        .members
        .values()
        .filter(|&&id| id == group)
        .count();
    if expected == 0 {
        return true;
    }
    let Some(crate::clip_alias::Content::Midi(old_content)) = source.aliases.sources.get(&group)
    else {
        return false;
    };
    let Some(crate::clip_alias::Content::Midi(new_content)) = target.aliases.sources.get(&group)
    else {
        return false;
    };
    let surviving = |(location, _): &(Location, MidiPlacement<'_>)| {
        target.clip_alias(location.clip()) == Some(group)
    };
    let mut peers = midi_placements(target).filter(surviving);
    let mut checked = 0;
    for (location, old) in midi_placements(source).filter(surviving) {
        let Some((next, mut new)) = peers.next() else {
            return false;
        };
        if next != location {
            // Inventory order can change independently of placement identity.
            let Some(found) = MidiPlacement::at(target, location) else {
                return false;
            };
            new = found;
        }
        let a = old.source();
        let b = new.source();
        if !std::sync::Arc::ptr_eq(&a.content, old_content)
            || !std::sync::Arc::ptr_eq(&b.content, new_content)
        {
            return false;
        }
        if location.clip() != initiating
            && (!old.matches_shell(new, false, false) || !source_window_matches(a, b))
        {
            return false;
        }

        checked += 1;
    }
    checked == expected && peers.next().is_none()
}

fn same_shell(
    a: &Project,
    b: &Project,
    alias_source: Option<crate::AliasSourceId>,
    kind: Kind,
) -> bool {
    let crate::SessionGrid {
        scenes: _,
        cells: _,
    } = &*a.session;
    let Project {
        aliases,
        native_sources,
        arrangement_sections,
        auto_first_section,
        arrangement_locators,
        mark_types,
        tuning,
        routing,
        audio_feeds,
        midi_routes,
        sidechains,
        device_output_routes,
        import_provenance,
        sample_rate,
        sample_rate_mode,
        next_id: _,
        assets,
        tracks,
        returns,
        session: _,
        loop_region,
        master_gain,
        main_devices,
        tempo_map,
        meter_map,
        offline_assets,
    } = a;
    if offline_assets != &b.offline_assets {
        return false;
    }
    let death = match kind {
        Kind::ArrangeDeath { clip, .. } | Kind::ConsoleDeath { clip, .. } => Some(clip),
        _ => None,
    };
    let aliases_match = if let (Some(changed), Some(removed)) = (alias_source, death) {
        aliases
            .members
            .iter()
            .filter(|(clip, _)| **clip != removed)
            .eq(b.aliases.members.iter())
            && aliases
                .sources
                .iter()
                .filter(|(id, _)| {
                    **id != changed || b.aliases.members.values().any(|source| *source == changed)
                })
                .eq(b.aliases.sources.iter())
    } else if let Some(changed) = alias_source {
        aliases.members == b.aliases.members
            && aliases.sources.len() == b.aliases.sources.len()
            && aliases.sources.iter().all(|(id, content)| {
                b.aliases.sources.get(id).is_some_and(|other| {
                    if *id == changed {
                        matches!(
                            (content, other),
                            (
                                crate::clip_alias::Content::Midi(_),
                                crate::clip_alias::Content::Midi(_)
                            )
                        )
                    } else {
                        content == other
                    }
                })
            })
    } else {
        aliases == &b.aliases
    };
    let auto_sections_match = (arrangement_sections == &b.arrangement_sections
        && auto_first_section == &b.auto_first_section)
        || matches!(
            (auto_first_section, b.auto_first_section),
            (
                crate::AutoFirstSection::Armed | crate::AutoFirstSection::Active(_),
                crate::AutoFirstSection::Armed | crate::AutoFirstSection::Active(_),
            )
        );
    if !aliases_match
        || native_sources != &b.native_sources
        || !auto_sections_match
        || arrangement_locators != &b.arrangement_locators
        || mark_types != &b.mark_types
        || tuning != &b.tuning
        || routing != &b.routing
        || audio_feeds != &b.audio_feeds
        || midi_routes != &b.midi_routes
        || sidechains != &b.sidechains
        || device_output_routes != &b.device_output_routes
        || import_provenance != &b.import_provenance
        || sample_rate != &b.sample_rate
        || sample_rate_mode != &b.sample_rate_mode
        || assets != &b.assets
        || returns != &b.returns
        || loop_region != &b.loop_region
        || master_gain != &b.master_gain
        || main_devices != &b.main_devices
        || tempo_map != &b.tempo_map
        || meter_map != &b.meter_map
        || tracks.len() != b.tracks.len()
    {
        return false;
    }
    tracks.iter().zip(&b.tracks).all(|(a, b)| {
        if a.ptr_eq(b) {
            return true;
        }
        let crate::TrackData {
            group_output_mutes,
            focal_ranges,
            tags,
            kind,
            parent_group,
            color,
            gain_lane,
            balance_lane,
            mute_lane,
            send_lanes,
            frozen,
            output_destination,
            input_monitoring,
            id,
            name,
            automatic_name,
            gain,
            balance,
            muted,
            soloed,
            devices,
            midi_processor,
            instrument,
            retained_source_path,
            instrument_position,
            content,
            sends,
        } = &**a;
        let GainLane {
            base,
            spans,
            recording_epoch: _,
        } = gain_lane;
        let TrackContent {
            audio_clips,
            midi_clips: _,
        } = &**content;
        kind == &b.kind
            && parent_group == &b.parent_group
            && output_destination == &b.output_destination
            && input_monitoring == &b.input_monitoring
            && color == &b.color
            && id == &b.id
            && tags == &b.tags
            && group_output_mutes == &b.group_output_mutes
            && focal_ranges == &b.focal_ranges
            && name == &b.name
            && automatic_name == &b.automatic_name
            && gain == &b.gain
            && balance == &b.balance
            && muted == &b.muted
            && soloed == &b.soloed
            && devices == &b.devices
            && midi_processor == &b.midi_processor
            && instrument == &b.instrument
            && retained_source_path == &b.retained_source_path
            && instrument_position == &b.instrument_position
            && sends == &b.sends
            && balance_lane == &b.balance_lane
            && mute_lane == &b.mute_lane
            && send_lanes == &b.send_lanes
            && frozen == &b.frozen
            && base == &b.gain_lane.base
            && spans == &b.gain_lane.spans
            && audio_clips == &b.content.audio_clips
    })
}

mod preflight;
#[cfg(test)]
mod tests;
