//! Track, main, and return volume/pan widget builders and presentation adapters.
use super::*;

impl EditorView {
    pub(in crate::editor) fn track_volume(&mut self, track: &Track, cx: &mut Context<Self>) -> Div {
        self.track_volume_with_presentation(
            track,
            NumericControlPresentation::FilledSlider,
            None,
            cx,
        )
    }

    pub(in crate::editor) fn track_volume_fader_with_width(
        &mut self,
        track: &Track,
        fader_width: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        self.track_volume_with_presentation(
            track,
            NumericControlPresentation::MixerFader,
            Some(fader_width),
            cx,
        )
    }

    fn track_volume_with_presentation(
        &mut self,
        track: &Track,
        presentation: NumericControlPresentation,
        fader_width: Option<f32>,
        cx: &mut Context<Self>,
    ) -> Div {
        retire_stale(self, cx);
        let id = track.id();
        if automated(track) {
            return if presentation == NumericControlPresentation::MixerFader {
                div()
                    .w(px(fader_width.unwrap_or(hex_widgets::MIXER_FADER_WIDTH)))
                    .h_full()
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .rounded(px(2.0))
                    .border_1()
                    .border_color(gpui::rgb(theme::control_style(&*cx).border))
                    .bg(gpui::rgb(theme::color_in(
                        &*cx,
                        theme::PaletteRole::Background,
                    )))
                    .text_size(px(9.0))
                    .text_color(gpui::rgb(theme::color_in(&*cx, theme::PaletteRole::Muted)))
                    .debug_selector(move || format!("track-volume-auto-{}", id.value()))
                    .child(theme::text("auto"))
            } else {
                div()
                    .flex_1()
                    .min_w(px(60.0))
                    .h(px(18.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .debug_selector(move || format!("track-volume-auto-{}", id.value()))
                    .child(theme::text("auto"))
            };
        }
        let generation = self.project_generation;
        let default_gain = f64::from(self.settings.track_defaults.committed_gain());
        if let std::collections::btree_map::Entry::Vacant(entry) =
            self.tracks.gain_controls.bindings.entry(id)
        {
            let config = NumericSpec::new(
                0.0,
                2.0,
                default_gain,
                NumericScale::LinearAmplitudeDecibels,
                1,
                Some("db"),
            )
            .and_then(|spec| {
                NumericControlConfig::new(
                    format!("track-volume-{}", id.value()),
                    theme::text("track volume · db"),
                    NumericControlKind::HorizontalSlider,
                    spec,
                    f64::from(track.gain()),
                    theme::control_style(&*cx),
                )
            });
            let Ok(config) = config else { return div() };
            let entity = cx.new(|cx| {
                NumericControl::from_config(
                    cx,
                    config
                        .with_presentation(NumericControlPresentation::FilledSlider)
                        .with_double_click_reset()
                        .with_strict_numeric_text()
                        .with_revert_invalid_on_blur(),
                )
            });
            let lease: device_panel::NumericGestureLease = Rc::new(Cell::new(None));
            let captured = lease.clone();
            let subscription = cx.subscribe(
                &entity,
                move |view, control, event: &NumericControlEvent, cx| {
                    if generation != view.project_generation {
                        return;
                    }
                    if event.phase != NumericEventPhase::Begin
                        && let Some(result) = dispatch_degraded_recovery(
                            view,
                            ControlAnchor::TrackVolume(id),
                            event.phase,
                            event.value as f32,
                        )
                    {
                        if let Err(reason) = result {
                            view.error = Some(reason.into());
                            control.update(cx, |control, cx| control.cancel(cx));
                        }
                        cx.notify();
                        return;
                    }
                    if event.phase == NumericEventPhase::Begin {
                        let live_auto = view.can_record_unarmed_mixer_control(
                            id,
                            GestureTarget::TrackGain { track: id },
                        );
                        // Gesture pumping bypasses ordinary edit admission while recording.
                        let reason = if live_auto {
                            None
                        } else if view.recording_blocks_device_controls() {
                            Some("finish recording before changing track volume")
                        } else if view
                            .state
                            .as_ref()
                            .and_then(|s| s.project.track(id))
                            .is_none_or(automated)
                        {
                            Some("automation owns gain · edit or clear the gain lane")
                        } else if let Some(reason) = gain_recovery_blocker(view) {
                            Some(reason)
                        } else if view.track_gain_edit_blocked()
                            || view.audio_pub.pending_restart_request.is_some()
                            || view.tracks.gain_controls.pending_recovery.is_some()
                        {
                            Some("wait for the current project edit before changing volume")
                        } else {
                            None
                        };
                        if let Some(reason) = reason {
                            view.error = Some(reason.into());
                            control.update(cx, |control, cx| control.cancel(cx));
                            cx.notify();
                            return;
                        }
                        if view.has_output_fault_requiring_recovery() {
                            let target = match view.state.as_ref() {
                                Some(state)
                                    if view.tracks.selection.contains(id)
                                        && state
                                            .project
                                            .track(id)
                                            .is_some_and(|track| track.gain() > 0.0) =>
                                {
                                    let selected = view.tracks.selection.ordered(&state.project);
                                    if selected.len() > 1 {
                                        match RelativeTrackGains::capture(
                                            &state.project,
                                            id,
                                            &selected,
                                        ) {
                                            Ok(group) if group.len() > 1 => {
                                                RecoveryTarget::TrackGains(Box::new(group))
                                            }
                                            Ok(_) => RecoveryTarget::TrackGain(id),
                                            Err(error) => {
                                                view.error = Some(error.0.into());
                                                control
                                                    .update(cx, |control, cx| control.cancel(cx));
                                                cx.notify();
                                                return;
                                            }
                                        }
                                    } else {
                                        RecoveryTarget::TrackGain(id)
                                    }
                                }
                                _ => RecoveryTarget::TrackGain(id),
                            };
                            if let Err(reason) =
                                begin_degraded_recovery(view, target, event.value as f32)
                            {
                                if view.error.is_none() {
                                    view.error = Some(reason.into());
                                }
                                control.update(cx, |control, cx| control.cancel(cx));
                            }
                            cx.notify();
                            return;
                        }
                    }
                    if let Err(reason) = dispatch_track_gain(
                        view,
                        id,
                        &captured,
                        event.phase,
                        ParameterValue::Float(event.value as f32),
                    ) {
                        view.error = Some(reason.into());
                        control.update(cx, |control, cx| control.cancel(cx));
                    }
                    cx.notify();
                },
            );
            let observation = cx.observe(&entity, |_, _, cx| cx.notify());
            entry.insert(Binding {
                entity,
                lease,
                _subscription: subscription,
                _observation: observation,
            });
        }
        let active = self
            .tracks
            .gain_controls
            .displayed_track_gain(self.project_generation, id)
            .or_else(|| {
                self.device_panel
                    .gesture
                    .preview_track_gain(self.project_generation, id)
            });
        let live_auto =
            self.can_record_unarmed_mixer_control(id, GestureTarget::TrackGain { track: id });
        let enabled = (live_auto
            || (!automated(track) && !self.recording_blocks_device_controls()))
            && !self.persistence.opening_project
            && !self.persistence.close_prompt_open;
        let busy = !live_auto && self.device_panel.gesture.has_pending_terminal();
        let binding = &self.tracks.gain_controls.bindings[&id];
        binding.entity.update(cx, |control, cx| {
            control.set_presentation(presentation, cx);
            if let Some(width) = fader_width {
                let _ = control.set_inline_value_width(width, cx);
            }
            let _ = control.set_default(default_gain, cx);
            let _ = control.set_external_style(theme::control_style(&*cx), cx);
            // A held press resumes from the acknowledged gain when the prior edit settles.
            let _ = control.set_external_value(f64::from(active.unwrap_or(track.gain())), cx);
            control.set_availability(
                hex_widgets::ControlAvailability::for_edit(enabled, busy),
                cx,
            );
        });
        let mod_overlay = crate::editor::device_panel::mixer_target_overlay(
            self,
            cx,
            hex_project::MixerModulationTarget::TrackGain(id),
            &binding.entity,
            active.unwrap_or(track.gain()),
        );
        if presentation == NumericControlPresentation::MixerFader {
            div()
                .relative()
                .flex()
                .w(px(fader_width.unwrap_or(hex_widgets::MIXER_FADER_WIDTH)))
                .h_full()
                .flex_shrink_0()
                .child(binding.entity.clone())
                .children(mod_overlay)
        } else {
            div()
                .relative()
                .flex()
                .flex_1()
                .min_w(px(60.0))
                .h(px(18.0))
                .child(binding.entity.clone())
                .children(mod_overlay)
        }
    }
}

struct MixerControlSpec<'a> {
    key: MixerKey,
    id: String,
    label: &'a str,
    spec: NumericSpec,
    canonical: f32,
    presentation: NumericControlPresentation,
    dial_layout: Option<hex_widgets::DialLayout>,
    fader_width: Option<f32>,
}

impl EditorView {
    pub(in crate::editor) fn track_pan(&mut self, track: &Track, cx: &mut Context<Self>) -> Div {
        let Ok(spec) = NumericSpec::new(-1.0, 1.0, 0.0, NumericScale::Bipolar, 2, None::<&str>)
        else {
            return div();
        };
        self.mixer_control_with_presentation(
            MixerControlSpec {
                key: MixerKey::Balance(track.id()),
                id: format!("track-pan-{}", track.id().value()),
                label: "track pan · original stereo balance",
                spec: device_panel::balance_spec(spec),
                canonical: track.balance(),
                presentation: NumericControlPresentation::FilledSlider,
                dial_layout: None,
                fader_width: None,
            },
            cx,
        )
    }

    pub(in crate::editor) fn track_pan_dial(
        &mut self,
        track: &Track,
        cx: &mut Context<Self>,
    ) -> Div {
        let Ok(spec) = NumericSpec::new(-1.0, 1.0, 0.0, NumericScale::Bipolar, 2, None::<&str>)
        else {
            return div();
        };
        self.mixer_control_with_presentation(
            MixerControlSpec {
                key: MixerKey::Balance(track.id()),
                id: format!("track-pan-{}", track.id().value()),
                label: "track pan · original stereo balance",
                spec: device_panel::balance_spec(spec),
                canonical: track.balance(),
                presentation: NumericControlPresentation::MixerDial,
                dial_layout: Some(hex_widgets::DialLayout::Pan),
                fader_width: None,
            },
            cx,
        )
    }

    pub(in crate::editor) fn main_volume(&mut self, cx: &mut Context<Self>) -> Div {
        let Some(gain) = self.state.as_ref().map(|state| state.project.master_gain()) else {
            return div();
        };
        let Ok(spec) = NumericSpec::new(
            0.0,
            2.0,
            1.0,
            NumericScale::LinearAmplitudeDecibels,
            1,
            Some("db"),
        ) else {
            return div();
        };
        self.mixer_control_with_presentation(
            MixerControlSpec {
                key: MixerKey::MainGain,
                id: "main-volume".into(),
                label: "main volume · db",
                spec,
                canonical: gain,
                presentation: NumericControlPresentation::FilledSlider,
                dial_layout: None,
                fader_width: None,
            },
            cx,
        )
    }

    pub(in crate::editor) fn main_volume_fader(&mut self, cx: &mut Context<Self>) -> Div {
        let Some(gain) = self.state.as_ref().map(|state| state.project.master_gain()) else {
            return div();
        };
        let Ok(spec) = NumericSpec::new(
            0.0,
            2.0,
            1.0,
            NumericScale::LinearAmplitudeDecibels,
            1,
            Some("db"),
        ) else {
            return div();
        };
        self.mixer_control_with_presentation(
            MixerControlSpec {
                key: MixerKey::MainGain,
                id: "main-volume".into(),
                label: "main volume · db",
                spec,
                canonical: gain,
                presentation: NumericControlPresentation::MixerFader,
                dial_layout: None,
                fader_width: Some(hex_widgets::MIXER_FADER_WIDTH),
            },
            cx,
        )
    }

    pub(in crate::editor) fn return_volume(
        &mut self,
        track: &ReturnTrack,
        cx: &mut Context<Self>,
    ) -> Div {
        let Ok(spec) = NumericSpec::new(
            0.0,
            2.0,
            1.0,
            NumericScale::LinearAmplitudeDecibels,
            1,
            Some("db"),
        ) else {
            return div();
        };
        self.mixer_control_with_presentation(
            MixerControlSpec {
                key: MixerKey::ReturnGain(track.id()),
                id: format!("return-volume-{}", track.id().value()),
                label: "return volume · db",
                spec,
                canonical: track.gain(),
                presentation: NumericControlPresentation::FilledSlider,
                dial_layout: None,
                fader_width: None,
            },
            cx,
        )
    }

    pub(in crate::editor) fn return_volume_fader(
        &mut self,
        track: &ReturnTrack,
        cx: &mut Context<Self>,
    ) -> Div {
        let Ok(spec) = NumericSpec::new(
            0.0,
            2.0,
            1.0,
            NumericScale::LinearAmplitudeDecibels,
            1,
            Some("db"),
        ) else {
            return div();
        };
        self.mixer_control_with_presentation(
            MixerControlSpec {
                key: MixerKey::ReturnGain(track.id()),
                id: format!("return-volume-{}", track.id().value()),
                label: "return volume · db",
                spec,
                canonical: track.gain(),
                presentation: NumericControlPresentation::MixerFader,
                dial_layout: None,
                fader_width: Some(42.0),
            },
            cx,
        )
    }

    fn mixer_control_with_presentation(
        &mut self,
        control: MixerControlSpec<'_>,
        cx: &mut Context<Self>,
    ) -> Div {
        let MixerControlSpec {
            key,
            id,
            label,
            spec,
            canonical,
            presentation,
            dial_layout,
            fader_width,
        } = control;
        retire_stale(self, cx);
        let target = key.target();
        let generation = self.project_generation;
        if let std::collections::btree_map::Entry::Vacant(entry) =
            self.tracks.gain_controls.mixer.entry(key)
        {
            let Ok(config) = NumericControlConfig::new(
                id,
                theme::text(label),
                NumericControlKind::HorizontalSlider,
                spec,
                f64::from(canonical),
                theme::control_style(&*cx),
            ) else {
                return div();
            };
            let config = config
                .with_presentation(NumericControlPresentation::FilledSlider)
                .with_slider_center_mark(!matches!(key, MixerKey::Balance(_)))
                .with_double_click_reset()
                .with_strict_numeric_text()
                .with_revert_invalid_on_blur();
            let entity = cx.new(|cx| NumericControl::from_config(cx, config));
            let lease: device_panel::NumericGestureLease = Rc::new(Cell::new(None));
            let captured = lease.clone();
            let atomic_admitted = Cell::new(false);
            let subscription = cx.subscribe(
                &entity,
                move |view, control, event: &NumericControlEvent, cx| {
                    if generation != view.project_generation || !key.current(view) {
                        return;
                    }
                    if event.phase != NumericEventPhase::Begin
                        && let Some(result) = dispatch_degraded_recovery(
                            view,
                            ControlAnchor::Mixer(key),
                            event.phase,
                            event.value as f32,
                        )
                    {
                        if let Err(reason) = result {
                            view.error = Some(reason.into());
                            control.update(cx, |control, cx| control.cancel(cx));
                        }
                        cx.notify();
                        return;
                    }
                    if event.phase == NumericEventPhase::Begin {
                        atomic_admitted.set(false);
                    }
                    let explicit_gain = key.supports_atomic_gain() && event.gesture.is_none();
                    let live_auto = matches!(
                        key,
                        MixerKey::Balance(track)
                            if view.can_record_unarmed_mixer_control(track, target)
                    );
                    if event.phase == NumericEventPhase::Begin
                        && !live_auto
                        && view.audio_pub.document_audio_mode
                            == hex_session::DocumentAudioMode::Resident
                        && !view.recording_blocks_device_controls()
                        && let Some(reason) = gain_recovery_blocker(view)
                    {
                        view.error = Some(reason.into());
                        control.update(cx, |control, cx| control.cancel(cx));
                        cx.notify();
                        return;
                    }
                    if event.phase == NumericEventPhase::Begin
                        && !live_auto
                        && ((view.audio_pub.document_audio_mode
                            != hex_session::DocumentAudioMode::Resident
                            && !explicit_gain)
                            || view.recording_blocks_device_controls()
                            || view.mixer_edit_blocked()
                            || view.audio_pub.pending_restart_request.is_some()
                            || view.tracks.gain_controls.pending_recovery.is_some())
                    {
                        view.error = Some(if explicit_gain {
                            "finish the current edit before changing output volume"
                        } else {
                            "finish the current edit · held mixer controls require resident audio"
                        }.into());
                        let rejected_gain = (key.supports_atomic_gain()
                            && view.audio_pub.document_audio_mode
                                != hex_session::DocumentAudioMode::Resident)
                            .then(|| key.canonical_value(view).unwrap_or(canonical));
                        control.update(cx, |control, cx| {
                            control.cancel(cx);
                            if let Some(gain) = rejected_gain {
                                let _ = control.set_external_value(f64::from(gain), cx);
                            }
                        });
                        cx.notify();
                        return;
                    }
                    if event.phase == NumericEventPhase::Begin
                        && view.audio_pub.document_audio_mode
                            == hex_session::DocumentAudioMode::Resident
                        && view.has_output_fault_requiring_recovery()
                    {
                        let recovery_target = match key {
                            MixerKey::MainGain => RecoveryTarget::MainGain,
                            MixerKey::ReturnGain(id) => RecoveryTarget::ReturnGain(id),
                            MixerKey::Balance(track) => RecoveryTarget::TrackBalance(track),
                        };
                        if let Err(reason) =
                            begin_degraded_recovery(view, recovery_target, event.value as f32)
                        {
                            if view.error.is_none() {
                                view.error = Some(reason.into());
                            }
                            control.update(cx, |control, cx| control.cancel(cx));
                        }
                        cx.notify();
                        return;
                    }
                    // Verified sources retain explicit atomic output-gain edits. Held
                    // preview stays resident-only; the actor owns the sole edit.
                    if key.supports_atomic_gain()
                        && view.audio_pub.document_audio_mode
                            != hex_session::DocumentAudioMode::Resident
                    {
                        match event.phase {
                            NumericEventPhase::Begin => atomic_admitted.set(true),
                            NumericEventPhase::Commit if atomic_admitted.replace(false) => {
                                let Some(command) = key.atomic_gain_command(event.value as f32)
                                else {
                                    return;
                                };
                                if view.edit_pending()
                                    || view.any_recording_blocks_edits()
                                    || !view.enqueue_device_barrier(
                                        hex_session::service::Request::Edit(command),
                                    )
                                {
                                    view.error = Some(
                                        "finish the current edit before changing output volume"
                                            .into(),
                                    );
                                    let canonical = key.canonical_value(view).unwrap_or(canonical);
                                    control.update(cx, |control, cx| {
                                        control.cancel(cx);
                                        let _ =
                                            control.set_external_value(f64::from(canonical), cx);
                                    });
                                }
                            }
                            NumericEventPhase::Cancel => atomic_admitted.set(false),
                            _ => {}
                        }
                        cx.notify();
                        return;
                    }
                    if let Err(reason) = device_panel::dispatch_bound_numeric_gesture(
                        view,
                        target,
                        &captured,
                        event.phase,
                        ParameterValue::Float(event.value as f32),
                    ) {
                        view.error = Some(reason.into());
                        control.update(cx, |control, cx| control.cancel(cx));
                    }
                    cx.notify();
                },
            );
            let observation = cx.observe(&entity, |_, _, cx| cx.notify());
            entry.insert(Binding {
                entity,
                lease,
                _subscription: subscription,
                _observation: observation,
            });
        }
        let active = self
            .tracks
            .gain_controls
            .displayed_mixer_value(self.project_generation, key)
            .or_else(|| {
                self.device_panel
                    .gesture
                    .snapshot()
                    .filter(|active| active.target == target)
                    .and_then(|active| match active.value {
                        ParameterValue::Float(value) => Some(value),
                        _ => None,
                    })
            });
        let live_auto = matches!(
            key,
            MixerKey::Balance(track) if self.can_record_unarmed_mixer_control(track, target)
        );
        let enabled = (live_auto
            || ((self.audio_pub.document_audio_mode == hex_session::DocumentAudioMode::Resident
                || key.supports_atomic_gain())
                && !self.recording_blocks_device_controls()))
            && !self.persistence.opening_project
            && !self.persistence.close_prompt_open;
        let binding = &self.tracks.gain_controls.mixer[&key];
        binding.entity.update(cx, |control, cx| {
            control.set_presentation(presentation, cx);
            if let Some(layout) = dial_layout {
                control.set_dial_layout(layout, cx);
            }
            if let Some(width) = fader_width {
                let _ = control.set_inline_value_width(width, cx);
            }
            control.set_enabled(enabled, cx);
            let _ = control.set_external_style(theme::control_style(&*cx), cx);
            // The existing worker queue retains an explicit output-gain edit until its
            // acknowledgement; do not flash the old value during that handoff.
            if !(key.supports_atomic_gain()
                && self.audio_pub.document_audio_mode != hex_session::DocumentAudioMode::Resident
                && self.edit_pending())
            {
                let _ = control.set_external_value(f64::from(active.unwrap_or(canonical)), cx);
            }
        });
        let mod_target = match key {
            MixerKey::Balance(track) => hex_project::MixerModulationTarget::TrackPan(track),
            MixerKey::MainGain => hex_project::MixerModulationTarget::MainGain,
            MixerKey::ReturnGain(ret) => hex_project::MixerModulationTarget::ReturnGain(ret),
        };
        let mod_overlay = crate::editor::device_panel::mixer_target_overlay(
            self,
            cx,
            mod_target,
            &binding.entity,
            active.unwrap_or(canonical),
        );
        match presentation {
            NumericControlPresentation::MixerFader => div()
                .relative()
                .flex()
                .w(px(fader_width.unwrap_or(hex_widgets::MIXER_FADER_WIDTH)))
                .h_full()
                .flex_shrink_0()
                .child(binding.entity.clone())
                .children(mod_overlay),
            NumericControlPresentation::MixerDial => div()
                .relative()
                .flex()
                .flex_shrink_0()
                .child(binding.entity.clone())
                .children(mod_overlay),
            _ => div()
                .relative()
                .flex()
                .flex_1()
                .min_w(px(60.0))
                .h(px(18.0))
                .child(binding.entity.clone())
                .children(mod_overlay),
        }
    }
}
