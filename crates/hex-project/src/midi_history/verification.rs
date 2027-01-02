use super::*;

pub(super) fn birth_volume(
    source: &Project,
    copied: Option<ClipId>,
    volume: &crate::MidiClipVolume,
) -> bool {
    match copied {
        Some(clip) => source.midi_clip_volume(clip) == Some(volume),
        None => volume.is_unity(),
    }
}
pub(super) fn source_shell_with_extent(
    a: &MidiSource,
    b: &MidiSource,
    length: Option<BeatTime>,
) -> bool {
    match length {
        None => source_shell(a, b),
        Some(length) => {
            a.source_length() <= length
                && b.source_length() == length
                && source_window_matches(a, b)
        }
    }
}
pub(super) fn source_shell(a: &MidiSource, b: &MidiSource) -> bool {
    a.source_length == b.source_length && source_window_matches(a, b)
}
pub(super) fn source_window_matches(a: &MidiSource, b: &MidiSource) -> bool {
    let MidiSource {
        content: _,
        source_start,
        loop_start,
        loop_end,
        looping,
        pattern_mode,
        generator,
        pattern_lengths,
        one_shot_boundary,
    } = a;
    (
        *source_start,
        *loop_start,
        *loop_end,
        *looping,
        *pattern_mode,
        generator,
        pattern_lengths,
        *one_shot_boundary,
    ) == (
        b.source_start,
        b.loop_start,
        b.loop_end,
        b.looping,
        b.pattern_mode,
        &b.generator,
        &b.pattern_lengths,
        b.one_shot_boundary,
    )
}
pub(super) fn notes_match(a: &MidiSource, b: &MidiSource, edit: Notes) -> bool {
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
pub(super) fn author_counts(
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

pub(super) fn exact_prefixes(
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

pub(super) fn prefix_matches(
    old: &crate::MidiNote,
    new: &crate::MidiNote,
    gate: Option<BeatTime>,
) -> bool {
    gate == Some(new.duration)
        && old.id == new.id
        && old.start == new.start
        && old.pitch == new.pitch
        && old.channel == new.channel
        && old.velocity == new.velocity
        && old.active == new.active
}
pub(super) fn birth_source(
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
            && !source.pattern_mode
            && source.generator().is_none()
            && source.pattern_lengths.is_empty()
            && source.source_length == length
            && source.source_start == BeatTime::ZERO
            && source.loop_start == BeatTime::ZERO
            && source.loop_end == length
            && source.one_shot_boundary == crate::MidiOneShotBoundary::SourceEnd
    }
}
pub(super) fn matching_clip_shell(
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
pub(super) enum MidiPlacement<'a> {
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
                    content_view,
                    return_length,
                    active,
                    playback_offset,
                    id,
                    name,
                    flavor,
                    source: _,
                    volume,
                    follow,
                } = a;
                *active == b.active
                    && *playback_offset == b.playback_offset
                    && *content_view == b.content_view
                    && *return_length == b.return_length
                    && *id == b.id
                    && *name == b.name
                    && *flavor == b.flavor
                    && *follow == b.follow
                    && (volume_edit || volume == &b.volume)
            }
            _ => false,
        }
    }
}

pub(super) fn midi_placements(
    project: &Project,
) -> impl Iterator<Item = (Location, MidiPlacement<'_>)> {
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

pub(super) fn linked_peers_match(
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

pub(super) fn same_shell(
    a: &Project,
    b: &Project,
    alias_source: Option<crate::AliasSourceId>,
    kind: Kind,
) -> bool {
    let crate::SessionGrid {
        scenes: _,
        cells: _,
        pads,
    } = &*a.session;
    let Project {
        aliases,
        native_sources,
        arrangement_sections,
        auto_first_section,
        track_sounds,
        review_markers,
        arrangement_locators,
        tag_colors,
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
        target_gain_db,
        automation_write_style,
        groove_pool,
        metronome_settings,
        scene_metronome,
        main_devices,
        main_out_device_count,
        main_processing_bypassed,
        main_mono,
        main_automation_mode,
        reference_track,
        tempo_map,
        meter_map,
        parameter_reader: _,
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
        || pads != &b.session.pads
        || track_sounds != &b.track_sounds
        || review_markers != &b.review_markers
        || arrangement_locators != &b.arrangement_locators
        || tag_colors != &b.tag_colors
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
        || target_gain_db != &b.target_gain_db
        || automation_write_style != &b.automation_write_style
        || groove_pool != &b.groove_pool
        || metronome_settings != &b.metronome_settings
        || scene_metronome != &b.scene_metronome
        || main_devices != &b.main_devices
        || main_out_device_count != &b.main_out_device_count
        || main_processing_bypassed != &b.main_processing_bypassed
        || main_mono != &b.main_mono
        || main_automation_mode != &b.main_automation_mode
        || reference_track != &b.reference_track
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
            group_track_limit,
            color,
            gain_lane,
            balance_lane,
            mute_lane,
            send_lanes,
            group_device_automation,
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
            solo_locked,
            processing_bypassed,
            automation_mode,
            devices,
            out_device_count,
            midi_processors,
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
            && group_track_limit == &b.group_track_limit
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
            && solo_locked == &b.solo_locked
            && processing_bypassed == &b.processing_bypassed
            && automation_mode == &b.automation_mode
            && devices == &b.devices
            && out_device_count == &b.out_device_count
            && midi_processors == &b.midi_processors
            && instrument == &b.instrument
            && retained_source_path == &b.retained_source_path
            && instrument_position == &b.instrument_position
            && sends == &b.sends
            && balance_lane == &b.balance_lane
            && mute_lane == &b.mute_lane
            && send_lanes == &b.send_lanes
            && group_device_automation == &b.group_device_automation
            && frozen == &b.frozen
            && base == &b.gain_lane.base
            && spans == &b.gain_lane.spans
            && audio_clips == &b.content.audio_clips
    })
}
