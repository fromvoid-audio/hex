//! Persistent source identity is independent of every clip placement. The source
//! registry owns immutable content; a separate clip-ID index owns membership.
//! Explicit parent application copies the picked member's current local settings
//! to the group. There is no distinguished original clip or hidden reset default.
use crate::{
    AliasSourceId, AssetId, AudioClipContent, BeatTime, ClipId, Invalid, MidiContent, MidiNote,
    MidiNoteSnapshot, NoteId, Project,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Content {
    Audio {
        asset: AssetId,
        content: Arc<AudioClipContent>,
    },
    Midi(Arc<MidiContent>),
    ConsoleAudio(AssetId),
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ClipAliases {
    pub(crate) sources: BTreeMap<AliasSourceId, Content>,
    pub(crate) members: BTreeMap<ClipId, AliasSourceId>,
}
/// Complete source payloads are stored once; member MIDI snapshots contain no
/// inline notes. A reference is explicit even when its source has no notes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClipAliasesSnapshot {
    pub sources: Vec<AliasSourceSnapshot>,
    pub members: Vec<AliasMemberSnapshot>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AliasSourceSnapshot {
    pub id: u64,
    pub content: AliasContentSnapshot,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AliasContentSnapshot {
    Audio {
        asset: u64,
        content: Arc<AudioClipContent>,
    },
    Midi {
        source_length_raw: u64,
        notes: Vec<MidiNoteSnapshot>,
        expression_lanes: Vec<crate::MidiExpressionLane>,
    },
    ConsoleAudio {
        asset: u64,
    },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AliasMemberSnapshot {
    pub clip: u64,
    pub source: u64,
}
impl Project {
    /// Whether the project requires an alias-aware saved contract. Includes
    /// both inventories so an inconsistent private candidate cannot downgrade.
    pub fn has_clip_aliases(&self) -> bool {
        !self.aliases.sources.is_empty() || !self.aliases.members.is_empty()
    }
    /// Explicit persistent source membership, never inferred from pointer sharing.
    pub fn clip_alias(&self, clip: ClipId) -> Option<AliasSourceId> {
        self.aliases.members.get(&clip).copied()
    }
    /// Copy only the alias inventory for storage adapters without snapshotting the whole project.
    pub fn clip_aliases_snapshot(&self) -> ClipAliasesSnapshot {
        self.aliases.snapshot()
    }
    /// Directly validate clip alias inventory, source payloads, note limits,
    /// and member bindings in place without a full `Snapshot` + `Project` round-trip.
    pub(crate) fn validate_aliases(&self) -> Result<(), Invalid> {
        let aliases = &self.aliases;
        if aliases.sources.len() > crate::MAX_CLIPS || aliases.members.len() > crate::MAX_CLIPS {
            return Err(Invalid("clip alias inventory exceeds project limits"));
        }
        let mut seen_ids = BTreeSet::new();
        let mut alias_note_count = 0usize;
        for (source_id, content) in &aliases.sources {
            let raw = source_id.value();
            if raw == 0 || raw >= self.next_id || !seen_ids.insert(raw) {
                return Err(Invalid("invalid or duplicate alias source id"));
            }
            match content {
                Content::Audio { asset, content } => {
                    if !self.assets.contains_key(asset) {
                        return Err(Invalid("alias audio asset is missing"));
                    }
                    if matches!(
                        content.clock,
                        crate::AudioDomainClock::Frames(length)
                            if length > crate::MAX_AUDIO_DOMAIN_FRAMES
                    ) {
                        return Err(Invalid(
                            "linked audio exceeds the supported frame event extent",
                        ));
                    }
                }
                Content::ConsoleAudio(asset) => {
                    if !self.assets.contains_key(asset) {
                        return Err(Invalid("alias console audio asset is missing"));
                    }
                }
                Content::Midi(content) => {
                    if content.source_length == BeatTime::ZERO {
                        return Err(Invalid("alias midi source must have positive length"));
                    }
                    alias_note_count = alias_note_count
                        .checked_add(content.notes.len())
                        .filter(|count| *count <= crate::midi_note_capacity())
                        .ok_or(Invalid("alias note limit reached"))?;
                    for note in &content.notes {
                        let note_raw = note.id.value();
                        if note_raw == 0 || note_raw >= self.next_id || !seen_ids.insert(note_raw) {
                            return Err(Invalid("invalid or duplicate alias note id"));
                        }
                        crate::midi::validate_note(
                            note.start,
                            note.duration,
                            content.source_length,
                            note.pitch,
                            note.channel,
                            note.velocity,
                        )?;
                        note.expression.validate()?;
                        crate::midi::validate_note_expression_points(
                            &note.expression_points,
                            note.duration,
                        )?;
                    }
                    crate::midi_note_overwrite::validate_occupancy(&content.notes)?;
                    crate::midi::validate_expression_lanes(
                        &content.expression_lanes,
                        content.source_length,
                    )?;
                }
            }
        }
        let mut remaining = crate::midi_note_capacity() - alias_note_count;
        let mut referenced_sources = BTreeSet::new();
        let mut found = 0;
        for (id, placement) in placements(self) {
            let Some(source_id) = aliases.members.get(&id) else {
                if let Placement::Midi { source, .. } = placement {
                    remaining = remaining
                        .checked_sub(source.notes().len())
                        .ok_or(Invalid("project note limit reached"))?;
                }
                continue;
            };
            if id.value() == 0 {
                return Err(Invalid("invalid or duplicate alias member reference"));
            }
            found += 1;
            referenced_sources.insert(*source_id);
            let stored = aliases
                .sources
                .get(source_id)
                .ok_or(Invalid("alias source missing"))?;
            placement.needs_binding(stored)?;
            match placement {
                Placement::Midi {
                    arrangement: Some(clip),
                    ..
                } => {
                    clip.source_playback()?;
                }
                Placement::Midi {
                    source,
                    arrangement: None,
                } => {
                    source.playback_for_duration(source.source_length())?;
                }
                Placement::Audio(clip) => crate::audio_edit::validate_clip(self, clip)?,
                Placement::ConsoleAudio(_) => {}
            }
        }
        if found != aliases.members.len() {
            return Err(Invalid("alias member missing"));
        }
        if referenced_sources.len() != aliases.sources.len() {
            return Err(Invalid("orphan alias source"));
        }
        Ok(())
    }
}
fn snapshot_source(id: AliasSourceId, source: &Content) -> AliasSourceSnapshot {
    AliasSourceSnapshot {
        id: id.value(),
        content: match source {
            Content::Audio { asset, content } => AliasContentSnapshot::Audio {
                asset: asset.value(),
                content: Arc::clone(content),
            },
            Content::Midi(content) => AliasContentSnapshot::Midi {
                source_length_raw: content.source_length.raw(),
                notes: content.notes.iter().map(MidiNoteSnapshot::from).collect(),
                expression_lanes: content.expression_lanes.clone(),
            },
            Content::ConsoleAudio(asset) => AliasContentSnapshot::ConsoleAudio {
                asset: asset.value(),
            },
        },
    }
}
impl ClipAliases {
    pub(crate) fn snapshot(&self) -> ClipAliasesSnapshot {
        ClipAliasesSnapshot {
            sources: self
                .sources
                .iter()
                .map(|(id, source)| snapshot_source(*id, source))
                .collect(),
            members: self
                .members
                .iter()
                .map(|(clip, source)| AliasMemberSnapshot {
                    clip: clip.value(),
                    source: source.value(),
                })
                .collect(),
        }
    }
    pub(crate) fn snapshot_for_clips(
        &self,
        clips: impl Iterator<Item = ClipId>,
    ) -> Result<ClipAliasesSnapshot, Invalid> {
        if self.members.is_empty() {
            return Ok(ClipAliasesSnapshot::default());
        }
        let mut sources = BTreeSet::new();
        let mut members = Vec::new();
        for clip in clips {
            if let Some(&source) = self.members.get(&clip) {
                sources.insert(source);
                members.push(AliasMemberSnapshot {
                    clip: clip.value(),
                    source: source.value(),
                });
            }
        }
        members.sort_unstable_by_key(|member| member.clip);
        let sources = sources
            .into_iter()
            .map(|id| {
                self.sources
                    .get(&id)
                    .map(|content| snapshot_source(id, content))
                    .ok_or(Invalid("linked source no longer exists"))
            })
            .collect::<Result<_, _>>()?;
        Ok(ClipAliasesSnapshot { sources, members })
    }

    pub(crate) fn from_snapshot(
        snapshot: ClipAliasesSnapshot,
        ids: &mut BTreeSet<u64>,
        max_id: &mut u64,
    ) -> Result<(Self, usize), Invalid> {
        if snapshot.sources.len() > crate::MAX_CLIPS || snapshot.members.len() > crate::MAX_CLIPS {
            return Err(Invalid("clip alias inventory exceeds project limits"));
        }
        let mut result = Self::default();
        let mut note_count = 0usize;
        for source in snapshot.sources {
            crate::snapshot::insert_id(source.id, ids, max_id)?;
            let content = match source.content {
                AliasContentSnapshot::Audio { asset, content } => {
                    if matches!(content.clock, crate::AudioDomainClock::Frames(length)
                        if length > crate::MAX_AUDIO_DOMAIN_FRAMES)
                    {
                        return Err(Invalid(
                            "linked audio exceeds the supported frame event extent",
                        ));
                    }
                    Content::Audio {
                        asset: AssetId(asset),
                        content,
                    }
                }
                AliasContentSnapshot::ConsoleAudio { asset } => {
                    Content::ConsoleAudio(AssetId(asset))
                }
                AliasContentSnapshot::Midi {
                    source_length_raw,
                    notes,
                    expression_lanes,
                } => {
                    let length = BeatTime::from_raw(source_length_raw);
                    if length == BeatTime::ZERO {
                        return Err(Invalid("alias midi source must have positive length"));
                    }
                    note_count = note_count
                        .checked_add(notes.len())
                        .filter(|count| *count <= crate::midi_note_capacity())
                        .ok_or(Invalid("alias note limit reached"))?;
                    let mut compiled = Vec::new();
                    compiled
                        .try_reserve_exact(notes.len())
                        .map_err(|_| Invalid("could not reserve alias notes"))?;
                    for note in notes {
                        crate::snapshot::insert_id(note.id, ids, max_id)?;
                        let start = BeatTime::from_raw(note.start_raw);
                        let duration = BeatTime::from_raw(note.duration_raw);
                        crate::midi::validate_note(
                            start,
                            duration,
                            length,
                            note.pitch,
                            note.channel,
                            note.velocity,
                        )?;
                        note.expression.validate()?;
                        crate::midi::validate_note_expression_points(
                            &note.expression_points,
                            duration,
                        )?;
                        compiled.push(MidiNote {
                            id: NoteId(note.id),
                            active: note.active,
                            start,
                            duration,
                            pitch: note.pitch,
                            channel: note.channel,
                            velocity: note.velocity,
                            expression: note.expression,
                            expression_points: note.expression_points,
                        });
                    }
                    crate::midi_note_overwrite::validate_occupancy(&compiled)?;
                    crate::midi::validate_expression_lanes(&expression_lanes, length)?;
                    Content::Midi(Arc::new(MidiContent {
                        source_length: length,
                        notes: compiled,
                        expression_lanes,
                    }))
                }
            };
            if result
                .sources
                .insert(AliasSourceId(source.id), content)
                .is_some()
            {
                return Err(Invalid("duplicate alias source"));
            }
        }
        for member in snapshot.members {
            if member.clip == 0
                || !result.sources.contains_key(&AliasSourceId(member.source))
                || result
                    .members
                    .insert(ClipId(member.clip), AliasSourceId(member.source))
                    .is_some()
            {
                return Err(Invalid("invalid or duplicate alias member reference"));
            }
        }
        // Member admission already proved that every reference resolves.
        let used: BTreeSet<_> = result.members.values().copied().collect();
        if used.len() != result.sources.len() {
            return Err(Invalid("orphan alias source"));
        }
        Ok((result, note_count))
    }
    pub(crate) fn midi_content(&self, clip: ClipId) -> Result<Option<Arc<MidiContent>>, Invalid> {
        let Some(id) = self.members.get(&clip) else {
            return Ok(None);
        };
        match self.sources.get(id) {
            Some(Content::Midi(content)) => Ok(Some(Arc::clone(content))),
            _ => Err(Invalid("alias source kind differs from midi member")),
        }
    }
    pub(crate) fn validate_and_bind(&self, project: &mut Project) -> Result<(), Invalid> {
        if self.members.is_empty() {
            return Ok(());
        }
        let mut found = 0;
        let mut lookup = |id: ClipId| -> Result<Option<&Content>, Invalid> {
            let Some(source) = self.members.get(&id) else {
                return Ok(None);
            };
            found += 1;
            self.sources
                .get(source)
                .map(Some)
                .ok_or(Invalid("alias source missing"))
        };
        // Placement IDs are globally unique. Only detach a shared track
        // when an equal, independently owned payload needs rebinding.
        for track in &mut project.tracks {
            for index in 0..track.midi_clips().len() {
                let clip = &track.midi_clips()[index];
                if let Some(source) = lookup(clip.id)?
                    && let Some(content) = source.midi_binding(&clip.source)?
                {
                    Arc::make_mut(&mut track.content.midi_clips[index].source).content = content;
                }
            }
            for index in 0..track.clips().len() {
                let clip = &track.clips()[index];
                if let Some(source) = lookup(clip.id)?
                    && let Some(content) = source.audio_binding(clip)?
                {
                    let edit = track.content.audio_clips[index]
                        .audio_edit_mut()
                        .ok_or(Invalid("alias audio member has no processing root"))?;
                    Arc::make_mut(&mut edit.domain).content = content;
                }
            }
        }
        for index in 0..project.session.cells.len() {
            match &project.session.cells[index].content {
                crate::SessionCellContent::Midi(clip) => {
                    if let Some(source) = lookup(clip.id)?
                        && let Some(content) = source.midi_binding(&clip.source)?
                        && let crate::SessionCellContent::Midi(target) =
                            &mut project.session.cells[index].content
                    {
                        Arc::make_mut(&mut target.source).content = content;
                    }
                }
                crate::SessionCellContent::Audio(clip) => {
                    if let Some(source) = lookup(clip.id())?
                        && *source != Content::ConsoleAudio(clip.asset())
                    {
                        return Err(Invalid("alias console audio member differs from source"));
                    }
                }
                crate::SessionCellContent::Stop => {}
            }
        }
        if found != self.members.len() {
            return Err(Invalid("alias member missing"));
        }
        Ok(())
    }

    pub(crate) fn validate_in_place(
        &self,
        ids: &mut BTreeSet<u64>,
        max_id: &mut u64,
    ) -> Result<usize, Invalid> {
        if self.sources.len() > crate::MAX_CLIPS || self.members.len() > crate::MAX_CLIPS {
            return Err(Invalid("clip alias inventory exceeds project limits"));
        }
        let mut note_count = 0usize;
        for (&source_id, content) in &self.sources {
            crate::snapshot::insert_id(source_id.value(), ids, max_id)?;
            match content {
                Content::Audio { content, .. } => {
                    if matches!(content.clock, crate::AudioDomainClock::Frames(length)
                        if length > crate::MAX_AUDIO_DOMAIN_FRAMES)
                    {
                        return Err(Invalid(
                            "linked audio exceeds the supported frame event extent",
                        ));
                    }
                }
                Content::ConsoleAudio(_) => {}
                Content::Midi(midi) => {
                    let length = midi.source_length;
                    if length == BeatTime::ZERO {
                        return Err(Invalid("alias midi source must have positive length"));
                    }
                    note_count = note_count
                        .checked_add(midi.notes.len())
                        .filter(|count| *count <= crate::midi_note_capacity())
                        .ok_or(Invalid("alias note limit reached"))?;
                    for note in &midi.notes {
                        crate::snapshot::insert_id(note.id.value(), ids, max_id)?;
                        crate::midi::validate_note(
                            note.start,
                            note.duration,
                            length,
                            note.pitch,
                            note.channel,
                            note.velocity,
                        )?;
                        note.expression.validate()?;
                        crate::midi::validate_note_expression_points(
                            &note.expression_points,
                            note.duration,
                        )?;
                    }
                    crate::midi_note_overwrite::validate_occupancy(&midi.notes)?;
                    crate::midi::validate_expression_lanes(&midi.expression_lanes, length)?;
                }
            }
        }
        let mut used = BTreeSet::new();
        for (&clip_id, &source_id) in &self.members {
            if clip_id.value() == 0 || !self.sources.contains_key(&source_id) {
                return Err(Invalid("invalid or duplicate alias member reference"));
            }
            used.insert(source_id);
        }
        if used.len() != self.sources.len() {
            return Err(Invalid("orphan alias source"));
        }
        Ok(note_count)
    }

    pub(crate) fn validate_bindings(&self, project: &Project) -> Result<(), Invalid> {
        if self.members.is_empty() {
            return Ok(());
        }
        let mut found = 0usize;
        for (id, placement) in placements(project) {
            let Some(source_id) = self.members.get(&id) else {
                continue;
            };
            found += 1;
            let stored = self
                .sources
                .get(source_id)
                .ok_or(Invalid("alias source missing"))?;
            let _ = placement.needs_binding(stored)?;
        }
        if found != self.members.len() {
            return Err(Invalid("alias member missing"));
        }
        Ok(())
    }
}

pub(crate) enum Placement<'a> {
    Midi {
        source: &'a crate::MidiSource,
        arrangement: Option<&'a crate::MidiClip>,
    },
    Audio(&'a crate::Clip),
    ConsoleAudio(AssetId),
}

impl Placement<'_> {
    pub(crate) fn needs_binding(&self, stored: &Content) -> Result<bool, Invalid> {
        match self {
            Self::Midi { source, .. } => Ok(stored.midi_binding(source)?.is_some()),
            Self::Audio(clip) => Ok(stored.audio_binding(clip)?.is_some()),
            Self::ConsoleAudio(asset) if *stored == Content::ConsoleAudio(*asset) => Ok(false),
            Self::ConsoleAudio(_) => Err(Invalid("alias console audio member differs from source")),
        }
    }
}

pub(crate) fn placements(project: &Project) -> impl Iterator<Item = (ClipId, Placement<'_>)> {
    let arrangement = project.tracks.iter().flat_map(|row| {
        let audio = row.clips().iter().map(|c| (c.id, Placement::Audio(c)));
        let midi = row.midi_clips().iter().map(|c| {
            (
                c.id,
                Placement::Midi {
                    source: &c.source,
                    arrangement: Some(c),
                },
            )
        });
        audio.chain(midi)
    });
    let session = project
        .session
        .cells
        .iter()
        .filter_map(|cell| match &cell.content {
            crate::SessionCellContent::Midi(c) => Some((
                c.id,
                Placement::Midi {
                    source: &c.source,
                    arrangement: None,
                },
            )),
            crate::SessionCellContent::Audio(c) => {
                Some((c.id(), Placement::ConsoleAudio(c.asset())))
            }
            crate::SessionCellContent::Stop => None,
        });
    arrangement.chain(session)
}

impl Content {
    fn midi_binding(
        &self,
        source: &crate::MidiSource,
    ) -> Result<Option<Arc<MidiContent>>, Invalid> {
        let Self::Midi(content) = self else {
            return Err(Invalid("alias source kind differs from midi member"));
        };
        if Arc::ptr_eq(&source.content, content) {
            return Ok(None);
        }
        if source.content != *content {
            return Err(Invalid("alias midi member contradicts source"));
        }
        Ok(Some(Arc::clone(content)))
    }

    fn audio_binding(&self, clip: &crate::Clip) -> Result<Option<Arc<AudioClipContent>>, Invalid> {
        let Self::Audio { asset, content } = self else {
            return Err(Invalid("alias source kind differs from audio member"));
        };
        if clip.asset != *asset {
            return Err(Invalid("alias audio media differs from source"));
        }
        let edit = clip
            .audio_edit()
            .ok_or(Invalid("alias audio member has no processing root"))?;
        if Arc::ptr_eq(&edit.domain.content, content) {
            return Ok(None);
        }
        if edit.domain.content != *content {
            return Err(Invalid("alias audio member contradicts source"));
        }
        Ok(Some(Arc::clone(content)))
    }
}

#[cfg(test)]
#[path = "clip_alias_tests.rs"]
mod tests;
