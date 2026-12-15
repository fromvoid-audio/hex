//! Public inspection, admission, and state query methods on [`SessionPlayback`].
use super::*;

impl SessionPlayback {
    /// Pending deterministic next-scene follow trigger `(source_scene, next_scene, trigger_frame)`, if armed.
    pub fn pending_scene_follow(&self) -> Option<(SceneId, SceneId, u64)> {
        self.route_state
            .pending_scene_follow
            .map(|follow| (follow.source_scene, follow.next_scene, follow.trigger_frame))
    }

    /// Admit one bounded native MIDI processor before `track`'s mutable
    /// instrument on control before playback begins or is handed off.
    ///
    /// Construction, limit validation, and output scratch preallocation occur
    /// exclusively here on the control side. Callback rendering transforms the
    /// existing route event batch without a second scheduler or any callback
    /// allocation, lock, I/O, or final drop.
    pub fn install_track_midi_processor_on_control(
        &mut self,
        track: TrackId,
        identity: NonZeroU64,
        prepared: &dyn hex_lattice::midi_processor::PreparedNativeMidiProcessor,
    ) -> Result<(), SessionPlaybackError> {
        if self.clocks.playing || self.clocks.performance_frame != 0 {
            return Err(SessionPlaybackError::InvalidCommand);
        }
        let index = self
            .route_state
            .routes
            .iter()
            .position(|route| route.id == track)
            .ok_or(SessionPlaybackError::UnknownTrack)?;
        let runtime = self
            .mutable_instruments
            .get(index)
            .and_then(Option::as_ref)
            .ok_or(SessionPlaybackError::MutableInstrumentRuntime)?;
        let stage = runtime.prepare_midi_processor(identity, prepared)?;
        let storage = self
            .accounted_runtime_storage_bytes()
            .and_then(|total| total.checked_sub(runtime.midi_processor_storage_bytes()?))
            .and_then(|total| total.checked_add(stage.storage_bytes()?));
        if storage.is_none_or(|bytes| bytes > MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES) {
            return Err(SessionPlaybackError::MutableInstrumentRuntime);
        }
        // The revision already owns charges for effects and instruments. Add the
        // installed MIDI pairs, substituting the incoming pair at its track.
        let (count, bytes) = self
            .mutable_instruments
            .iter()
            .enumerate()
            .filter(|(slot, _)| *slot != index)
            .filter_map(|(_, runtime)| {
                let runtime = runtime.as_ref()?;
                if !runtime.has_midi_processor() {
                    return None;
                }
                Some((
                    runtime.midi_processor_count(),
                    runtime.midi_processor_declared_bytes()?,
                ))
            })
            .try_fold(
                (1_usize, stage.declared_pair_bytes()),
                |(count, bytes), (other_count, pair)| {
                    Some((count.checked_add(other_count)?, bytes.checked_add(pair)?))
                },
            )
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        crate::mutable_instrument::validate_prepared_graph_with_midi_processors(
            self.revision.arrangement(),
            self.revision.session(),
            count,
            bytes,
        )?;
        self.mutable_instruments
            .get_mut(index)
            .and_then(Option::as_mut)
            .ok_or(SessionPlaybackError::MutableInstrumentRuntime)?
            .install_prepared_midi_processor(stage);
        Ok(())
    }

    /// Compute the exact sample-accurate next-scene follow trigger from `launch_beat`
    /// using the prepared meter and tempo clocks (zero heap allocations).
    pub(super) fn plan_scene_follow(
        &self,
        scene: SceneId,
        launch_beat: BeatTime,
        note_chase: crate::NoteChase,
    ) -> Option<PendingSceneFollow> {
        let hex_project::SceneFollowAction::NextScene { after_bars } =
            self.revision.session().scene_follow_action(scene)?
        else {
            return None;
        };
        if after_bars == 0 {
            return None;
        }
        let next_scene = self.revision.session().next_scene_after(scene)?;
        let meter = self.revision.session().meter_map();
        let start_pos = meter.position(launch_beat).ok()?;
        let offset_in_bar = launch_beat
            .raw()
            .saturating_sub(start_pos.bar_start().raw());
        let mut target_bar_start = start_pos.bar_start();
        for _ in 0..after_bars {
            target_bar_start = meter.position(target_bar_start).ok()?.bar_end()?;
        }
        let target_pos = meter.position(target_bar_start).ok()?;
        let target_beat = if offset_in_bar == 0 {
            target_bar_start
        } else {
            let max_end = target_pos
                .bar_end()
                .map_or(u64::MAX, BeatTime::raw)
                .saturating_sub(1);
            BeatTime::from_raw(
                target_bar_start
                    .raw()
                    .saturating_add(offset_in_bar)
                    .min(max_end),
            )
        };
        let trigger_frame =
            crate::MidiTiming::beat_to_frame(&self.timing_view(), target_beat).ok()?;
        Some(PendingSceneFollow {
            source_scene: scene,
            next_scene,
            trigger_frame,
            trigger_beat: target_beat,
            note_chase,
        })
    }

    /// Structural work admitted for the actual runtime's Session MIDI templates.
    /// This is a guard envelope, not a measured physical CPU budget.
    pub fn session_work_envelope(&self) -> crate::SessionWorkEnvelope {
        crate::session_inventory::EffectiveSessionMidi::new(
            self.revision.session(),
            self.midi_admission.as_ref(),
        )
        .work()
    }

    pub(crate) fn periodic_tempo(&self) -> Option<PreparedPeriodicSessionTempo> {
        self.periodic_tempo_at(self.clocks.arrangement_frame)
    }

    pub(super) fn periodic_tempo_at(&self, frame: u64) -> Option<PreparedPeriodicSessionTempo> {
        self.active_loop_region_at(frame)
            .and(self.clocks.periodic_tempo)
    }

    pub fn performance_frame(&self) -> u64 {
        self.clocks.performance_frame
    }

    /// Configured loop law for capability/admission checks. Rendering and demand
    /// use `active_loop_region` to respect absolute cursors after the loop.
    /// A transient section loop never changes the immutable saved revision.
    pub(crate) fn loop_region(&self) -> Option<hex_project::LoopRegion> {
        if self.handoff_policy.linear_arrangement_export {
            None
        } else {
            self.handoff_policy
                .transient_loop
                .or_else(|| self.revision.arrangement().loop_region())
                .filter(|region| region.enabled())
        }
    }

    /// The saved/audition loop participates only while the cursor is before
    /// its end, on every pass. An absolute seek at or after the end begins a
    /// linear pass; a cursor before the start plays into the loop and wraps.
    /// A loop edited behind a cursor that already wrapped likewise lets
    /// playback continue linearly instead of jumping into the new region.
    /// Arrangement audio fades out immediately before a wrap, while the loop
    /// start keeps its authored level. Clip fades and transport action fades
    /// retain their independent contracts.
    /// This query does not change loop settings or introduce transport state.
    pub(crate) fn active_loop_region(&self) -> Option<hex_project::LoopRegion> {
        self.active_loop_region_at(self.clocks.arrangement_frame)
    }

    pub(super) fn active_loop_region_at(&self, frame: u64) -> Option<hex_project::LoopRegion> {
        self.loop_region().filter(|region| frame < region.end())
    }

    /// Exact immutable graph retained by this runtime.
    pub fn prepared_revision(&self) -> &Arc<PreparedRevision> {
        &self.revision
    }

    pub(crate) const fn is_linear_arrangement_export(&self) -> bool {
        self.handoff_policy.linear_arrangement_export
    }

    pub fn arrangement_frame(&self) -> u64 {
        self.clocks.arrangement_frame
    }

    /// Current pass and active loop law at the Arrangement cursor. The pass
    /// distinguishes loop wraps but can reset on a seek; this is not a fence.
    pub fn arrangement_loop_state(&self) -> ArrangementLoopState {
        ArrangementLoopState {
            pass: self.clocks.arrangement_loop_pass,
            active_region: self.active_loop_region().map(|r| (r.start(), r.end())),
        }
    }

    pub fn playing(&self) -> bool {
        self.clocks.playing
    }

    /// Freeze or restore the clock at a silent publication boundary. Preserve
    /// route, voice and processor history for handoff or resumption.
    pub(crate) fn set_playing_at_device_insert_cut(&mut self, playing: bool) {
        self.clocks.playing = playing;
    }

    pub(crate) fn retired_foreign_instruments(
        &self,
    ) -> impl Iterator<Item = hex_lattice_contract::ForeignProcessorBinding> + '_ {
        self.foreign_arrangement.retired_instruments()
    }

    /// Scalar translation used by the effective performance clock. Observers
    /// must correlate it with this runtime's applied revision and route snapshot.
    pub fn clock_anchor(&self) -> Option<SessionClockAnchor> {
        self.clocks.anchor
    }

    /// Opaque change stamp for the displayed route state. It wraps on change;
    /// callers compare for equality and must not use it for musical arithmetic.
    pub fn route_state_generation(&self) -> u64 {
        self.route_state.generation
    }

    /// Number of stable-track route entries in project order.
    pub fn route_count(&self) -> usize {
        self.route_state.routes.len()
    }

    /// Drain all committed applied Session route transitions in FIFO order
    /// without allocating. Returns `true` if bounded capacity overflowed since
    /// the prior drain.
    pub fn drain_applied_route_transitions(
        &mut self,
        visit: impl FnMut(route_transitions::AppliedSessionRouteTransition),
    ) -> bool {
        self.route_state.transitions.drain(visit)
    }

    /// Read one route without allocation. `None` means the index is out of range.
    pub fn route_status(&self, index: usize) -> Option<SessionRouteStatus> {
        let route = self.route_state.routes.get(index)?;
        let (owner, active_origin, audio_launch_frame) = match route.owner {
            RouteOwner::Arrangement => (SessionPlaybackOwner::Arrangement, None, None),
            RouteOwner::Session { clip, origin, .. } => {
                (SessionPlaybackOwner::Session { clip }, Some(origin), None)
            }
            RouteOwner::SessionAudio { clip, launch_frame } => (
                SessionPlaybackOwner::Session { clip },
                None,
                Some(launch_frame),
            ),
            RouteOwner::Silence => (SessionPlaybackOwner::Silence, None, None),
        };
        let pending = route.pending.map(|pending| SessionPendingRouteStatus {
            target: match pending.target {
                RouteTarget::Arrangement => SessionRouteTarget::Arrangement,
                RouteTarget::Session(clip) => SessionRouteTarget::Session { clip },
                RouteTarget::Silence => SessionRouteTarget::Silence,
            },
            performance_frame: pending.frame,
            beat: pending.beat,
        });
        Some(SessionRouteStatus {
            track: route.id,
            owner,
            active_origin,
            audio_launch_frame,
            pending,
        })
    }

    pub fn owner(&self, track: TrackId) -> Option<SessionPlaybackOwner> {
        self.route_state
            .routes
            .iter()
            .find(|route| route.id == track)
            .map(|route| match route.owner {
                RouteOwner::Arrangement => SessionPlaybackOwner::Arrangement,
                RouteOwner::Session { clip, .. } => SessionPlaybackOwner::Session { clip },
                RouteOwner::SessionAudio { clip, .. } => SessionPlaybackOwner::Session { clip },
                RouteOwner::Silence => SessionPlaybackOwner::Silence,
            })
    }

    pub(super) fn timing_view(&self) -> SessionTimingView<'_> {
        timing_view_for(
            self.revision.session(),
            self.periodic_tempo(),
            self.clocks.anchor,
        )
    }

    pub(super) fn owner_for_target(
        &self,
        target: RouteTarget,
        beat: BeatTime,
        frame: u64,
        note_chase: crate::NoteChase,
    ) -> Result<RouteOwner, SessionPlaybackError> {
        Ok(match target {
            RouteTarget::Arrangement => RouteOwner::Arrangement,
            RouteTarget::Silence => RouteOwner::Silence,
            RouteTarget::Session(clip) if self.revision.session().audio_clip(clip).is_some() => {
                RouteOwner::SessionAudio {
                    clip,
                    launch_frame: frame,
                }
            }
            RouteTarget::Session(clip)
                if crate::session_inventory::EffectiveSessionMidi::new(
                    self.revision.session(),
                    self.midi_admission.as_ref(),
                )
                .midi_clip(clip)
                .is_some() =>
            {
                RouteOwner::Session {
                    clip,
                    origin: SessionMidiOrigin::launch(beat),
                    note_chase,
                }
            }
            RouteTarget::Session(_) => return Err(SessionPlaybackError::UnknownClip),
        })
    }
}
