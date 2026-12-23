//! Control-side observation quotes, foreign continuation states, and PCM inspection on `Playback`.
use super::*;

impl Playback {
    /// Quote resource-free observation metadata for this actual runtime, including a
    /// transient section's effective MIDI timing. Does not acquire graph resources.
    pub fn observation_storage_quote_on_control(&self) -> Result<usize, Invalid> {
        let revision = self
            .prepared_revision
            .as_deref()
            .ok_or(Invalid("playback revision unavailable"))?;
        crate::PreparedPlaybackObservation::storage_quote(
            revision,
            crate::session_inventory::EffectiveSessionMidi::new(
                revision.session(),
                self.runtime
                    .session()
                    .and_then(|runtime| runtime.midi_admission.as_ref()),
            ),
        )
    }
    /// Capture gates from the installed candidate's immutable runtime metadata,
    /// preserving the original revision/resource identity and existing control custody.
    pub fn prepare_observation_on_control(
        &self,
    ) -> Result<crate::PreparedPlaybackObservation, Invalid> {
        let revision = self
            .prepared_revision
            .as_deref()
            .ok_or(Invalid("playback revision unavailable"))?;
        let runtime = self.runtime.session();
        crate::PreparedPlaybackObservation::prepare_effective(
            revision,
            crate::session_inventory::EffectiveSessionMidi::new(
                revision.session(),
                runtime.and_then(|runtime| runtime.midi_admission.as_ref()),
            ),
            runtime.map_or_else(
                || revision.session().periodic_tempo(),
                |runtime| runtime.periodic_tempo(),
            ),
            runtime.is_none() && revision.session().periodic_tempo_error().is_some(),
        )
    }
    pub(crate) fn device_resource_leases(
        &self,
    ) -> impl Iterator<Item = &crate::native_device_resources::PreparedDeviceResourceLease> {
        self.runtime
            .session()
            .into_iter()
            .flat_map(|runtime| runtime.device_resource_leases())
    }
    /// Control-side, before publication: a live handoff restarts this candidate
    /// at the cursor instead of inheriting voices and tails. Returns false when
    /// there is no Session runtime to restart.
    pub fn request_live_restart(&mut self) -> bool {
        self.runtime
            .session_mut()
            .map(|runtime| runtime.request_live_restart())
            .is_some()
    }
    /// Audition existing resident PCM through its destination route while
    /// the editor prepares the durable insertion.
    pub fn trigger_live_paste(&mut self, tap: LivePaste) -> bool {
        self.runtime
            .session_mut()
            .is_some_and(|session| session.trigger_live_paste(tap))
    }

    /// Start a preloaded mark before publication. Swap the previous window
    /// back to the caller for control-side retirement, even on refusal.
    pub fn trigger_live_paste_window(
        &mut self,
        track: hex_project::TrackId,
        start: u64,
        launch_frame: u64,
        window: &mut Option<LivePasteWindow>,
    ) {
        if let Some(session) = self.runtime.session_mut() {
            session.trigger_live_paste_window(track, start, launch_frame, window);
        }
    }

    /// Arm the clip in this exact candidate. Audio remains owned by
    /// the prepared revision; the gesture carries only track, placement and grid.
    pub fn arm_browser_audition(
        &mut self,
        track: hex_project::TrackId,
        start: u64,
        timing: BrowserAuditionTiming,
    ) {
        if let Some(runtime) = self.runtime.session_mut() {
            runtime.arm_browser_audition(track, start, timing);
        }
    }
    /// Audition a late V paste through the destination instrument on this pass.
    pub fn arm_midi_paste(
        &mut self,
        track: hex_project::TrackId,
        clip: hex_project::ClipId,
        start: u64,
        timing: &BrowserAuditionTiming,
    ) {
        if let Some(runtime) = self.runtime.session_mut() {
            runtime.arm_midi_paste(track, clip, start, timing);
        }
    }

    pub fn bind_browser_audition_transport(&mut self, output_identity: u64, epoch: u64) {
        if let Some(runtime) = self.runtime.session_mut() {
            runtime.bind_browser_audition_transport(output_identity, epoch);
        }
    }
    pub fn browser_audition_retained_bytes_on_control(&self) -> Option<usize> {
        self.runtime
            .session()
            .map_or(Some(0), |runtime| runtime.browser_audition_retained_bytes())
    }
    /// Whether `request_live_restart` applies to this candidate's live handoff.
    pub fn live_restart_requested(&self) -> bool {
        self.runtime
            .session()
            .is_some_and(|runtime| runtime.live_restart_requested())
    }
    /// Existing Session runtime-buffer accounting on control, excluding immutable prepared graph,
    /// source PCM and factory backing. This is the same bounded host/DSP inventory used by preroll;
    /// it is not whole-graph DATA identity or native constructor provenance.
    pub fn accounted_session_runtime_bytes_on_control(&self) -> Option<usize> {
        self.runtime.session()?.resident_storage_bytes()
    }
    /// Validated immutable inline resource-factory bytes retained by this graph. Publication may
    /// conservatively charge this per owner until its actual control-side destruction, separately
    /// from migrated source obligations. No revision owner is added to a source-tail anchor.
    pub fn resource_factory_inline_bytes_on_control(
        &self,
    ) -> Result<usize, crate::AudioStorageError> {
        match self.prepared_revision.as_deref() {
            Some(revision) if revision.device_resource_scope.is_some() => {
                revision.session().resource_factory_inline_bytes()
            }
            _ => Ok(0),
        }
    }
    /// Conservative resource-factory, ordinary handoff-evidence and source-program allowance.
    /// This follows the immutable graph's physical control-side destruction, not runtime leases.
    pub(crate) fn resource_control_metadata_bytes_on_control(
        &self,
    ) -> Result<usize, crate::AudioStorageError> {
        let continuation_bytes = self.foreign_continuation_metadata_bytes_on_control()?;
        self.resource_factory_inline_bytes_on_control()?
            .checked_add(
                self.prepared_revision
                    .as_deref()
                    .map_or(Ok(0), |revision| revision.device_handoff_metadata_bytes())?,
            )
            .and_then(|bytes| {
                bytes.checked_add(self.prepared_revision.as_deref().map_or(0, |revision| {
                    revision.session().instrument_automation_storage_bytes()
                }))
            })
            .and_then(|bytes| bytes.checked_add(continuation_bytes))
            .ok_or(crate::AudioStorageError::Overflow)
    }
    /// Conservative backing owned by this unpublished or admitted graph. The
    /// enclosing resource book or unpublished inventory must charge it once.
    pub(crate) fn foreign_continuation_metadata_bytes_on_control(
        &self,
    ) -> Result<usize, crate::AudioStorageError> {
        self.runtime
            .session()
            .and_then(|runtime| runtime.handoff_policy.foreign_continuation.as_ref())
            .map_or(Some(0), |states| states.retained_bytes())
            .ok_or(crate::AudioStorageError::Overflow)
    }
    /// Retain the exact two state allocations for a prospective ordinary
    /// continuation. This is comparison data only; the host must independently
    /// authenticate its worker, source, candidate and transport. The graph
    /// must use the ordinary resource book, and this owner is dropped on control.
    pub fn retain_foreign_continuation_states_on_control(
        &mut self,
        identity: hex_lattice::ProcessorInstanceIdentity,
        binding: hex_lattice_contract::ForeignProcessorBinding,
        previous: hex_lattice_contract::NativeDeviceState,
        candidate: hex_lattice_contract::NativeDeviceState,
    ) -> Result<(), Invalid> {
        if self.has_foreign_continuation_states()
            || self.resident_pcm_publication.is_some()
            || self
                .runtime
                .session()
                .is_none_or(|runtime| runtime.require_fresh_candidate().is_err())
        {
            return Err(Invalid(
                "foreign continuation requires a fresh ordinary graph",
            ));
        }
        hex_lattice::ForeignConfigurationContinuation::new(
            identity, binding, &previous, &candidate,
        )
        .map_err(|_| Invalid("foreign continuation states differ"))?;
        let retained = StoredForeignContinuation {
            identity,
            binding,
            previous,
            candidate,
        };
        retained
            .retained_bytes()
            .ok_or(Invalid("foreign continuation storage overflow"))?;
        let Some(runtime) = self.runtime.session_mut() else {
            return Err(Invalid(
                "foreign continuation requires a fresh ordinary graph",
            ));
        };
        runtime.handoff_policy.foreign_continuation = Some(Box::new(retained));
        Ok(())
    }
    /// Match a retry to the exact graph-owned comparison states. Equal bytes
    /// from another allocation are not the same candidate state.
    pub fn foreign_continuation_states_match_on_control(
        &self,
        identity: hex_lattice::ProcessorInstanceIdentity,
        binding: hex_lattice_contract::ForeignProcessorBinding,
        previous: &hex_lattice_contract::NativeDeviceState,
        candidate: &hex_lattice_contract::NativeDeviceState,
    ) -> bool {
        self.runtime
            .session()
            .and_then(|runtime| runtime.handoff_policy.foreign_continuation.as_ref())
            .is_some_and(|states| {
                states.identity == identity
                    && states.binding == binding
                    && states.previous.shares_payload_storage_with(previous)
                    && states.previous == *previous
                    && states.candidate.shares_payload_storage_with(candidate)
                    && states.candidate == *candidate
            })
    }

    /// Graph-owned comparison binding; this conveys no source or publication authority.
    #[cfg(test)]
    pub(crate) fn session_runtime_for_test(&self) -> Option<&SessionPlayback> {
        self.runtime.session()
    }

    pub fn foreign_continuation_binding(
        &self,
    ) -> Option<hex_lattice_contract::ForeignProcessorBinding> {
        self.runtime
            .session()?
            .handoff_policy
            .foreign_continuation
            .as_ref()
            .map(|states| states.binding)
    }

    /// Compare the retained predecessor against the named immutable graph node.
    /// This is bounded, allocation-free comparison data, not source or
    /// publication authority; the audio owner validates the actual source.
    /// A guarded instrument continuation still uses the normal same-worker
    /// instrument ledger and clock preflight during runtime handoff.
    /// An isolated comparison also requires the publisher's
    /// source and editor-admission fences.
    pub fn foreign_continuation_matches_predecessor_on_callback(
        &self,
        previous: &Self,
        isolated: bool,
    ) -> bool {
        let Some(states) = self
            .runtime
            .session()
            .and_then(|runtime| runtime.handoff_policy.foreign_continuation.as_ref())
        else {
            return false;
        };
        fn matches<'a>(
            nodes: impl Iterator<Item = &'a hex_lattice::PreparedRuntimeInstance>,
            states: &StoredForeignContinuation,
            isolated: bool,
        ) -> bool {
            let mut nodes = nodes.filter(|node| {
                node.owner == states.identity.owner()
                    && node.device_id == states.identity.device_id()
            });
            let Some(node) = nodes.next() else {
                return false;
            };
            nodes.next().is_none()
                && node.foreign_processor().is_some_and(|prepared| {
                    prepared.binding() == Some(states.binding)
                        && (!prepared.is_instrument_profile() || !node.bypassed)
                        && (node.modulation.is_none()
                            || (isolated && !prepared.is_instrument_profile()))
                        && (node.automation.is_empty() || isolated)
                })
                && node.configuration.as_deref().is_some_and(|state| {
                    state.shares_payload_storage_with(&states.previous) && *state == states.previous
                })
        }
        match states.identity.owner() {
            hex_lattice::ProcessorChainOwner::Main => {
                matches(previous.project.main_device_chain.iter(), states, isolated)
            }
            hex_lattice::ProcessorChainOwner::Track(owner) => previous
                .project
                .tracks
                .iter()
                .find(|track| {
                    track
                        .canonical_track_id()
                        .is_some_and(|id| id.value() == owner)
                })
                .is_some_and(|track| {
                    matches(
                        track
                            .device_chain
                            .iter()
                            .chain(track.foreign_instrument.iter()),
                        states,
                        isolated,
                    )
                }),
            hex_lattice::ProcessorChainOwner::Return(owner) => previous
                .project
                .return_buses
                .iter()
                .find(|bus| bus.id.value() == owner)
                .is_some_and(|bus| matches(bus.device_chain.iter(), states, isolated)),
            // Source effect stages reject foreign processors at preparation.
            hex_lattice::ProcessorChainOwner::Source(_) => false,
        }
    }

    /// This graph retains extra state backing that needs ordinary resource accounting.
    pub fn has_foreign_continuation_states(&self) -> bool {
        self.runtime
            .session()
            .is_some_and(|runtime| runtime.handoff_policy.foreign_continuation.is_some())
    }

    pub fn contains_device_resource_leases(&self) -> bool {
        self.device_resource_leases().next().is_some()
    }
    /// Borrow actual legacy PCM leaves on control. The iterator grants no callback
    /// or reclamation authority, and does not expose native device source banks.
    pub(crate) fn resident_pcm_sources(&self) -> impl Iterator<Item = &crate::Audio> + Clone {
        self.project
            .tracks()
            .iter()
            .flat_map(|t| t.clips.iter().filter_map(|c| c.audio.as_ref()))
            .chain(self.prepared_revision.iter().flat_map(|r| {
                r.session()
                    .audio_clips()
                    .iter()
                    .filter_map(|c| c.resident_audio())
            }))
    }
    /// Control-side PCM capacity of this graph, deduplicated by actual backing.
    pub fn resident_pcm_capacity_frames(&self) -> Option<u64> {
        self.resident_pcm_sources()
            .enumerate()
            .try_fold(0_u64, |n, (i, source)| {
                if self
                    .resident_pcm_sources()
                    .take(i)
                    .any(|old| old.shares_pcm_with(source))
                {
                    return Some(n);
                }
                n.checked_add(u64::try_from(source.pcm_capacity_frames()).ok()?)
            })
    }
}
