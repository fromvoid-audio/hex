//! Stopped, relocated, or restarted zero-history fast-reset handoff path.
use super::super::*;
use super::compensation_plan::CompensationPlan;
use super::preflight::PreflightPlan;

impl SessionPlayback {
    /// Whether this handoff qualifies for the zero-history fast reset instead
    /// of the full live chain/tail planner.
    pub(super) fn can_fast_reset_handoff(
        &self,
        previous: &Self,
        preflight: &PreflightPlan,
        comp: &CompensationPlan,
    ) -> bool {
        (self.compensation.is_some() || previous.compensation.is_some() || preflight.force_restart)
            && (!previous.playing || comp.running_restart || comp.running_relocate)
            && !previous.stopped_input_has_history()
            && (comp.paused_cursor.is_some()
                || comp.preserve_restart_clock
                || comp.running_relocate
                || (!previous.monitor_source_releases
                    && previous.performance_frame == 0
                    && previous.arrangement_frame == 0))
            && self.main_chain.can_inherit_from(&previous.main_chain)
    }

    /// Commit (or enumerate planning demand for) a zero-history fast reset.
    ///
    /// Stop/explicit reset removed every in-flight sample; a donor with
    /// admitted stopped monitoring must use the full source planner.
    /// A changed foreign binding also requires the full tail/source planner
    /// because fast reset cannot inherit that original endpoint.
    #[inline(never)]
    pub(super) fn execute_fast_reset_handoff(
        &mut self,
        previous: &mut Self,
        preflight: &PreflightPlan,
        foreign_handoff: &foreign_arrangement::Handoff,
        comp: &CompensationPlan,
        has_groups: bool,
        demand: Option<&mut super::super::super::stream_demand::HandoffDemand<'_>>,
    ) -> Result<SessionHandoffReport, SessionPlaybackError> {
        let confirmed_insert = preflight.confirmed_insert;
        let authored_clock_epoch = preflight.authored_clock_epoch;
        let donor_epoch_matches = comp.donor_epoch_matches;
        let restart_return_prefixes = comp.restart_return_prefixes;
        let running_restart = comp.running_restart;
        let preserve_restart_clock = comp.preserve_restart_clock;
        let keep_foreign_gates = comp.keep_foreign_gates;
        let paused_cursor = comp.paused_cursor;
        let running_relocate = comp.running_relocate;

        let recipient_epoch = self
            .capture_epoch
            .checked_add(1)
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        let donor_epoch = previous
            .capture_epoch
            .checked_add(1)
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        for route in &mut self.route_scratch {
            if let Some(old) = previous.routes.iter().find(|old| old.id == route.id) {
                route.owner = match old.owner {
                    RouteOwner::Session { clip, origin, .. }
                        if crate::session_inventory::EffectiveSessionMidi::new(
                            self.revision.session(),
                            self.midi_admission.as_ref(),
                        )
                        .midi_clip(clip)
                        .is_some_and(|clip| clip.track == route.id) =>
                    {
                        RouteOwner::Session {
                            clip,
                            origin,
                            note_chase: old.owner.note_chase(),
                        }
                    }
                    RouteOwner::SessionAudio { clip, launch_frame }
                        if self
                            .revision
                            .session()
                            .audio_clip(clip)
                            .is_some_and(|clip| clip.track == route.id) =>
                    {
                        RouteOwner::SessionAudio {
                            clip,
                            launch_frame: if preserve_restart_clock {
                                launch_frame
                            } else {
                                0
                            },
                        }
                    }
                    RouteOwner::Silence => RouteOwner::Silence,
                    _ => RouteOwner::Arrangement,
                };
                if confirmed_insert && route.owner != old.owner {
                    return Err(SessionPlaybackError::InvalidCommand);
                }
            }
        }
        // Queued launches cannot be proven against the restarted graph;
        // report them as cancelled rather than dropping them silently.
        let mut cancelled_pending = [None; MAX_TRACKS];
        let mut cancelled_pending_len = 0;
        if running_restart {
            for (slot, old) in cancelled_pending
                .iter_mut()
                .zip(previous.routes.iter().filter(|old| old.pending.is_some()))
            {
                *slot = Some(old.id);
                cancelled_pending_len += 1;
            }
        }
        let relocated = if running_relocate {
            use crate::MidiTiming as _;
            let beat = base_timing_for(previous.revision.session(), previous.periodic_tempo())
                .frame_to_beat(previous.arrangement_frame)
                .map_err(|_| SessionPlaybackError::TempoConversion)?;
            Some(
                base_timing_for(
                    self.revision.session(),
                    self.periodic_tempo_at(previous.arrangement_frame),
                )
                .beat_to_frame(beat)
                .map_err(|_| SessionPlaybackError::TempoConversion)?,
            )
        } else {
            None
        };
        let cursor = match paused_cursor.or(relocated) {
            Some(frame) => {
                let beat = base_timing_for(self.revision.session(), self.periodic_tempo_at(frame))
                    .frame_to_beat(frame)
                    .map_err(|_| SessionPlaybackError::TempoConversion)?;
                // The same route relaunch `install_seek` commits below.
                for route in &mut self.route_scratch {
                    route.pending = None;
                    if let RouteOwner::Session { clip, .. } = route.owner {
                        route.owner = RouteOwner::Session {
                            clip,
                            origin: SessionMidiOrigin::launch(beat),
                            note_chase: crate::NoteChase::On,
                        };
                    }
                    if let RouteOwner::SessionAudio { clip, .. } = route.owner {
                        route.owner = RouteOwner::SessionAudio {
                            clip,
                            launch_frame: frame,
                        };
                    }
                }
                Some((frame, beat))
            }
            None => None,
        };
        if let Some(demand) = demand {
            // This stopped reset is also a publication planning boundary.
            // Enumerate its candidate routes before either runtime's capture
            // epoch, DSP history or one-shot admission is changed.
            let (frame, arrangement_frame, loop_pass) = match cursor {
                Some((frame, _)) => (frame, frame, 0),
                None if preserve_restart_clock => (
                    previous.performance_frame,
                    previous.arrangement_frame,
                    previous.arrangement_loop_pass,
                ),
                None => (
                    self.performance_frame,
                    self.arrangement_frame,
                    self.arrangement_loop_pass,
                ),
            };
            demand.window = Some(
                self.visit_stream_chunk_with_history(
                    demand.ordinary,
                    &self.route_scratch,
                    frame,
                    arrangement_frame,
                    self.route_state_generation,
                    loop_pass,
                    demand.playing.unwrap_or(previous.playing),
                    demand.maximum_frames,
                    &mut demand.visit,
                    super::super::super::stream_demand::ScalarOriginHistory::Empty,
                )
                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?,
            );
            return Ok(SessionHandoffReport {
                cancelled_pending,
                cancelled_pending_len,
                running_audio_restart: running_restart || running_relocate,
            });
        }
        let restart_floor = if let Some((frame, _)) = cursor {
            self.interactive_floor_for(frame, crate::NoteChase::On)?
        } else if preserve_restart_clock {
            if confirmed_insert || keep_foreign_gates {
                previous.interactive_onset_floor
            } else {
                self.interactive_floor_for(previous.arrangement_frame, crate::NoteChase::On)?
            }
        } else {
            None
        };
        let (restart_track_prefixes, retained_instruments) = if confirmed_insert
            && cursor.is_none()
            && !has_groups
            && donor_epoch_matches
            && !self.revision.contains_streamed_sources()
            && !previous.revision.contains_streamed_sources()
        {
            let retained = self.stage_instrument_history_at_latency_cut(previous)?;
            (
                self.plan_track_history_at_latency_cut(previous, &retained),
                retained,
            )
        } else {
            ([None; MAX_TRACKS], [false; MAX_TRACKS])
        };
        self.routes.copy_from_slice(&self.route_scratch);
        self.capture_epoch = recipient_epoch;
        self.authored_clock_epoch = authored_clock_epoch;
        previous.capture_epoch = donor_epoch;
        self.candidate_admission_open = false;
        self.main_chain
            .transfer_history_from(&mut previous.main_chain);
        if let Some((frame, beat)) = cursor {
            // Admitted paused monitoring keeps rendering at the cursor.
            let monitoring = self.monitor_source_releases || previous.monitor_source_releases;
            self.install_seek(frame, beat);
            self.monitor_source_releases = monitoring;
            // Notes sounding at the cursor are chased when play resumes
            // (or on the next block when relocating while playing).
            self.interactive_start_frame = Some(frame);
            self.interactive_onset_floor = restart_floor;
            self.playing = running_relocate;
        } else if preserve_restart_clock {
            self.performance_frame = previous.performance_frame;
            self.arrangement_frame = previous.arrangement_frame;
            self.arrangement_loop_pass = previous.arrangement_loop_pass;
            self.anchor = previous.anchor;
            self.historical_floor = previous.historical_floor;
            self.route_historical_floors = previous.route_historical_floors;
            self.monitor_source_releases |= previous.monitor_source_releases;
            self.interactive_onset_floor = restart_floor;
            self.restart_audio_history(&retained_instruments);
            self.interactive_start_frame = Some(self.performance_frame);
            self.playing = previous.playing;
            self.route_state_generation = previous.route_state_generation.wrapping_add(1);
        }
        for (new, old) in self.device_chains.iter_mut().zip(restart_track_prefixes) {
            if let Some(old) = old.and_then(|index| previous.device_chains.get_mut(index)) {
                new.transfer_history_from(old);
            }
        }
        for (new, old) in self.return_chains.iter_mut().zip(restart_return_prefixes) {
            if let Some(old) = old.and_then(|index| previous.return_chains.get_mut(index)) {
                new.transfer_history_from(old);
            }
        }
        self.foreign_arrangement.inherit_handoff(
            &mut previous.foreign_arrangement,
            foreign_handoff,
            keep_foreign_gates,
        );
        Ok(SessionHandoffReport {
            cancelled_pending,
            cancelled_pending_len,
            running_audio_restart: running_restart || running_relocate,
        })
    }
}
