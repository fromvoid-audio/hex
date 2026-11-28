//! Pure preflight of carried detached tail-group occupancy, receiver power-off
//! slots, and release-bank voice reservation across a publication boundary.
use super::super::*;

pub(super) struct ActiveTailGroups {
    pub(super) active_tail_groups: [bool; SESSION_TAIL_GROUP_CAPACITY],
    pub(super) receiver_power_off_slots: [Option<u16>; MAX_TRACKS],
    pub(super) reserved_tail_voices: usize,
}

impl SessionPlayback {
    /// Identify which donor tail groups remain live (via carried releases,
    /// nonquiescent mutable instruments, or active tail outputs), validate
    /// receiver power-off / send custody, and enforce candidate slot and
    /// release-bank capacity before any runtime mutation.
    pub(super) fn plan_active_tail_groups(
        &self,
        previous: &Self,
        reenabled_release_receivers: &[Option<usize>; SESSION_TAIL_GROUP_CAPACITY],
        track_map: &[usize; MAX_TRACKS],
    ) -> Result<ActiveTailGroups, SessionPlaybackError> {
        // Only groups with live release voices or a nonquiescent mutable
        // instrument cross a publication boundary. Completed owners stay on
        // `previous` for control-side graph retirement.
        let mut active_tail_groups = [false; SESSION_TAIL_GROUP_CAPACITY];
        let mut receiver_power_off_slots = [None; MAX_TRACKS];
        for release in &self.release_scratch {
            let Some(group) = release.location.tail_group() else {
                continue;
            };
            let group_index = usize::from(group);
            let Some(active) = active_tail_groups.get_mut(group_index) else {
                return Err(SessionPlaybackError::DeviceRuntime);
            };
            if previous
                .tail_groups
                .get(group_index)
                .is_none_or(Option::is_none)
            {
                return Err(SessionPlaybackError::DeviceRuntime);
            }
            *active = true;
        }
        let mut reserved_tail_voices = self.release_scratch.len();
        for (slot, tail) in previous.tail_mutable_instruments.iter().enumerate() {
            if reenabled_release_receivers[slot].is_some() {
                continue;
            }
            let Some(tail) = tail.as_ref().filter(|tail| !tail.committed_is_quiescent()) else {
                continue;
            };
            if tail.powers_off_through_receiver() {
                let old_receiver = previous
                    .routes
                    .iter()
                    .position(|route| route.id == tail.track_id)
                    .ok_or(SessionPlaybackError::DeviceRuntime)?;
                let receiver = track_map[old_receiver];
                let old = &previous.revision.arrangement().tracks()[old_receiver];
                let Some(next) =
                    self.revision
                        .arrangement()
                        .tracks()
                        .get(receiver)
                        .filter(|track| {
                            track.instrument_bypassed
                                && track.instrument_id == tail.runtime.expression_identity
                                && track.source_id() == old.source_id()
                                && track.receives_source_audio()
                        })
                else {
                    // The receiver or the instrument was replaced during the
                    // fade. Its source stays on the donor for retirement.
                    continue;
                };
                if self.compensation.is_some()
                    || next.instrument_position() != old.instrument_position()
                    || previous.source_effects.has_chain(old_receiver)
                        != self.source_effects.has_chain(receiver)
                {
                    return Err(SessionPlaybackError::DeviceTransitionBusy);
                }
                let slot =
                    u16::try_from(slot).map_err(|_| SessionPlaybackError::ReleaseBankFull)?;
                receiver_power_off_slots[receiver] = Some(slot);
            }
            if !tail.sends.is_empty()
                && (self.compensation.is_some()
                    || tail.sends.iter().any(|(id, _)| {
                        !self
                            .revision
                            .arrangement()
                            .return_buses()
                            .iter()
                            .any(|bus| bus.id == id)
                    }))
            {
                return Err(SessionPlaybackError::DetachedReceiverHistoryUnavailable);
            }
            let Some(active) = active_tail_groups.get_mut(slot) else {
                return Err(SessionPlaybackError::DeviceRuntime);
            };
            if previous.tail_groups.get(slot).is_none_or(Option::is_none) {
                return Err(SessionPlaybackError::DeviceRuntime);
            }
            *active = true;
            reserved_tail_voices = reserved_tail_voices
                .checked_add(tail.runtime.max_active_occurrences())
                .ok_or(SessionPlaybackError::ReleaseBankFull)?;
        }
        for (slot, output_active) in previous.tail_output_active.iter().copied().enumerate() {
            if !output_active {
                continue;
            }
            let Some(active) = active_tail_groups.get_mut(slot) else {
                return Err(SessionPlaybackError::DeviceRuntime);
            };
            if previous.tail_groups.get(slot).is_none_or(Option::is_none) {
                return Err(SessionPlaybackError::DeviceRuntime);
            }
            *active = true;
        }
        if active_tail_groups.iter().enumerate().any(|(slot, active)| {
            *active
                && (self.tail_groups.get(slot).is_none_or(Option::is_some)
                    || self
                        .tail_mutable_instruments
                        .get(slot)
                        .is_none_or(Option::is_some))
        }) {
            return Err(SessionPlaybackError::DeviceRuntime);
        }
        if reserved_tail_voices > self.release_capacity {
            return Err(SessionPlaybackError::ReleaseBankFull);
        }
        Ok(ActiveTailGroups {
            active_tail_groups,
            receiver_power_off_slots,
            reserved_tail_voices,
        })
    }
}
