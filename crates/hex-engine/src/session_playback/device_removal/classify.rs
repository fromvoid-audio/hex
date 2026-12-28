use super::*;

impl SessionPlayback {
    pub(super) fn native_removal_ready(&self, transition: NativeRemovalTransition) -> bool {
        let chain = match transition.identity().owner() {
            ProcessorChainOwner::Track(id) => self
                .route_state
                .routes
                .iter()
                .position(|route| route.id.value() == id)
                .and_then(|index| self.device_chains.get(index)),
            ProcessorChainOwner::Return(id) => self
                .revision
                .arrangement()
                .return_buses()
                .iter()
                .position(|bus| bus.id.value() == id)
                .and_then(|index| self.return_chains.get(index)),
            ProcessorChainOwner::Main => Some(&self.main_chain),
            ProcessorChainOwner::Source(source) => self
                .source_effect_removal_receiver(source)
                .and_then(|receiver| self.source_effects.chain_for(receiver, source)),
        };
        chain.is_some_and(|chain| chain.native_removal_ready(transition))
    }

    pub(super) fn native_removal_chain_mut(
        &mut self,
        owner: ProcessorChainOwner,
    ) -> Option<&mut NativeRuntimeChain> {
        match owner {
            ProcessorChainOwner::Track(id) => self
                .route_state
                .routes
                .iter()
                .position(|route| route.id.value() == id)
                .and_then(|index| self.device_chains.get_mut(index)),
            ProcessorChainOwner::Return(id) => self
                .revision
                .arrangement()
                .return_buses()
                .iter()
                .position(|bus| bus.id.value() == id)
                .and_then(|index| self.return_chains.get_mut(index)),
            ProcessorChainOwner::Main => Some(&mut self.main_chain),
            ProcessorChainOwner::Source(source) => {
                let receiver = self.source_effect_removal_receiver(source)?;
                self.source_effects.chain_for_mut(receiver, source)
            }
        }
    }

    fn source_effect_removal_receiver(&self, source: u64) -> Option<usize> {
        self.revision
            .arrangement()
            .tracks()
            .iter()
            .position(|track| {
                track.receives_source_audio()
                    && track.source_id().is_some_and(|id| id.value() == source)
            })
    }

    /// One deletion, with every surviving canonical track still in order.
    pub(in crate::session_playback) fn removed_track_index(
        &self,
        previous: &Self,
    ) -> Option<usize> {
        let old = previous.revision.arrangement().tracks();
        let new = self.revision.arrangement().tracks();
        if old.len().checked_sub(1) != Some(new.len()) {
            return None;
        }
        let remaining = new.iter().map(|track| track.canonical_track_id());
        let mut new_ids = remaining.clone();
        let index = old
            .iter()
            .position(|track| new_ids.next() != Some(track.canonical_track_id()))?;
        if !old
            .iter()
            .enumerate()
            .filter_map(|(i, track)| (i != index).then_some(track.canonical_track_id()))
            .eq(remaining)
        {
            return None;
        }
        Some(index)
    }

    /// The donor owns this instrument until either its track fade finishes
    /// or the transport reaches an approved cut with a new latency horizon.
    pub(in crate::session_playback) fn direct_hosted_removal(
        &self,
        index: usize,
    ) -> Option<hex_project::TrackId> {
        let tracks = self.revision.arrangement().tracks();
        let track = tracks.get(index)?;
        let id = track.canonical_track_id()?;
        let route = self.route_state.routes.get(index)?;
        (track.foreign_instrument.is_some()
            && route.id == id
            && route.owner == RouteOwner::Arrangement
            && route.pending.is_none()
            && track.source_id.is_some()
            && track.source_receiver_index == Some(index)
            && track.receives_source_audio()
            && tracks
                .iter()
                .filter(|other| other.source_id == track.source_id)
                .take(2)
                .count()
                == 1
            && track.midi_source_index.is_none()
            && !self.source_effects.has_chain(index)
            && self.foreign_arrangement.can_retire_direct_move(index)
            && self.revision.gain_recording_track().is_none()
            && self.revision.native_parameter_input_target().is_none())
        .then_some(id)
    }

    /// A direct track's post-fader output feeds Main and ordinary sends.
    /// One native zero-latency Delay can keep processing through that fade
    /// and retire with the donor without attaching a separate tail owner.
    pub(super) fn direct_track_removal_from(&self, previous: &Self) -> Option<usize> {
        let index = self.removed_track_index(previous)?;
        let old = previous.revision.arrangement().tracks();
        let track = old.get(index)?;
        if track.foreign_instrument.is_some() {
            let id = previous.direct_hosted_removal(index)?;
            // The track fader follows the whole chain. Native effects without
            // latency can retire with it. Other chains still need the confirmed
            // cut, which retires the old graph without transferring their state.
            if track.has_gain_automation()
                || !track.device_chain.iter().all(|effect| {
                    effect.foreign_processor().is_none()
                        && effect.algorithmic_latency_frames() == Some(0)
                })
            {
                return None;
            }
            return self
                .direct_track_removal_keeps_timing(previous, id)
                .then_some(index);
        }
        let id = track.canonical_track_id()?;
        let route = previous.route_state.routes.get(index)?;
        let direct_audio = match route.owner {
            RouteOwner::Arrangement => !track.clips.is_empty(),
            RouteOwner::SessionAudio { clip, .. } => previous
                .revision
                .session()
                .audio_clip(clip)
                .is_some_and(|clip| clip.track == id),
            RouteOwner::Session { .. } | RouteOwner::Silence => false,
        };
        let can_retire_chain = match track.device_chain.as_ref() {
            [] => true,
            [device] => {
                matches!(route.owner, RouteOwner::Arrangement)
                    && route.pending.is_none()
                    && route.audio_release.is_none()
                    && self.compensation.is_none()
                    && previous.compensation.is_none()
                    && !self.revision.contains_streamed_sources()
                    && !previous.revision.contains_streamed_sources()
                    && device.device_type == hex_devices::delay::DEFINITION.type_id()
                    && device.foreign_processor().is_none()
                    && device.algorithmic_latency_frames() == Some(0)
            }
            _ => false,
        };
        (route.id == id
            && direct_audio
            && can_retire_chain
            && track.instrument_id.is_none()
            && track.source_id.is_none()
            && track.midi_source_index.is_none()
            && !track.has_gain_automation()
            && previous.revision.gain_recording_track() != Some(id)
            && self.direct_track_removal_keeps_timing(previous, id))
        .then_some(index)
    }

    fn direct_track_removal_keeps_timing(&self, previous: &Self, id: hex_project::TrackId) -> bool {
        match (&self.compensation, &previous.compensation) {
            (None, None) => true,
            (Some(next), Some(old)) => next.can_copy_from(
                old,
                Some(FreshHistory::RemovedTrack {
                    track: id,
                    staged: true,
                }),
            ),
            _ => false,
        }
    }

    /// Fade a flat Return after its native effects while the complete chain
    /// stays in the predecessor until the cut.
    pub(super) fn flat_return_removal_from(&self, previous: &Self) -> Option<ReturnId> {
        if self.compensation.is_some()
            || previous.compensation.is_some()
            || self.revision.contains_streamed_sources()
            || previous.revision.contains_streamed_sources()
        {
            return None;
        }
        let old = previous.revision.arrangement();
        let new = self.revision.arrangement();
        if old.return_buses().len().checked_sub(1) != Some(new.return_buses().len())
            || !old
                .tracks()
                .iter()
                .map(|track| track.canonical_track_id())
                .eq(new.tracks().iter().map(|track| track.canonical_track_id()))
        {
            return None;
        }
        let mut remaining = new.return_buses().iter().map(|bus| bus.id);
        let (removed_index, removed) = old
            .return_buses()
            .iter()
            .enumerate()
            .find(|(_, bus)| remaining.next() != Some(bus.id))?;
        if !old
            .return_buses()
            .iter()
            .filter(|bus| bus.id != removed.id)
            .map(|bus| bus.id)
            .eq(new.return_buses().iter().map(|bus| bus.id))
            || !new
                .return_feed_plan
                .keeps_feeds_after_removal(&old.return_feed_plan, removed_index)
            || previous
                .device_transitions
                .return_fade
                .is_some_and(|fade| fade.id != removed.id)
            || previous
                .return_effect_tails
                .slots()
                .iter()
                .flatten()
                .any(|tail| tail.output_active && tail.return_id() == Some(removed.id))
        {
            return None;
        }
        // The compiled Return has at most MAX_DEVICES_PER_TRACK stages and
        // keeps the same prepared instances through the fade. A hosted device
        // stays outside this path even when its prepared state has no endpoint.
        removed
            .device_chain
            .iter()
            .all(|device| {
                !matches!(
                    device.device_type,
                    hex_lattice_contract::VST3_DEVICE_TYPE_ID
                        | hex_lattice_contract::CLAP_DEVICE_TYPE_ID
                ) && device.foreign_processor().is_none()
                    && device.algorithmic_latency_frames() == Some(0)
            })
            .then_some(removed.id)
    }

    /// Fade one workerless Off hosted Return and drain its alignment ring when
    /// the running Main pass already covers the enabled hosted Return's latency.
    pub(in crate::session_playback) fn same_pass_hosted_return_power_on_from(
        &self,
        previous: &Self,
        cut_predecessor_pcm: bool,
    ) -> Option<(ReturnId, u64)> {
        let (next, old) = self
            .compensation
            .as_ref()
            .zip(previous.compensation.as_ref())?;
        let before = previous.revision.arrangement();
        let after = self.revision.arrangement();
        let ([old_bus], [new_bus]) = (before.return_buses(), after.return_buses()) else {
            return None;
        };
        let ([old_dev], [new_dev]) = (old_bus.device_chain.as_ref(), new_bus.device_chain.as_ref())
        else {
            return None;
        };
        let main_latency = before.main_latency_frames();
        if !previous.clocks.playing
            || main_latency == 0
            || main_latency != after.main_latency_frames()
            || self.revision.contains_streamed_sources()
            || previous.revision.contains_streamed_sources()
            || !before.main_device_chain.is_empty()
            || !after.main_device_chain.is_empty()
            || before.master_mix() != after.master_mix()
            || !before.return_feed_plan.is_empty()
            || !after.return_feed_plan.is_empty()
            || previous.device_transitions.main_pass_delay.is_some()
            || self.device_transitions.main_pass_delay.is_some()
            || previous.handoff_policy.stopped_input.is_some()
            || self.handoff_policy.stopped_input.is_some()
            || previous.capture_gain.live_gain.audible().is_some()
            || previous
                .device_transitions
                .return_fade
                .is_some_and(|fade| fade.id != old_bus.id)
            || previous.route_state.track_faders[..previous.route_state.routes.len()]
                .iter()
                .any(|fader| fader.active())
            || previous
                .return_effect_tails
                .slots()
                .iter()
                .flatten()
                .any(|tail| tail.output_active)
            || previous.tails.output_active.iter().any(|active| *active)
            || !previous.route_state.releases.is_empty()
            || previous.foreign_runtime_bindings().next().is_some()
            || old_bus.id != new_bus.id
            || old_bus.muted
            || new_bus.muted
            || old_bus.gain <= 0.0
            || old_bus.gain != new_bus.gain
            || old_bus.matrix != new_bus.matrix
            || old_dev.device_id != new_dev.device_id
            || old_dev.device_type != new_dev.device_type
            || !matches!(
                old_dev.device_type,
                hex_lattice_contract::VST3_DEVICE_TYPE_ID
                    | hex_lattice_contract::CLAP_DEVICE_TYPE_ID
            )
            || !old_dev.bypassed
            || old_dev.foreign_processor().is_some()
            || old_dev.algorithmic_latency_frames() != Some(0)
            || new_dev.bypassed
            || new_dev.foreign_processor().is_none()
            || !new_dev
                .algorithmic_latency_frames()
                .is_some_and(|frames| frames > 0 && frames <= main_latency)
            || before.tracks().len() != after.tracks().len()
            || !(1..=2).contains(&before.tracks().len())
            || previous.route_state.routes.len() != before.tracks().len()
            || self.route_state.routes.len() != after.tracks().len()
            || previous.revision.gain_recording_track().is_some()
            || self.revision.gain_recording_track().is_some()
        {
            return None;
        }
        let mut fed_return = false;
        for (index, (left, right)) in before.tracks().iter().zip(after.tracks()).enumerate() {
            let direct_arrangement = |playback: &SessionPlayback, track: &crate::Track| {
                playback.route_state.routes.get(index).is_some_and(|route| {
                    matches!(route.owner, RouteOwner::Arrangement)
                        && route.pending.is_none()
                        && route.audio_release.is_none()
                }) && !playback.source_effects.has_chain(index)
                    && track.clips.len() == 1
                    && track.instrument_id.is_none()
                    && track.source_id.is_none()
                    && track.midi_source_index.is_none()
                    && !track.has_gain_automation()
            };
            let same_sends = left.sends().len() == right.sends().len()
                && left.sends().iter().zip(right.sends()).all(|(a, b)| {
                    a.return_index == b.return_index && a.gain.to_bits() == b.gain.to_bits()
                });
            let same_chain = left.device_chain.len() == right.device_chain.len()
                && left.device_chain.iter().all(|dev| {
                    dev.foreign_processor().is_none()
                        && !matches!(
                            dev.device_type,
                            hex_lattice_contract::VST3_DEVICE_TYPE_ID
                                | hex_lattice_contract::CLAP_DEVICE_TYPE_ID
                        )
                })
                && self
                    .device_chains
                    .get(index)
                    .zip(previous.device_chains.get(index))
                    .is_some_and(|(next_chain, old_chain)| {
                        next_chain.len() == old_chain.len()
                            && next_chain.configuration_matches_range(old_chain, 0..old_chain.len())
                    });
            if left.canonical_track_id().is_none()
                || left.canonical_track_id() != right.canonical_track_id()
                || left.mix != right.mix
                || !direct_arrangement(previous, left)
                || !direct_arrangement(self, right)
                || !super::super::device_move::same_clip(&left.clips[0], &right.clips[0])
                || !same_sends
                || !same_chain
            {
                return None;
            }
            if let [send] = left.sends() {
                if send.return_index != 0
                    || send.gain <= 0.0
                    || !left.device_chain.is_empty()
                    || fed_return
                {
                    return None;
                }
                fed_return = true;
            } else if !left.sends().is_empty() {
                return None;
            }
        }
        if !fed_return {
            return None;
        }
        let history = FreshHistory::ChangedReturn {
            bus: old_bus.id,
            device: old_dev.device_id,
            cut_predecessor_pcm,
        };
        next.can_copy_from(old, Some(history))
            .then_some((old_bus.id, old_dev.device_id))
    }

    pub(super) fn native_removal_transition_from(
        &self,
        previous: &Self,
    ) -> Option<NativeRemovalTransition> {
        let old = previous.revision.arrangement();
        let new = self.revision.arrangement();
        if !old
            .tracks()
            .iter()
            .map(|track| track.canonical_track_id())
            .eq(new.tracks().iter().map(|track| track.canonical_track_id()))
            || !old
                .return_buses()
                .iter()
                .map(|bus| bus.id)
                .eq(new.return_buses().iter().map(|bus| bus.id))
        {
            return None;
        }
        let mut removal = None;
        for (current, old) in self
            .device_chains
            .iter()
            .zip(&previous.device_chains)
            .chain(self.return_chains.iter().zip(&previous.return_chains))
            .chain(std::iter::once((&self.main_chain, &previous.main_chain)))
        {
            if current.len() != old.len() {
                let transition = current.native_removal_transition_from(old)?;
                if removal.replace(transition).is_some() {
                    return None;
                }
            }
        }
        let nested = self
            .source_effects
            .native_removal_transition_from(&previous.source_effects);
        match (removal, nested) {
            (Some(_), Some(_)) => None,
            (main, nested) => main.or(nested),
        }
    }
}
