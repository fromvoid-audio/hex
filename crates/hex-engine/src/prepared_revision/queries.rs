//! Read-only accessors, streaming/preroll queries, retention/topology/retarget
//! matching, and handoff metadata byte accounting for [`PreparedRevision`].
use super::*;

impl PreparedRevision {
    /// Immutable contributor/receiver metadata; no independent DSP owner.
    pub fn source_routing(&self) -> &crate::PreparedSourceRouting {
        &self.source_routing
    }

    pub fn arrangement(&self) -> &Arc<PlaybackProject> {
        &self.arrangement
    }

    pub fn session(&self) -> &Arc<PreparedSessionInventory> {
        &self.session
    }

    pub fn midi_preview(&self) -> &Arc<MidiArrangementPreview> {
        &self.midi_preview
    }

    /// Borrow the actual immutable graph dependencies on control. Repeated
    /// bindings may appear in multiple clips; no allocation, clone or custody
    /// transfer occurs. Hosts must match these facts against retained catalogs.
    pub fn streamed_sources(&self) -> impl Iterator<Item = &crate::StreamedSourceMetadata> {
        self.arrangement
            .streamed_sources()
            .chain(
                self.session
                    .audio_clips()
                    .iter()
                    .filter_map(|clip| match clip.source() {
                        crate::compile::PreparedAudioSource::Streamed(source) => {
                            Some(source.as_ref())
                        }
                        crate::compile::PreparedAudioSource::Resident(_) => None,
                    }),
            )
    }
    /// Borrow the exact source metadata retained by compiled Arrangement clips.
    /// Duplicate clip references may repeat a source; Session-only clips and
    /// unused asset records are excluded. This inventory includes inactive clip
    /// entries and grants no file freshness, page readiness or source custody.
    /// Offline consumers must budget/deduplicate it and prepare each real demand.
    pub fn arrangement_stream_sources(
        &self,
    ) -> impl Iterator<Item = &crate::StreamedSourceMetadata> {
        self.arrangement.tracks().iter().flat_map(|track| {
            track.clips.iter().filter_map(|clip| {
                clip.metadata
                    .as_ref()
                    .and_then(|metadata| metadata.streamed.as_deref())
            })
        })
    }

    pub fn contains_streamed_sources(&self) -> bool {
        self.scalar_automation.is_some()
            || self.arrangement.contains_streamed_sources()
            || self.session.contains_streamed_sources()
    }

    /// Whether these immutable ordinary revisions are suitable for attempting
    /// a compensated Arrangement tempo cut. The callback still proves route,
    /// transport and delay-history continuity against the actual donor.
    pub fn can_schedule_ordinary_tempo_edit_from(&self, previous: &Self) -> bool {
        !self
            .session()
            .timing()
            .same_map(previous.session().timing())
            && [self, previous].into_iter().all(|revision| {
                let arrangement = revision.arrangement();
                arrangement.main_latency_frames() > 0
                    && revision.scalar_automation.is_none()
                    && arrangement.source_effects.is_empty()
                    && arrangement.tracks().iter().all(|track| {
                        track.instrument.is_none() || track.foreign_instrument.is_some()
                    })
            })
    }

    /// Whether the compiled Arrangement owns any enabled mutable instrument.
    /// Session-only inventory must not affect linear Arrangement range policy.
    pub fn has_arrangement_mutable_instruments(&self) -> bool {
        self.arrangement
            .tracks()
            .iter()
            .any(crate::Track::has_mutable_instrument)
    }

    /// Whether any active (non-bypassed) External Audio Effect or External
    /// Instrument is present across tracks, return buses, source effects, or
    /// the Main chain. Offline export entry points must reject revisions where
    /// this returns `true` rather than writing silently empty audio.
    pub fn has_active_external_hardware_devices(&self) -> bool {
        self.arrangement.has_active_external_hardware_devices()
    }

    /// Conservative, cursor-independent guard for live structural section edits
    /// and history. Existing mutable MIDI identities cannot be relocated or
    /// expose previously unplayed onsets without a separate history proof.
    /// Length-only retained prefixes remain eligible when no onset is exposed.
    /// Missing ordinary source evidence requires stopped preparation. This is
    /// a read-only control query, not runtime handoff admission or DSP custody.
    /// The section coordinator separately validates clock and transport fences.
    pub fn section_midi_relocation_requires_stop(&self, candidate: &Self) -> bool {
        if !self.has_arrangement_mutable_instruments()
            && !candidate.has_arrangement_mutable_instruments()
        {
            return false;
        }
        if self.device_resource_scope.is_none() || candidate.device_resource_scope.is_none() {
            return true;
        }
        for compiled in self
            .arrangement
            .tracks()
            .iter()
            .chain(candidate.arrangement.tracks())
        {
            if !compiled.has_mutable_instrument() {
                continue;
            }
            let Some(id) = compiled.canonical_track_id() else {
                return true;
            };
            let (Some(old), Some(new)) = (
                self.mutable_track_revision(id),
                candidate.mutable_track_revision(id),
            ) else {
                return true;
            };
            if old.midi_source_track != new.midi_source_track {
                return true;
            }
            for old_clip in &old.arrangement_midi_sources {
                let Some(new_clip) = new
                    .arrangement_midi_sources
                    .binary_search_by_key(&old_clip.id, |clip| clip.id)
                    .ok()
                    .and_then(|index| new.arrangement_midi_sources.get(index))
                else {
                    continue;
                };
                if old_clip.start != new_clip.start
                    || old_clip.playback_offset != new_clip.playback_offset
                    || old_clip.source != new_clip.source
                    || old_clip.content_view != new_clip.content_view
                {
                    return true;
                }
                if new_clip.length > old_clip.length {
                    let Some(track) = candidate
                        .arrangement
                        .tracks()
                        .iter()
                        .find(|track| track.canonical_track_id() == Some(id))
                    else {
                        return true;
                    };
                    let mut exposed = false;
                    if track
                        .for_each_mutable_midi_span(
                            old_clip.end_frame,
                            new_clip.end_frame,
                            |span| {
                                exposed |=
                                    span.clip == old_clip.id && span.start >= old_clip.end_frame;
                            },
                        )
                        .is_err()
                        || exposed
                    {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Whether an Arrangement seek must reconstruct stateful history instead
    /// of using the direct absolute-frame sampler path. Built-in Sine and
    /// Operator MIDI notes are deterministic functions of note age and gate
    /// duration, so they can be evaluated directly at a seek destination.
    /// Mutable Arrangement instruments and stateful track/return processors
    /// carry history and require preroll. Return processors are checked
    /// conservatively even when no current send reaches them.
    pub fn arrangement_seek_requires_preroll(&self) -> bool {
        chain_requires_history(&self.arrangement.main_device_chain)
            || self.arrangement.tracks().iter().any(|track| {
                track.has_mutable_instrument() || chain_requires_history(&track.device_chain)
            })
            || self
                .arrangement
                .return_buses()
                .iter()
                .any(|bus| chain_requires_history(&bus.device_chain))
    }

    /// A linear range render must also restore processors owned by shared
    /// instrument sources before taking the first output sample.
    pub fn arrangement_export_requires_preroll(&self) -> bool {
        self.arrangement_seek_requires_preroll()
            || self
                .arrangement
                .source_effects
                .iter()
                .any(|stage| chain_requires_history(&stage.instances))
    }

    /// A private finite renderer must replay the note history of foreign
    /// instruments before a nonzero bounce start.
    pub fn arrangement_bounce_requires_preroll(&self) -> bool {
        self.arrangement_export_requires_preroll()
            || self.arrangement.tracks().iter().any(|track| {
                track
                    .foreign_instrument
                    .as_ref()
                    .is_some_and(|node| !node.bypassed)
            })
    }

    /// Whether offline bounce/export starting at a non-zero timeline frame
    /// needs a short settling preroll before the earliest content onset so
    /// automated/modulated devices and foreign processors reach their target
    /// parameters before audio begins (preventing cold-start slew chirps/clicks).
    pub fn arrangement_requires_settling_preroll(&self) -> bool {
        self.scalar_automation.is_some()
            || chain_requires_settling(&self.arrangement.main_device_chain)
            || self
                .arrangement
                .source_effects
                .iter()
                .any(|stage| chain_requires_settling(&stage.instances))
            || self
                .arrangement
                .return_buses()
                .iter()
                .any(|bus| chain_requires_settling(&bus.device_chain))
            || self
                .arrangement
                .tracks()
                .iter()
                .enumerate()
                .any(|(index, track)| {
                    chain_requires_settling(&track.device_chain)
                        || track
                            .foreign_instrument
                            .as_ref()
                            .is_some_and(|node| !node.bypassed)
                        || track.instrument_id.is_some_and(|device| {
                            self.session
                                .instrument_automation_at(index, device)
                                .is_some()
                        })
                })
    }

    /// Earliest timeline frame where any compiled Arrangement audio clip, MIDI
    /// note onset, or MIDI expression event begins (`None` when the Arrangement
    /// contains no audio or MIDI content). Offline export and bounce preroll
    /// use this lower bound to seek past dead leading silence instead of
    /// replaying silent prefixes from frame zero.
    pub fn arrangement_earliest_content_frame(&self) -> Option<u64> {
        let mut earliest: Option<u64> = None;
        let mut consider = |frame: u64| {
            earliest = Some(earliest.map_or(frame, |current| current.min(frame)));
        };
        for track in self.arrangement.tracks() {
            for clip in &track.clips {
                consider(clip.start);
            }
            if let Some(instrument) = &track.instrument {
                for span in &instrument.spans {
                    consider(span.start);
                }
                for event in &instrument.expression_events {
                    consider(event.frame);
                }
            }
        }
        earliest
    }

    /// Source identity/configuration is independent of receiver position and
    /// every contributor's local effects. Reuse existing exact canonical device
    /// descriptors; this query creates no competing source/resource owner.
    pub(crate) fn analytic_context_for_track(&self, track: TrackId) -> Option<u16> {
        self.arrangement()
            .tracks()
            .iter()
            .position(|row| row.canonical_track_id() == Some(track))
            .and_then(|index| self.source_routing.source(index))
            .and_then(|source| self.arrangement.shared_contexts().index_for_source(source))
            .or_else(|| self.arrangement.shared_contexts().index_for_track(track))
    }

    pub(crate) fn track_retains_source_configuration(
        &self,
        candidate: &Self,
        track: TrackId,
    ) -> bool {
        let source = |revision: &Self| {
            revision
                .arrangement()
                .tracks()
                .iter()
                .position(|row| row.canonical_track_id() == Some(track))
                .filter(|index| revision.source_routing.receiver_index(*index).is_some())
                .and_then(|index| revision.source_routing.source(index))
        };
        source(self)
            .zip(source(candidate))
            .is_some_and(|(old, new)| {
                old == new && self.retained_source_configuration_matches(candidate, old)
            })
    }

    pub(crate) fn retained_source_identity_matches(
        &self,
        candidate: &Self,
        source: hex_project::SourceId,
    ) -> bool {
        let device = |revision: &Self| {
            revision
                .arrangement()
                .tracks()
                .iter()
                .enumerate()
                .find(|(index, track)| {
                    revision.source_routing.source(*index) == Some(source)
                        && track.receives_source_audio()
                })
                .and_then(|(_, track)| track.canonical_track_id())
                .and_then(|track| revision.mutable_track_revision(track))
                .and_then(|track| track.instrument.as_ref())
                .map(|device| (device.id, device.state.type_id(), device.bypassed))
        };
        // Retargeting may change tuning/state only through the target-bound
        // provider proof. Exact configuration matching below still includes
        // tuning; source identity alone never grants runtime compatibility.
        device(self)
            .zip(device(candidate))
            .is_some_and(|(old, new)| old == new)
    }

    pub(crate) fn retained_source_configuration_matches(
        &self,
        candidate: &Self,
        source: hex_project::SourceId,
    ) -> bool {
        fn instrument(
            revision: &PreparedRevision,
            source: hex_project::SourceId,
        ) -> Option<&PreparedDeviceIdentity> {
            revision
                .arrangement()
                .tracks()
                .iter()
                .enumerate()
                .find(|(index, track)| {
                    revision.source_routing.source(*index) == Some(source)
                        && track.receives_source_audio()
                })
                .and_then(|(_, track)| track.canonical_track_id())
                .and_then(|track| revision.mutable_track_revision(track))
                .and_then(|track| track.instrument.as_ref())
        }
        self.arrangement.shared_contexts().tuning_identity()
            == candidate.arrangement.shared_contexts().tuning_identity()
            && instrument(self, source)
                .zip(instrument(candidate, source))
                .is_some_and(|(old, new)| old == new)
    }

    /// Conservative callback-side source proof with bounded state comparison.
    pub(crate) fn retained_source_configuration_matches_on_callback(
        &self,
        candidate: &Self,
        source: hex_project::SourceId,
    ) -> bool {
        fn instrument(
            revision: &PreparedRevision,
            source: hex_project::SourceId,
        ) -> Option<&PreparedDeviceIdentity> {
            revision
                .arrangement()
                .tracks()
                .iter()
                .enumerate()
                .find(|(index, track)| {
                    revision.source_routing.source(*index) == Some(source)
                        && track.receives_source_audio()
                })
                .and_then(|(_, track)| track.canonical_track_id())
                .and_then(|track| revision.mutable_track_revision(track))
                .and_then(|track| track.instrument.as_ref())
        }
        self.arrangement.shared_contexts().tuning_identity()
            == candidate.arrangement.shared_contexts().tuning_identity()
            && instrument(self, source)
                .zip(instrument(candidate, source))
                .is_some_and(|(old, new)| {
                    old.id == new.id
                        && old.parent == new.parent
                        && old.bypassed == new.bypassed
                        && old.state.processing_eq_on_callback(&new.state)
                })
    }

    pub(crate) fn mutable_track_topology_matches(&self, other: &Self, track: TrackId) -> bool {
        let Some(old) = self.mutable_track_revision(track) else {
            return false;
        };
        let Some(new) = other.mutable_track_revision(track) else {
            return false;
        };
        self.arrangement.shared_contexts().tuning_identity()
            == other.arrangement.shared_contexts().tuning_identity()
            && old.topology_matches(new)
    }

    /// The callback proves that an appended stage is native and downstream
    /// of this generator. Match the retained authored prefix and, for an
    /// Arrangement route, the exact authored notes.
    pub(crate) fn mutable_track_matches_at_latency_cut(
        &self,
        other: &Self,
        track: TrackId,
        arrangement: bool,
        native_append: bool,
    ) -> bool {
        let Some((old, new)) = self
            .mutable_track_revision(track)
            .zip(other.mutable_track_revision(track))
        else {
            return false;
        };
        self.arrangement.shared_contexts().tuning_identity()
            == other.arrangement.shared_contexts().tuning_identity()
            && old.generator_matches(new)
            && (old.effects == new.effects
                || native_append
                    && new
                        .effects
                        .split_last()
                        .is_some_and(|(_, prefix)| prefix == old.effects))
            && (!arrangement || old.arrangement_sources_match(new))
    }

    pub(crate) fn mutable_track_retarget_topology_matches(
        &self,
        other: &Self,
        track: TrackId,
    ) -> bool {
        let Some(old) = self.mutable_track_revision(track) else {
            return false;
        };
        let Some(new) = other.mutable_track_revision(track) else {
            return false;
        };
        old.retarget_topology_matches(new)
    }

    pub(crate) fn mutable_arrangement_track_matches(&self, other: &Self, track: TrackId) -> bool {
        let Some(old) = self.mutable_track_revision(track) else {
            return false;
        };
        let Some(new) = other.mutable_track_revision(track) else {
            return false;
        };
        self.arrangement.shared_contexts().tuning_identity()
            == other.arrangement.shared_contexts().tuning_identity()
            && old.topology_matches(new)
            && old.arrangement_sources_match(new)
    }

    /// `mutable_arrangement_track_matches` across an edited base tempo map:
    /// the same topology and beat-anchored sources, whose frames may move.
    pub(crate) fn mutable_arrangement_track_matches_retimed(
        &self,
        other: &Self,
        track: TrackId,
    ) -> bool {
        let Some(old) = self.mutable_track_revision(track) else {
            return false;
        };
        let Some(new) = other.mutable_track_revision(track) else {
            return false;
        };
        self.arrangement.shared_contexts().tuning_identity()
            == other.arrangement.shared_contexts().tuning_identity()
            && old.topology_matches(new)
            && old.arrangement_sources_match_retimed(new)
    }

    pub(crate) fn mutable_arrangement_retarget_matches(
        &self,
        other: &Self,
        track: TrackId,
    ) -> bool {
        let Some(old) = self.mutable_track_revision(track) else {
            return false;
        };
        let Some(new) = other.mutable_track_revision(track) else {
            return false;
        };
        old.retarget_topology_matches(new) && old.arrangement_sources_match(new)
    }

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
        self.mutable_track_revision(track)
            .and_then(|track| {
                track
                    .arrangement_midi_sources
                    .binary_search_by_key(&clip, |source| source.id)
                    .ok()
                    .and_then(|index| track.arrangement_midi_sources.get(index))
            })
            .is_some_and(|clip| !clip.active)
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
        let old = self.mutable_track_revision(key.track)?;
        let new = candidate.mutable_track_revision(key.track)?;
        if !old.topology_matches(new) || old.midi_source_track != new.midi_source_track {
            return None;
        }
        fn find(
            track: &PreparedMutableTrackRevision,
            clip: hex_project::ClipId,
        ) -> Option<&PreparedArrangementMidiSource> {
            track
                .arrangement_midi_sources
                .binary_search_by_key(&clip, |source| source.id)
                .ok()
                .and_then(|index| track.arrangement_midi_sources.get(index))
        }
        let old = find(old, key.clip)?;
        let new = find(new, key.clip)?;
        (old.active
            && new.active
            && old.content_view == new.content_view
            && old.source == new.source
            && old.start == new.start
            && old.playback_offset == new.playback_offset
            && new.length < old.length)
            .then(|| {
                new.start
                    .raw()
                    .checked_add(new.length.raw())
                    .map(|end| (hex_project::BeatTime::from_raw(end), new.end_frame))
            })
            .flatten()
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
        self.source_track_revision(track)
            .zip(candidate.source_track_revision(track))
            .is_some_and(|(old, new)| {
                old.midi_source_track == new.midi_source_track
                    && old.arrangement_midi_sources.len() <= maximum
                    && new.arrangement_midi_sources.len() <= maximum
                    && old.arrangement_sources_match(new)
            })
    }

    #[cfg(test)]
    pub(crate) fn has_mutable_track_revision(&self, track: TrackId) -> bool {
        self.mutable_track_revision(track).is_some()
    }

    fn mutable_track_revision(&self, track: TrackId) -> Option<&PreparedMutableTrackRevision> {
        self.source_track_revision(track)
            .filter(|revision| !revision.continuity_only)
    }

    #[cfg(test)]
    pub(crate) fn has_source_track_revision(&self, track: TrackId) -> bool {
        self.source_track_revision(track).is_some()
    }

    fn source_track_revision(&self, track: TrackId) -> Option<&PreparedMutableTrackRevision> {
        self.mutable_track_revisions
            .binary_search_by_key(&track, |revision| revision.id)
            .ok()
            .and_then(|index| self.mutable_track_revisions.get(index))
    }
}

pub(super) fn keyboard_source_facts_match(
    source: &PreparedRevision,
    target: &PreparedRevision,
) -> bool {
    source.arrangement.tracks().len() == target.arrangement.tracks().len()
        && source
            .arrangement
            .tracks()
            .iter()
            .zip(target.arrangement.tracks())
            .all(|(a, b)| {
                a.track_id == b.track_id
                    && a.instrument_id == b.instrument_id
                    && a.instrument_state == b.instrument_state
                    && a.instrument_bypassed == b.instrument_bypassed
                    && a.instrument_position == b.instrument_position
                    && a.instrument_input_gain == b.instrument_input_gain
                    && a.instrument_output_gain == b.instrument_output_gain
                    && a.midi_source_index == b.midi_source_index
                    && a.device_chain.len() == b.device_chain.len()
                    && a.device_chain
                        .iter()
                        .zip(b.device_chain.iter())
                        .all(|(a, b)| {
                            a.owner == b.owner
                                && a.device_id == b.device_id
                                && a.device_type == b.device_type
                                && a.bypassed == b.bypassed
                                && a.sample_rate == b.sample_rate
                                && a.matrix == b.matrix
                                && a.automation == b.automation
                                && match (&a.configuration, &b.configuration) {
                                    (Some(a), Some(b)) => a.processing_eq(b),
                                    (None, None) => true,
                                    _ => false,
                                }
                        })
                    && match (&a.instrument, &b.instrument) {
                        (None, None) => true,
                        (Some(a), Some(b)) => {
                            a.spans.len() == b.spans.len()
                                && a.spans.iter().zip(&b.spans).all(|(a, b)| {
                                    (
                                        a.start,
                                        a.gate_end,
                                        a.onset_beat,
                                        a.gate_end_beat,
                                        a.pitch,
                                        a.channel,
                                        a.velocity,
                                        a.clip,
                                        a.note,
                                        a.iteration,
                                    ) == (
                                        b.start,
                                        b.gate_end,
                                        b.onset_beat,
                                        b.gate_end_beat,
                                        b.pitch,
                                        b.channel,
                                        b.velocity,
                                        b.clip,
                                        b.note,
                                        b.iteration,
                                    )
                                })
                        }
                        _ => false,
                    }
            })
        && source.session.tuning_source_facts_match(&target.session)
}

fn chain_requires_history(devices: &[hex_lattice::PreparedRuntimeInstance]) -> bool {
    devices.iter().any(|device| {
        device
            .definition
            .as_ref()
            .is_some_and(|factory| !factory.is_powered_off())
            || device.modulation.is_some()
            || !device.automation.is_empty()
    })
}

fn chain_requires_settling(devices: &[hex_lattice::PreparedRuntimeInstance]) -> bool {
    devices.iter().any(|device| {
        let active = device
            .definition
            .as_ref()
            .is_some_and(|factory| !factory.is_powered_off());
        let foreign = matches!(
            device.definition.as_ref(),
            Some(hex_lattice::PreparedProcessorFactory::Foreign(_))
        );
        (active && foreign) || device.modulation.is_some() || !device.automation.is_empty()
    })
}

#[cfg(test)]
mod earliest_content_tests {
    use super::*;
    use crate::{Audio, SineTable};
    use hex_project::{BeatTime, Command, Created, Editor, Project};
    use std::collections::BTreeMap;

    #[test]
    fn arrangement_earliest_content_frame_tracks_audio_and_midi_across_tracks() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let empty = PreparedRevision::prepare(
            editor.project(),
            &BTreeMap::new(),
            Arc::new(SineTable::new()),
            None,
        )
        .unwrap();
        assert_eq!(empty.arrangement_earliest_content_frame(), None);

        let late_audio_start = crate::MAX_ARRANGEMENT_PREROLL_FRAMES + 48_000;
        let Created::Imported { asset, .. } = editor
            .execute(Command::from(
                hex_project::ClipCommand::ImportPreparedAudioTrackAt {
                    name: "audio".into(),
                    before_track: None,
                    start: late_audio_start,
                    path: "late.wav".into(),
                    source_sample_rate: 48_000,
                    source_frames: 480,
                    playback_frames: 480,
                    conversion_version: hex_project::IDENTITY_CONVERSION,
                },
            ))
            .unwrap()
        else {
            panic!("imported audio track")
        };
        let media = BTreeMap::from([(asset, Audio::new(48_000, vec![[0.25; 2]; 480]).unwrap())]);
        let audio_only =
            PreparedRevision::prepare(editor.project(), &media, Arc::new(SineTable::new()), None)
                .unwrap();
        assert_eq!(
            audio_only.arrangement_earliest_content_frame(),
            Some(late_audio_start)
        );

        let Created::Track(midi_track) = editor
            .execute(Command::from(
                hex_project::TrackCommand::InsertTrackWithDevice {
                    name: "midi".into(),
                    before_track: None,
                    slot: hex_project::TrackDeviceSlot::Instrument,
                    state: hex_project::default_instrument_state().unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("midi track")
        };
        let Created::Clip(midi_clip) = editor
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track: midi_track,
                start: BeatTime::from_quarters(4).unwrap(),
                length: BeatTime::from_quarters(4).unwrap(),
            }))
            .unwrap()
        else {
            panic!("midi clip")
        };
        editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip: midi_clip,
                start: BeatTime::from_quarters(1).unwrap(),
                duration: BeatTime::ONE,
                pitch: 60,
                channel: 0,
                velocity: 100,
            }))
            .unwrap();
        let mixed =
            PreparedRevision::prepare(editor.project(), &media, Arc::new(SineTable::new()), None)
                .unwrap();
        // Default 120 BPM at 48 kHz = 24_000 frames/beat; clip at beat 4 + note at beat 1 = beat 5 = 120_000 frames.
        assert_eq!(mixed.arrangement_earliest_content_frame(), Some(120_000));
    }
}
