//! Monitoring, recording, spectrum, gain/MIDI capture, and route transitions on `Client`.
use super::*;
use crate::sample_recording::console::punch::{Input as PunchInput, Request as PunchRequest};

impl ClientEndpoints {
    pub(super) fn sync_spectrum_worker_active(&self) {
        let Some(reader) = self.spectrum_reader.as_ref() else {
            return;
        };
        let active = !self.spectrum_target.desired_targets().is_empty()
            || self
                .status
                .project_spectrum
                .read()
                .is_some_and(|selection| selection.active);
        reader.set_worker_active(active);
    }
}

impl Client {
    /// Access monitor state and reclamation, including after an output fault.
    /// A queued publication is stopped by the callback when the output faults.
    pub fn input_monitor(&mut self) -> Option<&mut input_monitor::Control> {
        self.endpoints
            .owner_mut()
            .map(|owner| &mut owner.input_monitor)
    }

    /// Reserve a single isolated prefix before the recorder is permitted to run.
    pub fn arm_console_midi(
        &mut self,
        target: crate::midi_recording::Target,
        scene: u64,
        start: impl Into<hex_engine::session_playback::recording_clock::Start>,
        replay: hex_engine::midi_capture::replay::Replay,
    ) -> Result<(), Invalid> {
        let control = self
            .endpoints
            .owner_mut()
            .ok_or(Invalid("audio client is closed"))?;
        let start = start.into();
        control.sample_recording.prepare_console_at(
            PunchRequest {
                track: target.capture.track.value(),
                scene,
                generation: target.project_generation,
                epoch: target.transport_epoch,
                grid: start.grid,
                input: PunchInput::Midi(target.capture.take_id, Box::new(replay)),
            },
            start.earliest,
        )
    }

    pub fn arm_console_audio(
        &mut self,
        track: u64,
        scene: u64,
        reader: &mut crate::sample_recording::Reader,
        start: impl Into<hex_engine::session_playback::recording_clock::Start>,
    ) -> Result<(), Invalid> {
        let control = self
            .endpoints
            .owner_mut()
            .ok_or(Invalid("audio client is closed"))?;
        let source = reader
            .source_binding()
            .ok_or(Invalid("missing recording source"))?;
        let start = start.into();
        control.sample_recording.prepare_console_at(
            PunchRequest {
                track,
                scene,
                generation: source.context.project_generation,
                epoch: control.status.transport_epoch.load(Acquire),
                grid: start.grid,
                input: PunchInput::Audio(reader),
            },
            start.earliest,
        )
    }

    /// Reserve one scene in capture order (instrument, routed print, then
    /// interface pairs). The worker opens every sink before readying the
    /// supplied reader. The callback alone can transfer the tracks.
    pub fn arm_console_scene(
        &mut self,
        scene: u64,
        start: impl Into<hex_engine::session_playback::recording_clock::Start>,
        midi: Option<(
            crate::midi_recording::Target,
            hex_engine::midi_capture::replay::Replay,
        )>,
        reader: &mut crate::sample_recording::Reader,
        physical: &[u64],
    ) -> Result<Vec<hex_engine::session_playback::RecordedCell>, Invalid> {
        let control = self
            .endpoints
            .owner_mut()
            .ok_or(Invalid("audio client is closed"))?;
        let epoch = control.status.transport_epoch.load(Acquire);
        for (_, stream) in &mut reader.scene_monitors {
            control.input_monitor.configure_stream(stream)
        }
        let target = midi.as_ref().map(|(target, _)| *target);
        let cells = control
            .sample_recording
            .prepare_scene(scene, start, epoch, midi, reader, physical)?;
        if let Some(target) = target
            && let Err(reason) = control.midi_recording.begin(target)
        {
            control.sample_recording.cancel_console_capture();
            reader.stop();
            return Err(Invalid(reason));
        }
        Ok(cells)
    }

    /// A failed monitor is silent but never stops an independent recorder.
    pub fn scene_monitor_failed(&self, cell: hex_engine::session_playback::RecordedCell) -> bool {
        self.endpoints
            .owner_ref()
            .is_some_and(|o| o.sample_recording.scene_monitor_failed(cell))
    }

    /// Exact beat duration in project ticks for a grid-bound audio cell.
    pub fn console_period(&self, cell: hex_engine::session_playback::RecordedCell) -> Option<u64> {
        self.endpoints
            .owner_ref()?
            .sample_recording
            .console_period(cell)
    }

    /// The first frame and exact beat acknowledged on the device.
    pub fn console_punch(&self) -> Option<(u64, u64)> {
        self.endpoints.owner_ref()?.sample_recording.console_punch()
    }
    /// Most recent projection while capture and route admission are pending.
    pub fn pending_console_punch(&self) -> Option<u64> {
        self.endpoints.owner_ref()?.sample_recording.pending_punch()
    }

    /// Control-side observations only. Neither call consumes a receipt.
    pub fn console_capacity(&self) -> Option<crate::sample_recording::ConsoleCapacity> {
        let owner = self.endpoints.owner_ref()?;
        let frame = owner
            .status
            .performance_frame
            .load(std::sync::atomic::Ordering::Acquire);
        Some(owner.sample_recording.console_capacity(frame))
    }

    pub fn midi_backlog(&self) -> Option<crate::midi_recording::MidiBacklog> {
        Some(self.endpoints.owner_ref()?.midi_recording.backlog())
    }

    /// Identity of the current foreground reservation on this output.
    pub fn console_recording_cell(&self) -> Option<hex_engine::session_playback::RecordedCell> {
        self.endpoints.owner_ref()?.sample_recording.console_cell()
    }

    /// Keep a ready input open and switch only the destination at the grid.
    /// The caller validates and reserves the empty project cell before enqueue.
    pub fn queue_next_console_cell(
        &mut self,
        from: hex_engine::session_playback::RecordedCell,
        scene: u64,
        grid: hex_engine::LaunchQuantization,
    ) -> Result<crate::sample_recording::ConsoleCut, Invalid> {
        self.endpoints
            .owner_mut()
            .ok_or(Invalid("audio client is closed"))?
            .sample_recording
            .queue_next_cell(from, scene, grid)
    }

    /// Change the destination of the same continuous input. Control must
    /// validate an empty, armed cell with compatible routing and content.
    /// Playback rechecks both track owners when the grid line arrives.
    pub fn queue_console_destination(
        &mut self,
        from: hex_engine::session_playback::RecordedCell,
        track: u64,
        scene: u64,
        grid: hex_engine::LaunchQuantization,
    ) -> Result<crate::sample_recording::ConsoleCut, Invalid> {
        self.endpoints
            .owner_mut()
            .ok_or(Invalid("audio client is closed"))?
            .sample_recording
            .queue_destination(from, track, scene, grid)
    }

    pub fn queue_console_finish(
        &self,
        grid: hex_engine::LaunchQuantization,
    ) -> Result<hex_engine::session_playback::RecordedCell, Invalid> {
        self.endpoints
            .owner_ref()
            .ok_or(Invalid("audio client is closed"))?
            .sample_recording
            .queue_console(grid)
    }

    /// The callback's accepted (performance frame, Q32 beat) for this take.
    pub fn console_boundary(&self) -> Option<(u64, u64)> {
        self.endpoints
            .owner_ref()?
            .sample_recording
            .console_boundary()
    }

    /// Independent of editor publication and ordinary command capacity.
    pub fn request_console_action(&self, command: hex_engine::SessionPlaybackCommand) -> bool {
        self.endpoints
            .owner_ref()
            .is_some_and(|control| control.sample_recording.console_action(command))
    }

    /// The callback has closed an unattended audio take at its reserved limit.
    pub fn console_limit_finish(&self) -> Option<hex_engine::session_playback::RecordedCell> {
        self.endpoints.owner_ref()?.sample_recording.limit_finish()
    }

    /// A replay burst exceeded its voice budget. All confirmed notes are
    /// still available for the committed clip.
    pub fn console_voice_pressure(&self, cell: hex_engine::session_playback::RecordedCell) -> bool {
        self.endpoints
            .owner_ref()
            .is_some_and(|owner| owner.sample_recording.console_voice_pressure(cell))
    }

    pub fn console_finish(
        &self,
        cell: hex_engine::session_playback::RecordedCell,
    ) -> crate::sample_recording::ConsoleFinish {
        self.endpoints
            .owner_ref()
            .map_or(crate::sample_recording::ConsoleFinish::Stopped, |control| {
                control.sample_recording.console_finish(cell)
            })
    }

    /// Fetch only the launch that belongs to this exact sealed recording.
    pub fn console_boundary_for(
        &self,
        cell: hex_engine::session_playback::RecordedCell,
    ) -> Option<(u64, u64)> {
        self.endpoints
            .owner_ref()?
            .sample_recording
            .console_boundary_for(cell)
    }

    /// Withdraw one take without touching a later recording or a neighbor.
    pub fn cancel_console_cell(&self, cell: hex_engine::session_playback::RecordedCell) {
        if let Some(control) = self.endpoints.owner_ref() {
            control.sample_recording.cancel_console_cell(cell);
        }
    }

    /// Abort a foreground recorder. During setup the last sealed clip
    /// might still occupy the active slot, and belongs to a different edit.
    pub fn cancel_console_capture(&self) {
        if let Some(control) = self.endpoints.owner_ref() {
            control.sample_recording.cancel_console_capture();
        }
    }

    pub fn cancel_console_loop(&self) {
        if let Some(control) = self.endpoints.owner_ref() {
            control.sample_recording.cancel_console();
        }
    }

    pub fn start_sample_recording(
        &mut self,
        project_generation: u64,
        outputs: &[crate::sample_recording::OutputCaptureId],
        main: bool,
    ) -> Result<crate::sample_recording::Reader, Invalid> {
        let endpoints = self
            .endpoints
            .owner_mut()
            .ok_or(Invalid("audio client is closed"))?;
        if endpoints.status.closing.load(Acquire) || endpoints.status.device_fault.load(Acquire) {
            return Err(Invalid("sample recording output is unavailable"));
        }
        let reader = endpoints
            .sample_recording
            .start(project_generation, outputs, main)?;
        endpoints.status.bound_recording.store(false, Release);
        Ok(reader)
    }

    /// Reserve output timing for exactly the currently applied source. The
    /// returned reader contains timing and clock evidence, not PCM sources.
    /// Callback validation remains authoritative if the source changes after admission.
    pub fn start_bound_output_recording(
        &mut self,
        source: AppliedAudioSource,
    ) -> Result<crate::sample_recording::Reader, Invalid> {
        self.start_bound_recording(source, |control| control.start_bound(source))
    }

    /// Start a clock for a primed interface. A paired command remains
    /// pending until the callback has admitted both owners.
    pub fn start_interface_recording(
        &mut self,
        source: AppliedAudioSource,
        punch: Option<u64>,
        pair: Option<u64>,
    ) -> Result<crate::sample_recording::Reader, Invalid> {
        let status = self.status().ok_or(Invalid("audio output is closed"))?;
        let now = status.performance_frame.load(Acquire);
        if punch.is_some_and(|at| at < now) {
            return Err(Invalid("audio input missed the scheduled punch"));
        }
        let mut reader = self.start_bound_recording(source, |control| {
            control.start_interface(source, pair, punch)
        })?;
        reader.interface_count = punch.map(|at| at.saturating_sub(now));
        Ok(reader)
    }

    /// Capture the input mix for a single Arrangement take from the exact
    /// applied graph. Console launches and Arrangement clips share these taps.
    pub fn start_bound_input_recording(
        &mut self,
        source: AppliedAudioSource,
        destination: crate::sample_recording::OutputCaptureId,
        inputs: &[(crate::sample_recording::OutputCaptureId, f32)],
    ) -> Result<crate::sample_recording::Reader, Invalid> {
        self.start_bound_recording(source, |control| {
            control.start_bound_input(source, destination, inputs)
        })
    }

    fn start_bound_recording(
        &mut self,
        source: AppliedAudioSource,
        start: impl FnOnce(
            &mut crate::sample_recording::Control,
        ) -> Result<crate::sample_recording::Reader, Invalid>,
    ) -> Result<crate::sample_recording::Reader, Invalid> {
        let generation = self.project_generation;
        let endpoints = self
            .endpoints
            .owner_mut()
            .ok_or(Invalid("audio client is closed"))?;
        if endpoints.status.closing.load(Acquire)
            || endpoints.status.device_fault.load(Acquire)
            || generation != Some(source.context.project_generation)
            || endpoints.status.recording_source() != Some(source)
        {
            return Err(Invalid("audio recording source is unavailable or changed"));
        }
        let reader = start(&mut endpoints.sample_recording)?;
        endpoints.status.bound_recording.store(true, Release);
        Ok(reader)
    }

    pub fn sample_recording_phase(&self) -> Option<crate::sample_recording::Phase> {
        self.endpoints.owner_ref()?.sample_recording.phase()
    }

    pub fn stop_sample_recording(&self) {
        if let Some(endpoints) = self.endpoints.owner_ref() {
            endpoints.sample_recording.stop();
        }
    }

    pub fn reclaim_sample_recording(&mut self) {
        if let Some(endpoints) = self.endpoints.owner_mut() {
            endpoints.sample_recording.reclaim();
            if endpoints.sample_recording.phase().is_none() {
                endpoints.status.bound_recording.store(false, Release);
            }
        }
    }

    pub fn start_rolling_recording(
        &mut self,
        project_generation: u64,
        source: crate::rolling_recorder::RollingSource,
    ) -> Result<crate::rolling_recorder::Reader, Invalid> {
        let endpoints = self
            .endpoints
            .owner_mut()
            .ok_or(Invalid("audio client is closed"))?;
        if endpoints.status.closing.load(Acquire) || endpoints.status.device_fault.load(Acquire) {
            return Err(Invalid("rolling audio recorder output is unavailable"));
        }
        endpoints.rolling_recorder.start(project_generation, source)
    }

    pub fn set_rolling_source(
        &mut self,
        project_generation: u64,
        source: crate::rolling_recorder::RollingSource,
    ) -> Result<u64, Invalid> {
        let endpoints = self
            .endpoints
            .owner_mut()
            .ok_or(Invalid("audio client is closed"))?;
        if endpoints.status.closing.load(Acquire) || endpoints.status.device_fault.load(Acquire) {
            return Err(Invalid("rolling audio recorder output is unavailable"));
        }
        endpoints
            .rolling_recorder
            .set_source(project_generation, source)
    }

    pub fn stop_rolling_recording(&mut self) {
        if let Some(endpoints) = self.endpoints.owner_mut() {
            endpoints.rolling_recorder.stop();
        }
    }

    pub fn reclaim_rolling_recording(&mut self) {
        if let Some(endpoints) = self.endpoints.owner_mut() {
            endpoints.rolling_recorder.reclaim();
        }
    }

    pub fn midi_target(&self) -> Option<crate::midi_recording::Target> {
        self.endpoints
            .owner_ref()
            .and_then(|e| e.midi_recording.target())
    }
    /// Reserve replay before publishing the arm. If the arm is refused,
    /// only its own reservation is revoked.
    pub fn midi_begin_overdub(
        &mut self,
        target: crate::midi_recording::Target,
        scene: u64,
        replay: hex_engine::midi_capture::replay::Replay,
    ) -> Result<(), &'static str> {
        let control = self.endpoints.owner_mut().ok_or("audio client is closed")?;
        if control.midi_recording.target().is_some() {
            return Err("finish the current midi take first");
        }
        control
            .sample_recording
            .prepare_overdub(target, scene, replay)
            .map_err(|e| e.0)?;
        if let Err(error) = control.midi_recording.begin(target) {
            control
                .sample_recording
                .cancel_overdub(target.capture.take_id);
            return Err(error);
        }
        Ok(())
    }
    pub fn cancel_console_overdub(&self, take_id: u64) {
        if let Some(owner) = self.endpoints.owner_ref() {
            owner.sample_recording.cancel_overdub(take_id);
        }
    }

    pub fn midi_begin(
        &mut self,
        target: crate::midi_recording::Target,
    ) -> Result<(), &'static str> {
        self.endpoints
            .owner_mut()
            .ok_or("audio client is closed")?
            .midi_recording
            .begin(target)
    }
    pub fn midi_begin_with_interface(
        &mut self,
        target: crate::midi_recording::Target,
        punch: Option<u64>,
    ) -> Result<(), &'static str> {
        self.endpoints
            .owner_mut()
            .ok_or("audio client is closed")?
            .midi_recording
            .begin_recording(target, punch, true)
    }

    /// Prepare a rolling Arrangement take before its first performance frame.
    pub fn midi_begin_after_count(
        &mut self,
        target: crate::midi_recording::Target,
        punch: u64,
    ) -> Result<(), &'static str> {
        self.endpoints
            .owner_mut()
            .ok_or("audio client is closed")?
            .midi_recording
            .begin_at(target, Some(punch))
    }
    pub fn midi_finish(&self) {
        if let Some(e) = self.endpoints.owner_ref() {
            e.midi_recording.finish();
        }
    }
    pub fn midi_cancel(&self) {
        if let Some(e) = self.endpoints.owner_ref() {
            e.midi_recording.cancel();
        }
    }
    pub fn midi_receipt(&mut self) -> Option<crate::midi_recording::Receipt> {
        self.endpoints
            .owner_mut()
            .and_then(|e| e.midi_recording.try_receipt())
    }
    /// Pass callback-delivered applied Session route transitions to `visit`.
    pub fn drain_session_route_transitions(
        &mut self,
        visit: impl FnMut(SessionRouteTransitionObservation),
    ) -> SessionRouteTransitionDrain {
        let Some(endpoints) = self.endpoints.owner_mut() else {
            return SessionRouteTransitionDrain {
                count: 0,
                overflowed: false,
                dropped_total: 0,
            };
        };
        endpoints.route_transitions.drain(&endpoints.status, visit)
    }
    pub fn session_route_transitions_overflowed(&self) -> bool {
        self.endpoints
            .owner_ref()
            .is_some_and(|e| e.status.route_transition_overflowed.load(Acquire))
    }
    pub fn session_route_transitions_dropped(&self) -> u64 {
        self.endpoints
            .owner_ref()
            .map_or(0, |e| e.status.route_transition_dropped.load(Acquire))
    }
    pub fn native_parameter_target(&self) -> Option<crate::native_parameter_input::Target> {
        self.endpoints
            .owner_ref()
            .and_then(|e| e.native_parameter_input.target())
    }
    pub fn native_parameter_active_count(&self) -> usize {
        self.endpoints
            .owner_ref()
            .map_or(0, |e| e.native_parameter_input.active_count())
    }
    /// Audition a console latch without taking ownership of native parameter drafts.
    pub fn monitor_latched_bypass(
        &mut self,
        target: crate::native_parameter_input::Target,
        bypassed: bool,
    ) -> Result<(), &'static str> {
        self.endpoints
            .owner_mut()
            .ok_or("audio client is closed")?
            .native_parameter_input
            .monitor_bypass(target, bypassed)
    }

    pub fn retire_bypass_monitors(&mut self) {
        if let Some(endpoints) = self.endpoints.owner_mut() {
            endpoints.native_parameter_input.retire_monitors();
        }
    }

    pub fn native_parameter_begin(
        &mut self,
        target: crate::native_parameter_input::Target,
        value: hex_lattice::NativeTransientValue,
    ) -> Result<(), &'static str> {
        self.endpoints
            .owner_mut()
            .ok_or("audio client is closed")?
            .native_parameter_input
            .begin(target, value)
    }
    pub fn native_parameter_begin_with_release(
        &mut self,
        target: crate::native_parameter_input::Target,
        value: hex_lattice::NativeTransientValue,
        release: crate::native_parameter_input::ReleaseMode,
    ) -> Result<(), &'static str> {
        self.endpoints
            .owner_mut()
            .ok_or("audio client is closed")?
            .native_parameter_input
            .begin_with_release(target, value, release)
    }
    pub fn native_parameter_change(
        &mut self,
        value: hex_lattice::NativeTransientValue,
    ) -> Result<(), &'static str> {
        self.endpoints
            .owner_mut()
            .ok_or("audio client is closed")?
            .native_parameter_input
            .change(value)
    }
    pub fn native_parameter_change_for(
        &mut self,
        target: crate::native_parameter_input::Target,
        value: hex_lattice::NativeTransientValue,
    ) -> Result<(), &'static str> {
        self.endpoints
            .owner_mut()
            .ok_or("audio client is closed")?
            .native_parameter_input
            .change_for(target, value)
    }
    pub fn native_parameter_release(&mut self) -> Result<(), &'static str> {
        self.endpoints
            .owner_mut()
            .ok_or("audio client is closed")?
            .native_parameter_input
            .release()
    }
    pub fn native_parameter_release_for(
        &mut self,
        target: crate::native_parameter_input::Target,
    ) -> Result<(), &'static str> {
        self.endpoints
            .owner_mut()
            .ok_or("audio client is closed")?
            .native_parameter_input
            .release_for(target)
    }
    pub fn native_parameter_cancel(&mut self) -> Result<(), &'static str> {
        self.endpoints
            .owner_mut()
            .ok_or("audio client is closed")?
            .native_parameter_input
            .cancel()
    }
    pub fn native_parameter_cancel_for(
        &mut self,
        target: crate::native_parameter_input::Target,
    ) -> Result<(), &'static str> {
        self.endpoints
            .owner_mut()
            .ok_or("audio client is closed")?
            .native_parameter_input
            .cancel_for(target)
    }
    pub fn native_parameter_flush_owner(
        &mut self,
        owner: hex_lattice::ProcessorChainOwner,
    ) -> Result<(), &'static str> {
        self.endpoints
            .owner_mut()
            .ok_or("audio client is closed")?
            .native_parameter_input
            .flush_owner(owner)
    }
    pub fn native_parameter_flush_all(&mut self) -> Result<(), &'static str> {
        self.endpoints
            .owner_mut()
            .ok_or("audio client is closed")?
            .native_parameter_input
            .flush_all()
    }
    pub fn native_parameter_receipt(&mut self) -> Option<crate::native_parameter_input::Receipt> {
        self.endpoints
            .owner_mut()?
            .native_parameter_input
            .try_receipt()
    }
    /// Monitor a mute already recorded by the console. Source and transport
    /// identity are checked again by the normal mixer callback each quantum.
    pub fn monitor_latched_mute(
        &mut self,
        target: crate::gain_recording::Target,
        muted: bool,
    ) -> Result<(), &'static str> {
        let owner = self.endpoints.owner_mut().ok_or("audio client is closed")?;
        owner.gain_recording.monitor_mute(target, muted)
    }

    /// Retire monitor-only acknowledgements when there is no gain take reader.
    pub fn retire_mute_monitors(&mut self) {
        if let Some(owner) = self.endpoints.owner_mut() {
            owner.gain_recording.retire_monitors();
        }
    }

    pub fn gain_target(&self) -> Option<crate::gain_recording::Target> {
        self.endpoints
            .owner_ref()
            .and_then(|e| e.gain_recording.target())
    }
    pub fn gain_active_count(&self) -> usize {
        self.endpoints
            .owner_ref()
            .map_or(0, |e| e.gain_recording.active_count())
    }
    pub fn gain_begin(
        &mut self,
        target: crate::gain_recording::Target,
        gain: f32,
    ) -> Result<(), &'static str> {
        self.endpoints
            .owner_mut()
            .ok_or("audio client is closed")?
            .gain_recording
            .begin(target, gain)
    }
    pub fn gain_begin_with_release(
        &mut self,
        target: crate::gain_recording::Target,
        gain: f32,
        release: crate::gain_recording::ReleaseMode,
    ) -> Result<(), &'static str> {
        self.endpoints
            .owner_mut()
            .ok_or("audio client is closed")?
            .gain_recording
            .begin_with_release(target, gain, release)
    }
    pub fn gain_change(&mut self, gain: f32) -> Result<(), &'static str> {
        self.endpoints
            .owner_mut()
            .ok_or("audio client is closed")?
            .gain_recording
            .change(gain)
    }
    pub fn gain_change_for(
        &mut self,
        target: crate::gain_recording::Target,
        gain: f32,
    ) -> Result<(), &'static str> {
        self.endpoints
            .owner_mut()
            .ok_or("audio client is closed")?
            .gain_recording
            .change_for(target, gain)
    }
    pub fn gain_release(&mut self) -> Result<(), &'static str> {
        self.endpoints
            .owner_mut()
            .ok_or("audio client is closed")?
            .gain_recording
            .release()
    }
    pub fn gain_release_for(
        &mut self,
        target: crate::gain_recording::Target,
    ) -> Result<(), &'static str> {
        self.endpoints
            .owner_mut()
            .ok_or("audio client is closed")?
            .gain_recording
            .release_for(target)
    }
    pub fn gain_cancel(&mut self) -> Result<(), &'static str> {
        self.endpoints
            .owner_mut()
            .ok_or("audio client is closed")?
            .gain_recording
            .cancel()
    }
    pub fn gain_cancel_for(
        &mut self,
        target: crate::gain_recording::Target,
    ) -> Result<(), &'static str> {
        self.endpoints
            .owner_mut()
            .ok_or("audio client is closed")?
            .gain_recording
            .cancel_for(target)
    }
    pub fn gain_flush_owner(&mut self, track_id: u64) -> Result<(), &'static str> {
        self.endpoints
            .owner_mut()
            .ok_or("audio client is closed")?
            .gain_recording
            .flush_owner(track_id)
    }
    pub fn gain_flush_all(&mut self) -> Result<(), &'static str> {
        self.endpoints
            .owner_mut()
            .ok_or("audio client is closed")?
            .gain_recording
            .flush_all()
    }
    pub fn gain_receipt(&mut self) -> Option<crate::gain_recording::Receipt> {
        self.endpoints
            .owner_mut()
            .and_then(|e| e.gain_recording.try_receipt())
    }
    pub fn spectrum_latest(&mut self) -> Option<crate::spectrum_worker::PublishedSpectrum> {
        self.endpoints
            .owner_mut()?
            .spectrum_reader
            .as_mut()?
            .try_latest()
    }
    pub fn project_spectrum_available(&self) -> bool {
        self.endpoints
            .owner_ref()
            .and_then(|e| e.spectrum_reader.as_ref())
            .is_some_and(|r| r.project_available())
    }
    pub fn project_spectrum_select(
        &self,
        tracks: &[u64],
        generation: u64,
        floor: u64,
        rate: u32,
    ) -> Result<crate::spectrum_worker::ProjectSelection, &'static str> {
        if !self.project_spectrum_available() {
            return Err("project spectrum unavailable");
        }
        let endpoints = self.endpoints.owner_ref().ok_or("audio client is closed")?;
        let selected = endpoints
            .status
            .project_spectrum
            .select(tracks, generation, floor, rate)?;
        endpoints.sync_spectrum_worker_active();
        Ok(selected)
    }
    pub fn project_spectrum_clear(&self) -> Result<(), &'static str> {
        let endpoints = self.endpoints.owner_ref().ok_or("audio client is closed")?;
        let res = endpoints.status.project_spectrum.clear();
        endpoints.sync_spectrum_worker_active();
        res
    }
    pub fn project_spectrum_desired(&self) -> Option<crate::spectrum_worker::ProjectSelection> {
        self.endpoints
            .owner_ref()?
            .status
            .project_spectrum
            .read()
            .filter(|s| s.active)
    }

    /// Subscribe to the existing spectrum master stream off the audio callback.
    /// A new subscription replaces the previous one for this output.
    pub fn project_terrain_tap(
        &self,
        generation: u64,
    ) -> Option<crate::spectrum_worker::TerrainTap> {
        self.endpoints
            .owner_ref()?
            .spectrum_reader
            .as_ref()?
            .terrain_tap(generation)
    }

    pub fn project_spectrum_latest(
        &mut self,
    ) -> Option<crate::spectrum_worker::PublishedProjectSpectrum> {
        let endpoints = self.endpoints.owner_mut()?;
        let selection = endpoints
            .status
            .project_spectrum
            .read()
            .filter(|s| s.active)?;
        endpoints
            .spectrum_reader
            .as_mut()?
            .try_latest_project_at(Instant::now(), selection)
    }
    /// One fresh, aligned pair; input is absent for legacy output-only captures.
    pub fn spectrum_latest_pair(&mut self) -> Option<crate::spectrum_worker::PublishedSpectra> {
        self.endpoints
            .owner_mut()?
            .spectrum_reader
            .as_mut()?
            .try_latest_pair()
    }
    pub fn spectrum_desired(&self) -> Option<spectrum_target::SpectrumTarget> {
        self.endpoints
            .owner_ref()
            .and_then(|e| e.spectrum_target.desired())
    }
    /// Current complete analyzer membership for this guarded output incarnation.
    pub fn spectrum_desired_targets(&self) -> Option<&spectrum_target::SpectrumTargets> {
        self.endpoints
            .owner_ref()
            .map(|e| e.spectrum_target.desired_targets())
    }
    pub fn spectrum_set_targets(
        &mut self,
        requests: &[spectrum_target::SpectrumTargetRequest],
    ) -> Result<spectrum_target::TargetUpdate, spectrum_target::TargetError> {
        let endpoints = self
            .endpoints
            .owner_mut()
            .ok_or(spectrum_target::TargetError::OutputClosed)?;
        let update = endpoints.spectrum_target.set_targets(requests)?;
        endpoints.sync_spectrum_worker_active();
        Ok(update)
    }
    /// Fresh independent pairs, filtered by this endpoint's exact desired tokens,
    /// generation, rate and publication floors. The bounded cache lives on control.
    pub fn spectrum_latest_pairs(&mut self) -> Vec<crate::spectrum_worker::PublishedSpectra> {
        let mut pairs = Vec::new();
        self.spectrum_latest_pairs_into(&mut pairs);
        pairs
    }
    /// Replace `out` with the latest fresh pairs, reusing its capacity. A
    /// closed output or absent reader leaves it empty.
    pub fn spectrum_latest_pairs_into(
        &mut self,
        out: &mut Vec<crate::spectrum_worker::PublishedSpectra>,
    ) {
        out.clear();
        let Some(endpoints) = self.endpoints.owner_mut() else {
            return;
        };
        let Some(reader) = endpoints.spectrum_reader.as_mut() else {
            return;
        };
        reader.try_latest_pairs_into(
            Instant::now(),
            endpoints.spectrum_target.desired_targets(),
            out,
        );
    }
    pub fn spectrum_select(
        &mut self,
        identity: PostNodeIdentity,
        generation: u64,
        floor: u64,
        rate: u32,
    ) -> Result<
        (
            spectrum_target::SpectrumTarget,
            spectrum_target::TargetUpdate,
        ),
        spectrum_target::TargetError,
    > {
        let endpoints = self
            .endpoints
            .owner_mut()
            .ok_or(spectrum_target::TargetError::OutputClosed)?;
        let result = endpoints
            .spectrum_target
            .select(identity, generation, floor, rate)?;
        endpoints.sync_spectrum_worker_active();
        Ok(result)
    }
    pub fn spectrum_clear(
        &mut self,
    ) -> Result<spectrum_target::TargetUpdate, spectrum_target::TargetError> {
        let endpoints = self
            .endpoints
            .owner_mut()
            .ok_or(spectrum_target::TargetError::OutputClosed)?;
        let update = endpoints.spectrum_target.clear()?;
        endpoints.sync_spectrum_worker_active();
        Ok(update)
    }
    pub fn spectrum_retry_pending(&mut self) -> Option<spectrum_target::TargetUpdate> {
        self.endpoints
            .owner_mut()
            .map(|e| e.spectrum_target.retry_pending())
    }
    pub fn audition_desired(&self) -> Option<processor_audition::ProcessorAuditionTarget> {
        self.endpoints
            .owner_ref()
            .and_then(|e| e.processor_audition.desired())
    }
    pub fn audition_select(
        &mut self,
        target: processor_audition::ProcessorAuditionTarget,
    ) -> Result<processor_audition::TargetUpdate, processor_audition::TargetError> {
        self.endpoints
            .owner_mut()
            .ok_or(processor_audition::TargetError::OutputClosed)?
            .processor_audition
            .select(
                target.identity,
                target.project_generation,
                target.activation_floor,
                target.sample_rate_hz,
                target.selection,
            )
            .map(|(_, update)| update)
    }
    pub fn audition_release(
        &mut self,
    ) -> Result<processor_audition::TargetUpdate, processor_audition::TargetError> {
        self.endpoints
            .owner_mut()
            .ok_or(processor_audition::TargetError::OutputClosed)?
            .processor_audition
            .release()
    }
    pub fn audition_cancel(
        &mut self,
    ) -> Result<processor_audition::TargetUpdate, processor_audition::TargetError> {
        self.endpoints
            .owner_mut()
            .ok_or(processor_audition::TargetError::OutputClosed)?
            .processor_audition
            .cancel_immediately()
    }
    pub fn audition_retry_pending(&mut self) -> Option<processor_audition::TargetUpdate> {
        self.endpoints
            .owner_mut()
            .map(|e| e.processor_audition.retry_pending())
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        self.close();
    }
}
