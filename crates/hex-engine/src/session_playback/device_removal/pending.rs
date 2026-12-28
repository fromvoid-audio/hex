use super::*;

#[derive(Clone, Copy)]
pub(in crate::session_playback) struct PendingNativeRemoval {
    pub(super) transition: RemovalTransition,
    pub(super) runtime: u64,
    pub(super) epoch: u64,
    pub(super) started_at: Option<NonZeroU64>,
}

#[derive(Clone, Copy, Default)]
pub(super) struct MuteFadeMask([u64; 4]);

impl MuteFadeMask {
    pub(in crate::session_playback) fn set(&mut self, index: usize) {
        if index < 256 {
            self.0[index / 64] |= 1u64 << (index % 64);
        }
    }
    pub(in crate::session_playback) fn is_empty(self) -> bool {
        self.0 == [0; 4]
    }
    pub(in crate::session_playback) fn iter_indices(self) -> impl Iterator<Item = usize> {
        self.0.into_iter().enumerate().flat_map(|(word, bits)| {
            (0..64usize)
                .filter_map(move |bit| ((bits & (1u64 << bit)) != 0).then_some(word * 64 + bit))
        })
    }
}

#[derive(Clone, Copy)]
pub(super) enum RemovalTransition {
    Device(NativeRemovalTransition),
    MainPass(NativeRemovalTransition),
    Track(usize),
    Reorder(usize),
    Route {
        leaf: usize,
        outgoing: usize,
        /// The flat boundary fades a different post-device output after the cut.
        incoming: Option<usize>,
    },
    Instrument(usize),
    Move(StagedTrackMove),
    Return {
        id: ReturnId,
        pass_latency: Option<u32>,
    },
    ReturnPowerOn {
        id: ReturnId,
        device: u64,
    },
    Mute(MuteFadeMask),
}

#[derive(Clone, Copy)]
pub(super) enum StagedTrackMove {
    Effect(NativeTrackMove),
    Instrument(InstrumentTrackMove),
    Hosted(HostedTrackCut),
    HostedEffect(HostedEffectCut),
}

impl StagedTrackMove {
    pub(in crate::session_playback) fn indices(self) -> [usize; 2] {
        match self {
            Self::Effect(NativeTrackMove {
                source,
                destination,
                ..
            })
            | Self::Instrument(InstrumentTrackMove {
                source,
                destination,
                ..
            })
            | Self::Hosted(HostedTrackCut {
                source,
                destination,
                ..
            })
            | Self::HostedEffect(HostedEffectCut {
                source,
                destination,
                ..
            }) => [source, destination],
        }
    }
}

impl PendingNativeRemoval {
    pub(in crate::session_playback) fn matches(self, previous: &SessionPlayback) -> bool {
        self.runtime == previous.capture_gain.capture_runtime
            && self.epoch == previous.capture_gain.capture_epoch
    }

    pub(in crate::session_playback) fn group_reroute_track(
        self,
        previous: &SessionPlayback,
    ) -> Option<TrackId> {
        match self.transition {
            RemovalTransition::Route { leaf, .. } if self.matches(previous) => {
                previous.route_state.routes.get(leaf).map(|route| route.id)
            }
            _ => None,
        }
    }

    pub(in crate::session_playback) fn verified_flat_group_faders(
        self,
        previous: &SessionPlayback,
    ) -> Option<(usize, usize)> {
        match self.transition {
            RemovalTransition::Route {
                outgoing,
                incoming: Some(incoming),
                ..
            } if self.matches(previous) => Some((outgoing, incoming)),
            _ => None,
        }
    }

    pub(in crate::session_playback) fn is_mute_fade(self) -> bool {
        matches!(self.transition, RemovalTransition::Mute(_))
    }

    pub(in crate::session_playback) fn device_transition(self) -> Option<NativeRemovalTransition> {
        match self.transition {
            RemovalTransition::Device(transition) | RemovalTransition::MainPass(transition) => {
                Some(transition)
            }
            RemovalTransition::Track(_)
            | RemovalTransition::Reorder(_)
            | RemovalTransition::Route { .. }
            | RemovalTransition::Instrument(_)
            | RemovalTransition::Move(_)
            | RemovalTransition::Return { .. }
            | RemovalTransition::ReturnPowerOn { .. }
            | RemovalTransition::Mute(_) => None,
        }
    }

    pub(in crate::session_playback) fn main_pass_transition(
        self,
    ) -> Option<NativeRemovalTransition> {
        match self.transition {
            RemovalTransition::MainPass(transition) => Some(transition),
            _ => None,
        }
    }

    pub(in crate::session_playback) fn faded_instrument_track(
        self,
        previous: &SessionPlayback,
    ) -> Option<hex_project::TrackId> {
        match self.transition {
            // The whole instrument route has already faded. Its downstream
            // effects must retire with the donor, not become audible tails.
            RemovalTransition::Track(index)
                if previous
                    .revision
                    .arrangement()
                    .tracks()
                    .get(index)?
                    .foreign_instrument
                    .is_some() =>
            {
                previous.route_state.routes.get(index).map(|route| route.id)
            }
            RemovalTransition::Instrument(index)
            | RemovalTransition::Move(StagedTrackMove::Instrument(InstrumentTrackMove {
                source: index,
                ..
            })) => previous.route_state.routes.get(index).map(|route| route.id),
            _ => None,
        }
    }

    pub(in crate::session_playback) fn faded_return(self) -> Option<ReturnId> {
        match self.transition {
            RemovalTransition::Return { id, .. } | RemovalTransition::ReturnPowerOn { id, .. } => {
                Some(id)
            }
            _ => None,
        }
    }

    pub(in crate::session_playback) fn return_power_on(self) -> Option<(ReturnId, u64)> {
        match self.transition {
            RemovalTransition::ReturnPowerOn { id, device } => Some((id, device)),
            _ => None,
        }
    }

    pub(in crate::session_playback) fn return_pass_latency(self) -> Option<u32> {
        match self.transition {
            RemovalTransition::Return { pass_latency, .. } => pass_latency,
            _ => None,
        }
    }

    pub(in crate::session_playback) fn track_move(self) -> Option<NativeTrackMove> {
        match self.transition {
            RemovalTransition::Move(StagedTrackMove::Effect(movement)) => Some(movement),
            _ => None,
        }
    }

    pub(in crate::session_playback) fn instrument_track_move(self) -> Option<InstrumentTrackMove> {
        match self.transition {
            RemovalTransition::Move(StagedTrackMove::Instrument(movement)) => Some(movement),
            _ => None,
        }
    }

    pub(in crate::session_playback) fn hosted_track_move(self) -> Option<HostedTrackCut> {
        match self.transition {
            RemovalTransition::Move(StagedTrackMove::Hosted(movement)) => Some(movement),
            _ => None,
        }
    }

    pub(in crate::session_playback) fn hosted_effect_move(self) -> Option<HostedEffectCut> {
        match self.transition {
            RemovalTransition::Move(StagedTrackMove::HostedEffect(movement)) => Some(movement),
            _ => None,
        }
    }

    pub(in crate::session_playback) fn faded_native_identity(
        self,
    ) -> Option<hex_lattice::ProcessorInstanceIdentity> {
        self.device_transition()
            .map(|transition| transition.identity())
            .or_else(|| self.track_move().map(|movement| movement.identity))
            .or_else(|| {
                let request = self.hosted_effect_move()?.request;
                hex_lattice::ProcessorInstanceIdentity::new(
                    ProcessorChainOwner::Track(request.donor.value()),
                    request.device.value(),
                )
                .ok()
            })
    }

    pub(in crate::session_playback) fn faded_track(
        self,
        previous: &SessionPlayback,
        id: hex_project::TrackId,
    ) -> bool {
        matches!(self.transition, RemovalTransition::Route { outgoing, .. }
            if previous.route_state.routes.get(outgoing).is_some_and(|route| route.id == id))
            || self.reordered_track(previous) == Some(id)
            || self.faded_instrument_track(previous) == Some(id)
            || self.track_move_indices().is_some_and(|indices| {
                indices.into_iter().any(|index| {
                    previous
                        .route_state
                        .routes
                        .get(index)
                        .is_some_and(|route| route.id == id)
                })
            })
    }

    pub(super) fn track_move_indices(&self) -> Option<[usize; 2]> {
        match self.transition {
            RemovalTransition::Move(movement) => Some(movement.indices()),
            _ => None,
        }
    }

    pub(in crate::session_playback) fn reordered_track(
        self,
        previous: &SessionPlayback,
    ) -> Option<hex_project::TrackId> {
        match self.transition {
            RemovalTransition::Reorder(index) => {
                previous.route_state.routes.get(index).map(|route| route.id)
            }
            _ => None,
        }
    }

    pub(in crate::session_playback) fn staged_track_id(
        self,
        previous: &SessionPlayback,
    ) -> Option<hex_project::TrackId> {
        match self.transition {
            RemovalTransition::Track(index) => {
                previous.route_state.routes.get(index).map(|route| route.id)
            }
            RemovalTransition::Device(_)
            | RemovalTransition::MainPass(_)
            | RemovalTransition::Reorder(_)
            | RemovalTransition::Route { .. }
            | RemovalTransition::Instrument(_)
            | RemovalTransition::Move(_)
            | RemovalTransition::Return { .. }
            | RemovalTransition::ReturnPowerOn { .. }
            | RemovalTransition::Mute(_) => None,
        }
    }

    pub(in crate::session_playback) fn ready_on(self, previous: &SessionPlayback) -> bool {
        match self.transition {
            RemovalTransition::Mute(mask) => {
                !previous.clocks.playing
                    || mask.iter_indices().all(|index| {
                        previous
                            .route_state
                            .track_faders
                            .get(index)
                            .is_some_and(|fader| fader.mute_ready())
                    })
            }
            RemovalTransition::Move(movement) => {
                movement.indices().into_iter().all(|index| {
                    previous
                        .route_state
                        .track_faders
                        .get(index)
                        .zip(previous.revision.arrangement().tracks().get(index))
                        .is_some_and(|(fader, track)| {
                            if track.has_gain_automation() {
                                fader.mute_ready()
                            } else {
                                fader.removal_ready()
                            }
                        })
                }) && self.hosted_effect_move().is_none_or(|effect| {
                    previous
                        .compensation
                        .as_ref()
                        .is_some_and(|runtime| runtime.hosted_effect_clock_ready(effect.clock))
                })
            }
            RemovalTransition::Device(transition) | RemovalTransition::MainPass(transition) => {
                previous.native_removal_ready(transition)
            }
            RemovalTransition::Return { id, .. } => previous
                .device_transitions
                .return_fade
                .is_some_and(|fade| fade.id == id && fade.fader.removal_ready()),
            RemovalTransition::ReturnPowerOn { id, device } => {
                previous
                    .device_transitions
                    .return_fade
                    .is_some_and(|fade| fade.id == id && fade.fader.removal_ready())
                    && previous.compensation.as_ref().is_some_and(|compensation| {
                        compensation.owner_history_is_silent(FreshHistory::ChangedReturn {
                            bus: id,
                            device,
                            cut_predecessor_pcm: false,
                        })
                    })
            }
            RemovalTransition::Track(index)
            | RemovalTransition::Reorder(index)
            | RemovalTransition::Route {
                outgoing: index, ..
            }
            | RemovalTransition::Instrument(index) => {
                previous
                    .route_state
                    .track_faders
                    .get(index)
                    .is_some_and(|fader| fader.removal_ready())
                    && previous.compensation.as_ref().is_none_or(|compensation| {
                        // A zero fader can still have its last audible samples
                        // waiting in the old route's alignment ring.
                        previous.route_state.routes.get(index).is_some_and(|route| {
                            compensation.owner_history_is_silent(FreshHistory::RemovedTrack {
                                track: route.id,
                                staged: true,
                            })
                        })
                    })
            }
        }
    }
}
