//! Transactional route-command scratch planning, quantization scheduling, and commit.
use super::*;
use crate::MidiTiming;

impl SessionPlayback {
    pub(in crate::session_playback) fn route_index(
        &self,
        track: TrackId,
    ) -> Result<usize, SessionPlaybackError> {
        self.route_state
            .routes
            .iter()
            .position(|route| route.id == track)
            .ok_or(SessionPlaybackError::UnknownTrack)
    }

    pub(in crate::session_playback) fn pending_scene_follow_after_route_command(
        &self,
        command: SessionPlaybackCommand,
        target_beat: BeatTime,
    ) -> Option<PendingSceneFollow> {
        match command {
            SessionPlaybackCommand::LaunchScene { scene, .. } => {
                self.plan_scene_follow(scene, target_beat, crate::NoteChase::On)
            }
            SessionPlaybackCommand::LaunchSceneWithNoteChase {
                scene, note_chase, ..
            } => self.plan_scene_follow(scene, target_beat, note_chase),
            SessionPlaybackCommand::LaunchClip { .. }
            | SessionPlaybackCommand::JoinRecordedClip { .. }
            | SessionPlaybackCommand::LaunchClipWithNoteChase { .. }
            | SessionPlaybackCommand::LaunchGroupScene { .. }
            | SessionPlaybackCommand::StopAllClips { .. }
            | SessionPlaybackCommand::BackToArrangement { .. } => None,
            _ => self.route_state.pending_scene_follow,
        }
    }

    pub(super) fn apply_route_command(
        &mut self,
        command: SessionPlaybackCommand,
    ) -> Result<(), SessionPlaybackError> {
        let moment = self.plan_route_command(command)?;
        self.commit_route_scratch();
        if let SessionPlaybackCommand::JoinRecordedClip { cell, .. } = command
            && let Some(keyboard) = self.live_input.computer_keyboard.as_mut()
            && keyboard.track().value() == cell.track
        {
            keyboard.join_recorded_clip(cell.serial);
        }
        self.route_state.pending_scene_follow =
            self.pending_scene_follow_after_route_command(command, moment.target_beat);
        Ok(())
    }

    fn begin_route_plan_scratch(&mut self) {
        self.scratch
            .routes
            .copy_from_slice(&self.route_state.routes);
        self.route_state.transitions.begin_scratch();
        self.scratch.releases.clear();
        self.scratch
            .releases
            .extend_from_slice(&self.route_state.releases);
        self.scratch.release_order = self.route_state.release_order;
        self.scratch.recall = self.route_state.recall;
        self.scratch.suppressions.clear();
        self.scratch.suppressions.extend(
            self.route_state
                .suppressions
                .iter()
                .copied()
                .filter(|entry| entry.until_frame > self.clocks.performance_frame),
        );
        self.scratch
            .releases
            .retain(|entry| entry.end_frame() > self.clocks.performance_frame);
    }

    fn build_midi_fanout_mask(
        &self,
    ) -> Result<[u64; MAX_TRACKS.div_ceil(64)], SessionPlaybackError> {
        // Only roots with downstream MIDI destinations need a fan-out scan.
        // Build one compact mask for the action, without callback allocation.
        let mut midi_fanout = [0u64; MAX_TRACKS.div_ceil(64)];
        for track in self.revision.arrangement().tracks() {
            if let Some(source) = track.midi_source_index {
                let word = midi_fanout
                    .get_mut(source / 64)
                    .ok_or(SessionPlaybackError::UnknownTrack)?;
                *word |= 1 << (source % 64);
            }
        }
        Ok(midi_fanout)
    }

    fn plan_cue_midi_clip(
        &mut self,
        track: TrackId,
        clip: ClipId,
        source_beat: BeatTime,
        expected_route_generation: u64,
        moment: TransitionMoment,
        note_chase: crate::NoteChase,
    ) -> Result<(), SessionPlaybackError> {
        if expected_route_generation != self.route_state.generation {
            return Err(SessionPlaybackError::InvalidCommand);
        }
        let index = self.route_index(track)?;
        if !matches!(self.route_state.routes[index].owner, RouteOwner::Session { clip: active, .. } if active == clip)
        {
            return Err(SessionPlaybackError::InvalidCommand);
        }
        let prepared = crate::session_inventory::EffectiveSessionMidi::new(
            self.revision.session(),
            self.midi_admission.as_ref(),
        )
        .midi_clip_for_track(clip, track)
        .ok_or(SessionPlaybackError::UnknownClip)?;
        let elapsed = prepared
            .source_template()
            .earliest_elapsed_for_source(source_beat)
            .map_err(SessionPlaybackError::Midi)?
            .ok_or(SessionPlaybackError::InvalidCommand)?;
        let timing = self.timing_view();
        if timing
            .beat_to_frame(moment.target_beat)
            .map_err(|_| SessionPlaybackError::TempoConversion)?
            != self.clocks.performance_frame
        {
            return Err(SessionPlaybackError::TempoConversion);
        }
        // CURRENT's same-runtime cut is proven only for its direct destination.
        // Other mutable fan-out has no equivalent atomic release reservation.
        for destination in 0..self.scratch.routes.len() {
            if destination != index
                && self.revision.arrangement().tracks()[destination]
                    .midi_source_index
                    .unwrap_or(destination)
                    == index
                && self
                    .mutable_instruments
                    .get(destination)
                    .and_then(Option::as_ref)
                    .is_some()
            {
                return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                    "midi cue does not support mutable fan-out",
                ));
            }
        }
        self.set_route(
            index,
            RouteTarget::Session(clip),
            None,
            moment,
            Some(RouteOwner::Session {
                clip,
                origin: SessionMidiOrigin::new(moment.target_beat, elapsed),
                note_chase,
            }),
            note_chase,
        )
    }

    fn plan_launch_scene(
        &mut self,
        scene: hex_project::SceneId,
        group: Option<TrackId>,
        moment: TransitionMoment,
        note_chase: crate::NoteChase,
    ) -> Result<(), SessionPlaybackError> {
        let (start, end) = self
            .revision
            .session()
            .scene_cell_range(scene)
            .ok_or(SessionPlaybackError::UnknownScene)?;
        if group.is_some_and(|group| self.revision.session().tracks_inside(group).is_none()) {
            return Err(SessionPlaybackError::UnknownTrack);
        }
        for scene_position in start..end {
            let cell_index = self
                .revision
                .session()
                .scene_cell_index(scene_position)
                .ok_or(SessionPlaybackError::UnknownScene)?;
            let Some((cell_track, content)) = self.revision.session().cell_route(cell_index) else {
                return Err(SessionPlaybackError::UnknownScene);
            };
            if group
                .and_then(|group| self.revision.session().tracks_inside(group))
                .is_some_and(|inside| inside.iter().all(|track| track.id != cell_track))
            {
                continue;
            }
            let target = match content {
                crate::PreparedSessionCellContent::Stop => RouteTarget::Silence,
                crate::PreparedSessionCellContent::Midi(clip) => {
                    let prepared = crate::session_inventory::EffectiveSessionMidi::new(
                        self.revision.session(),
                        self.midi_admission.as_ref(),
                    )
                    .midi_clip(clip)
                    .ok_or(SessionPlaybackError::UnknownClip)?;
                    if prepared.track != cell_track {
                        return Err(SessionPlaybackError::ClipTrackMismatch);
                    }
                    RouteTarget::Session(clip)
                }
                crate::PreparedSessionCellContent::Audio(clip) => {
                    let prepared = self
                        .revision
                        .session()
                        .audio_clip(clip)
                        .ok_or(SessionPlaybackError::UnknownClip)?;
                    if prepared.track != cell_track {
                        return Err(SessionPlaybackError::ClipTrackMismatch);
                    }
                    RouteTarget::Session(clip)
                }
            };
            // Dense scenes commonly follow route order. Sparse and
            // reordered scenes still resolve by stable track identity.
            let position = scene_position - start;
            let index = if self
                .route_state
                .routes
                .get(position)
                .is_some_and(|route| route.id == cell_track)
            {
                position
            } else {
                self.route_index(cell_track)?
            };
            self.set_route(index, target, Some(scene), moment, None, note_chase)?;
        }
        Ok(())
    }

    /// Prepare only existing preallocated scalar/release scratch. No route,
    /// DSP, clock, owner or generation commit occurs here.
    pub(in crate::session_playback) fn plan_route_command(
        &mut self,
        command: SessionPlaybackCommand,
    ) -> Result<TransitionMoment, SessionPlaybackError> {
        let note_chase = match command {
            SessionPlaybackCommand::LaunchClipWithNoteChase { note_chase, .. }
            | SessionPlaybackCommand::LaunchSceneWithNoteChase { note_chase, .. }
            | SessionPlaybackCommand::LaunchGroupScene { note_chase, .. } => note_chase,
            _ => crate::NoteChase::On,
        };
        self.begin_route_plan_scratch();
        let (target_frame, target_beat) = match command {
            SessionPlaybackCommand::LaunchClip { quantization, .. }
            | SessionPlaybackCommand::LaunchClipWithNoteChase { quantization, .. }
            | SessionPlaybackCommand::LaunchScene { quantization, .. }
            | SessionPlaybackCommand::LaunchSceneWithNoteChase { quantization, .. }
            | SessionPlaybackCommand::LaunchGroupScene { quantization, .. }
            | SessionPlaybackCommand::StopTrack { quantization, .. }
            | SessionPlaybackCommand::ReturnTrackToArrangement { quantization, .. }
            | SessionPlaybackCommand::StopAllClips { quantization }
            | SessionPlaybackCommand::BackToArrangement { quantization } => {
                self.scheduled_at(quantization)?
            }
            SessionPlaybackCommand::JoinRecordedClip {
                cell,
                clip,
                launch_beat,
                ..
            } if self
                .live_input
                .computer_keyboard
                .as_ref()
                .is_some_and(|k| k.holds_recorded_gate(cell.serial))
                || self.foreign_arrangement.holds_recorded_gate(cell.serial) =>
            {
                let source = self
                    .revision
                    .session()
                    .midi_clip(clip)
                    .ok_or(SessionPlaybackError::UnknownClip)?
                    .source_template()
                    .playback();
                let (start, end) = source
                    .loop_range()
                    .ok_or(SessionPlaybackError::InvalidCommand)?;
                let period = end
                    .raw()
                    .checked_sub(start.raw())
                    .filter(|p| *p > 0)
                    .ok_or(SessionPlaybackError::InvalidCommand)?;
                let timing = self.timing_view();
                let lower = timing
                    .beat_lower_bound_for_frame(self.clocks.performance_frame)
                    .map_err(|_| SessionPlaybackError::ArithmeticOverflow)?;
                let elapsed = lower.saturating_sub(u128::from(launch_beat.raw()));
                let at = u128::from(launch_beat.raw())
                    + elapsed.div_ceil(u128::from(period)) * u128::from(period);
                let beat = hex_project::BeatTime::from_raw(
                    u64::try_from(at).map_err(|_| SessionPlaybackError::ArithmeticOverflow)?,
                );
                let frame = timing
                    .beat_to_frame(beat)
                    .map_err(|_| SessionPlaybackError::ArithmeticOverflow)?;
                (frame, beat)
            }
            SessionPlaybackCommand::JoinRecordedClip { .. }
            | SessionPlaybackCommand::CueMidiClip { .. } => {
                self.scheduled_at(LaunchQuantization::Immediate)?
            }
            _ => return Err(SessionPlaybackError::InvalidCommand),
        };
        let lead_in = match command {
            SessionPlaybackCommand::LaunchScene {
                scene,
                quantization,
            }
            | SessionPlaybackCommand::LaunchSceneWithNoteChase {
                scene,
                quantization,
                ..
            } => {
                scene_lead_in::drop_all(&mut self.scratch.routes);
                self.plan_lead_in(scene, quantization)?
            }
            _ => None,
        };
        let (target_frame, target_beat) =
            lead_in.map_or((target_frame, target_beat), |plan| plan.boundary);
        let moment = self.route_moment(target_frame, target_beat)?;
        match command {
            SessionPlaybackCommand::LaunchClip { clip, .. }
            | SessionPlaybackCommand::JoinRecordedClip { clip, .. }
            | SessionPlaybackCommand::LaunchClipWithNoteChase { clip, .. } => {
                let track = crate::session_inventory::EffectiveSessionMidi::new(
                    self.revision.session(),
                    self.midi_admission.as_ref(),
                )
                .midi_clip(clip)
                .map(|prepared| prepared.track)
                .or_else(|| {
                    self.revision
                        .session()
                        .audio_clip(clip)
                        .map(|prepared| prepared.track)
                })
                .ok_or(SessionPlaybackError::UnknownClip)?;
                let index = self.route_index(track)?;
                let target = RouteTarget::Session(clip);
                let owner = if let SessionPlaybackCommand::JoinRecordedClip {
                    launch_frame,
                    launch_beat,
                    cell,
                    ..
                } = command
                {
                    if cell.track != track.value()
                        || self
                            .revision
                            .session()
                            .clip_scene(clip)
                            .is_none_or(|scene| scene.value() != cell.scene)
                        || !self.clocks.playing
                        || launch_frame > moment.performance_frame
                        || self.timing_view().beat_to_frame(launch_beat).ok() != Some(launch_frame)
                        || self.route_state.routes[index].owner != RouteOwner::Silence
                        || self.route_state.routes[index].pending.is_some()
                    {
                        return Err(SessionPlaybackError::InvalidCommand);
                    }
                    Some(self.owner_for_target(target, launch_beat, launch_frame, note_chase)?)
                } else {
                    None
                };
                self.set_route(index, target, None, moment, owner, note_chase)?;
            }
            SessionPlaybackCommand::CueMidiClip {
                track,
                clip,
                source_beat,
                expected_route_generation,
            } => {
                self.plan_cue_midi_clip(
                    track,
                    clip,
                    source_beat,
                    expected_route_generation,
                    moment,
                    note_chase,
                )?;
            }
            SessionPlaybackCommand::LaunchScene { scene, .. }
            | SessionPlaybackCommand::LaunchSceneWithNoteChase { scene, .. } => {
                self.plan_launch_scene(scene, None, moment, note_chase)?;
                if let Some(plan) = lead_in {
                    self.queue_lead_in(scene, plan.start, moment, note_chase)?;
                }
            }
            SessionPlaybackCommand::LaunchGroupScene { scene, group, .. } => {
                self.plan_launch_scene(scene, Some(group), moment, note_chase)?;
            }
            SessionPlaybackCommand::StopTrack { track, .. } => {
                let index = self.route_index(track)?;
                self.set_route(index, RouteTarget::Silence, None, moment, None, note_chase)?;
            }
            SessionPlaybackCommand::StopAllClips { .. } => {
                for index in 0..self.scratch.routes.len() {
                    self.set_route(index, RouteTarget::Silence, None, moment, None, note_chase)?;
                }
            }
            SessionPlaybackCommand::ReturnTrackToArrangement { track, .. } => {
                let index = self.route_index(track)?;
                self.set_route(
                    index,
                    RouteTarget::Arrangement,
                    None,
                    moment,
                    None,
                    note_chase,
                )?;
            }
            SessionPlaybackCommand::BackToArrangement { .. } => {
                for index in 0..self.scratch.routes.len() {
                    self.set_route(
                        index,
                        RouteTarget::Arrangement,
                        None,
                        moment,
                        None,
                        note_chase,
                    )?;
                    if let Some(pending) = &mut self.scratch.routes[index].pending {
                        pending.reset_scene_recall = true;
                    }
                }
            }
            _ => return Err(SessionPlaybackError::InvalidCommand),
        }
        scene_lead_in::drop_orphans(&mut self.scratch.routes);
        self.scratch.recall.planned(
            command,
            moment.immediate,
            moment.target_beat,
            &self.scratch.routes,
        );
        self.validate_route_scratch()?;
        Ok(moment)
    }

    fn route_moment(
        &self,
        target_frame: u64,
        target_beat: BeatTime,
    ) -> Result<TransitionMoment, SessionPlaybackError> {
        let immediate = !self.clocks.playing || target_frame == self.clocks.performance_frame;
        Ok(TransitionMoment {
            midi_fanout: self.build_midi_fanout_mask()?,
            target_frame,
            target_beat,
            immediate,
            source_frame: self.clocks.arrangement_frame,
            performance_frame: self.clocks.performance_frame,
        })
    }

    fn validate_route_scratch(&mut self) -> Result<(), SessionPlaybackError> {
        self.check_release_reservations(&self.scratch.routes, self.scratch.releases.len())?;
        self.scratch.releases.sort_unstable_by_key(|entry| {
            (
                entry.location.track_index(),
                entry.location.tail_group(),
                entry.order,
            )
        });
        Ok(())
    }

    /// The callback has confirmed the entire set of writers and the MIDI
    /// recorder. Plan all owner changes against one clock and one release
    /// budget. No earlier route may be cut if the last one refuses.
    pub(crate) fn transfer_recording_routes(
        &mut self,
        tracks: &[u64],
        start: impl Into<crate::session_playback::recording_clock::Start>,
    ) -> Result<(), SessionPlaybackError> {
        if tracks.is_empty()
            || tracks.len() > MAX_RECORDED_TRACKS
            || !self.clocks.playing
            || self.handoff_policy.linear_arrangement_export
        {
            return Err(SessionPlaybackError::InvalidCommand);
        }
        let start = start.into();
        let quantization = start.grid;
        // Transfer at the punch itself, including an immediate punch in the
        // middle of the render span. An earlier boundary can still be audible.
        let (frame, beat) =
            self.scheduled_from(quantization, start.earliest.max(self.performance_frame()))?;
        let moment = self.route_moment(frame, beat)?;
        self.begin_route_plan_scratch();
        for (i, &id) in tracks.iter().enumerate() {
            if tracks[..i].contains(&id) {
                return Err(SessionPlaybackError::InvalidCommand);
            }
            let index = self
                .route_state
                .routes
                .iter()
                .position(|route| route.id.value() == id)
                .ok_or(SessionPlaybackError::UnknownTrack)?;
            let route = &self.route_state.routes[index];
            self.admits_transport(&SessionPlaybackCommand::StopTrack {
                track: route.id,
                quantization,
            })?;
            if route.pending.is_some() {
                return Err(SessionPlaybackError::InvalidCommand);
            }
            if route.owner != RouteOwner::Silence {
                self.set_route(
                    index,
                    RouteTarget::Silence,
                    None,
                    moment,
                    None,
                    crate::NoteChase::On,
                )?;
            }
        }
        scene_lead_in::drop_orphans(&mut self.scratch.routes);
        self.scratch.recall.drop_orphan(&self.scratch.routes);
        self.validate_route_scratch()?;
        self.handoff_policy.candidate_admission_open = false;
        self.commit_route_scratch();
        Ok(())
    }

    fn commit_route_scratch(&mut self) {
        // Entire command/scene has passed all fallible planning. Accepted cuts
        // change only committed deadlines; DSP receives NoteOff next segment.
        if self.handoff_policy.current_sampler_console {
            for index in 0..self.route_state.routes.len() {
                if self.route_state.routes[index].current_incarnation
                    != self.scratch.routes[index].current_incarnation
                    && let Some(runtime) = self
                        .mutable_instruments
                        .get_mut(index)
                        .and_then(Option::as_mut)
                {
                    runtime.cut_gate_deadlines_at(self.clocks.performance_frame);
                }
            }
        }
        for contributor in 0..self.route_state.routes.len() {
            if self.route_state.routes[contributor].current_incarnation
                != self.scratch.routes[contributor].current_incarnation
                && let Some(receiver) = self.shared_source_runtime_index(contributor)
                && let Some(runtime) = self.mutable_instruments[receiver].as_mut()
            {
                runtime.cut_contributor_at(
                    self.route_state.routes[contributor].id,
                    self.clocks.performance_frame,
                );
            }
        }
        let route_changed = self.route_state.routes != self.scratch.routes;
        std::mem::swap(&mut self.route_state.routes, &mut self.scratch.routes);
        std::mem::swap(&mut self.route_state.releases, &mut self.scratch.releases);
        std::mem::swap(
            &mut self.route_state.suppressions,
            &mut self.scratch.suppressions,
        );
        self.route_state.release_order = self.scratch.release_order;
        self.route_state.transitions.commit_scratch();
        self.route_state.recall = self.scratch.recall;
        if route_changed {
            self.advance_route_state_generation();
        }
    }

    pub(crate) fn scheduled_at(
        &self,
        quantization: LaunchQuantization,
    ) -> Result<(u64, BeatTime), SessionPlaybackError> {
        self.scheduled_from(quantization, self.clocks.performance_frame)
    }

    /// The first launch boundary at or after `frame`.
    pub(in crate::session_playback) fn scheduled_from(
        &self,
        quantization: LaunchQuantization,
        frame: u64,
    ) -> Result<(u64, BeatTime), SessionPlaybackError> {
        quantization
            .scheduled_at(
                &self.timing_view(),
                self.revision.session().meter_map(),
                frame,
                self.clocks.playing,
                self.clocks.anchor.map(|anchor| anchor.old_beat),
            )
            .map_err(|_| SessionPlaybackError::TempoConversion)
    }
}

#[cfg(test)]
mod tests;
