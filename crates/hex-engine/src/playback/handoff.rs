//! Transport and runtime handoff, hosted move requests, and native removal transitions.
use super::*;

impl Playback {
    /// Running reset committed by this runtime's handoff, excluding previews.
    pub fn restart_diagnostic(&self) -> Option<PlaybackRestart> {
        self.runtime.session()?.handoff_policy.restart_diagnostic
    }

    /// Copy transport position and play state onto this playback graph.
    /// Native publication uses `try_inherit_runtime_from` to carry Session
    /// routes and DSP history. A changed tempo map keeps the cursor's
    /// Arrangement beat; refusal leaves this transport unchanged when the
    /// conversion cannot be proven or when this runtime is unavailable.
    pub fn inherit_transport(&mut self, previous: &Self) -> Result<(), PlaybackHandoffError> {
        let position =
            remapped_linear_position(&self.project, &previous.project, previous.position())?;
        let performance_frame = previous.performance_frame();
        let playing = previous.playing();
        match &mut self.runtime {
            PlaybackRuntime::Session(session) => {
                if playing {
                    session
                        .play_from(position)
                        .map_err(PlaybackHandoffError::Session)?;
                } else {
                    session
                        .apply(crate::SessionPlaybackCommand::Seek(position))
                        .map_err(PlaybackHandoffError::Session)?;
                    session
                        .apply(crate::SessionPlaybackCommand::Pause)
                        .map_err(PlaybackHandoffError::Session)?;
                }
            }
            PlaybackRuntime::Unavailable(error) => {
                return Err(PlaybackHandoffError::Session(*error));
            }
        }
        self.position = position;
        self.performance_frame = performance_frame;
        self.performance_clock_exhausted = previous.performance_clock_exhausted();
        self.playing = playing;
        self.inherit_metronome(previous);
        Ok(())
    }

    pub(super) fn inherit_metronome(&mut self, previous: &Self) {
        if !self.metronome_supported() {
            if let Some(metronome) = self.metronome.as_mut() {
                metronome.set_enabled(false);
            }
            return;
        }
        let same_timing = match (&self.prepared_revision, &previous.prepared_revision) {
            (Some(next), Some(old)) => {
                next.session().timing().same_map(old.session().timing())
                    && next.session().meter_map() == old.session().meter_map()
                    && self.project.loop_region() == previous.project.loop_region()
            }
            _ => false,
        };
        if let (Some(next), Some(old)) = (&mut self.metronome, &previous.metronome) {
            next.inherit(old, same_timing);
        }
    }

    #[cfg(test)]
    pub(crate) fn test_swap_compensation_origins(
        &mut self,
        previous: &mut Self,
        groups: &mut crate::audio_candidate::groups::Transfer<'_>,
    ) -> Result<(usize, Option<usize>), crate::SessionPlaybackError> {
        let next = self
            .runtime
            .session_mut()
            .ok_or(crate::SessionPlaybackError::DeviceRuntime)?;
        let old = previous
            .runtime
            .session_mut()
            .ok_or(crate::SessionPlaybackError::DeviceRuntime)?;
        next.test_swap_compensation_origins(old, groups)
    }
    pub(crate) fn inherit_candidate_groups(
        &mut self,
        previous: &mut Self,
        groups: crate::audio_candidate::groups::Transfer<'_>,
        handoff: crate::audio_candidate::CandidateHandoff<'_>,
    ) -> Result<(), PlaybackHandoffError> {
        let confirmed_insert = matches!(
            handoff,
            crate::audio_candidate::CandidateHandoff::ApprovedInsert
        );
        if confirmed_insert && !previous.device_insert_held()
            || !confirmed_insert && previous.device_insert_cut_pending()
        {
            return Err(PlaybackHandoffError::RuntimeFenceChanged);
        }
        let next = self
            .runtime
            .session_mut()
            .ok_or(PlaybackHandoffError::ActiveSessionStateCannotBeDropped)?;
        let old = previous
            .runtime
            .session_mut()
            .ok_or(PlaybackHandoffError::ActiveSessionStateCannotBeDropped)?;
        let report = next
            .inherit_candidate_groups(old, groups, handoff)
            .map_err(PlaybackHandoffError::Session)?;
        self.inherit_metronome(previous);
        if confirmed_insert {
            *self.transport_fade = std::mem::take(&mut *previous.transport_fade);
            self.release_device_insert_cut();
        } else {
            let frames = transport_fade::fade_frames(self.sample_rate());
            self.transport_fade
                .continue_mix_from(&previous.transport_fade);
            self.transport_fade.join_cut_tails(report.tail_cuts, frames);
        }
        Ok(())
    }

    /// Inherit graph-local state at a publication boundary without allocating
    /// or retaining ownership of the previous graph.
    pub fn try_inherit_runtime_from(
        &mut self,
        previous: &mut Self,
    ) -> Result<(), PlaybackHandoffError> {
        self.try_inherit_runtime_impl(previous, false, false, false, None)
    }

    /// Mark this prepared insert for the same no-restart law in stream
    /// preflight and callback commit. Only Session graphs support that proof.
    pub fn require_continuous_device_insert(&mut self) {
        if let Some(runtime) = self.runtime.session_mut() {
            runtime.handoff_policy.require_continuous_insert = true;
        }
    }

    /// Mark an unpublished ordinary candidate for its exact hosted move proof.
    pub fn require_hosted_instrument_move(
        &mut self,
        movement: HostedInstrumentMove,
    ) -> Result<(), Invalid> {
        let (owner, binding) = self
            .foreign_instrument_binding_on_control(movement.receiver, movement.device)
            .ok_or(Invalid("hosted move receiver has no prepared worker"))?;
        if movement.donor == movement.receiver
            || owner != crate::ProcessorChainOwner::Track(movement.receiver.value())
            || movement.receiver_binding != binding
            || movement.donor_binding == binding
            || movement.donor_binding.root != binding.root
        {
            return Err(Invalid(
                "hosted instrument receiver differs from its fresh worker",
            ));
        }
        let runtime = self
            .runtime
            .session_mut()
            .ok_or(Invalid("hosted move has no session runtime"))?;
        runtime.handoff_policy.hosted_move = Some(HostedMoveRequest::Instrument(movement));
        Ok(())
    }

    /// Mark one unpublished ordinary graph for the exact hosted effect cut.
    pub fn require_hosted_track_effect_move(
        &mut self,
        movement: HostedTrackEffectMove,
    ) -> Result<(), Invalid> {
        let installed = self
            .project
            .tracks
            .iter()
            .find(|track| track.canonical_track_id() == Some(movement.receiver));
        let matching = installed.is_some_and(|track| {
            matches!(track.device_chain.as_ref(), [node]
            if node.owner == crate::ProcessorChainOwner::Track(movement.receiver.value())
                && node.device_id == movement.device.value()
                && node.foreign_processor().is_some_and(|facts| {
                    !facts.is_instrument_profile() && facts.binding() == Some(movement.binding)
                }))
        });
        if movement.donor == movement.receiver || !matching {
            return Err(Invalid(
                "hosted effect receiver differs from the fresh worker",
            ));
        }
        let runtime = self
            .runtime
            .session_mut()
            .ok_or(Invalid("hosted effect move has no session runtime"))?;
        runtime.handoff_policy.hosted_move = Some(HostedMoveRequest::Effect(movement));
        Ok(())
    }

    /// Fence a same-Track reorder to the fresh endpoint in this prepared graph.
    pub fn require_hosted_track_effect_reorder(
        &mut self,
        reorder: HostedTrackEffectReorder,
    ) -> Result<(), Invalid> {
        let owner = crate::ProcessorChainOwner::Track(reorder.track.value());
        let device = reorder.device.value();
        let matching = self.project.tracks.iter().any(|track| {
            track.canonical_track_id() == Some(reorder.track)
                && track.device_chain.iter().any(|node| {
                    node.owner == owner
                        && node.device_id == device
                        && node.foreign_processor().is_some_and(|facts| {
                            !facts.is_instrument_profile()
                                && facts.binding() == Some(reorder.binding)
                        })
                })
        });
        if !matching
            || reorder.binding == reorder.previous_binding
            || reorder.binding.root != reorder.previous_binding.root
            || reorder.binding.instance != device
            || reorder.previous_binding.instance != device
        {
            return Err(Invalid("hosted reorder differs from its fresh worker"));
        }
        let runtime = self
            .runtime
            .session_mut()
            .ok_or(Invalid("hosted reorder has no session runtime"))?;
        runtime.handoff_policy.hosted_move = Some(HostedMoveRequest::Reorder(reorder));
        Ok(())
    }

    /// Advance the Engine's stage-local fade for an exact staged resident
    /// removal. The publication owner authenticates the source and command fence.
    pub fn advance_native_removal_from(
        &mut self,
        previous: &mut Self,
    ) -> Result<crate::session_playback::NativeRemovalProgress, PlaybackHandoffError> {
        use crate::session_playback::NativeRemovalProgress;
        let (Some(next), Some(old)) = (self.runtime.session_mut(), previous.runtime.session_mut())
        else {
            return Ok(NativeRemovalProgress::NotApplicable);
        };
        next.advance_native_removal_from(old)
            .map_err(PlaybackHandoffError::Session)
    }

    /// Fade tracks that mute or change clip placement under the playing
    /// Arrangement cursor. Audible successors ramp back up after installation.
    pub fn advance_mute_fade_from(
        &mut self,
        previous: &mut Self,
    ) -> Result<crate::session_playback::NativeRemovalProgress, PlaybackHandoffError> {
        use crate::session_playback::NativeRemovalProgress;
        let (Some(next), Some(old)) = (self.runtime.session_mut(), previous.runtime.session_mut())
        else {
            return Ok(NativeRemovalProgress::NotApplicable);
        };
        next.advance_mute_fade_from(old)
            .map_err(PlaybackHandoffError::Session)
    }

    /// Plan a stage-local removal before the stream owner proves its pages.
    pub fn plan_native_removal_from(
        &mut self,
        previous: &Self,
    ) -> Result<bool, PlaybackHandoffError> {
        match (self.runtime.session_mut(), previous.runtime.session()) {
            (Some(next), Some(old)) => next
                .plan_native_removal_from(old)
                .map_err(PlaybackHandoffError::Session),
            _ => Ok(false),
        }
    }

    /// Advance a planned stage fade with the publication window protected.
    pub fn advance_planned_native_removal_from(
        &mut self,
        previous: &mut Self,
    ) -> Result<crate::session_playback::NativeRemovalProgress, PlaybackHandoffError> {
        match (self.runtime.session_mut(), previous.runtime.session_mut()) {
            (Some(next), Some(old)) => next
                .advance_planned_native_removal_from(old)
                .map_err(PlaybackHandoffError::Session),
            _ => Ok(crate::session_playback::NativeRemovalProgress::NotApplicable),
        }
    }

    /// True once this candidate has mutated the predecessor’s stage mix.
    pub fn native_removal_started(&self) -> bool {
        self.runtime
            .session()
            .is_some_and(crate::SessionPlayback::native_removal_started)
    }

    /// Restore the original stage of an abandoned removal on its donor.
    pub fn cancel_native_removal_from(&mut self, previous: &mut Self) {
        if let (Some(next), Some(old)) =
            (self.runtime.session_mut(), previous.runtime.session_mut())
        {
            next.cancel_native_removal_from(old);
        }
    }

    /// A previously armed stage must be restored if its route becomes ineligible.
    pub fn native_removal_pending(&self) -> bool {
        self.runtime
            .session()
            .is_some_and(crate::SessionPlayback::native_removal_pending)
    }

    /// Exact active endpoint and settled dry PCM length needed at this cut.
    pub fn pending_foreign_main_pass(
        &self,
    ) -> Option<(hex_lattice_contract::ForeignProcessorBinding, u32)> {
        self.runtime.session()?.pending_foreign_main_pass()
    }

    /// Supply a value-only snapshot from the active endpoint after host acceptance.
    /// It becomes audible only if this candidate inherits the same fenced predecessor.
    pub fn stage_foreign_main_pass_delay(
        &mut self,
        binding: hex_lattice_contract::ForeignProcessorBinding,
        delay: hex_lattice::MainPassDelay,
    ) -> bool {
        self.stage_foreign_main_pass_delay_ref(binding, &delay)
    }

    /// Borrowed variant of [`Self::stage_foreign_main_pass_delay`] that copies
    /// only active frames without passing a 32 KiB value across call frames.
    pub fn stage_foreign_main_pass_delay_ref(
        &mut self,
        binding: hex_lattice_contract::ForeignProcessorBinding,
        delay: &hex_lattice::MainPassDelay,
    ) -> bool {
        self.runtime
            .session_mut()
            .is_some_and(|next| next.stage_foreign_main_pass_delay(binding, delay))
    }

    /// Identity, binding, and latency of the active Return whose input-aligned
    /// bypass must settle before the original worker and graph can be returned.
    pub fn pending_foreign_return_pass(
        &self,
    ) -> Option<(
        hex_lattice::ProcessorInstanceIdentity,
        hex_lattice_contract::ForeignProcessorBinding,
        u32,
    )> {
        self.runtime.session()?.pending_foreign_return_pass()
    }

    /// Identity, binding, and latency of the active Track effect whose
    /// input-aligned bypass must settle before the original worker and graph
    /// can be returned.
    pub fn pending_foreign_track_pass(
        &self,
    ) -> Option<(
        hex_lattice::ProcessorInstanceIdentity,
        hex_lattice_contract::ForeignProcessorBinding,
        u32,
    )> {
        self.runtime.session()?.pending_foreign_track_pass()
    }

    /// Expected accepted bypass performance frame for a Return or Track foreign
    /// stage, accounting for any upstream compensation arrival latency.
    pub fn expected_foreign_pass_frame(
        &self,
        identity: hex_lattice::ProcessorInstanceIdentity,
    ) -> u64 {
        self.runtime.session().map_or_else(
            || self.performance_frame(),
            |session| session.expected_foreign_pass_frame(identity),
        )
    }

    /// Latest performance frame for a running direct hosted effect cut.
    pub fn pending_hosted_track_effect_deadline(&self) -> Option<u64> {
        self.runtime
            .session()?
            .pending_hosted_track_effect_deadline()
    }

    /// Stage Main PCM for the matching live Return cut after its exact endpoint
    /// settles. Uses the donor's current committed route stamp and inline copy.
    pub fn stage_foreign_return_pass_delay(
        &mut self,
        previous: &Self,
        identity: hex_lattice::ProcessorInstanceIdentity,
        binding: hex_lattice_contract::ForeignProcessorBinding,
    ) -> bool {
        self.runtime
            .session_mut()
            .zip(previous.runtime.session())
            .is_some_and(|(next, old)| next.stage_foreign_return_pass_delay(old, identity, binding))
    }

    /// Stage the track or Main delay at the settled endpoint's dry boundary.
    pub fn stage_foreign_track_pass_delay(
        &mut self,
        previous: &Self,
        identity: hex_lattice::ProcessorInstanceIdentity,
        binding: hex_lattice_contract::ForeignProcessorBinding,
        dry: (&[crate::Frame], &[crate::Frame]),
    ) -> bool {
        self.runtime
            .session_mut()
            .zip(previous.runtime.session())
            .is_some_and(|(next, old)| {
                next.stage_foreign_track_pass_delay(old, identity, binding, dry)
            })
    }

    /// Ordinary publication may rebind a fresh monitor to the same physical input client in
    /// the same explicitly known project generation. This carries no voice/DSP history or
    /// source compatibility. Unknown generations (including legacy defaults) authorize nothing.
    /// Selection precedes graph inheritance; old input custody changes only after it succeeds.
    pub fn try_inherit_runtime_in_control_context(
        &mut self,
        previous: &mut Self,
        generation: Option<u64>,
        previous_generation: Option<u64>,
    ) -> Result<(), PlaybackHandoffError> {
        let same_generation = generation.is_some() && generation == previous_generation;
        if same_generation
            && self.can_switch_keyboard_from(previous)
            && let (PlaybackRuntime::Session(next), PlaybackRuntime::Session(old)) =
                (&mut self.runtime, &mut previous.runtime)
        {
            next.swap_keyboard_inputs(old);
            old.handoff_policy.restart_diagnostic = None;
            std::mem::swap(next, old);
            previous.cancel_computer_keyboard();
            self.inherit_metronome(previous);
            std::mem::swap(&mut self.transport_fade, &mut previous.transport_fade);
            return Ok(());
        }
        self.try_inherit_runtime_impl(previous, same_generation, false, false, None)
    }

    /// Use the graph-owned comparison data; the publication owner must validate
    /// the original endpoint and transaction before calling. The data is put
    /// back on every result and remains owned until control reclaims the graph.
    pub fn try_inherit_runtime_with_stored_foreign_continuation(
        &mut self,
        previous: &mut Self,
        generation: Option<u64>,
        previous_generation: Option<u64>,
    ) -> Result<(), PlaybackHandoffError> {
        if generation.is_none() || generation != previous_generation {
            return Err(PlaybackHandoffError::RuntimeFenceChanged);
        }
        self.try_inherit_runtime_impl(previous, true, false, true, None)
    }

    /// Borrow a control-prepared tempo anchor through the ordinary Playback
    /// lifecycle. Both graphs must have the same known control generation.
    /// The publication owner must validate the output, command,
    /// route, fault and cancellation fence and reclaim the plan on control.
    pub fn try_inherit_runtime_with_tempo_anchor(
        &mut self,
        previous: &mut Self,
        generation: Option<u64>,
        previous_generation: Option<u64>,
        anchor: &crate::session_playback::PreparedTempoAnchor,
    ) -> Result<(), PlaybackHandoffError> {
        if generation.is_none()
            || generation != previous_generation
            || self.runtime.session().is_none()
            || previous.runtime.session().is_none()
        {
            return Err(PlaybackHandoffError::RuntimeFenceChanged);
        }
        self.try_inherit_runtime_impl(previous, true, false, false, Some(anchor))
    }

    /// Reset an explicitly prepared bounce successor at a verified live
    /// Arrangement fence. The publication owner must validate the fence and
    /// unchanged source context in the callback before invoking this method.
    pub fn try_restart_runtime_under_arrangement_fence(
        &mut self,
        previous: &mut Self,
        generation: Option<u64>,
        previous_generation: Option<u64>,
    ) -> Result<(), PlaybackHandoffError> {
        if generation.is_none()
            || generation != previous_generation
            || !self.live_restart_requested()
            || previous.runtime.session().is_none()
        {
            return Err(PlaybackHandoffError::RuntimeFenceChanged);
        }
        self.try_inherit_runtime_impl(previous, true, true, false, None)
    }

    pub(super) fn try_inherit_runtime_impl(
        &mut self,
        previous: &mut Self,
        same_control_context: bool,
        fenced_restart: bool,
        use_stored_continuation: bool,
        tempo_anchor: Option<&crate::session_playback::PreparedTempoAnchor>,
    ) -> Result<(), PlaybackHandoffError> {
        if use_stored_continuation && !self.has_foreign_continuation_states() {
            return Err(PlaybackHandoffError::RuntimeFenceChanged);
        }
        if use_stored_continuation
            && (fenced_restart
                || tempo_anchor.is_some()
                || self.runtime.session().is_none()
                || previous.runtime.session().is_none())
        {
            return Err(PlaybackHandoffError::RuntimeFenceChanged);
        }
        if let (Some(next), Some(old)) = (self.runtime.session(), previous.runtime.session())
            && old.midi_capture_active()
            && (fenced_restart
                || tempo_anchor.is_some()
                || previous.transport_fade.device_insert_held()
                || !next.can_carry_midi_capture_from(old))
        {
            return Err(PlaybackHandoffError::Session(
                crate::SessionPlaybackError::DeviceRuntime,
            ));
        }
        let rebind_keyboard = same_control_context && self.can_rebind_keyboard_input(previous);
        let continued_audition = match (&self.tuning_audition, &previous.tuning_audition) {
            (Some(next), Some(old)) if next.shares_live_lease(old) => {
                Some(next.continued_synth(old).map_err(|_| {
                    PlaybackHandoffError::Session(crate::SessionPlaybackError::DeviceRuntime)
                })?)
            }
            _ => None,
        };
        // Fenced bounce restarts (`Restart::Baked`) reset all track DSP and
        // instrument history at the cut, so never carry old keyboard voice
        // tables onto the freshly reset graph; surviving inputs rebind fresh
        // via `rebind_keyboard` below.
        let preserve_keyboard = if fenced_restart {
            false
        } else {
            match (
                self.runtime
                    .session()
                    .and_then(|runtime| runtime.live_input.computer_keyboard.as_ref()),
                previous
                    .runtime
                    .session()
                    .and_then(|runtime| runtime.live_input.computer_keyboard.as_ref()),
            ) {
                (Some(next), Some(old)) if next.requests_preservation_from(old) => {
                    let exact_revision = self
                        .prepared_revision
                        .as_ref()
                        .zip(previous.prepared_revision.as_ref())
                        .is_some_and(|(next, old)| Arc::ptr_eq(next, old));
                    let tuning_revision = next.tuning_preservation_matches(old)
                        && self
                            .prepared_revision
                            .as_ref()
                            .zip(previous.prepared_revision.as_ref())
                            .is_some_and(|(next, old)| next.tuning_family() == old.tuning_family());
                    // Input-only source schedulers carry no synthesis history.
                    // Their exact live tokens can follow a source publication only
                    // after Session's complete source runtime/import proof succeeds.
                    let source_revision = same_control_context
                        && next.is_source_input()
                        && old.is_source_input()
                        && self
                            .prepared_revision
                            .as_ref()
                            .zip(previous.prepared_revision.as_ref())
                            .is_some_and(|(next_revision, old_revision)| {
                                let source =
                                    |revision: &PreparedRevision, track: hex_project::TrackId| {
                                        revision
                                            .arrangement()
                                            .tracks()
                                            .iter()
                                            .position(|row| row.canonical_track_id() == Some(track))
                                            .and_then(|index| {
                                                revision.source_routing().source(index)
                                            })
                                    };
                                source(next_revision, next.track())
                                    .zip(source(old_revision, old.track()))
                                    .is_some_and(|(next, old)| next == old)
                            });
                    if (!exact_revision && !tuning_revision && !source_revision)
                        || !next.can_preserve_from(old)
                    {
                        return Err(PlaybackHandoffError::Session(
                            crate::SessionPlaybackError::DeviceRuntime,
                        ));
                    }
                    true
                }
                _ => false,
            }
        };
        let confirmed_insert_cut = previous.transport_fade.device_insert_held();
        let report = match (&mut self.runtime, &mut previous.runtime) {
            (PlaybackRuntime::Session(next), PlaybackRuntime::Session(old)) => (if fenced_restart {
                next.try_inherit_state_fenced_restart_from(old)
            } else if use_stored_continuation {
                let Some(states) = next.handoff_policy.foreign_continuation.take() else {
                    return Err(PlaybackHandoffError::RuntimeFenceChanged);
                };
                let result = match states.matcher() {
                    Ok(matcher) => {
                        next.try_inherit_state_live_with_foreign_continuation_from(old, &matcher)
                    }
                    Err(_) => Err(crate::SessionPlaybackError::DeviceRuntime),
                };
                next.handoff_policy.foreign_continuation = Some(states);
                result
            } else if let Some(anchor) = tempo_anchor {
                next.try_inherit_state_with_tempo_anchor(old, anchor)
            } else if confirmed_insert_cut {
                next.try_inherit_state_at_device_insert_cut(old)
            } else {
                next.try_inherit_state_live_from(old)
            })
            .map_err(PlaybackHandoffError::Session)?,
            (PlaybackRuntime::Unavailable(error), _)
            | (PlaybackRuntime::Session(_), PlaybackRuntime::Unavailable(error)) => {
                return Err(PlaybackHandoffError::Session(*error));
            }
        };
        if same_control_context
            && !fenced_restart
            && let (Some(next), Some(old)) =
                (self.runtime.session_mut(), previous.runtime.session())
        {
            next.inherit_browser_audition(old);
        }
        self.inherit_metronome(previous);
        if let (Some(continued), Some(next), Some(old)) = (
            continued_audition,
            self.tuning_audition.as_mut(),
            previous.tuning_audition.as_mut(),
        ) {
            next.preserve_from(old, continued);
        }
        previous.cancel_tuning_audition();
        // Before the previous graph gives up its keyboard, which ends its take.
        if let (Some(next), Some(old)) =
            (self.runtime.session_mut(), previous.runtime.session_mut())
        {
            next.carry_midi_capture_from(old);
        }
        if preserve_keyboard {
            if let (Some(next), Some(old)) = (
                self.runtime
                    .session_mut()
                    .and_then(|runtime| runtime.live_input.computer_keyboard.as_mut()),
                previous
                    .runtime
                    .session_mut()
                    .and_then(|runtime| runtime.live_input.computer_keyboard.as_mut()),
            ) {
                next.preserve_from(old).map_err(|_| {
                    PlaybackHandoffError::Session(crate::SessionPlaybackError::DeviceRuntime)
                })?;
            }
        } else {
            if rebind_keyboard {
                previous.detach_rebound_keyboard_input();
            }
            previous.cancel_computer_keyboard();
        }
        // A fade in progress continues on the inheriting graph's transport.
        *self.transport_fade = std::mem::take(&mut *previous.transport_fade);
        let mut tail_cuts = report.tail_cuts;
        if report.running_audio_restart()
            && !report.restarted_midi_chase
            && !confirmed_insert_cut
            && !fenced_restart
        {
            // Delay lines restarted too, so the step is heard at once.
            tail_cuts.add(0);
        }
        self.transport_fade
            .join_cut_tails(tail_cuts, transport_fade::fade_frames(self.sample_rate()));
        if report.restarted_midi_chase {
            self.transport_fade
                .begin_bridge(transport_fade::audition_frames(self.sample_rate()));
        }
        Ok(())
    }

    pub(super) fn can_rebind_keyboard_input(&self, previous: &Self) -> bool {
        if self
            .runtime
            .session()
            .zip(previous.runtime.session())
            .is_some_and(|(next, old)| next.shares_foreign_keyboard(old))
        {
            return true;
        }
        self.runtime
            .session()
            .and_then(|runtime| runtime.live_input.computer_keyboard.as_ref())
            .zip(
                previous
                    .runtime
                    .session()
                    .and_then(|runtime| runtime.live_input.computer_keyboard.as_ref()),
            )
            .is_some_and(|(next, old)| next.can_rebind_input_from(old))
    }
    pub(super) fn detach_rebound_keyboard_input(&mut self) {
        if let Some(runtime) = self.runtime.session_mut() {
            runtime.detach_foreign_keyboard();
            if let Some(keyboard) = runtime.live_input.computer_keyboard.as_mut() {
                keyboard.detach_rebound_input();
            }
        }
    }

    /// Infallible input-only retirement at the callback's final accepted-install cut. Fresh
    /// seeks retain their reconstructed history and read held keys with fresh monitor voices.
    /// Call only after all fence/cancellation/refusal decisions, before canceling the old graph.
    pub fn detach_rebound_inputs_from(
        &self,
        previous: &mut Self,
        generation: Option<u64>,
        previous_generation: Option<u64>,
    ) {
        if generation.is_none() || generation != previous_generation {
            return;
        }
        if self.can_rebind_keyboard_input(previous) {
            previous.detach_rebound_keyboard_input();
        }
        if let (Some(next), Some(old)) = (&self.tuning_audition, &mut previous.tuning_audition)
            && next.can_rebind_input_from(old)
        {
            old.detach_rebound_input();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inherit_transport_preserves_position_and_playing_state() {
        let project = Project::new(48_000, Vec::new()).unwrap();
        let mut previous = Playback::new(project.clone());
        previous
            .try_apply_action(PlaybackAction::Transport(PlaybackCommand::PlayFrom(320)))
            .unwrap();
        let mut candidate = Playback::new(project);
        candidate.inherit_transport(&previous).unwrap();
        assert!(candidate.playing());
        assert_eq!(candidate.position(), 320);
    }

    #[test]
    fn fenced_bounce_restart_rebinds_surviving_live_inputs_and_retires_baked_track_inputs() {
        let mut editor = hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 8)
            .expect("editor");
        let operator_state = crate::default_native_device_state_for_class(
            crate::NativeDeviceClass::Instrument,
            hex_devices::operator_state::OPERATOR_TYPE_ID,
        )
        .unwrap();
        let hex_project::Created::Track(track1) = editor
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::InsertTrackWithDevice {
                    name: "baked".into(),
                    before_track: None,
                    slot: hex_project::TrackDeviceSlot::Instrument,
                    state: operator_state.clone(),
                },
            ))
            .unwrap()
        else {
            panic!("track1");
        };
        let hex_project::Created::Track(track2) = editor
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::InsertTrackWithDevice {
                    name: "live".into(),
                    before_track: None,
                    slot: hex_project::TrackDeviceSlot::Instrument,
                    state: operator_state,
                },
            ))
            .unwrap()
        else {
            panic!("track2");
        };
        let before = editor.project().clone();
        let track2_inst = before.track(track2).unwrap().instrument().unwrap().id();

        editor
            .execute(hex_project::Command::from(
                hex_project::DeviceCommand::RemoveInstrument { track: track1 },
            ))
            .unwrap();
        let after = editor.project().clone();

        let media = std::collections::BTreeMap::new();
        let sine = Arc::new(crate::SineTable::new());
        let rev_before =
            Arc::new(PreparedRevision::prepare(&before, &media, Arc::clone(&sine), None).unwrap());
        let rev_after =
            Arc::new(PreparedRevision::prepare(&after, &media, Arc::clone(&sine), None).unwrap());

        // Case A: surviving track2 owns live keyboard, expression, and tuning audition
        // while track1 is baked (shifting source indices). All surviving inputs stay live.
        let keyboard = Arc::new(crate::live_keyboard_runtime::ComputerKeyboardInput::default());
        let expression = Arc::new(crate::live_expression::LiveExpressionInput::new(
            7,
            track2,
            track2_inst,
        ));
        let audition = Arc::new(crate::tuning_audition::TuningAuditionInput::new(7));
        keyboard.set_key(0, Some((60, 100, 1))).unwrap();
        audition.set_key(0, Some((64, 100, 1))).unwrap();

        let mut previous = Playback::try_from_prepared_with_session(Arc::clone(&rev_before))
            .expect("before playback");
        previous
            .prepare_computer_keyboard(&before, track2, Arc::clone(&keyboard))
            .unwrap();
        previous
            .prepare_live_expression(&before, Arc::clone(&expression))
            .unwrap();
        previous
            .prepare_tuning_audition(&before, Arc::clone(&audition))
            .unwrap();
        previous.apply(PlaybackCommand::Play);
        previous.render(&mut [[0.0; 2]; 32]).unwrap();

        let mut candidate = Playback::try_from_prepared_with_session(Arc::clone(&rev_after))
            .expect("after playback");
        candidate.request_live_restart();
        candidate
            .prepare_computer_keyboard(&after, track2, Arc::clone(&keyboard))
            .unwrap();
        candidate
            .prepare_live_expression(&after, Arc::clone(&expression))
            .unwrap();
        candidate
            .prepare_tuning_audition(&after, Arc::clone(&audition))
            .unwrap();

        candidate
            .try_restart_runtime_under_arrangement_fence(&mut previous, Some(7), Some(7))
            .unwrap();
        assert!(candidate.playing());
        assert_eq!(
            candidate.restart_diagnostic(),
            Some(PlaybackRestart {
                fallback: None,
                copied_compensation: false,
            })
        );
        assert_eq!(candidate.position(), previous.position());
        assert!(!keyboard.is_cancelled());
        assert!(!expression.is_cancelled());
        assert!(!audition.is_cancelled());
        let mut out = [[0.0; 2]; 64];
        candidate.render(&mut out).unwrap();
        assert!(out.iter().flatten().any(|sample| sample.abs() > 0.001));

        // Case B: keyboard on the baked track retires cleanly while audition stays live.
        let baked_keyboard =
            Arc::new(crate::live_keyboard_runtime::ComputerKeyboardInput::default());
        let audition_b = Arc::new(crate::tuning_audition::TuningAuditionInput::new(7));
        let mut prev_b = Playback::try_from_prepared_with_session(Arc::clone(&rev_before)).unwrap();
        prev_b
            .prepare_computer_keyboard(&before, track1, Arc::clone(&baked_keyboard))
            .unwrap();
        prev_b
            .prepare_tuning_audition(&before, Arc::clone(&audition_b))
            .unwrap();
        prev_b.apply(PlaybackCommand::Play);
        prev_b.render(&mut [[0.0; 2]; 16]).unwrap();

        let mut cand_b = Playback::try_from_prepared_with_session(Arc::clone(&rev_after)).unwrap();
        cand_b.request_live_restart();
        cand_b
            .prepare_tuning_audition(&after, Arc::clone(&audition_b))
            .unwrap();
        cand_b
            .try_restart_runtime_under_arrangement_fence(&mut prev_b, Some(7), Some(7))
            .unwrap();
        assert!(baked_keyboard.is_cancelled());
        assert!(!audition_b.is_cancelled());

        // Case C: muted shared-source contributor with held keyboard onset still succeeds on
        // Restart::Baked (proving both `preserve_keyboard = false` and preflight `Restart::Baked`).
        let mut muted_editor = hex_project::Editor::new(before.clone(), 8).unwrap();
        let track2_source = muted_editor
            .project()
            .track(track2)
            .unwrap()
            .source_id()
            .unwrap();
        let hex_project::Created::Track(contributor) = muted_editor
            .execute(hex_project::Command::from(
                hex_project::MidiCommand::AddMidiTrack {
                    name: "contributor".into(),
                },
            ))
            .unwrap()
        else {
            panic!("contributor");
        };
        muted_editor
            .execute(hex_project::Command::from(
                hex_project::LinkedSourceEdit::BindTrackSource {
                    track: contributor,
                    source: Some(track2_source),
                },
            ))
            .unwrap();
        muted_editor
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::Mute {
                    track: contributor,
                    muted: true,
                },
            ))
            .unwrap();
        let muted_before = muted_editor.project().clone();
        muted_editor
            .execute(hex_project::Command::from(
                hex_project::DeviceCommand::RemoveInstrument { track: track1 },
            ))
            .unwrap();
        let muted_after = muted_editor.project().clone();
        let rev_muted_before = Arc::new(
            PreparedRevision::prepare(&muted_before, &media, Arc::clone(&sine), None).unwrap(),
        );
        let rev_muted_after =
            Arc::new(PreparedRevision::prepare(&muted_after, &media, sine, None).unwrap());

        let muted_kb = Arc::new(crate::live_keyboard_runtime::ComputerKeyboardInput::default());
        muted_kb.set_key(0, Some((60, 127, 1))).unwrap();
        let mut prev_muted = Playback::try_from_prepared_with_session(rev_muted_before).unwrap();
        prev_muted
            .prepare_computer_keyboard(&muted_before, contributor, Arc::clone(&muted_kb))
            .unwrap();
        prev_muted.apply(PlaybackCommand::Play);
        prev_muted.render(&mut [[0.0; 2]; 16]).unwrap();
        assert!(
            prev_muted
                .runtime
                .session()
                .and_then(|runtime| runtime.live_input.computer_keyboard.as_ref())
                .is_some_and(|kb| kb.has_muted_source_onset()),
            "case C must exercise muted-source onset on the predecessor"
        );

        let mut cand_muted = Playback::try_from_prepared_with_session(rev_muted_after).unwrap();
        cand_muted.request_live_restart();
        cand_muted
            .prepare_computer_keyboard(&muted_after, contributor, Arc::clone(&muted_kb))
            .unwrap();
        cand_muted
            .try_restart_runtime_under_arrangement_fence(&mut prev_muted, Some(7), Some(7))
            .unwrap();
        assert!(!muted_kb.is_cancelled());
    }
}
