use super::*;

// Inspect only the active Arrangement placement. A drop elsewhere on the
// timeline must not dip a playing track.
fn audio_placement(track: &crate::Track, frame: u64) -> Option<(&crate::Clip, u64)> {
    let mut placement = None;
    crate::clip_index::visit_audio(
        &track.clip_index,
        &track.clips,
        frame,
        frame.saturating_add(1),
        false,
        |clip, frame, _, _| {
            if clip.active && clip.start <= frame && frame < clip.end {
                placement = Some((clip, frame));
            }
        },
    );
    placement
}

// Use the renderer's offset, wrap and reverse mapping for exactly one frame.
// Visiting a span only inspects prepared metadata and never requests a page.
fn streamed_read(
    clip: &crate::Clip,
    frame: u64,
) -> Option<(&crate::StreamedSourceMetadata, u64, bool)> {
    let source = clip.metadata.as_deref()?.streamed.as_deref()?;
    let mut read = None;
    clip.visit_streamed_spans(frame, frame + 1, |_, span| {
        read = Some((source, span.source_frame, span.reversed));
        span.count
    });
    read
}

// Compare the audible cut, including fades and repeat phase. Moving identical
// material should not duck the track. A fixed end alone cannot prove that a
// left trim kept the sample at the cursor. Never fetch stream pages here.
fn audio_moved(old: &crate::Track, new: &crate::Track, frame: u64) -> bool {
    let before = audio_placement(old, frame);
    let after = audio_placement(new, frame);
    // Play-start edits can shift the first read inside the same source region.
    let read_origin = |clip: &crate::Clip| {
        let metadata = clip.metadata.as_deref();
        (
            clip.source_offset,
            metadata.map_or(0, |m| m.source_phase),
            metadata.and_then(|m| m.frame_view),
        )
    };
    match (before, after) {
        (None, None) => return false,
        (Some((a, x)), Some((b, y))) if a.audio.is_none() && b.audio.is_none() => {
            return streamed_read(a, x) != streamed_read(b, y);
        }
        (Some((a, x)), Some((b, y)))
            if x == y && a.start == b.start && read_origin(a) == read_origin(b) =>
        {
            if let (Some(left), Some(right)) = (&a.audio, &b.audio)
                && left.shares_pcm_with(right)
            {
                return false;
            }
        }
        _ => {}
    }
    let at_cut = |track: &crate::Track, placement: Option<(&crate::Clip, u64)>| {
        let mut sample = [[0.0; 2]];
        if let Some((clip, frame)) = placement {
            clip.audio.as_ref()?;
            crate::Track::render_resident_clip(
                clip,
                frame,
                frame + 1,
                &mut sample,
                None,
                track.source_mix(),
            );
        }
        Some(sample[0])
    };
    match (at_cut(old, before), at_cut(new, after)) {
        (Some(a), Some(b)) => a != b,
        // A stream starts, stops or changes between resident and streamed.
        _ => true,
    }
}

// The interval tree includes release tails. Ignore tails past the clip's
// visible range and use only exact clip bounds, never sampled preview notes.
fn midi_placement<'a>(
    revision: &'a crate::PreparedRevision,
    track: &crate::Track,
    frame: u64,
) -> Option<&'a crate::MidiClipPreview> {
    let instrument = track.instrument.as_ref()?;
    let mut placement = None;
    instrument.for_each_intersecting(frame, frame.saturating_add(1), None, |span| {
        if placement.is_none()
            && let Some(clip) = revision.midi_preview().get(span.clip)
            && frame < clip.frame_end
        {
            placement = Some(clip);
        }
    });
    placement
}

// Playable spans disappear on bypass or note deactivation. Confirm a
// placement change against authored clip positions before fading a track.
// Deleted clips use the normal note-release path.
fn midi_moved(
    old: &crate::PreparedRevision,
    new: &crate::PreparedRevision,
    old_track: &crate::Track,
    new_track: &crate::Track,
    frame: u64,
) -> bool {
    let before = midi_placement(old, old_track, frame);
    let after = midi_placement(new, new_track, frame);
    if before.is_none() && after.is_none() {
        return false;
    }
    // A repeat resize keeps one edge fixed. The same sounding clip
    // remains anchored even when extending its start to an earlier cycle.
    if let (Some(a), Some(b)) = (before, after)
        && a.clip_id == b.clip_id
        && (a.frame_start == b.frame_start || a.frame_end == b.frame_end)
    {
        return false;
    }
    // Powering down can remove the mutable descriptor itself. Its absence
    // only proves a track move when both tracks still own descriptors.
    let mutable_track = old_track
        .canonical_track_id()
        .filter(|_| old_track.has_mutable_instrument() && new_track.has_mutable_instrument());
    let moved = |placement: &crate::MidiClipPreview, other: &crate::PreparedRevision, added| {
        let id = placement.clip_id;
        other.midi_preview().get(id).map_or(added, |clip| {
            clip.frame_start != placement.frame_start
                || mutable_track
                    .is_some_and(|track| other.arrangement_midi_start(track, id).is_none())
        })
    };
    before.is_some_and(|place| moved(place, new, false))
        || after.is_some_and(|place| moved(place, old, true))
}

impl SessionPlayback {
    /// Preview a fitting resident removal and start its stage-local fade.
    /// Call again at render boundaries and install only at `Ready`. This
    /// never changes the transport or transfers the removed stage's custody.
    pub fn advance_native_removal_from(
        &mut self,
        previous: &mut Self,
    ) -> Result<NativeRemovalProgress, SessionPlaybackError> {
        if self.device_transitions.native_removal.is_some() {
            return self.advance_planned_native_removal_from(previous);
        }
        if self.revision.contains_streamed_sources()
            || previous.revision.contains_streamed_sources()
            || !self.plan_native_removal_from(previous)?
        {
            return Ok(NativeRemovalProgress::NotApplicable);
        }
        let preview = self.preview_stream_handoff_with_policy_and_report(
            previous,
            1,
            None,
            &mut |_| Err(crate::Invalid("native removal requires resident audio")),
            true,
            false,
        );
        match preview {
            Ok((_, report)) if !report.running_audio_restart => {}
            result => {
                self.device_transitions.native_removal = None;
                return Err(result
                    .err()
                    .unwrap_or(SessionPlaybackError::DeviceInsertNeedsConfirmation));
            }
        }
        self.advance_planned_native_removal_from(previous)
    }

    /// Classify a candidate before preview, without touching the running stage.
    /// For a streamed graph the caller must prove page readiness at this plan
    /// before advancing it. The exact successor still goes through full handoff.
    pub(crate) fn plan_native_removal_from(
        &mut self,
        previous: &Self,
    ) -> Result<bool, SessionPlaybackError> {
        if let Some(pending) = self.device_transitions.native_removal {
            return if pending.matches(previous) {
                Ok(true)
            } else {
                Err(SessionPlaybackError::InvalidCommand)
            };
        }
        if !self.handoff_policy.require_continuous_insert
            || !previous.clocks.playing
            || self.handoff_policy.live_restart
        {
            return Ok(false);
        }
        let before_main = previous.revision.arrangement().main_latency_frames();
        let after_main = self.revision.arrangement().main_latency_frames();
        let old_floor = previous.main_output_latency_frames();
        let same_latency = after_main == before_main;
        let fits_existing_pass_floor = after_main <= old_floor && after_main >= before_main;
        let transition = if matches!(
            self.handoff_policy.hosted_move,
            Some(HostedMoveRequest::Instrument(_))
        ) {
            let movement = self
                .direct_hosted_track_cut_from(previous)
                .ok_or(super::super::foreign_arrangement::INCOMPATIBLE_HANDOFF)?;
            Some(RemovalTransition::Move(StagedTrackMove::Hosted(movement)))
        } else if matches!(
            self.handoff_policy.hosted_move,
            Some(HostedMoveRequest::Effect(_))
        ) {
            let movement = self
                .direct_hosted_effect_cut_from(previous)
                .ok_or(SessionPlaybackError::DeviceInsertNeedsConfirmation)?;
            Some(RemovalTransition::Move(StagedTrackMove::HostedEffect(
                movement,
            )))
        } else if matches!(
            self.handoff_policy.hosted_move,
            Some(HostedMoveRequest::Reorder(_))
        ) {
            let (index, _) = self
                .direct_hosted_effect_reorder_from(previous)
                .ok_or(SessionPlaybackError::DeviceInsertNeedsConfirmation)?;
            Some(RemovalTransition::Reorder(index))
        } else if self.retained_signal_graph().is_some()
            && previous.retained_signal_graph().is_none()
        {
            let transition = self
                .recording_track_pass_from(previous)
                .ok_or(SessionPlaybackError::DeviceInsertNeedsConfirmation)?;
            Some(RemovalTransition::Device(transition))
        } else if same_latency || fits_existing_pass_floor {
            self.native_removal_transition_from(previous)
                .map(RemovalTransition::Device)
                .or_else(|| {
                    self.direct_track_removal_from(previous)
                        .map(RemovalTransition::Track)
                })
                .or_else(|| {
                    self.direct_audio_track_reorder_from(previous)
                        .map(RemovalTransition::Reorder)
                })
                .or_else(|| {
                    self.group_reroute_from(previous).map(|leaf| {
                        let (outgoing, incoming) = self
                            .verified_flat_group_faders(previous, leaf)
                            .map_or((leaf, None), |(outgoing, incoming)| {
                                (outgoing, Some(incoming))
                            });
                        RemovalTransition::Route {
                            leaf,
                            outgoing,
                            incoming,
                        }
                    })
                })
                .or_else(|| {
                    self.direct_audio_track_move_from(previous)
                        .map(|movement| RemovalTransition::Move(StagedTrackMove::Effect(movement)))
                })
                .or_else(|| {
                    self.direct_instrument_move_from(previous).map(|movement| {
                        RemovalTransition::Move(StagedTrackMove::Instrument(movement))
                    })
                })
                .or_else(|| {
                    self.direct_instrument_removal_from(previous)
                        .map(RemovalTransition::Instrument)
                })
                .or_else(|| {
                    self.flat_return_removal_from(previous)
                        .map(|id| RemovalTransition::Return {
                            id,
                            pass_latency: None,
                        })
                })
                .or_else(|| {
                    self.same_pass_hosted_return_power_on_from(previous, true)
                        .map(|(id, device)| RemovalTransition::ReturnPowerOn { id, device })
                })
        } else {
            self.short_main_pass_removal_from(previous)
                .or_else(|| self.short_hosted_return_off_from(previous))
                .map(RemovalTransition::MainPass)
                .or_else(|| {
                    self.short_hosted_return_pass_from(previous)
                        .map(|(id, latency)| RemovalTransition::Return {
                            id,
                            pass_latency: Some(latency),
                        })
                })
                .or_else(|| {
                    self.direct_track_removal_from(previous)
                        .map(RemovalTransition::Track)
                })
        };
        let Some(transition) = transition else {
            return Ok(false);
        };
        self.device_transitions.native_removal = Some(PendingNativeRemoval {
            transition,
            runtime: previous.capture_gain.capture_runtime,
            epoch: previous.capture_gain.capture_epoch,
            started_at: None,
        });
        Ok(true)
    }

    pub(crate) fn advance_planned_native_removal_from(
        &mut self,
        previous: &mut Self,
    ) -> Result<NativeRemovalProgress, SessionPlaybackError> {
        let Some(pending) = self.device_transitions.native_removal.as_mut() else {
            return Ok(NativeRemovalProgress::NotApplicable);
        };
        if !pending.matches(previous) {
            return Err(SessionPlaybackError::InvalidCommand);
        }
        if pending.started_at.is_none() {
            let started_at = NonZeroU64::MIN
                .checked_add(previous.clocks.performance_frame)
                .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
            let started = match pending.transition {
                RemovalTransition::Move(movement) => {
                    let indices = movement.indices();
                    let arrangement = previous.revision.arrangement();
                    let valid = indices.into_iter().all(|index| {
                        index < arrangement.tracks().len()
                            && index < previous.route_state.track_faders.len()
                    });
                    if valid {
                        let rate = arrangement.sample_rate();
                        for index in indices {
                            let fader = &mut previous.route_state.track_faders[index];
                            // Automation replaces the fader gain every frame. Ramp its
                            // independent mute multiplier so the lane keeps running
                            // through the cut and the ordinary unmute handoff.
                            if arrangement.tracks()[index].has_gain_automation() {
                                fader.begin_mute(rate);
                            } else {
                                fader.begin_removal(rate);
                            }
                        }
                    }
                    valid
                }
                RemovalTransition::Device(transition) | RemovalTransition::MainPass(transition) => {
                    previous
                        .native_removal_chain_mut(transition.identity().owner())
                        .is_some_and(|chain| chain.begin_native_removal(transition))
                }
                RemovalTransition::Return { id, .. }
                | RemovalTransition::ReturnPowerOn { id, .. } => {
                    let rate = previous.revision.arrangement().sample_rate();
                    let fade = previous
                        .device_transitions
                        .return_fade
                        .get_or_insert_with(|| ReturnFade {
                            id,
                            fader: super::super::track_fader::TrackFader::new([1.0; 2]),
                        });
                    if fade.id == id {
                        fade.fader.begin_removal(rate);
                        true
                    } else {
                        false
                    }
                }
                RemovalTransition::Track(index)
                | RemovalTransition::Reorder(index)
                | RemovalTransition::Route {
                    outgoing: index, ..
                }
                | RemovalTransition::Instrument(index) => {
                    let rate = previous.revision.arrangement().sample_rate();
                    previous
                        .route_state
                        .track_faders
                        .get_mut(index)
                        .is_some_and(|fader| {
                            fader.begin_removal(rate);
                            true
                        })
                }
                RemovalTransition::Mute(mask) => {
                    let rate = previous.revision.arrangement().sample_rate();
                    let mut started_any = false;
                    for index in mask.iter_indices() {
                        let Some(fader) = previous.route_state.track_faders.get_mut(index) else {
                            return Err(SessionPlaybackError::DeviceRuntime);
                        };
                        if self
                            .revision
                            .arrangement()
                            .tracks()
                            .get(index)
                            .is_some_and(crate::Track::solo_muted_key_source)
                        {
                            fader.begin_mute_audible_only(rate);
                        } else {
                            fader.begin_mute(rate);
                        }
                        started_any = true;
                    }
                    started_any
                }
            };
            if !started {
                self.device_transitions.native_removal = None;
                return Err(SessionPlaybackError::DeviceRuntime);
            }
            pending.started_at = Some(started_at);
        }
        Ok(if pending.ready_on(previous) {
            NativeRemovalProgress::Ready
        } else {
            NativeRemovalProgress::Fading
        })
    }

    pub(crate) fn native_removal_started(&self) -> bool {
        self.device_transitions
            .native_removal
            .is_some_and(|pending| pending.started_at.is_some())
    }

    pub(crate) fn native_removal_pending(&self) -> bool {
        self.device_transitions.native_removal.is_some()
    }

    pub(crate) fn pending_hosted_track_effect_deadline(&self) -> Option<u64> {
        let pending = self.device_transitions.native_removal?;
        pending.hosted_effect_move()?;
        let started = pending.started_at?.get() - 1;
        let fade = u64::from(super::super::track_fader::TrackFader::fade_frames(
            self.revision.arrangement().sample_rate(),
        ));
        // Bound the fade and the old dry alignment drain, including callback
        // subdivision. Expiry restores both predecessor faders.
        Some(started.saturating_add(fade + 512 + 2 * 1024))
    }

    pub(crate) fn pending_foreign_main_pass(
        &self,
    ) -> Option<(hex_lattice_contract::ForeignProcessorBinding, u32)> {
        self.device_transitions
            .native_removal
            .filter(|pending| pending.started_at.is_some())?
            .main_pass_transition()?
            .foreign_main_pass()
    }

    pub(crate) fn stage_foreign_main_pass_delay(
        &mut self,
        binding: hex_lattice_contract::ForeignProcessorBinding,
        delay: &hex_lattice::MainPassDelay,
    ) -> bool {
        if self.pending_foreign_main_pass() != Some((binding, delay.latency_frames())) {
            return false;
        }
        delay.copy_into(&mut self.device_transitions.main_pass_delay);
        true
    }

    pub(crate) fn pending_foreign_return_pass(
        &self,
    ) -> Option<(
        hex_lattice::ProcessorInstanceIdentity,
        hex_lattice_contract::ForeignProcessorBinding,
        u32,
    )> {
        let transition = self
            .device_transitions
            .native_removal
            .filter(|pending| pending.started_at.is_some())?
            .main_pass_transition()?;
        Some((
            transition.identity(),
            transition.foreign_return_pass()?,
            transition.foreign_return_pass_frames()?,
        ))
    }

    pub(crate) fn stage_foreign_return_pass_delay(
        &mut self,
        previous: &Self,
        identity: hex_lattice::ProcessorInstanceIdentity,
        binding: hex_lattice_contract::ForeignProcessorBinding,
    ) -> bool {
        if !self
            .pending_foreign_return_pass()
            .is_some_and(|(id, b, _)| id == identity && b == binding)
            || !self
                .device_transitions
                .native_removal
                .is_some_and(|pending| pending.matches(previous) && pending.ready_on(previous))
        {
            return false;
        }
        let Some(needed_floor) = previous
            .main_output_latency_frames()
            .checked_sub(self.revision.arrangement().main_latency_frames())
            .filter(|&frames| frames > 0)
        else {
            return false;
        };
        previous.write_committed_return_off_main_pass(
            identity.owner(),
            needed_floor,
            &mut self.device_transitions.main_pass_delay,
        )
    }

    pub(crate) fn pending_foreign_track_pass(
        &self,
    ) -> Option<(
        hex_lattice::ProcessorInstanceIdentity,
        hex_lattice_contract::ForeignProcessorBinding,
        u32,
    )> {
        let transition = self
            .device_transitions
            .native_removal
            .filter(|pending| pending.started_at.is_some())?
            .device_transition()?;
        let (binding, frames) = transition.foreign_track_pass()?;
        Some((transition.identity(), binding, frames))
    }

    pub(crate) fn stage_foreign_track_pass_delay(
        &mut self,
        previous: &Self,
        identity: hex_lattice::ProcessorInstanceIdentity,
        binding: hex_lattice_contract::ForeignProcessorBinding,
        dry: (&[crate::Frame], &[crate::Frame]),
    ) -> bool {
        if !self
            .pending_foreign_track_pass()
            .is_some_and(|(id, b, _)| id == identity && b == binding)
            || !self
                .device_transitions
                .native_removal
                .is_some_and(|pending| pending.matches(previous) && pending.ready_on(previous))
        {
            return false;
        }
        if let Some((track, _)) = self
            .compensation
            .as_ref()
            .and_then(|signal| signal.retained_track_input())
        {
            return identity.owner() == hex_lattice::ProcessorChainOwner::Track(track.value())
                && self.prime_recording_input(track, dry.0, dry.1).is_ok();
        }
        let Some(needed_floor) = previous
            .main_output_latency_frames()
            .checked_sub(self.revision.arrangement().main_latency_frames())
            .filter(|&frames| frames > 0)
        else {
            return false;
        };
        previous.write_committed_return_main_pass(
            needed_floor,
            &mut self.device_transitions.main_pass_delay,
        )
    }

    pub(crate) fn expected_foreign_pass_frame(
        &self,
        identity: hex_lattice::ProcessorInstanceIdentity,
    ) -> u64 {
        let arrival = self
            .compensation
            .as_ref()
            .and_then(|comp| match identity.owner() {
                hex_lattice::ProcessorChainOwner::Return(return_id) => {
                    let (bus_idx, bus) = self
                        .revision
                        .arrangement()
                        .return_buses()
                        .iter()
                        .enumerate()
                        .find(|(_, bus)| bus.id.value() == return_id)?;
                    let stage = bus
                        .device_chain
                        .iter()
                        .position(|device| device.device_id == identity.device_id())?;
                    let node = *comp.graph.returns.get(bus_idx)?.devices.get(stage)?;
                    Some(comp.graph.plan.nodes().get(node)?.input_arrival_frames)
                }
                hex_lattice::ProcessorChainOwner::Track(track_id) => {
                    let (track_idx, track) = self
                        .revision
                        .arrangement()
                        .tracks()
                        .iter()
                        .enumerate()
                        .find(|(_, track)| {
                            track
                                .canonical_track_id()
                                .is_some_and(|id| id.value() == track_id)
                        })?;
                    let stage = track
                        .device_chain
                        .iter()
                        .position(|device| device.device_id == identity.device_id())?;
                    let node = *comp.graph.tracks.get(track_idx)?.devices.get(stage)?;
                    Some(comp.graph.plan.nodes().get(node)?.input_arrival_frames)
                }
                _ => None,
            });
        self.clocks
            .performance_frame
            .saturating_sub(u64::from(arrival.unwrap_or(0)))
    }

    /// Return a pending removal and restore the original stage from its
    /// current wet/dry mix, including after a transport command invalidates it.
    pub fn cancel_native_removal_from(&mut self, previous: &mut Self) {
        let Some(pending) = self.device_transitions.native_removal.take() else {
            return;
        };
        if pending.main_pass_transition().is_some() {
            // A refused candidate must discard its uninstalled PCM snapshot.
            self.device_transitions.main_pass_delay = None;
        }
        if pending.started_at.is_some() && pending.runtime == previous.capture_gain.capture_runtime
        {
            match pending.transition {
                RemovalTransition::Move(movement) => {
                    let arrangement = previous.revision.arrangement();
                    for index in movement.indices() {
                        if let Some(track) = arrangement.tracks().get(index)
                            && let Some(fader) = previous.route_state.track_faders.get_mut(index)
                        {
                            if track.has_gain_automation() {
                                fader.cancel_mute(arrangement.sample_rate());
                            } else {
                                fader.cancel_removal(
                                    track.mix().channel_gain(),
                                    arrangement.sample_rate(),
                                );
                            }
                        }
                    }
                }
                RemovalTransition::Device(transition) | RemovalTransition::MainPass(transition) => {
                    if let Some(chain) =
                        previous.native_removal_chain_mut(transition.identity().owner())
                    {
                        chain.cancel_native_removal(transition);
                    }
                }
                RemovalTransition::Return { id, .. }
                | RemovalTransition::ReturnPowerOn { id, .. } => {
                    if let Some(fade) = previous
                        .device_transitions
                        .return_fade
                        .as_mut()
                        .filter(|fade| fade.id == id)
                    {
                        fade.fader.cancel_removal(
                            [1.0; 2],
                            previous.revision.arrangement().sample_rate(),
                        );
                    }
                }
                RemovalTransition::Track(index)
                | RemovalTransition::Reorder(index)
                | RemovalTransition::Route {
                    outgoing: index, ..
                }
                | RemovalTransition::Instrument(index) => {
                    let arrangement = previous.revision.arrangement();
                    if let Some(track) = arrangement.tracks().get(index)
                        && let Some(fader) = previous.route_state.track_faders.get_mut(index)
                    {
                        fader.cancel_removal(track.mix().channel_gain(), arrangement.sample_rate());
                    }
                }
                RemovalTransition::Mute(mask) => {
                    let rate = previous.revision.arrangement().sample_rate();
                    for index in mask.iter_indices() {
                        if let Some(fader) = previous.route_state.track_faders.get_mut(index) {
                            fader.cancel_mute(rate);
                        }
                    }
                }
            }
        }
    }

    /// Stage a short pre-commit fade-out on predecessor tracks transitioning
    /// to mute or changing clip placement at the playing cursor. An audible
    /// successor reverses the mute ramp after inheriting the silent fader.
    /// Excludes shared-source contributors so receiver routes stay unaffected.
    pub(crate) fn plan_mute_fade_from(
        &mut self,
        previous: &Self,
    ) -> Result<bool, SessionPlaybackError> {
        if let Some(pending) = self.device_transitions.native_removal {
            if !pending.is_mute_fade() {
                return Ok(false);
            }
            return if pending.matches(previous) {
                Ok(true)
            } else {
                Err(SessionPlaybackError::InvalidCommand)
            };
        }
        if !previous.clocks.playing
            || self.handoff_policy.live_restart
            || previous.device_transitions.return_fade.is_some()
        {
            return Ok(false);
        }
        let old = previous.revision.arrangement();
        let new = self.revision.arrangement();
        if old.sample_rate() != new.sample_rate()
            || old.main_latency_frames() != new.main_latency_frames()
            || old.tracks().len() != new.tracks().len()
            || old.tracks().len() > 256
            || previous.route_state.routes.len() != old.tracks().len()
            || self.route_state.routes.len() != new.tracks().len()
            || !old
                .tracks()
                .iter()
                .map(|track| track.canonical_track_id())
                .eq(new.tracks().iter().map(|track| track.canonical_track_id()))
            || !old
                .return_buses()
                .iter()
                .map(|bus| bus.id)
                .eq(new.return_buses().iter().map(|bus| bus.id))
            || previous.route_state.track_faders[..previous.route_state.routes.len()]
                .iter()
                .any(|fader| fader.is_removing())
        {
            return Ok(false);
        }
        let frame = previous.clocks.arrangement_frame;
        // A live paste launches from its onset. A placement fade would
        // delay the launch and attenuate the transient on the new voice.
        let audition_track = self.aux_routers.browser_audition.pending_track();
        let mut mask = MuteFadeMask::default();
        for (index, (old_track, new_track)) in old.tracks().iter().zip(new.tracks()).enumerate() {
            if old_track.mix().muted()
                || previous.revision.gain_recording_track() == old_track.canonical_track_id()
                || old_track.source_id != new_track.source_id
                || previous.revision.source_routing().is_shared(index)
                || self.revision.source_routing().is_shared(index)
            {
                continue;
            }
            let fade = new_track.mix().muted()
                || (previous.route_state.routes[index].owner == RouteOwner::Arrangement
                    && Some(previous.route_state.routes[index].id) != audition_track
                    && (audio_moved(old_track, new_track, frame)
                        || midi_moved(
                            &previous.revision,
                            &self.revision,
                            old_track,
                            new_track,
                            frame,
                        )));
            if fade {
                mask.set(index);
            }
        }
        if mask.is_empty() {
            return Ok(false);
        }
        self.device_transitions.native_removal = Some(PendingNativeRemoval {
            transition: RemovalTransition::Mute(mask),
            runtime: previous.capture_gain.capture_runtime,
            epoch: previous.capture_gain.capture_epoch,
            started_at: None,
        });
        Ok(true)
    }

    /// Plan and advance a short pre-commit fade-out on predecessor tracks that
    /// mute or change the clip playing at the Arrangement cursor.
    pub fn advance_mute_fade_from(
        &mut self,
        previous: &mut Self,
    ) -> Result<NativeRemovalProgress, SessionPlaybackError> {
        if let Some(pending) = self.device_transitions.native_removal {
            if !pending.is_mute_fade() {
                return Ok(NativeRemovalProgress::NotApplicable);
            }
            return self.advance_planned_native_removal_from(previous);
        }
        if !self.plan_mute_fade_from(previous)? {
            return Ok(NativeRemovalProgress::NotApplicable);
        }
        self.advance_planned_native_removal_from(previous)
    }
}
