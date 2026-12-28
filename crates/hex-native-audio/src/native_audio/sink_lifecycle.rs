//! Output lifecycle, document switching, polling, quiescence, and shutdown
//! routines for `NativeAudioSink`.

use super::*;

impl NativeAudioSink {
    pub(super) fn relinquish_output(&mut self) {
        self.lifecycle.begin_relinquish();
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if let Some(control) = self
            .output
            .as_mut()
            .and_then(|output| output.publication.control())
        {
            self.plugins.retire_parameter_delivery(control);
            self.plugins.retire_editor_recording(control);
        }
        self.plugins.output_closed();
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if let (Some(generation), Some(identity)) = (
            self.lifecycle.output_generation,
            self.lifecycle.output_identity,
        ) {
            self.plugins.abandon_restore(generation, Some(identity));
        }
        // Publication/StreamOwner relinquish before any event can backpressure.
        // All accepted construction stays inside Root's terminal/lifecycle book.
        self.retain_relinquished_output();
        if let Some(control) = self
            .output
            .as_mut()
            .and_then(|output| output.publication.control())
        {
            self.lifecycle.last_stopped_frame = control.status.position.load(Acquire);
        }
        self.verified.clear_for_relinquish();
        drop(self.output.take());
        self.section_edit = None;
        self.offline_section_edit = None;
        self.resident.current_submission = None;
        self.resident.active_live_preview = None;
        self.resident.capture_target = None;
        self.resident.applied_loop = None;
        self.lifecycle.finish_relinquish();
        self.events.clear_for_relinquish();
        self.last_context = None;
        self.blocked = None;
        self.sampler_budget_wait = None;
    }

    /// Close an output that stopped confirming edits. The client restarts
    /// audio on this notice, which releases its endpoint and restores playback.
    pub(super) fn lose_output(&mut self) {
        let output_identity = self.lifecycle.output_identity;
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if let Some(snapshot) = self.desired.clone()
            && let Err(error) = self.preserve_restart_states(&snapshot)
        {
            self.log_audio_warning(&format!(
                "vst3 state was not captured before audio closed: {error}"
            ));
        }
        self.relinquish_output();
        if let Some(output_identity) = output_identity {
            self.events.pending_route = Some(EditorAudioEvent::OutputLost { output_identity });
        }
    }

    pub(super) fn request_open(&mut self, rate: Option<u32>, request: Option<u64>) {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        self.plugins.begin_output_request();
        self.lifecycle.request_open(rate, request);
    }

    pub(super) fn poll_open(&mut self) {
        self.poll_open_with_wait(None);
    }

    pub(super) fn poll_open_wait(&mut self, wait: std::time::Duration) {
        self.poll_open_with_wait(Some(wait));
    }

    fn poll_open_with_wait(&mut self, wait: Option<std::time::Duration>) {
        if !self.lifecycle.open_pending || self.events.pending_release.is_some() {
            return;
        }
        #[cfg(all(test, feature = "allocation-probe"))]
        let timeout = self.hooks.startup_open_deadline;
        #[cfg(not(all(test, feature = "allocation-probe")))]
        let timeout = STARTUP_OPEN_DEADLINE;
        if self.lifecycle.startup_timed_out(timeout) {
            // Abandon interest; the lifecycle owner retires a late result.
            self.lifecycle.opening = None;
            self.lifecycle.open_pending = false;
            self.lifecycle.initial_open_started = None;
            self.lifecycle.open_error = Some(STARTUP_OPEN_TIMEOUT.to_owned().into());
            return;
        }
        let failure = hex_audio::audio_lifecycle_failure();
        #[cfg(all(test, feature = "allocation-probe"))]
        let failure = self
            .hooks
            .lifecycle_status
            .map_or(failure, |status| status());
        if let Some(failure) = failure {
            self.lifecycle.open_error = Some(lifecycle_failure_error(failure));
            self.lifecycle.open_pending = false;
            // Abandon only this result request. The lifecycle owner retains the
            // old output lease, failed resources and first destructor payload.
            self.lifecycle.opening = None;
            return;
        }
        #[cfg(all(test, feature = "allocation-probe"))]
        if let Some(factory) = self.hooks.output_factory.as_mut() {
            let requested = self.lifecycle.requested_rate;
            match factory(requested)
                .and_then(|output| output.map(|o| rate_checked(requested, o)).transpose())
            {
                Ok(Some(output)) => {
                    self.opened_output(output);
                    self.lifecycle.open_pending = false;
                }
                Ok(None) => {}
                Err(error) => {
                    self.lifecycle.open_error = Some(error);
                    self.lifecycle.open_pending = false;
                }
            }
            return;
        }
        if self.lifecycle.opening.is_none() {
            let profile = self.lifecycle.output_profile(self.plugins.wants_profile());
            match hex_audio::request_worker_open_with_selection(
                self.lifecycle.requested_rate,
                profile,
                self.lifecycle.output_selection.clone(),
                true,
            ) {
                Ok(opening) => self.lifecycle.opening = Some(opening),
                Err(
                    hex_audio::RecoveryOpenError::Busy | hex_audio::RecoveryOpenError::QueueFull,
                ) => return,
                Err(error) => {
                    self.lifecycle.open_error = Some(error.to_string().into());
                    self.lifecycle.open_pending = false;
                    return;
                }
            }
        }
        let requested_rate = self.lifecycle.requested_rate;
        let result = {
            let Some(opening) = self.lifecycle.opening.as_mut() else {
                return;
            };
            let taken = match wait {
                Some(timeout) => opening.wait_take_timeout(timeout),
                None => opening.try_take(),
            };
            taken.map(|taken| {
                taken.map(|result| result.and_then(|o| rate_checked(requested_rate, o)))
            })
        };
        match result {
            Ok(Some(Ok(output))) => {
                self.opened_output(output);
                self.lifecycle.open_pending = false;
                self.lifecycle.opening = None;
            }
            Ok(Some(Err(error))) => {
                if self.plugins.wants_profile() && self.lifecycle.bridge_rate_mismatch.is_none() {
                    if let Some(mismatch) = error.rate_mismatch() {
                        // A document without VST3 can use CoreAudio's ordinary
                        // converting stream. Keep the bridge eligible for later opens.
                        if !self.open_requires_plugin_profile() {
                            self.lifecycle.bridge_rate_mismatch = Some(mismatch);
                            self.lifecycle.opening = None;
                            return;
                        }
                    } else {
                        self.plugins
                            .refuse_profile(format!("vst3 output profile unavailable: {error}"));
                        self.lifecycle.opening = None;
                        return;
                    }
                }
                self.lifecycle.open_error = Some(error);
                self.lifecycle.open_pending = false;
                self.lifecycle.opening = None;
            }
            Ok(None) => {}
            Err(error) => {
                self.lifecycle.open_error = Some(error.to_string().into());
                self.lifecycle.open_pending = false;
                self.lifecycle.opening = None;
            }
        }
    }

    fn report_open_failure(&mut self, generation: u64, error: hex_audio::OutputOpenError) {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if self.output.is_none() {
            self.plugins.abandon_restore(generation, None);
        }
        self.lifecycle.output_generation = Some(generation);
        self.events.pending_open = Some(EditorAudioEvent::Unavailable {
            project_generation: generation,
            restart_request: self.lifecycle.restart_request,
            error,
        });
    }

    pub(super) fn deliver_open(&mut self) {
        if self.sampler_blocks_client() || self.events.pending_release.is_some() {
            // The release must reach the UI before the next open result.
            return;
        }
        let Some(snapshot) = self.desired.as_ref() else {
            return;
        };
        let generation = snapshot.context().project_generation;
        if let Some(error) = self.lifecycle.open_error.take() {
            self.report_open_failure(generation, error);
            return;
        }
        let Some(output) = self.output.as_mut() else {
            return;
        };
        if self.lifecycle.output_generation.is_some() {
            return;
        }
        let mode = snapshot.audio_mode();
        let ordinary_owner = snapshot.uses_ordinary_worker_publication();
        let configured = if mode == DocumentAudioMode::VerifiedStreaming && !ordinary_owner {
            self.policy
                .as_ref()
                .map_err(Clone::clone)
                .and_then(|policy| {
                    let control = output
                        .publication
                        .control()
                        .ok_or("audio publication endpoint is closed")?;
                    policy.configure(control)?;
                    if self.lifecycle.bridge_rate_mismatch.is_none()
                        && let Err(error) = self.plugins.configure(control, policy.plugins)
                    {
                        self.plugins.refuse_profile(error);
                    }
                    Ok(())
                })
        } else {
            Ok(())
        };
        if let Err(error) = configured {
            drop(self.output.take());
            self.report_open_failure(generation, error.into());
            return;
        }
        if let Some(control) = output.publication.control() {
            control.set_audio_diagnostics(self.audio_diagnostics);
        }
        let Some(mut client) = output.take_client() else {
            return;
        };
        if ordinary_owner && client.worker_owns_graph_publication() {
            client.bind_resident_transport(generation);
        }
        let reader = output.take_action_outcomes();
        if reader.is_none_or(|reader| client.attach_action_outcomes(reader).is_err()) {
            client.close();
            drop(self.output.take());
            self.report_open_failure(generation, "audio command outcomes unavailable".into());
            return;
        }
        self.lifecycle.output_identity = client.output_identity();
        self.lifecycle.output_generation = Some(generation);
        self.events.pending_open = Some(EditorAudioEvent::Opened {
            project_generation: generation,
            restart_request: self.lifecycle.restart_request,
            audio: EditorAudio {
                control: client,
                sample_rate: output.sample_rate,
                label: output.label.clone(),
                spectrum_error: output.spectrum_error.clone(),
                mode,
            },
        });
    }

    pub(super) fn observe(
        &mut self,
        context: AudioSourceContext,
        tag: &'static str,
        state: EditorPublicationState,
    ) {
        self.events
            .observe(self.lifecycle.output_identity, context, tag, state);
    }

    pub(super) fn flush_events(&mut self) {
        if self.events.flush() {
            self.events.pending_release = None;
            self.relinquish_output();
        }
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn observe_plugin_editor_windows(&mut self, generation: u64, output: u64) {
        if self.events.editor_windows.as_ref().is_some_and(
            |(previous_generation, previous_output, devices)| {
                *previous_generation == generation
                    && *previous_output == output
                    && self
                        .plugins
                        .open_editor_devices(generation)
                        .eq(devices.iter().copied())
            },
        ) {
            return;
        }
        let devices: Vec<_> = self.plugins.open_editor_devices(generation).collect();
        self.events.editor_windows = Some((generation, output, devices.clone()));
        self.events.pending_editor_windows = Some(EditorAudioEvent::PluginEditorWindows {
            project_generation: generation,
            output_identity: output,
            devices,
        });
    }

    /// Compares newly confirmed default routes with the delivered output's
    /// route and queues one `OutputRouteChanged` notice when it moved.
    pub(super) fn observe_route(&mut self) {
        if let Some(route) = self
            .lifecycle
            .route_watch
            .as_ref()
            .and_then(|watch| watch.latest_if_newer(&mut self.lifecycle.route_seen))
        {
            self.lifecycle.route_follow.confirm(route);
        }
        let delivered = self.lifecycle.output_identity.zip(self.output.as_ref());
        if let Some(output_identity) = self.lifecycle.route_follow.output_to_move_for_selection(
            delivered.map(|(identity, output)| (identity, output.route.as_ref())),
            self.lifecycle.output_selection.device_uid.as_deref(),
        ) {
            self.events.pending_route =
                Some(EditorAudioEvent::OutputRouteChanged { output_identity });
        }
    }

    pub(super) fn log_audio_warning(&self, message: &str) {
        if let Some(log) = self.diagnostics_log.as_ref() {
            let _ = log.record_typed(
                hex_diagnostics::Level::Warn,
                hex_diagnostics::Category::Audio,
                message,
            );
        }
    }

    pub(super) fn reload_output_preferences(&mut self) {
        if let Err(error) = self.lifecycle.reload_preferences() {
            self.log_audio_warning(&format!("audio device preferences unavailable: {error}"));
        }
    }

    pub(super) fn sink_default_project_sample_rate(&self) -> Option<u32> {
        #[cfg(all(test, feature = "allocation-probe"))]
        let rate = (self.hooks.project_rate_probe)();
        #[cfg(not(all(test, feature = "allocation-probe")))]
        let rate = hex_audio::probe_output_route_for_device_on_control(
            self.lifecycle.output_selection.device_uid.as_deref(),
        )
        .map(|route| route.nominal_hz);
        rate.filter(|rate| hex_audio::is_supported_device_sample_rate(*rate))
    }

    fn start_route_watch(&self) -> Option<hex_audio::OutputRouteWatch> {
        // An injected output owns its route. Registering a host listener here
        // can block the first session event and feed unrelated device changes.
        #[cfg(all(test, feature = "allocation-probe"))]
        if self.hooks.output_factory.is_some() {
            return None;
        }
        match hex_audio::OutputRouteWatch::spawn() {
            Ok(watch) => Some(watch),
            Err(error) => {
                self.log_audio_warning(&format!("output route watch unavailable: {error}"));
                None
            }
        }
    }

    pub(super) fn sink_initialize(&mut self, shutdown: &AtomicBool) -> Result<u32, String> {
        if shutdown.load(Acquire) {
            self.sink_close();
            return Err("audio startup cancelled".into());
        }
        self.reload_output_preferences();
        self.plugins.initialize();
        self.lifecycle.route_watch = self.start_route_watch();
        // Choose the rate before the first project is authored. Stream
        // completion still happens asynchronously.
        let rate = self
            .lifecycle
            .preferred_sample_rate
            .or_else(|| self.sink_default_project_sample_rate())
            .unwrap_or(48_000);
        self.request_open(Some(rate), None);
        self.lifecycle.initial_open_started = Some(std::time::Instant::now());
        Ok(rate)
    }

    pub(super) fn sink_canonical_changed(&mut self, source: Arc<CanonicalAudioSourceSnapshot>) {
        if self
            .desired
            .as_ref()
            .is_none_or(|old| !Arc::ptr_eq(old, &source))
        {
            self.verified.clip_control.reset();
        }
        if self.desired.as_ref().is_none_or(|old| {
            old.context().project_generation != source.context().project_generation
        }) || source.audio_mode() != DocumentAudioMode::VerifiedStreaming
        {
            self.verified.preview_watermark = None;
        }
        if self
            .verified
            .preview
            .as_ref()
            .is_some_and(|preview| !Arc::ptr_eq(preview.canonical_arc(), &source))
        {
            self.verified.preview = None;
        }
        // Cancel stale preparation before any poll can classify a newly opened
        // ordinary output using the old sampler's phase.
        if self
            .sampler
            .as_ref()
            .is_some_and(|s| s.context() != source.context())
            && !self.cancel_sampler()
        {
            self.lifecycle.opening = None;
            self.lifecycle.open_pending = false;
            self.report_sampler_cleanup_failure(source.context());
            self.desired = Some(source);
            return;
        }
        let previous = self
            .desired
            .as_ref()
            .map(|s| s.context().project_generation);
        let generation = source.context().project_generation;
        if previous.is_some_and(|previous| previous != generation) {
            if source.audio_mode() == DocumentAudioMode::VerifiedStreaming
                && !source.uses_ordinary_worker_publication()
            {
                self.resident.discard_obsolete_pending(source.context());
            }
            if self
                .lifecycle
                .replacement_output
                .take()
                .is_none_or(|replacement| replacement.context != source.context())
            {
                if !self.begin_document_rebind(&source) {
                    self.release_output_for_document(generation);
                    self.request_open(Some(source.sample_rate()), None);
                }
            } else {
                // The incoming generation already owns a fresh installed graph.
                self.resident.discard_obsolete_pending(source.context());
            }
        }
        if previous != Some(generation) {
            self.plugins.request_reopen(&source);
        }
        self.desired = Some(source);
    }

    pub(super) fn sink_restart_audio(
        &mut self,
        generation: u64,
        request_id: u64,
    ) -> Result<(), String> {
        let snapshot = self
            .desired
            .as_ref()
            .filter(|s| s.context().project_generation == generation)
            .cloned()
            .ok_or("audio document changed")?;
        let rate = snapshot.sample_rate();
        let incomplete = snapshot.audio_mode() == DocumentAudioMode::VerifiedStreaming
            && self
                .output
                .as_mut()
                .and_then(|o| o.publication.control())
                .is_some_and(|control| !control.audio_candidate_claims_available());
        let preflight = self.reset_refused_sampler_for_retry();
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let preflight = preflight.and_then(|()| self.preserve_restart_states(&snapshot));
        if let Err(reason) = preflight {
            // Complete the correlated restart without giving up the old
            // output. The session error alone cannot settle UI recovery.
            self.events.pending_open = Some(EditorAudioEvent::Unavailable {
                project_generation: generation,
                restart_request: Some(request_id),
                error: reason.clone().into(),
            });
            return Err(reason);
        }
        // A failed edit may already have closed the output while the client
        // still holds its endpoint. Release that identity too.
        self.release_output_for_document(generation);
        if incomplete {
            // A retained failed Root intentionally bars the native lease. Do
            // not promise an in-process reopen that can never acquire it.
            self.lifecycle.output_generation = Some(generation);
            self.events.pending_open = Some(EditorAudioEvent::Unavailable {
                project_generation: generation,
                restart_request: Some(request_id),
                error: "audio ownership cleanup is incomplete; save project and restart hex".into(),
            });
            return Ok(());
        }
        self.reload_output_preferences();
        self.request_open(Some(rate), Some(request_id));
        self.plugins.request_reopen(&snapshot);
        Ok(())
    }

    pub(super) fn sink_prepare_sampler_keyboard(
        &mut self,
        context: hex_engine::AudioSourceContext,
        output: u64,
        epoch: u64,
        track: u64,
        device: u64,
    ) -> Result<(), String> {
        if !self
            .sampler
            .as_ref()
            .is_some_and(|s| s.context() == context)
        {
            return Err("sampler keyboard source is not current".into());
        }
        let control = self
            .output
            .as_mut()
            .and_then(|o| o.publication.control())
            .ok_or("sampler keyboard output is unavailable")?;
        let applied = control
            .status
            .applied_audio_source()
            .filter(|a| a.context == context && a.output_identity == output)
            .ok_or("sampler keyboard output is not current")?;
        control
            .activate_sampler_keyboard(applied, epoch, track, device)
            .map_err(str::to_owned)
    }

    pub(super) fn sink_native_sampler_hold(
        &self,
    ) -> hex_session::service::NativeSamplerReservationHold {
        let mut hold = self.sampler_hold();
        if self.plugins.pool_held || self.plugins.control_held() {
            if let Ok(policy) = self.policy.as_ref() {
                let (mut retained, mut peak) = if self.plugins.pool_held {
                    (policy.plugins.retained, policy.plugins.peak)
                } else {
                    (0, 0)
                };
                // Helper provenance/records remain owned after profile refusal
                // and output teardown, independently of any configured Root pool.
                if self.plugins.control_held() {
                    retained = retained.saturating_add(policy.plugins.control_bytes);
                    peak = peak.saturating_add(policy.plugins.control_bytes);
                }
                hold.retained_bytes = hold.retained_bytes.saturating_add(retained);
                hold.construction_bytes = hold.construction_bytes.saturating_add(peak);
            } else {
                hold.retained_bytes = usize::MAX;
                hold.construction_bytes = usize::MAX;
            }
        }
        hold
    }

    pub(super) fn sink_poll(&mut self) {
        self.reap_resident_control_owners();
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if self.lifecycle.output_generation.is_none() || self.output.is_none() {
            self.plugins.poll_retiring_edits();
        }
        self.poll_edit_timeout();
        self.poll_section_edit();
        self.poll_open();
        if !self.lifecycle.open_pending {
            self.lifecycle.initial_open_started = None;
        }
        self.deliver_open();
        self.observe_route();
        if let Some(mut output) = self.output.take() {
            if self.lifecycle.output_generation.is_some() {
                let use_verified_driver = self.desired.as_ref().is_some_and(|s| {
                    s.audio_mode() == DocumentAudioMode::VerifiedStreaming
                        && !s.uses_ordinary_worker_publication()
                }) && output
                    .publication
                    .control()
                    .is_none_or(|control| !control.status.ordinary_owner_active())
                    && self.resident.pending.is_none()
                    && self.resident.current_submission.is_none();
                if self.sampler.is_some() {
                    self.poll_sampler_output(&mut output);
                } else if use_verified_driver {
                    self.drive_verified(&mut output);
                } else if let Some(control) = output.publication.control() {
                    self.maintain_returns(control);
                    control.poll_resident_publication();
                    self.poll_live_parameter_preview(control);
                }
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                if self.resident.paused_monitor.is_none()
                    && self
                        .resident
                        .pending_paused_notes
                        .as_ref()
                        .is_none_or(|pending| pending.effects.is_none())
                    && let Some(control) = output.publication.control()
                {
                    self.plugins.reap_paused_monitor(control);
                }
                if self
                    .lifecycle
                    .document_rebind
                    .as_ref()
                    .is_none_or(|rebind| {
                        output
                            .publication
                            .control()
                            .is_some_and(|control| rebind.ready(control))
                    })
                {
                    self.plugins
                        .poll_reopen(&mut output, self.desired.as_deref());
                }
                self.plugins.poll(&mut output, self.desired.as_deref());
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                if let Some(desired) = self.desired.as_deref()
                    && let Some(control) = output.publication.control()
                {
                    let project_generation = desired.context().project_generation;
                    if self.events.pending_plugin_transport.is_none() {
                        if self
                            .plugins
                            .take_transport_space(control, project_generation)
                        {
                            self.events.pending_plugin_transport =
                                Some(EditorAudioEvent::PluginTransportToggle {
                                    project_generation,
                                });
                        }
                    } else {
                        self.plugins
                            .drain_ineligible_transport_space(control, project_generation);
                    }
                }
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                if let Some(desired) = self.desired.as_deref() {
                    self.plugins.close_removed_editor(desired);
                }
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                if let Some(desired) = self.desired.as_deref()
                    && let Some(output_identity) = output
                        .publication
                        .control()
                        .and_then(|control| control.output_identity())
                {
                    self.observe_plugin_editor_windows(
                        desired.context().project_generation,
                        output_identity,
                    );
                }
                if let Some(desired) = self.desired.as_ref() {
                    let recovery = self.sampler.is_none()
                        && desired.audio_mode() == DocumentAudioMode::Resident;
                    if let Some(source) =
                        self.plugins
                            .poll_parameter_edits(&mut output, desired.context(), recovery)
                    {
                        self.events.pending_latency =
                            Some(EditorAudioEvent::NativeLatencyRestart { source });
                    }
                }
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                self.plugins
                    .poll_editor_recording(output.publication.control());
                if let Some((project_generation, output_identity, reasons)) =
                    self.plugins.take_degraded_change()
                {
                    let devices = reasons.iter().map(|(device, _)| *device).collect();
                    self.events.pending_degraded = Some(EditorAudioEvent::DegradedPlugins {
                        project_generation,
                        output_identity,
                        devices,
                        reasons,
                    });
                }
            }
            self.ordinary_pcm_frames = output
                .publication
                .control()
                .and_then(|c| c.resident_forwarding_pcm_frames())
                .and_then(|n| n.checked_add(self.verified.pcm_frames))
                .unwrap_or(u64::MAX);
            self.output = Some(output);
        }
        self.poll_document_rebind();
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if self.events.pending_parameter.is_none() {
            self.events.pending_parameter = self.plugins.take_retiring_editor_issue();
        }
        if self.events.pending_parameter.is_none() && self.lifecycle.output_generation.is_some() {
            self.events.pending_parameter = self.plugins.take_parameter_touch();
        }
        self.flush_events();
    }

    /// Idle only with every poll-driven duty quiescent (#4574, #13527): no open,
    /// queued event, sampler, section/sampler edit, plugin or resident work,
    /// no active VerifiedStreaming preparation/domain/return work, and an opened
    /// output that is delivered, stopped and has applied its latest resident submission.
    /// Any doubt keeps the busy cadence; transport commands reach the
    /// callback through the UI client, so stopped playback cannot be starved.
    pub(super) fn sink_worker_idle(&mut self) -> bool {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let pending_paused_notes_idle = self.resident.pending_paused_notes.is_none();
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        let pending_paused_notes_idle = true;

        let quiescent = self.lifecycle.is_quiescent()
            && self.events.is_quiescent()
            && self.verified.is_quiescent_for(self.desired.as_ref())
            && self.sampler.is_none()
            && self.sampler_parameter.is_none()
            && self.sampler_budget_wait.is_none()
            && self.section_edit.is_none()
            && self.offline_section_edit.is_none()
            && self.resident.pending.is_none()
            && self.resident.retired.is_none()
            && self.resident.active_live_preview.is_none()
            && pending_paused_notes_idle
            && self.plugins.idle();
        let Some(output) = self.output.as_mut() else {
            return quiescent;
        };
        let Some(status) = output.publication.control().map(|control| &control.status) else {
            return false;
        };
        let applied = status.applied_revision.load(Acquire);
        quiescent
            && self.lifecycle.output_generation.is_some()
            && !status.playing.load(Acquire)
            && self.resident.current_submission.is_none_or(|submitted| {
                submitted.audio_revision == applied
                    || status
                        .rejected_revision()
                        .is_some_and(|(revision, _)| revision == submitted.audio_revision)
            })
    }

    pub(super) fn sink_close(&mut self) {
        self.verified.clip_control.reset();
        self.shutdown_sampler();
        self.relinquish_output();
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        self.plugins.handoff_editor_receipts_on_shutdown();
        self.events.pending_release = None;
        self.lifecycle.relinquished_output_identity = None;
        self.desired = None;
    }
}
