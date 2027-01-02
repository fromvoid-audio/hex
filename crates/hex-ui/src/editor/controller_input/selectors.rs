//! Controller port, channel, and MPE selector management, discovery refresh, and prepared host connection.
use super::*;

const NOTE_RECONNECT_DELAY: std::time::Duration = std::time::Duration::from_millis(250);

impl EditorView {
    pub(super) fn refresh_controller_inputs(&mut self, cx: &mut Context<Self>) {
        if self.audio_pub.document_audio_mode == hex_session::DocumentAudioMode::VerifiedStreaming {
            self.error =
                Some("controller input is unavailable for verified streaming audio".into());
            cx.notify();
            return;
        }
        if self.recording.controller_input.handle.is_none() {
            self.recording.controller_input.handle = cx
                .try_global::<crate::controller_input::ControllerWorker>()
                .map(|worker| worker.0.clone());
        }
        let Some(request_id) = self.recording.controller_input.discovery.checked_add(1) else {
            self.error = Some("controller discovery identity exhausted".into());
            return;
        };
        self.recording.controller_input.discovery = request_id;
        match &self.recording.controller_input.handle {
            Some(handle) => {
                if let Err(error) = handle.send(hex_midi::Command::Discover { request_id }) {
                    self.error = Some(error.into());
                }
            }
            None => self.error = Some("controller input worker is unavailable".into()),
        }
        cx.notify();
    }
    /// Reads the port list again after a controller was connected or removed. An
    /// active take keeps its connection; the new list waits until it ends.
    pub(super) fn refresh_changed_controller_ports(&mut self, cx: &mut Context<Self>) -> bool {
        let route = &mut self.recording.controller_input;
        if route.handle.is_none() && route.ports_stale {
            route.handle = cx
                .try_global::<crate::controller_input::ControllerWorker>()
                .map(|worker| worker.0.clone());
        }
        let Some(handle) = &route.handle else {
            return false;
        };
        route.ports_stale |= handle.take_ports_changed();
        if !route.ports_stale
            || route.preferences.loading
            || self.midi_editor.recorder.capture_active_on_audio()
        {
            return false;
        }
        let Some(request_id) = route.discovery.checked_add(1) else {
            return false;
        };
        // A full command queue leaves the list stale and is retried next tick.
        if handle
            .send(hex_midi::Command::Discover { request_id })
            .is_err()
        {
            return false;
        }
        route.discovery = request_id;
        route.port_change_discovery = Some(request_id);
        route.ports_stale = false;
        true
    }
    /// Reopens the configured ports after note delivery failed. The selection
    /// stays, so one lost event cannot switch the keyboard off.
    fn recover_controller_notes(&mut self) {
        self.error = Some("controller note input was interrupted · reconnecting".into());
        let route = &mut self.recording.controller_input;
        route.cancel();
        route.step_faulted = true;
        route.reconnect_at = Some(std::time::Instant::now() + NOTE_RECONNECT_DELAY);
    }
    pub(super) fn select_controller_port(&mut self, index: usize, cx: &mut Context<Self>) {
        if !self.controller_preferences_editable() {
            self.sync_controller_selectors(cx);
            return;
        }
        self.recording.controller_input.clear_mapping();
        self.recording.controller_input.cancel();
        self.recording.controller_input.step_faulted = false;
        let all_ports_index = self.recording.controller_input.ports.len() + 1;
        if !self.recording.controller_input.ports.is_empty() && index == all_ports_index {
            self.recording.controller_input.selected_port = None;
            self.recording.controller_input.all_ports = true;
            self.recording.controller_input.preferences.value.port = None;
            self.recording
                .controller_input
                .preferences
                .value
                .ports
                .clear();
            self.recording.controller_input.preferences.value.all_ports = true;
        } else {
            self.recording.controller_input.all_ports = false;
            self.recording.controller_input.selected_port = index
                .checked_sub(1)
                .and_then(|index| self.recording.controller_input.ports.get(index))
                .cloned();
            self.recording.controller_input.preferences.value.all_ports = false;
            self.recording
                .controller_input
                .preferences
                .value
                .ports
                .clear();
            self.recording.controller_input.preferences.value.port = self
                .recording
                .controller_input
                .selected_port
                .as_ref()
                .map(|port| hex_preferences::MidiInputPort {
                    id: port.id,
                    name: port.name.clone(),
                });
        }
        self.save_controller_preferences(cx);
        self.recording.controller_input.failed_expression_revision = None;
        self.recording.computer_keyboard.suspended = false;
        self.recording.computer_keyboard.hardware_retry_blocked = false;
        self.tick_controller_input(cx);
        cx.notify();
    }
    pub(super) fn install_controller_selectors(
        &mut self,
        ports: Vec<hex_midi::Port>,
        cx: &mut Context<Self>,
    ) {
        self.recording.controller_input.cancel();
        let want_all = self.recording.controller_input.all_ports
            || self.recording.controller_input.preferences.value.all_ports;
        if want_all && !ports.is_empty() {
            self.recording.controller_input.selected_port = None;
            self.recording.controller_input.all_ports = true;
        } else {
            self.recording.controller_input.all_ports = false;
            let restore = self
                .recording
                .controller_input
                .selected_port
                .as_ref()
                .map(|port| port.id)
                .or_else(|| {
                    self.recording
                        .controller_input
                        .preferences
                        .value
                        .selected_ports()
                        .first()
                        .map(|port| port.id)
                });
            self.recording.controller_input.selected_port =
                ports.iter().find(|port| Some(port.id) == restore).cloned();
        }
        self.recording.controller_input.step_faulted = false;
        self.recording.controller_input.ports = ports;
        self.recording.controller_input.subscriptions.clear();
        let mut choices: Vec<_> = std::iter::once(theme::text("off"))
            .chain(
                self.recording
                    .controller_input
                    .ports
                    .iter()
                    .map(|port| theme::text(&port.name)),
            )
            .collect();
        if !self.recording.controller_input.ports.is_empty() {
            choices.push(theme::text("all ports"));
        }
        let active_theme = theme::ActiveTheme::get(cx);
        let port_config = SelectorConfig::new(
            "controller-input-port",
            choices,
            self.recording.controller_input.port_selector_index(),
            theme::control_style(active_theme),
        );
        let channel_choices = (1..=16)
            .map(|channel| theme::text(format!("channel {channel}")))
            .chain(std::iter::once(theme::text("omni")));
        let channel_config = SelectorConfig::new(
            "controller-input-channel",
            channel_choices,
            self.recording.controller_input.channel_selector_index(),
            theme::control_style(active_theme),
        );
        let mpe_zone_choices = [
            theme::text("mpe off"),
            theme::text("mpe lower zone"),
            theme::text("mpe upper zone"),
        ];
        let mpe_zone_config = SelectorConfig::new(
            "controller-input-mpe-zone",
            mpe_zone_choices,
            self.recording.controller_input.mpe_zone_selector_index(),
            theme::control_style(active_theme),
        );
        let mpe_members_choices = (1_u8..=15).map(|count| {
            if count == 1 {
                theme::text("1 member channel")
            } else {
                theme::text(format!("{count} member channels"))
            }
        });
        let mpe_members_config = SelectorConfig::new(
            "controller-input-mpe-members",
            mpe_members_choices,
            self.recording.controller_input.mpe_members_selector_index(),
            theme::control_style(active_theme),
        );
        let mpe_member_bend_config = SelectorConfig::new(
            "controller-input-mpe-member-bend",
            MPE_MEMBER_BEND_CHOICES.map(|st| theme::text(format!("member bend ±{st} st"))),
            self.recording
                .controller_input
                .mpe_member_bend_selector_index(),
            theme::control_style(active_theme),
        );
        let mpe_master_bend_config = SelectorConfig::new(
            "controller-input-mpe-master-bend",
            MPE_MASTER_BEND_CHOICES.map(|st| theme::text(format!("master bend ±{st} st"))),
            self.recording
                .controller_input
                .mpe_master_bend_selector_index(),
            theme::control_style(active_theme),
        );
        let (
            Ok(port_config),
            Ok(channel_config),
            Ok(mpe_zone_config),
            Ok(mpe_members_config),
            Ok(mpe_member_bend_config),
            Ok(mpe_master_bend_config),
        ) = (
            port_config,
            channel_config,
            mpe_zone_config,
            mpe_members_config,
            mpe_member_bend_config,
            mpe_master_bend_config,
        )
        else {
            self.error = Some("controller input options exceed supported limits".into());
            return;
        };
        let port = cx.new(|cx| Selector::from_config(cx, port_config));
        let channel = cx.new(|cx| Selector::from_config(cx, channel_config));
        let mpe_zone = cx.new(|cx| Selector::from_config(cx, mpe_zone_config));
        let mpe_members = cx.new(|cx| Selector::from_config(cx, mpe_members_config));
        let mpe_member_bend = cx.new(|cx| Selector::from_config(cx, mpe_member_bend_config));
        let mpe_master_bend = cx.new(|cx| Selector::from_config(cx, mpe_master_bend_config));
        let port_subscription = cx.subscribe(&port, |view, _, event: &SelectorChanged, cx| {
            view.select_controller_port(event.index, cx)
        });
        let channel_subscription =
            cx.subscribe(&channel, |view, _, event: &SelectorChanged, cx| {
                if !view.controller_preferences_editable() || event.index > 16 {
                    view.sync_controller_selectors(cx);
                    return;
                }
                view.recording.controller_input.cancel();
                view.recording.controller_input.step_faulted = false;
                if event.index == 16 {
                    view.recording.controller_input.omni = true;
                    view.recording.controller_input.preferences.value.omni = true;
                } else {
                    view.recording.controller_input.omni = false;
                    view.recording.controller_input.channel = event.index as u8;
                    view.recording.controller_input.preferences.value.omni = false;
                    view.recording.controller_input.preferences.value.channel = event.index as u8;
                }
                view.recording.controller_input.clear_mapping();
                view.save_controller_preferences(cx);
                view.recording.controller_input.failed_expression_revision = None;
                view.recording.computer_keyboard.hardware_retry_blocked = false;
                view.tick_controller_input(cx);
                cx.notify();
            });
        let mpe_zone_subscription = cx
            .subscribe(&mpe_zone, |view, _, event: &SelectorChanged, cx| {
                view.select_controller_mpe_zone(event.index, cx)
            });
        let mpe_members_subscription =
            cx.subscribe(&mpe_members, |view, _, event: &SelectorChanged, cx| {
                view.select_controller_mpe_members(event.index, cx)
            });
        let mpe_member_bend_subscription =
            cx.subscribe(&mpe_member_bend, |view, _, event: &SelectorChanged, cx| {
                view.select_controller_mpe_member_bend(event.index, cx)
            });
        let mpe_master_bend_subscription =
            cx.subscribe(&mpe_master_bend, |view, _, event: &SelectorChanged, cx| {
                view.select_controller_mpe_master_bend(event.index, cx)
            });
        self.recording.controller_input.subscriptions.extend([
            port_subscription,
            channel_subscription,
            mpe_zone_subscription,
            mpe_members_subscription,
            mpe_member_bend_subscription,
            mpe_master_bend_subscription,
        ]);
        self.recording.controller_input.port_selector = Some(port);
        self.recording.controller_input.channel_selector = Some(channel);
        self.recording.controller_input.mpe_zone_selector = Some(mpe_zone);
        self.recording.controller_input.mpe_members_selector = Some(mpe_members);
        self.recording.controller_input.mpe_member_bend_selector = Some(mpe_member_bend);
        self.recording.controller_input.mpe_master_bend_selector = Some(mpe_master_bend);
    }
    pub(super) fn select_controller_mpe_zone(&mut self, index: usize, cx: &mut Context<Self>) {
        if !self.controller_preferences_editable() || index > 2 {
            self.sync_controller_selectors(cx);
            return;
        }
        self.recording.controller_input.cancel();
        self.recording.controller_input.step_faulted = false;
        let members = self
            .recording
            .controller_input
            .effective_mpe_member_channels();
        let member_bend = self.recording.controller_input.effective_mpe_member_bend();
        let master_bend = self.recording.controller_input.effective_mpe_master_bend();
        let next = match index {
            0 => None,
            1 => Some(hex_preferences::MidiInputMpeZone {
                kind: hex_preferences::MidiInputMpeZoneKind::Lower,
                member_channels: members,
                member_pitch_bend_semitones: member_bend,
                master_pitch_bend_semitones: master_bend,
            }),
            2 => Some(hex_preferences::MidiInputMpeZone {
                kind: hex_preferences::MidiInputMpeZoneKind::Upper,
                member_channels: members,
                member_pitch_bend_semitones: member_bend,
                master_pitch_bend_semitones: master_bend,
            }),
            _ => return,
        };
        self.recording.controller_input.mpe_zone = next;
        self.recording.controller_input.preferences.value.mpe_zone = next;
        self.save_controller_preferences(cx);
        self.sync_controller_selectors(cx);
        self.tick_controller_input(cx);
        cx.notify();
    }
    pub(super) fn select_controller_mpe_members(&mut self, index: usize, cx: &mut Context<Self>) {
        if !self.controller_preferences_editable() || index >= 15 {
            self.sync_controller_selectors(cx);
            return;
        }
        let members = (index + 1) as u8;
        self.recording.controller_input.cancel();
        self.recording.controller_input.step_faulted = false;
        self.recording.controller_input.mpe_member_channels = members;
        if let Some(zone) = &mut self.recording.controller_input.mpe_zone {
            zone.member_channels = members;
            self.recording.controller_input.preferences.value.mpe_zone = Some(*zone);
            self.save_controller_preferences(cx);
        }
        self.sync_controller_selectors(cx);
        self.tick_controller_input(cx);
        cx.notify();
    }
    pub(super) fn apply_live_mpe_bend_range_update(&mut self) {
        let Some(zone) = self.recording.controller_input.mpe_zone else {
            return;
        };
        if self.recording.controller_input.connected
            && let Some(handle) = &self.recording.controller_input.handle
        {
            // Live configuration transition: update member/master bend ranges on the
            // active worker without disconnecting or resetting sounding notes.
            if let Err(error) = handle.send(hex_midi::Command::SetMpePitchBendRanges {
                activation: self.recording.controller_input.activation,
                member_semitones: zone.member_pitch_bend_semitones,
                master_semitones: zone.master_pitch_bend_semitones,
            }) {
                self.error = Some(error.into());
            }
        }
    }
    pub(super) fn select_controller_mpe_member_bend(
        &mut self,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(&semitones) = MPE_MEMBER_BEND_CHOICES.get(index) else {
            self.sync_controller_selectors(cx);
            return;
        };
        if !self.controller_preferences_editable() {
            self.sync_controller_selectors(cx);
            return;
        }
        self.recording.controller_input.mpe_member_bend_semitones = semitones;
        if let Some(zone) = &mut self.recording.controller_input.mpe_zone {
            zone.member_pitch_bend_semitones = semitones;
            self.recording.controller_input.preferences.value.mpe_zone = Some(*zone);
            self.save_controller_preferences(cx);
            self.apply_live_mpe_bend_range_update();
        }
        self.sync_controller_selectors(cx);
        cx.notify();
    }
    pub(super) fn select_controller_mpe_master_bend(
        &mut self,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(&semitones) = MPE_MASTER_BEND_CHOICES.get(index) else {
            self.sync_controller_selectors(cx);
            return;
        };
        if !self.controller_preferences_editable() {
            self.sync_controller_selectors(cx);
            return;
        }
        self.recording.controller_input.mpe_master_bend_semitones = semitones;
        if let Some(zone) = &mut self.recording.controller_input.mpe_zone {
            zone.master_pitch_bend_semitones = semitones;
            self.recording.controller_input.preferences.value.mpe_zone = Some(*zone);
            self.save_controller_preferences(cx);
            self.apply_live_mpe_bend_range_update();
        }
        self.sync_controller_selectors(cx);
        cx.notify();
    }
    pub(super) fn sync_controller_selectors(&mut self, cx: &mut Context<Self>) {
        let index = self.recording.controller_input.port_selector_index();
        if let Some(selector) = &self.recording.controller_input.port_selector {
            selector.update(cx, |selector, cx| {
                let _ = selector.set_selected(index, cx);
            });
        }
        if let Some(selector) = &self.recording.controller_input.channel_selector {
            let channel_index = self.recording.controller_input.channel_selector_index();
            selector.update(cx, |selector, cx| {
                let _ = selector.set_selected(channel_index, cx);
            });
        }
        if let Some(selector) = &self.recording.controller_input.mpe_zone_selector {
            let zone_index = self.recording.controller_input.mpe_zone_selector_index();
            selector.update(cx, |selector, cx| {
                let _ = selector.set_selected(zone_index, cx);
            });
        }
        if let Some(selector) = &self.recording.controller_input.mpe_members_selector {
            let members_index = self.recording.controller_input.mpe_members_selector_index();
            selector.update(cx, |selector, cx| {
                let _ = selector.set_selected(members_index, cx);
            });
        }
        if let Some(selector) = &self.recording.controller_input.mpe_member_bend_selector {
            let bend_index = self
                .recording
                .controller_input
                .mpe_member_bend_selector_index();
            selector.update(cx, |selector, cx| {
                let _ = selector.set_selected(bend_index, cx);
            });
        }
        if let Some(selector) = &self.recording.controller_input.mpe_master_bend_selector {
            let bend_index = self
                .recording
                .controller_input
                .mpe_master_bend_selector_index();
            selector.update(cx, |selector, cx| {
                let _ = selector.set_selected(bend_index, cx);
            });
        }
    }
    pub(super) fn reset_controller_selector(&mut self, cx: &mut Context<Self>) {
        if let Some(selector) = &self.recording.controller_input.port_selector {
            selector.update(cx, |selector, cx| {
                let _ = selector.set_selected(0, cx);
            });
        }
    }
    pub(in crate::editor) fn tick_controller_input(&mut self, cx: &mut Context<Self>) -> bool {
        if self.worker_requests_pending == 0 && self.pending_requests.is_empty() {
            self.recording.controller_input.wait_for_history = false;
        }
        if self.audio_pub.document_audio_mode == hex_session::DocumentAudioMode::VerifiedStreaming {
            if !self.recording.controller_input.blocked_for_streaming {
                let active = self.recording.controller_input.has_selected_ports()
                    || self.recording.controller_input.input.is_some();
                self.recording.controller_input.cancel();
                self.recording.controller_input.clear_selection();
                self.recording.controller_input.blocked_for_streaming = true;
                self.reset_controller_selector(cx);
                if active {
                    self.error =
                        Some("controller input is unavailable for verified streaming audio".into());
                }
                return true;
            }
            return false;
        }
        self.recording.controller_input.blocked_for_streaming = false;
        let mut changed = self.refresh_changed_controller_ports(cx);
        for _ in 0..4 {
            let event = self
                .recording
                .controller_input
                .handle
                .as_ref()
                .and_then(|handle| handle.try_event().ok());
            match event {
                Some(hex_midi::Event::Ports { request_id, result }) => {
                    let port_change =
                        self.recording.controller_input.port_change_discovery == Some(request_id);
                    if port_change {
                        self.recording.controller_input.port_change_discovery = None;
                    }
                    if port_change || request_id == self.recording.controller_input.discovery {
                        match result {
                            // Something else on the system changed; keep playing.
                            Ok(ports)
                                if port_change
                                    && ports == self.recording.controller_input.ports
                                    && self.recording.controller_input.has_selected_ports() => {}
                            Ok(ports) => self.install_controller_selectors(ports, cx),
                            Err(error) => self.error = Some(theme::text(error).to_string().into()),
                        }
                        changed = true;
                    }
                }
                Some(hex_midi::Event::Connection { activation, result }) => {
                    if let Some(error) = self
                        .recording
                        .controller_input
                        .connection_event(activation, result)
                    {
                        self.error = Some(theme::text(error).to_string().into());
                    }
                    changed = true;
                }
                None => break,
            }
        }
        // Keep processing port discovery, but do not submit expression
        // preparation or reconnect a route to an output that has failed.
        if self.has_output_fault() {
            return self.recording.controller_input.cancel_active_route() || changed;
        }
        if self.settings.tuning.open {
            return self.tick_tuning_controller() || changed;
        }
        let target = self.controller_target();
        let revision = self.state.as_ref().map_or(0, |state| state.revision);
        let same_target = target == self.recording.controller_input.target;
        let delivery_fault = self
            .recording
            .controller_input
            .note_delivery_fault
            .as_ref()
            .is_some_and(|fault| fault.load(std::sync::atomic::Ordering::Acquire));
        let held_cancelled = self
            .recording
            .controller_input
            .held_notes
            .as_ref()
            .is_some_and(|notes| notes.is_cancelled());
        let expression_cancelled = self
            .recording
            .controller_input
            .input
            .as_ref()
            .is_some_and(|input| input.is_cancelled());
        if same_target
            && !delivery_fault
            && let Some((input, _)) = self.recording.controller_input.note_input.as_ref()
            && input.is_cancelled()
            && !input.rejected()
        {
            // Audio-graph root retirement (for example fresh VST3 runtime
            // publication or output restart) is not a CoreMIDI port fault.
            // Even if the MIDI worker already tore down its active connection
            // (cancelling held_notes and the live-note activation on Drop),
            // preserve the user's configured port(s) so the next prepared root
            // reconnects automatically.
            self.recording.controller_input.cancel();
            return true;
        }
        if expression_cancelled && !delivery_fault {
            let route = &mut self.recording.controller_input;
            if same_target
                && let Some(((generation, track, instrument), submitted)) =
                    route.target.zip(route.expression_revision)
            {
                route.failed_expression_revision = Some((generation, track, instrument, submitted));
            }
            self.recording.controller_input.cancel();
            return true;
        }
        if same_target
            && let Some((input, activation)) = self.recording.controller_input.note_input.as_ref()
            && (delivery_fault
                || input.is_cancelled()
                || input
                    .live_notes()
                    .is_none_or(|notes| !notes.same_current_activation(*activation)))
        {
            self.recover_controller_notes();
            return true;
        }
        if same_target && (delivery_fault || held_cancelled) {
            self.recover_controller_notes();
            return true;
        }
        if let Some(at) = self.recording.controller_input.reconnect_at {
            if std::time::Instant::now() < at {
                return changed;
            }
            self.recording.controller_input.reconnect_at = None;
        }
        if !self.recording.controller_input.has_selected_ports() {
            self.reset_controller_selector(cx);
            return changed;
        }
        let note_only_state_changed = self.recording.controller_input.note_only
            && target == self.recording.controller_input.target
            && self
                .state
                .as_ref()
                .and_then(|state| {
                    let track = self.live_midi_target_track(&state.project)?;
                    state.project.track(track)?.instrument()
                })
                .is_some_and(|instrument| {
                    self.recording.controller_input.note_only_state.as_ref()
                        != Some(instrument.state())
                });
        if target != self.recording.controller_input.target || note_only_state_changed {
            let failed_same = target.is_some_and(|(generation, track, instrument)| {
                self.recording.controller_input.failed_expression_revision
                    == Some((generation, track, instrument, revision))
            });
            if failed_same {
                return changed;
            }
            self.recording.controller_input.failed_expression_revision = None;
            let had_active = self.recording.controller_input.cancel_active_route();
            let Some((generation, track, instrument)) = target else {
                return true;
            };
            if self.recording.controller_input.activation == u64::MAX {
                self.error = Some("controller activation identity exhausted".into());
                return true;
            }
            if !self.controller_target_uses_vst3_notes() {
                // Keyboard polling retires non-reusable roots during a gesture.
                // Rebuilding here would race cancellation on the next tick and
                // queue the old revision behind the gesture's commit.
                // Stop can retire the keyboard while the WAV drains or a MIDI
                // commit is pending. Reconnect against the resulting project.
                if self.device_gesture_pending()
                    || (self.recording.audio.blocks_edits()
                        && !self.can_switch_recording_keyboard())
                    || self.recording.audio.pending_commit_path.is_some()
                    || (self.midi_editor.recorder.blocks_edits()
                        && !self.midi_editor.recorder.preparing())
                {
                    return changed || had_active;
                }
                // Wait for any in-flight resident audio publication (including
                // a PrepareComputerKeyboard just submitted in the same tick) so
                // the single-slot publication handoff does not reject
                // PrepareLiveExpression with "playback publication already pending".
                let keyboard_publication_pending = self.worker_owns_keyboard_publication()
                    && self.recording.computer_keyboard.input.is_some()
                    && !self.recording.computer_keyboard.prepared;
                if self.audio_publication_pending() || keyboard_publication_pending {
                    return changed || had_active;
                }
            }
            self.recording.controller_input.held_notes =
                Some(Arc::new(hex_midi::HeldNoteInput::default()));
            if self.controller_target_uses_vst3_notes() {
                self.recording.controller_input.target = target;
                self.connect_prepared_controller();
                return true;
            }
            if let Some(input) = self.recording.computer_keyboard.paired_expression.take() {
                if !input.is_cancelled()
                    && (input.project_generation, input.track, input.instrument)
                        == (generation, track, instrument)
                {
                    self.recording.controller_input.target = target;
                    self.recording.controller_input.expression_revision = Some(revision);
                    self.recording.controller_input.input = Some(input);
                    self.controller_expression_prepared();
                    return true;
                }
                input.cancel();
            }
            // An Undo or Redo just after Stop can still advance the revision
            // before the worker sees this request. Reuse an existing connection
            // above, but prepare a new one only against the settled revision.
            if self.recording.controller_input.wait_for_history
                || self.recording.audio.blocks_edits()
            {
                return changed || had_active;
            }
            let input = Arc::new(LiveExpressionInput::new(generation, track, instrument));
            if !self.enqueue(hex_session::service::Request::PrepareLiveExpression {
                input: Arc::clone(&input),
                revision,
            }) {
                input.cancel();
                self.recording.controller_input.cancel();
                self.recording.controller_input.failed_expression_revision =
                    Some((generation, track, instrument, revision));
                return true;
            }
            // Preparation must complete before opening a hardware port. The tick
            // below observes the same lease only after the worker's event returns.
            self.recording.controller_input.target = target;
            self.recording.controller_input.expression_revision = Some(revision);
            self.recording.controller_input.input = Some(input);
            return true;
        }
        self.connect_prepared_controller();
        changed
    }
    pub(in crate::editor) fn controller_input_matches(
        &self,
        input: &Arc<LiveExpressionInput>,
    ) -> bool {
        let current_target = self.controller_target();
        self.audio_pub.document_audio_mode == hex_session::DocumentAudioMode::Resident
            && self
                .recording
                .controller_input
                .input
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, input))
            && self.recording.controller_input.target == current_target
            && current_target == Some((input.project_generation, input.track, input.instrument))
            && !input.is_cancelled()
    }
    pub(in crate::editor) fn controller_note_only_matches(
        &self,
        input: &Arc<LiveExpressionInput>,
    ) -> bool {
        let current_target = self.controller_target();
        self.audio_pub.document_audio_mode == hex_session::DocumentAudioMode::Resident
            && self
                .recording
                .controller_input
                .input
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, input))
            && self.recording.controller_input.target == current_target
            && current_target == Some((input.project_generation, input.track, input.instrument))
    }
    pub(in crate::editor) fn connect_prepared_controller(&mut self) {
        let note_only = self.controller_target_is_note_only();
        let Some((generation, track, _)) = self.recording.controller_input.target else {
            return;
        };
        if self.recording.controller_input.connected
            || self.recording.controller_input.connecting
            || (!note_only && !self.recording.controller_input.expression_prepared)
            || !self.recording.computer_keyboard.prepared
            || self.recording.controller_input.target != self.controller_target()
            || !self
                .recording
                .computer_keyboard
                .target
                .is_some_and(|(owner, _, selected)| owner == generation && selected == track)
        {
            return;
        }
        let Some(note_input) = self
            .recording
            .computer_keyboard
            .input
            .as_ref()
            .filter(|input| !input.is_cancelled() && input.live_notes().is_some())
        else {
            return;
        };
        let note_input = Arc::clone(note_input);
        let expression = self
            .recording
            .controller_input
            .input
            .as_ref()
            .filter(|input| !input.is_cancelled())
            .cloned();
        if !note_only && expression.is_none() {
            return;
        }
        let ports = self.recording.controller_input.active_ports();
        if ports.is_empty() {
            return;
        }
        let Some(handle) = &self.recording.controller_input.handle else {
            return;
        };
        let Some(notes) = self.recording.controller_input.held_notes.as_ref() else {
            return;
        };
        let mpe_config = match self.recording.controller_input.mpe_config() {
            Ok(config) => config,
            Err(error) => {
                self.recording.controller_input.cancel();
                self.error = Some(error.into());
                return;
            }
        };
        if mpe_config.is_some() && !self.controller_target_supports_mpe_pitch() {
            self.recording.controller_input.cancel();
            self.error =
                Some("mpe per-note pitch is unsupported on the selected instrument".into());
            return;
        }
        let activation = match note_input.begin_live_notes_activation_on_control() {
            Ok(activation) => activation,
            Err(error) => {
                self.error = Some(
                    format!("controller note activation failed · {error}")
                        .to_lowercase()
                        .into(),
                );
                return;
            }
        };
        let held = Arc::clone(notes);
        self.recording.controller_input.note_input = Some((Arc::clone(&note_input), activation));
        let capture = crate::editor::capture_midi::HardwareCapture::new(
            self.recording.capture_midi.ingress(),
            generation,
            track,
        );
        if let Some(old) = self
            .recording
            .controller_input
            .note_capture
            .replace(Arc::clone(&capture))
        {
            old.close();
        }
        let delivery_fault = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.recording.controller_input.note_delivery_fault = Some(Arc::clone(&delivery_fault));
        let sink = monitoring::sink_with_capture_and_fault(
            expression,
            held,
            note_input,
            activation,
            Some(capture),
            Some(delivery_fault),
        );
        self.recording.controller_input.connecting = true;
        let command = self
            .recording
            .controller_input
            .connection_command(ports, mpe_config, sink);
        if let Err(error) = handle.send(command) {
            self.recording.controller_input.connecting = false;
            self.error = Some(error.into());
        }
    }
}

impl ControllerInput {
    fn connection_command(
        &self,
        ports: Vec<hex_midi::Port>,
        mpe_config: Option<hex_midi::MpeConfig>,
        sink: hex_midi::Sink,
    ) -> hex_midi::Command {
        if let Some(config) = mpe_config {
            hex_midi::Command::ConnectMpe {
                activation: self.activation,
                ports,
                config,
                sink,
            }
        } else if ports.len() == 1 && !self.omni {
            hex_midi::Command::Connect {
                activation: self.activation,
                port: ports.into_iter().next().unwrap_or(hex_midi::Port {
                    id: 0,
                    name: String::new(),
                }),
                channel: self.channel,
                sink,
            }
        } else {
            hex_midi::Command::ConnectPorts {
                activation: self.activation,
                ports,
                channel_filter: self.channel_filter(),
                sink,
            }
        }
    }
}

impl EditorView {
    pub(in crate::editor) fn disconnect_tuning_controller(&mut self) {
        let route = &mut self.recording.controller_input;
        if let Some(input) = &route.tuning_input {
            // A refused preparation or lost port must not start a retry on every tick.
            if input.is_cancelled() {
                route.reconnect_at = Some(std::time::Instant::now() + NOTE_RECONNECT_DELAY);
            }
            route.cancel();
        }
    }

    fn tick_tuning_controller(&mut self) -> bool {
        let route = &self.recording.controller_input;
        if !self.settings.tuning.window_active || self.has_strict_blocking_modal() {
            let active = route.tuning_input.is_some();
            self.disconnect_tuning_controller();
            return active;
        }
        if !route.has_selected_ports() {
            return false;
        }
        if let Some(input) = &route.tuning_input {
            if input.is_cancelled()
                || route
                    .held_notes
                    .as_ref()
                    .is_some_and(|notes| notes.is_cancelled())
            {
                self.disconnect_tuning_controller();
                return true;
            }
            return false;
        }
        if let Some(at) = route.reconnect_at {
            if std::time::Instant::now() < at {
                return false;
            }
            self.recording.controller_input.reconnect_at = None;
        }
        if self.settings.tuning.audition_input.is_none() {
            if self.audio_publication_pending() || self.state.is_none() {
                return false;
            }
            self.prepare_tuning_audition();
            if self.settings.tuning.audition_input.is_none() {
                self.recording.controller_input.reconnect_at =
                    Some(std::time::Instant::now() + NOTE_RECONNECT_DELAY);
                return true;
            }
        }
        let Some(handle) = self.recording.controller_input.handle.clone() else {
            return false;
        };
        let Some(command) = self.tuning_controller_command() else {
            return false;
        };
        if let Err(error) = handle.send(command) {
            self.disconnect_tuning_controller();
            self.recording.controller_input.reconnect_at =
                Some(std::time::Instant::now() + NOTE_RECONNECT_DELAY);
            self.error = Some(error.into());
        }
        true
    }

    pub(super) fn tuning_controller_command(&mut self) -> Option<hex_midi::Command> {
        let input = self.settings.tuning.audition_input.as_ref()?.clone();
        if input.is_cancelled() {
            return None;
        }
        let sink = self.tuning_midi_sink()?;
        let route = &mut self.recording.controller_input;
        let ports = route.active_ports();
        if ports.is_empty() || route.activation == u64::MAX {
            return None;
        }
        let config = match route.mpe_config() {
            Ok(config) => config,
            Err(error) => {
                self.error = Some(error.into());
                return None;
            }
        };
        route.tuning_input = Some(input);
        route.held_notes = Some(sink.notes.clone());
        route.connecting = true;
        Some(route.connection_command(ports, config, sink))
    }
}
