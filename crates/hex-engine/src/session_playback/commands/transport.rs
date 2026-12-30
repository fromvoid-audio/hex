//! Transport stop, seek, interactive play-from, and audio-history reset commands.
use super::*;
use crate::MidiTiming;

impl SessionPlayback {
    pub(in crate::session_playback) fn stop_transport(&mut self) -> bool {
        if let Some(compensation) = &mut self.compensation {
            compensation.release_retained_input();
        }
        self.device_transitions.main_pass_delay = None;
        self.device_transitions.jump_crossfade = None;
        self.aux_routers.browser_audition.voices = Default::default();
        self.foreign_arrangement.cut();
        if let Some(router) = self.aux_routers.processor_midi_router.as_deref_mut() {
            router.request_release_flush();
        }
        if let Some(router) = self.aux_routers.multi_output_router.as_deref_mut() {
            router.reset();
        }
        let mut changed = self.clocks.performance_frame != 0;
        self.clocks.playing = false;
        self.handoff_policy.monitor_source_releases = false;
        self.handoff_policy.ringing_effects = false;
        if let Some(input) = &mut self.handoff_policy.stopped_input {
            input.rendered = false;
        }
        self.clocks.performance_frame = 0;
        self.clocks.run = self.clocks.run.wrapping_add(1);
        self.route_state.recall.relocated();
        self.clocks.arrangement_frame = 0;
        self.clocks.arrangement_loop_pass = 0;
        self.clocks.anchor = None;
        self.clocks.interactive_start_frame = None;
        self.clocks.interactive_onset_floor = None;
        self.route_state.pending_shared_chase = None;
        self.route_state.pending_shared_live = None;
        self.clocks.historical_floor = None;
        self.clocks.route_historical_floors.fill(None);
        self.analytic_state.analytic_continuations.fill(None);
        self.scratch.analytic_continuations.fill(None);
        self.route_state.releases.clear();
        self.route_state.suppressions.clear();
        self.route_state.release_order = 0;
        self.main_chain.reset();
        for chain in self.source_effects.chains_mut() {
            chain.reset();
        }
        for chain in &mut self.device_chains {
            chain.reset();
        }
        for chain in &mut self.return_chains {
            chain.reset();
        }
        self.return_effect_tails.reset();
        if let Some(compensation) = self.compensation.as_mut() {
            compensation.delays.reset_epoch();
        }
        for chain in self.tails.groups.iter_mut().flatten() {
            chain.reset();
        }
        self.tails.output_active.fill(false);
        self.tails.output_scratch.fill(false);
        for runtime in self.mutable_instruments.iter_mut().flatten() {
            runtime.reset();
        }
        for tail in self.tails.mutable_instruments.iter_mut().flatten() {
            tail.cancel();
        }
        for route in &mut self.route_state.routes {
            route.midi_paste = None;
            route.current_first_frame = false;
            route.audio_release = None;
            route.clip_fade = None;
            route.last_source_frame = SourceFrameBits::default();
            route.jump_crossfade_outgoing = None;
            changed |= route.pending.take().is_some();
            changed |= route.owner.note_chase() != crate::NoteChase::On;
            if let RouteOwner::Session { clip, origin, .. } = route.owner {
                changed |= origin != SessionMidiOrigin::launch(BeatTime::ZERO);
                route.owner = RouteOwner::Session {
                    clip,
                    origin: SessionMidiOrigin::launch(BeatTime::ZERO),
                    note_chase: crate::NoteChase::On,
                };
            }
            if let RouteOwner::SessionAudio { clip, launch_frame } = route.owner {
                changed |= launch_frame != 0;
                route.owner = RouteOwner::SessionAudio {
                    clip,
                    launch_frame: 0,
                };
            }
        }
        changed
    }

    pub(in crate::session_playback) fn seek_coordinates(
        &mut self,
        frame: u64,
    ) -> Result<BeatTime, SessionPlaybackError> {
        if self
            .tails
            .mutable_instruments
            .iter()
            .flatten()
            .any(|tail| !tail.committed_is_quiescent())
        {
            return Err(SessionPlaybackError::MutableInstrumentActive);
        }
        for index in 0..self.mutable_instruments.len() {
            let Some(runtime) = self.mutable_instruments[index].as_ref() else {
                continue;
            };
            if !runtime.committed_is_quiescent() {
                return Err(SessionPlaybackError::MutableInstrumentActive);
            }
            let owner =
                effective_midi_route(&self.revision, &self.route_state.routes, index)?.owner;
            if self.mutable_destination_has_active_occurrence(index, owner, frame)? {
                return Err(SessionPlaybackError::MutableInstrumentChase);
            }
        }
        let base_timing = base_timing_for(self.revision.session(), self.periodic_tempo_at(frame));
        let beat = base_timing
            .frame_to_beat(frame)
            .map_err(|_| SessionPlaybackError::TempoConversion)?;
        Ok(beat)
    }

    pub(super) fn seek(&mut self, frame: u64) -> Result<(), SessionPlaybackError> {
        let beat = self.seek_coordinates(frame)?;
        self.install_seek(frame, beat);
        Ok(())
    }

    /// Interactive starts replace voices and keep ringing effects after Pause.
    /// Retrigger gate-active notes and retain their authored note-offs.
    /// No song-prefix replay, runtime construction or allocation occurs here.
    /// Strict Seek and control-side exact-history preroll retain their own laws.
    pub(crate) fn play_from(&mut self, frame: u64) -> Result<(), SessionPlaybackError> {
        self.play_from_with_note_chase(frame, crate::NoteChase::On)
    }

    /// Capture a normal interactive start's note policy. Ordinary handoffs
    /// retain its admission; source cues and exact-history keep their own laws.
    pub(crate) fn play_from_with_note_chase(
        &mut self,
        frame: u64,
        note_chase: crate::NoteChase,
    ) -> Result<(), SessionPlaybackError> {
        self.admits_note_chase(note_chase)?;
        if self.handoff_policy.stopped_input.is_some() {
            return Err(SessionPlaybackError::InvalidCommand);
        }
        if self.handoff_policy.linear_arrangement_export
            || self.revision.requires_control_sampler_sources()
        {
            // Keep the independently admitted offline/private source policy.
            self.apply(SessionPlaybackCommand::Seek(frame))?;
            return self.apply(SessionPlaybackCommand::Play);
        }
        let beat = self.play_from_coordinates(frame)?;
        // Capture the original rounded frame's complete canonical beat bucket
        // before mutating transport. A later tempo edit can collapse distinct
        // old frames into one candidate frame, but cannot change this admission.
        let interactive_onset_floor = self.interactive_floor_for(frame, note_chase)?;
        let generation = self.route_state.generation;
        let continue_effects = self.monitoring_ringing_effects();
        self.relocate(frame, beat, continue_effects);
        for route in &mut self.route_state.routes {
            if let RouteOwner::Session {
                note_chase: policy, ..
            } = &mut route.owner
            {
                *policy = note_chase;
            }
        }
        if self.route_state.generation == generation {
            self.advance_route_state_generation();
        }
        self.clocks.interactive_start_frame = (note_chase == crate::NoteChase::On).then_some(frame);
        self.clocks.interactive_onset_floor = interactive_onset_floor;
        self.clear_gain_recording_override();
        self.invalidate_native_parameter_input();
        self.handoff_policy.candidate_admission_open = false;
        self.clocks.playing = true;
        Ok(())
    }

    pub(in crate::session_playback) fn interactive_floor_for(
        &self,
        frame: u64,
        note_chase: crate::NoteChase,
    ) -> Result<Option<crate::midi_compile::InteractiveOnsetFloor>, SessionPlaybackError> {
        if note_chase == crate::NoteChase::On && frame == 0 {
            return Ok(None);
        }
        let next = frame
            .checked_add(1)
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        let timing = base_timing_for(self.revision.session(), self.periodic_tempo_at(frame));
        Ok(Some(crate::midi_compile::InteractiveOnsetFloor {
            note_chase,
            onset_raw: timing
                .beat_lower_bound_for_frame(frame)
                .map_err(|_| SessionPlaybackError::TempoConversion)?,
            after_start_frame_raw: timing
                .beat_lower_bound_for_frame(next)
                .map_err(|_| SessionPlaybackError::TempoConversion)?,
        }))
    }

    pub(crate) fn admits_note_chase(
        &self,
        note_chase: crate::NoteChase,
    ) -> Result<(), SessionPlaybackError> {
        if note_chase == crate::NoteChase::Off
            && (self.handoff_policy.linear_arrangement_export
                || self.revision.requires_control_sampler_sources())
        {
            return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                "note chase off requires ordinary interactive playback",
            ));
        }
        Ok(())
    }

    pub(in crate::session_playback) fn play_from_coordinates(
        &self,
        frame: u64,
    ) -> Result<BeatTime, SessionPlaybackError> {
        // Private offline/CURRENT-only source owners keep their capability
        // fences. Ordinary resource-backed samplers use the mutable event path.
        if self.handoff_policy.current_sampler_console
            || self.revision.requires_control_sampler_sources()
        {
            return Err(SessionPlaybackError::InvalidCommand);
        }
        frame
            .checked_add(1)
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        base_timing_for(self.revision.session(), self.periodic_tempo_at(frame))
            .frame_to_beat(frame)
            .map_err(|_| SessionPlaybackError::TempoConversion)
    }

    pub(in crate::session_playback) fn install_seek(&mut self, frame: u64, beat: BeatTime) {
        self.relocate(frame, beat, false);
    }

    fn relocate(&mut self, frame: u64, beat: BeatTime, continue_effects: bool) {
        self.end_paused_source_interval();
        self.aux_routers.browser_audition.voices = Default::default();
        self.handoff_policy.monitor_source_releases = false;
        self.handoff_policy.ringing_effects = false;
        if let Some(input) = &mut self.handoff_policy.stopped_input {
            input.rendered = false;
        }
        self.route_state.recall.relocated();
        let mut changed = self.clocks.performance_frame != frame;
        for route in &self.route_state.routes {
            changed |= route.pending.is_some();
            changed |= route.owner.note_chase() != crate::NoteChase::On;
            if let RouteOwner::Session { origin, .. } = route.owner {
                changed |= origin != SessionMidiOrigin::launch(beat);
            }
            if let RouteOwner::SessionAudio { launch_frame, .. } = route.owner {
                changed |= launch_frame != frame;
            }
        }
        self.clocks.performance_frame = frame;
        self.clocks.arrangement_frame = frame;
        self.clocks.arrangement_loop_pass = 0;
        self.clocks.anchor = None;
        self.clocks.interactive_start_frame = None;
        self.clocks.interactive_onset_floor = None;
        self.route_state.pending_shared_chase = None;
        self.route_state.pending_shared_live = None;
        self.clocks.historical_floor = None;
        self.clocks.route_historical_floors.fill(None);
        self.restart_sources(&[false; MAX_TRACKS], continue_effects, false);
        for route in &mut self.route_state.routes {
            route.midi_paste = None;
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
        if changed {
            self.advance_route_state_generation();
        }
    }

    /// The seek law's audio cut without moving the transport: analytic
    /// releases/continuations, device chains, return/effect tails, the
    /// compensation epoch start empty except for a proven same-clock MIDI
    /// chase. A confirmed publication can keep staged generators.
    pub(in crate::session_playback) fn restart_audio_history(
        &mut self,
        retained_instruments: &[bool; MAX_TRACKS],
        keep_chase_history: bool,
    ) {
        self.restart_sources(retained_instruments, false, keep_chase_history);
    }

    fn restart_sources(
        &mut self,
        retained_instruments: &[bool; MAX_TRACKS],
        continue_effects: bool,
        keep_chase_history: bool,
    ) {
        if let Some(delay) = self.device_transitions.main_pass_delay.as_mut() {
            delay.reset();
        }
        self.device_transitions.jump_crossfade = None;
        self.foreign_arrangement.cut();
        if let Some(router) = self.aux_routers.processor_midi_router.as_deref_mut() {
            router.request_release_flush();
        }
        if let Some(router) = self.aux_routers.multi_output_router.as_deref_mut() {
            router.reset();
        }
        for route in &mut self.route_state.routes {
            route.audio_release = None;
            route.clip_fade = None;
            route.last_source_frame = SourceFrameBits::default();
            route.jump_crossfade_outgoing = None;
        }
        self.analytic_state.analytic_continuations.fill(None);
        self.scratch.analytic_continuations.fill(None);
        self.route_state.releases.clear();
        self.route_state.suppressions.clear();
        self.route_state.release_order = 0;
        // A new play location replaces voices and queued timeline PCM.
        // Leave the live insert, send and main processors on their own clocks.
        if !continue_effects {
            self.main_chain.reset();
            for chain in self.source_effects.chains_mut() {
                chain.reset();
            }
            for chain in &mut self.device_chains {
                chain.reset();
            }
            for chain in &mut self.return_chains {
                chain.reset();
            }
        }
        self.return_effect_tails.reset();
        if !keep_chase_history && let Some(compensation) = self.compensation.as_mut() {
            compensation.delays.reset_epoch();
        }
        for chain in self.tails.groups.iter_mut().flatten() {
            chain.reset();
        }
        self.tails.output_active.fill(false);
        self.tails.output_scratch.fill(false);
        for (runtime, retained) in self
            .mutable_instruments
            .iter_mut()
            .zip(retained_instruments)
        {
            if !retained && let Some(runtime) = runtime {
                runtime.reset();
            }
        }
        for tail in self.tails.mutable_instruments.iter_mut().flatten() {
            tail.cancel();
        }
    }

    pub(in crate::session_playback) fn mutable_destination_has_active_occurrence(
        &mut self,
        index: usize,
        owner: RouteOwner,
        frame: u64,
    ) -> Result<bool, SessionPlaybackError> {
        let end = frame
            .checked_add(1)
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        match owner {
            RouteOwner::Arrangement => {
                let track = self
                    .revision
                    .arrangement()
                    .tracks()
                    .get(index)
                    .ok_or(SessionPlaybackError::UnknownTrack)?;
                let mut active = false;
                track
                    .for_each_mutable_midi_span(frame, end, |span| {
                        active |= span.start < frame && span.end > frame;
                    })
                    .map_err(|_| SessionPlaybackError::MutableInstrumentEvents)?;
                Ok(active)
            }
            RouteOwner::Session { clip, origin, .. } => {
                let prepared = crate::session_inventory::EffectiveSessionMidi::new(
                    self.revision.session(),
                    self.midi_admission.as_ref(),
                )
                .midi_clip_for_track(clip, self.route_state.routes[index].id)
                .ok_or(SessionPlaybackError::UnknownClip)?;
                if !prepared.instrument_enabled()
                    || !prepared.instrument_template().is_event_source()
                {
                    return Ok(false);
                }
                let timing = timing_view_for(
                    self.revision.session(),
                    self.periodic_tempo_at(frame),
                    self.clocks.anchor,
                );
                prepared
                    .instrument_template()
                    .query_with_origin_and_note_chase(
                        origin,
                        &timing,
                        (frame, end),
                        &mut self.spans,
                        owner.note_chase(),
                    )
                    .map_err(SessionPlaybackError::Midi)?;
                Ok(self
                    .spans
                    .spans()
                    .any(|span| span.start_frame < frame && span.end_frame > frame))
            }
            RouteOwner::SessionAudio { .. } | RouteOwner::Silence => Ok(false),
        }
    }
}
