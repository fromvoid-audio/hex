//! Public and crate-internal transport seeding, bounce quiescence, and candidate handoff entrypoints.
use super::*;

impl SessionPlayback {
    /// Seed a fresh all-Arrangement runtime from legacy finite transport state.
    /// This is used only when a graph first gains Session capability; no Session
    /// route, pending action, or release bank is copied from the legacy graph.
    pub(crate) fn seed_legacy_transport(
        &mut self,
        arrangement_frame: u64,
        performance_frame: u64,
        playing: bool,
    ) -> Result<(), SessionPlaybackError> {
        self.require_fresh_candidate()?;
        self.validate_legacy_transport(arrangement_frame, performance_frame)?;
        self.handoff_policy.candidate_admission_open = false;
        self.clocks.arrangement_frame = arrangement_frame;
        self.clocks.performance_frame = performance_frame;
        self.clocks.playing = playing;
        Ok(())
    }

    pub(crate) fn validate_legacy_transport(
        &self,
        arrangement_frame: u64,
        performance_frame: u64,
    ) -> Result<(), SessionPlaybackError> {
        use crate::MidiTiming;
        // Legacy finite playback accepts frame positions beyond the Session
        // beat domain. Refuse promotion before modifying the candidate rather
        // than accepting a graph that will fail at its first render/launch.
        base_timing_for(
            self.revision.session(),
            self.periodic_tempo_at(arrangement_frame),
        )
        .frame_to_beat(performance_frame)
        .map_err(|_| SessionPlaybackError::TempoConversion)?;
        Ok(())
    }

    /// A Session runtime can fall back to the legacy finite renderer only when
    /// doing so cannot discard a selected route or any carried control state.
    pub(crate) fn can_demote_to_arrangement(&self) -> bool {
        self.route_state
            .routes
            .iter()
            .enumerate()
            .all(|(index, route)| {
                if route.owner != RouteOwner::Arrangement || route.pending.is_some() {
                    return false;
                }
                let Some(track) = self.revision.arrangement().tracks().get(index) else {
                    return false;
                };
                if !track.instrument_enabled() {
                    return true;
                }
                let mut active = false;
                track
                    .for_each_active_midi_span(self.clocks.arrangement_frame, None, |_, _| {
                        active = true
                    })
                    .is_ok()
                    && !active
            })
            && self.route_state.releases.is_empty()
            && self.route_state.suppressions.is_empty()
            && (self.clocks.performance_frame == 0
                || !self
                    .revision
                    .arrangement()
                    .tracks()
                    .iter()
                    .any(crate::Track::has_device_chain))
    }

    pub(crate) fn has_active_arrangement_voices(&self) -> bool {
        self.route_state
            .routes
            .iter()
            .enumerate()
            .any(|(index, route)| {
                if route.owner != RouteOwner::Arrangement {
                    return false;
                }
                let Some(track) = self.revision.arrangement().tracks().get(index) else {
                    return false;
                };
                if !track.instrument_enabled() {
                    return false;
                }
                let mut active = false;
                track
                    .for_each_active_midi_span(self.clocks.arrangement_frame, None, |_, _| {
                        active = true
                    })
                    .is_err()
                    || active
            })
    }

    /// Offline bounce completion after the isolated source's final gate. Checks
    /// actual analytic releases and mutable processor state, never output silence.
    /// The caller must exclude future source events. This does not inspect
    /// compensation delay buffers: after an idle observation, callers must
    /// render at least the full output-path latency and recheck before stopping.
    pub fn arrangement_bounce_is_quiescent(&self) -> bool {
        !self.has_active_arrangement_voices()
            && !self.foreign_arrangement.has_held_notes()
            && self.route_state.releases.is_empty()
            && self
                .mutable_instruments
                .iter()
                .flatten()
                .all(|r| r.committed_is_quiescent())
            && self
                .device_chains
                .iter()
                .chain(self.source_effects.chains())
                .chain(self.return_chains.iter())
                .chain(std::iter::once(&self.main_chain))
                .all(|c| c.committed_range_is_quiescent(0..c.len()))
            && self.tails.groups.iter().all(Option::is_none)
            && self.tails.mutable_instruments.iter().all(Option::is_none)
    }

    /// Release an input scheduler only after its control-side replacement has
    /// passed storage admission. Every matching source/tail keeps DSP custody.
    pub(crate) fn release_source_input_on_control(
        &mut self,
        input: crate::mutable_instrument::LiveInputId,
    ) {
        for runtime in self.mutable_instruments.iter_mut().flatten().chain(
            self.tails
                .mutable_instruments
                .iter_mut()
                .flatten()
                .filter(|tail| !tail.is_powering_off())
                .map(|tail| &mut tail.runtime),
        ) {
            runtime.request_live_input_release(input);
        }
    }

    /// Borrow the existing source runtime during control-side input preparation.
    /// This grants no DSP/resource custody and constructs no additional instance.
    pub(crate) fn source_runtime_on_control(
        &self,
        receiver: usize,
    ) -> Option<&MutableInstrumentTrackRuntime> {
        self.mutable_instruments
            .get(receiver)
            .and_then(Option::as_ref)
    }

    pub fn release_voice_count(&self) -> usize {
        self.route_state.releases.len()
    }

    pub fn release_voice_capacity(&self) -> usize {
        self.route_state.release_capacity
    }

    /// Preallocated shared capacity for carried and outgoing voices.
    pub fn release_storage_capacity(&self) -> usize {
        self.route_state.release_capacity
    }

    /// Reconcile this unused prepared runtime with an accepted predecessor.
    /// Preflight refusals, including `ReleaseBankFull`, leave both committed
    /// runtimes unchanged and keep this candidate available for retry. Once
    /// runtime inheritance starts, admission closes before any possibly partial
    /// mutation; a later error consumes the candidate. Any public apply/render
    /// attempt also consumes candidate admission, even if rendering is refused;
    /// an accepted legacy transport seed does as well. Handoff uses preallocated
    /// route/release storage and retains at most one
    /// `Arc` per unique carried shared context; it never retains an old playback
    /// graph or allocates an owner per voice.
    pub fn try_inherit_state_from(
        &mut self,
        previous: &mut Self,
    ) -> Result<SessionHandoffReport, SessionPlaybackError> {
        // Linear export is a deliberately fresh Arrangement-only owner. It
        // cannot inherit route state, Session launches, or a live transport
        // clock from the interactive playback graph.
        if self.midi_capture_active()
            || previous.midi_capture_active()
            || self.handoff_policy.linear_arrangement_export
            || previous.handoff_policy.linear_arrangement_export
            || self.handoff_policy.current_sampler_console
            || previous.handoff_policy.current_sampler_console
        {
            return Err(SessionPlaybackError::InvalidCommand);
        }
        self.require_fresh_candidate()?;
        self.inherit_state(previous)
    }

    /// The live publication handoff: as `try_inherit_state_from`, except an
    /// unproven mutable chase restarts audio at the cursor instead of
    /// refusing (Pulse #3770). An ordinary reset refuses while an active
    /// detached Return tail cannot be preserved. Allocation-free; nothing is
    /// committed before the strict planner's refusal.
    pub fn try_inherit_state_live_from(
        &mut self,
        previous: &mut Self,
    ) -> Result<SessionHandoffReport, SessionPlaybackError> {
        self.try_inherit_live_from(previous, false)
    }

    /// Rebuild at an output-owned silent cut without reanchoring either
    /// transport clock or already-playing Session clip origins.
    pub(crate) fn try_inherit_state_at_device_insert_cut(
        &mut self,
        previous: &mut Self,
    ) -> Result<SessionHandoffReport, SessionPlaybackError> {
        self.try_inherit_live_from(previous, true)
    }

    fn try_inherit_live_from(
        &mut self,
        previous: &mut Self,
        confirmed_insert: bool,
    ) -> Result<SessionHandoffReport, SessionPlaybackError> {
        if self.midi_capture_active()
            || previous.midi_capture_active()
            || self.handoff_policy.linear_arrangement_export
            || previous.handoff_policy.linear_arrangement_export
            || self.handoff_policy.current_sampler_console
            || previous.handoff_policy.current_sampler_console
        {
            return Err(SessionPlaybackError::InvalidCommand);
        }
        self.require_fresh_candidate()?;
        if confirmed_insert {
            self.inherit_state_at_device_insert_cut(previous, None, None)
        } else {
            self.inherit_state_live(previous, None)
        }
    }

    /// The caller must authenticate and retain the source and state identities.
    pub(crate) fn try_inherit_state_live_with_foreign_continuation_from(
        &mut self,
        previous: &mut Self,
        continuation: &hex_lattice::ForeignConfigurationContinuation<'_>,
    ) -> Result<SessionHandoffReport, SessionPlaybackError> {
        if self.midi_capture_active()
            || previous.midi_capture_active()
            || self.handoff_policy.linear_arrangement_export
            || previous.handoff_policy.linear_arrangement_export
            || self.handoff_policy.current_sampler_console
            || previous.handoff_policy.current_sampler_console
        {
            return Err(SessionPlaybackError::InvalidCommand);
        }
        self.require_fresh_candidate()?;
        self.inherit_state_planned(previous, None, None, true, false, Some(continuation))
    }

    /// Reset a prepared bounce successor at an authenticated Arrangement fence.
    /// The audio publication owner must validate the live fence before calling;
    /// this does not grant permission to use an unfenced live handoff.
    pub(crate) fn try_inherit_state_fenced_restart_from(
        &mut self,
        previous: &mut Self,
    ) -> Result<SessionHandoffReport, SessionPlaybackError> {
        if !self.handoff_policy.live_restart
            || self.revision.requires_control_sampler_sources()
            || self.midi_capture_active()
            || previous.midi_capture_active()
            || self.handoff_policy.linear_arrangement_export
            || previous.handoff_policy.linear_arrangement_export
            || self.handoff_policy.current_sampler_console
            || previous.handoff_policy.current_sampler_console
        {
            return Err(SessionPlaybackError::InvalidCommand);
        }
        self.require_fresh_candidate()?;
        self.inherit_state_fenced_restart(previous)
    }

    /// Make a later live handoff restart at the cursor (voices and tails
    /// reset, gate-active notes chased) without first trying to carry state.
    /// In-place bounces need this: their baked PCM already contains the old
    /// instrument and effect output, so detached tails would sound twice.
    pub fn request_live_restart(&mut self) {
        self.handoff_policy.live_restart = true;
    }
    pub fn live_restart_requested(&self) -> bool {
        self.handoff_policy.live_restart
    }

    pub(crate) fn inherit_candidate_groups(
        &mut self,
        previous: &mut Self,
        groups: crate::audio_candidate::groups::Transfer<'_>,
        handoff: crate::audio_candidate::CandidateHandoff<'_>,
    ) -> Result<SessionHandoffReport, SessionPlaybackError> {
        if self.midi_capture_active()
            || previous.midi_capture_active()
            || self.handoff_policy.linear_arrangement_export
            || previous.handoff_policy.linear_arrangement_export
            || self.handoff_policy.current_sampler_console
            || previous.handoff_policy.current_sampler_console
        {
            return Err(SessionPlaybackError::InvalidCommand);
        }
        self.require_fresh_candidate()?;
        use crate::audio_candidate::CandidateHandoff;
        match handoff {
            CandidateHandoff::Ordinary => self.inherit_state_live(previous, Some(groups)),
            CandidateHandoff::ApprovedInsert => {
                self.inherit_state_at_device_insert_cut(previous, Some(groups), None)
            }
            CandidateHandoff::Tempo(anchor, pair) => {
                if !self.supports_closed_stream_demand()
                    || !previous.supports_closed_stream_demand()
                {
                    return Err(SessionPlaybackError::InvalidCommand);
                }
                self.validate_tempo_cut(previous, anchor, Some(pair))?;
                self.inherit_state_planned_with_anchor(
                    previous,
                    Some(groups),
                    None,
                    handoff::preflight::AnchorHandoffOptions {
                        live: true,
                        fenced_restart: false,
                        continuation: None,
                        anchor: Some(anchor),
                        confirmed_insert: false,
                    },
                )
            }
        }
    }

    pub(crate) fn require_fresh_candidate(&self) -> Result<(), SessionPlaybackError> {
        if self.handoff_policy.candidate_admission_open {
            Ok(())
        } else {
            Err(SessionPlaybackError::CandidateAlreadyUsed)
        }
    }
}
