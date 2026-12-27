//! Device handoff metadata construction quotes and mutable-track continuity queries.

use super::*;

impl PreparedArrangementMidiSource {
    fn same_active_source(&self, old: &Self) -> bool {
        self.active
            && old.active
            && self.id == old.id
            && self.content_view == old.content_view
            && self.source == old.source
            && self.playback_offset == old.playback_offset
    }

    fn changed_loop_scope_from(&self, old: &Self) -> bool {
        self.loop_scope != old.loop_scope
            && self.active
            && old.active
            && self.start == old.start
            && self.length == old.length
            && self.content_view == old.content_view
            && self.playback_offset == old.playback_offset
    }

    /// Edited notes in an unmoved placement. Growing the source to fit a
    /// moved note may also extend the placement's length.
    fn edits_notes_of(&self, old: &Self) -> bool {
        self.active
            && old.active
            && self.source != old.source
            && self.start == old.start
            && self.loop_scope == old.loop_scope
            && self.content_view == old.content_view
            && self.playback_offset == old.playback_offset
    }

    /// A right trim can shorten a gate but cannot expose a new onset.
    fn retains_onsets_from(&self, old: &Self) -> bool {
        self.same_active_source(old) && self.start == old.start && self.length <= old.length
    }
}

impl PreparedMutableTrackRevision {
    fn arrangement_clip(
        &self,
        clip: hex_project::ClipId,
    ) -> Option<&PreparedArrangementMidiSource> {
        self.arrangement_midi_sources
            .binary_search_by_key(&clip, |source| source.id)
            .ok()
            .and_then(|index| self.arrangement_midi_sources.get(index))
    }
}

impl PreparedRevision {
    /// Preallocation quote for ordinary compilation's complete predecessor evidence. Counts
    /// canonical source/state backing conservatively, including shared duplicates. One additional
    /// same-project descriptor set is reserved for tuning-continuation validation scratch; this
    /// construction-only allowance does not multiply retained inventory. Native source program
    /// construction is separately quoted once, including retained/temporary overlap. Actual Vec
    /// capacities are checked after construction. Legacy closed compilation is unchanged.
    pub fn device_handoff_metadata_construction_bytes(project: &Project) -> Result<usize, Invalid> {
        Self::device_handoff_metadata_construction_bytes_with_input(project, None)
    }

    /// Ordinary construction with one optional source-owned automation target.
    pub fn device_handoff_metadata_construction_bytes_with_input(
        project: &Project,
        native_input: Option<crate::NativeParameterInputTarget>,
    ) -> Result<usize, Invalid> {
        let bytes = (|| {
            let mut bytes = project
                .tracks()
                .len()
                .checked_mul(std::mem::size_of::<PreparedMutableTrackRevision>())?;
            for track in project.tracks() {
                bytes = bytes.checked_add(
                    track
                        .devices()
                        .len()
                        .checked_mul(std::mem::size_of::<PreparedDeviceIdentity>())?,
                )?;
                for device in track.instrument().into_iter().chain(track.devices()) {
                    bytes = bytes.checked_add(device.state().retained_control_metadata_bytes()?)?;
                }
                let source = project.track(project.midi_source_track(track.id()))?;
                bytes = bytes.checked_add(
                    source
                        .midi_clips()
                        .len()
                        .checked_mul(std::mem::size_of::<PreparedArrangementMidiSource>())?,
                )?;
                for clip in source.midi_clips() {
                    bytes = bytes
                        .checked_add(clip.source_identity().retained_control_metadata_bytes()?)?;
                }
            }
            bytes
                .checked_add(authored_midi::construction_bytes(project).ok()?)?
                .checked_add(crate::PreparedSourceRouting::construction_bytes(project))?
                .checked_add(crate::source_effect_stage::metadata::construction_bytes(
                    project,
                    native_input,
                )?)
        })();
        let programs = crate::foreign_automation::candidate::quote_instruments(project)
            .map_err(|_| Invalid("vst3 instrument automation reservation overflow"))?;
        let candidate = bytes
            .and_then(|bytes| bytes.checked_add(programs))
            .ok_or(Invalid("device handoff metadata byte count overflow"))?;
        // Tuning continuation validates same_except_tuning before rebuilding predecessor
        // descriptors. It may coexist with the candidate; reserve that finite worst case even
        // when this generic preparation call does not know whether validation will be requested.
        let predecessor_validation_scratch = candidate;
        let native_programs = PreparedSessionInventory::instrument_automation_construction_bytes(
            project,
            native_input,
        )?;
        candidate
            .checked_add(predecessor_validation_scratch)
            .and_then(|bytes| bytes.checked_add(native_programs))
            .ok_or(Invalid("device handoff construction byte count overflow"))
    }

    /// Actual ordinary predecessor-evidence capacity. This conservative control-metadata
    /// allowance is retained per immutable graph until control destroys that graph, independently
    /// of migrating source leases. It is not a closed constructor or shared-allocation proof.
    pub(crate) fn device_handoff_metadata_bytes(&self) -> Result<usize, crate::AudioStorageError> {
        if self.device_resource_scope.is_none() {
            return Ok(0);
        }
        let bytes = (|| {
            let mut bytes = self
                .mutable_track_revisions
                .capacity()
                .checked_mul(std::mem::size_of::<PreparedMutableTrackRevision>())?;
            for track in &self.mutable_track_revisions {
                bytes = bytes.checked_add(
                    track
                        .effects
                        .capacity()
                        .checked_mul(std::mem::size_of::<PreparedDeviceIdentity>())?,
                )?;
                bytes = bytes.checked_add(
                    track
                        .arrangement_midi_sources
                        .capacity()
                        .checked_mul(std::mem::size_of::<PreparedArrangementMidiSource>())?,
                )?;
                for device in track.instrument.iter().chain(&track.effects) {
                    bytes = bytes.checked_add(device.state.retained_control_metadata_bytes()?)?;
                }
                for clip in &track.arrangement_midi_sources {
                    bytes = bytes.checked_add(clip.source.retained_control_metadata_bytes()?)?;
                }
            }
            for track in &self.arrangement().tracks {
                if let Some(program) = track
                    .foreign_instrument
                    .as_ref()
                    .and_then(|instrument| instrument.automation.foreign())
                {
                    bytes = bytes.checked_add(program.storage_bytes())?;
                }
            }
            bytes
                .checked_add(authored_midi::retained_bytes(&self.authored_midi_sources)?)?
                .checked_add(self.source_routing.retained_bytes())?
                .checked_add(crate::source_effect_stage::metadata::retained_bytes(
                    &self.arrangement().source_effects,
                )?)
        })();
        bytes.ok_or(crate::AudioStorageError::Overflow)
    }

    /// An authored slot discontinuity permits suppression of pre-cut gates, never chasing them.
    /// Both graphs need ordinary complete evidence; absent legacy evidence grants no exception.
    pub(crate) fn fresh_mutable_device_install(&self, candidate: &Self, track: TrackId) -> bool {
        if self.device_resource_scope.is_none()
            || candidate.device_resource_scope.is_none()
            || self.arrangement.shared_contexts().tuning_identity()
                != candidate.arrangement.shared_contexts().tuning_identity()
        {
            return false;
        }
        let Some(new) = candidate.mutable_track_revision(track) else {
            return false;
        };
        let Some(new_device) = new.instrument.as_ref().filter(|device| !device.bypassed) else {
            return false;
        };
        let Some(old) = self.mutable_track_revision(track) else {
            // Complete ordinary evidence distinguishes a genuinely new canonical track.
            return !self
                .arrangement
                .tracks()
                .iter()
                .any(|old| old.canonical_track_id() == Some(track));
        };
        old.instrument.as_ref().is_none_or(|device| {
            device.bypassed || device.id != new_device.id || device.state != new_device.state
        })
    }

    /// Missing DSP history is suppressed for a genuinely added/restored or newly enabled
    /// authored note. Complete evidence prevents a moved clip or an old note outside playback
    /// markers from being mistaken for a new note. This grants no voice/history continuity.
    pub(crate) fn newly_authored_mutable_note(
        &self,
        candidate: &Self,
        key: crate::mutable_instrument::MutableOccurrenceKey,
        session: bool,
    ) -> bool {
        if self.device_resource_scope.is_none()
            || candidate.device_resource_scope.is_none()
            || !self.mutable_track_topology_matches(candidate, key.track)
        {
            return false;
        }
        let source = |revision: &Self| {
            revision
                .mutable_track_revision(key.track)
                .map(|track| track.midi_source_track)
        };
        let (Some(old_root), Some(new_root)) = (source(self), source(candidate)) else {
            return false;
        };
        old_root == new_root
            && authored_midi::newly_authored(
                &self.authored_midi_sources,
                &candidate.authored_midi_sources,
                key.clip,
                key.note,
                new_root,
                session,
            )
    }

    /// Exact authored inactivity for an existing prepared MIDI instance. Missing
    /// or deleted clips retain their separate handoff policy. Routed sources
    /// are queried through their destination's canonical descriptor.
    pub(crate) fn midi_clip_inactive(&self, track: TrackId, clip: hex_project::ClipId) -> bool {
        if let Some(clip) = self.session.midi_clip_for_track(clip, track) {
            return !clip.active;
        }
        self.source_track_revision(track)
            .and_then(|source| source.arrangement_clip(clip))
            .is_some_and(|clip| !clip.active)
    }

    pub(crate) fn arrangement_midi_start(
        &self,
        track: TrackId,
        clip: hex_project::ClipId,
    ) -> Option<hex_project::BeatTime> {
        self.source_track_revision(track)
            .and_then(|source| source.arrangement_clip(clip))
            .map(|source| source.start)
    }

    pub(crate) fn midi_note_inactive(
        &self,
        clip: hex_project::ClipId,
        note: hex_project::NoteId,
    ) -> bool {
        authored_midi::inactive_note(&self.authored_midi_sources, clip, note)
    }

    /// A retained prefix is a strict narrowing of the same source clock, not
    /// an edited/replaced source. Handoff separately validates clock/loop and
    /// actual dispatched occurrence proofs before allowing a shorter gate.
    pub(crate) fn retained_midi_prefix_end(
        &self,
        candidate: &Self,
        key: crate::mutable_instrument::MutableOccurrenceKey,
    ) -> Option<(hex_project::BeatTime, u64)> {
        let old = self.source_track_revision(key.track)?;
        let new = candidate.source_track_revision(key.track)?;
        if !old.topology_matches(new) || old.midi_source_track != new.midi_source_track {
            return None;
        }
        let old = old.arrangement_clip(key.clip)?;
        let new = new.arrangement_clip(key.clip)?;
        (new.length < old.length && new.retains_onsets_from(old))
            .then(|| {
                new.start
                    .raw()
                    .checked_add(new.length.raw())
                    .map(|end| (hex_project::BeatTime::from_raw(end), new.end_frame))
            })
            .flatten()
    }

    /// A loop edit can change the onset represented by an iteration number.
    /// Require the same active placement and source route. This authorizes
    /// skipping past attacks only, never carrying an unverified gate.
    pub(crate) fn arrangement_loop_scope_changed(
        &self,
        candidate: &Self,
        key: crate::mutable_instrument::MutableOccurrenceKey,
    ) -> bool {
        self.source_track_revision(key.track)
            .zip(candidate.source_track_revision(key.track))
            .filter(|(old, new)| old.midi_source_track == new.midi_source_track)
            .and_then(|(old, new)| {
                old.arrangement_clip(key.clip)
                    .zip(new.arrangement_clip(key.clip))
            })
            .is_some_and(|(old, new)| new.changed_loop_scope_from(old))
    }

    /// A live note edit changes future attacks only. Moving a note so that its
    /// gate spans the cut must not replay the attack behind the playhead. This
    /// authorizes skipping that attack, never carrying an unverified gate.
    pub(crate) fn arrangement_notes_edited(
        &self,
        candidate: &Self,
        key: crate::mutable_instrument::MutableOccurrenceKey,
    ) -> bool {
        self.source_track_revision(key.track)
            .zip(candidate.source_track_revision(key.track))
            .filter(|(old, new)| old.midi_source_track == new.midi_source_track)
            .and_then(|(old, new)| {
                old.arrangement_clip(key.clip)
                    .zip(new.arrangement_clip(key.clip))
            })
            .is_some_and(|(old, new)| new.edits_notes_of(old))
    }

    /// Only for suppressing pre-cut onsets on a carried, already rendered
    /// source with unchanged timing. This does not prove a live voice or its
    /// note-off deadline. Lookup uses sorted track/clip IDs and COW identity.
    pub(crate) fn can_suppress_arrangement_onset(
        &self,
        candidate: &Self,
        key: crate::mutable_instrument::MutableOccurrenceKey,
    ) -> bool {
        self.source_track_revision(key.track)
            .zip(candidate.source_track_revision(key.track))
            .filter(|(old, new)| old.midi_source_track == new.midi_source_track)
            .is_some_and(|(old, new)| {
                let Some(clip) = new.arrangement_clip(key.clip) else {
                    return false;
                };
                // A scene insertion creates fresh clip IDs and shifts existing
                // placements. Neither it nor Undo should replay a past attack.
                clip.active
                    && match old.arrangement_clip(key.clip) {
                        Some(prior) if clip.start == prior.start => {
                            clip.retains_onsets_from(prior) || clip.changed_loop_scope_from(prior)
                        }
                        Some(prior) => {
                            clip.same_active_source(prior) && clip.length == prior.length
                        }
                        // Missing on this track can also mean a move from
                        // another owner. Only a globally new ID is fresh.
                        None => {
                            self.device_resource_scope.is_some()
                                && self
                                    .authored_midi_sources
                                    .binary_search_by_key(&key.clip, |source| source.id)
                                    .is_err()
                        }
                    }
            })
    }

    pub(crate) fn mutable_arrangement_sources_match(
        &self,
        candidate: &Self,
        track: TrackId,
    ) -> bool {
        let source_root = |revision: &Self| {
            revision
                .arrangement
                .tracks()
                .iter()
                .enumerate()
                .find(|(_, value)| value.canonical_track_id() == Some(track))
                .and_then(|(index, value)| {
                    revision
                        .arrangement
                        .tracks()
                        .get(value.midi_source_index.unwrap_or(index))
                })
                .and_then(crate::Track::canonical_track_id)
        };
        match (
            self.mutable_track_revision(track),
            candidate.mutable_track_revision(track),
        ) {
            (Some(old), Some(new)) => {
                source_root(self) == source_root(candidate) && old.arrangement_sources_match(new)
            }
            (None, Some(_)) => !self
                .arrangement
                .tracks()
                .iter()
                .any(|old| old.canonical_track_id() == Some(track)),
            _ => false,
        }
    }

    /// Callback-bounded equality of immutable Arrangement source identities.
    /// Source identity uses copy-on-write pointer equality, not note traversal.
    pub(crate) fn bounded_mutable_arrangement_sources_match(
        &self,
        candidate: &Self,
        track: TrackId,
        maximum: usize,
    ) -> bool {
        self.bounded_source_pair(candidate, track, maximum)
            .is_some_and(|(old, new)| old.arrangement_sources_match(new))
    }

    /// Only active clips can reserve authored voices. Compare their complete
    /// descriptors for capacity accounting, keeping the scan bounded even if
    /// every clip is muted. Device moves still require exact source equality.
    pub(crate) fn bounded_active_arrangement_sources_match(
        &self,
        candidate: &Self,
        track: TrackId,
        maximum: usize,
    ) -> bool {
        self.bounded_source_pair(candidate, track, maximum)
            .is_some_and(|(old, new)| {
                old.arrangement_midi_sources
                    .iter()
                    .filter(|clip| clip.active)
                    .eq(new
                        .arrangement_midi_sources
                        .iter()
                        .filter(|clip| clip.active))
            })
    }

    fn bounded_source_pair<'a>(
        &'a self,
        candidate: &'a Self,
        track: TrackId,
        maximum: usize,
    ) -> Option<(
        &'a PreparedMutableTrackRevision,
        &'a PreparedMutableTrackRevision,
    )> {
        self.source_track_revision(track)
            .zip(candidate.source_track_revision(track))
            .filter(|(old, new)| {
                old.midi_source_track == new.midi_source_track
                    && old.arrangement_midi_sources.len() <= maximum
                    && new.arrangement_midi_sources.len() <= maximum
            })
    }
}
