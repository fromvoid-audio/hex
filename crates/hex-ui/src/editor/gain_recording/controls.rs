//! Gain automation recording control-strip UI builders and recovery banner.
use super::*;

/// Recovery stays visible even when the recorded track/source was replaced.
pub(in crate::editor) fn retained_controls(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
) -> gpui::AnyElement {
    if !view.recording.gain.has_retained_take() {
        return div().into_any_element();
    }
    let active_theme = theme::ActiveTheme::get(cx);
    let retry_available = view.gain_take_retry_available();
    let waiting = view
        .recording
        .gain
        .sealed
        .as_ref()
        .is_some_and(SealedTake::awaiting_commit);
    div()
        .id("retained-gain-take")
        .flex()
        .items_center()
        .child(theme::text(if waiting {
            "saving gain take"
        } else if view.recording.gain.retired.is_some() {
            "recovering gain take"
        } else if view
            .recording
            .gain
            .sealed
            .as_ref()
            .is_some_and(|take| !take.complete())
        {
            "incomplete gain take"
        } else {
            "gain take retained"
        }))
        .child(
            super::waveform::button(
                active_theme,
                "↻",
                if retry_available {
                    "retry retained gain take against its original source"
                } else {
                    "retry unavailable · keep or explicitly discard the retained gain take"
                },
                ("gain-take-retry", 0),
            )
            .opacity(if retry_available { 1.0 } else { 0.4 })
            .on_click(cx.listener(|view, _, _, cx| {
                view.retry_gain_take();
                cx.notify();
            })),
        )
        .child(
            super::waveform::button(
                active_theme,
                "×",
                "explicitly discard retained gain take · unavailable while applying",
                ("gain-take-discard", 0),
            )
            .opacity(if waiting { 0.4 } else { 1.0 })
            .on_click(cx.listener(|view, _, _, cx| {
                view.discard_gain_take();
                cx.notify();
            })),
        )
        .into_any_element()
}

pub(in crate::editor) fn controls(
    view: &mut EditorView,
    track: TrackId,
    cx: &mut Context<EditorView>,
) -> Div {
    let active_theme = theme::ActiveTheme::get(cx);
    let armed = view.recording.gain.mode != Mode::Idle;
    let mut controls = div().flex().items_center().gap_1().child(
        super::waveform::button(
            active_theme,
            if armed { "■" } else { "●" },
            if view.recording.gain.has_retained_take() {
                "gain take retained · use the transport retry/discard controls"
            } else {
                "arm gain touch recording · stop cancels the uncommitted take"
            },
            ("gain-record-arm", track.value()),
        )
        .on_click(cx.listener(move |view, _, _, cx| view.toggle_gain_recording(track, cx))),
    );
    if !armed || view.recording.gain.track != Some(track) || view.recording.gain.has_retained_take()
    {
        return controls;
    }
    if view.recording.gain.binding.is_none() {
        let gain = view
            .state
            .as_ref()
            .and_then(|state| {
                state
                    .gain_preview
                    .as_ref()
                    .ok()
                    .and_then(|preview| preview.value_at(track, view.cursor_position()))
                    .or_else(|| state.project.track(track).map(|owner| owner.gain()))
            })
            .unwrap_or(1.0);
        let config = NumericSpec::new(
            0.0,
            200.0,
            f64::from(gain) * 100.0,
            NumericScale::Linear,
            2,
            Some("%"),
        )
        .and_then(|spec| {
            NumericControlConfig::new(
                "gain-record-value",
                theme::text("touch gain"),
                NumericControlKind::HorizontalSlider,
                spec,
                f64::from(gain) * 100.0,
                crate::theme::control_style(active_theme),
            )
        });
        let config = match config {
            Ok(value) => value.with_presentation(NumericControlPresentation::InlineValue),
            Err(reason) => {
                view.error = Some(reason.to_string().into());
                return controls;
            }
        };
        let entity = cx.new(|cx| NumericControl::from_config(cx, config));
        let subscription = cx.subscribe(&entity, |view, _, event: &NumericControlEvent, cx| {
            let gain = (event.value / 100.0) as f32;
            match event.phase {
                NumericEventPhase::Begin => view.begin_gain_touch(gain),
                NumericEventPhase::Change => view.change_gain_touch(gain),
                NumericEventPhase::Commit => {
                    view.change_gain_touch(gain);
                    view.end_gain_touch();
                }
                NumericEventPhase::Cancel => {
                    // Disabling a full take cancels the local widget gesture,
                    // but its reserved release is already saving delivered data.
                    if matches!(view.recording.gain.mode, Mode::Ready | Mode::Touching) {
                        view.cancel_gain_recording();
                    }
                }
            }
            cx.notify();
        });
        view.recording.gain.binding = Some(Binding {
            entity,
            _subscription: subscription,
        });
    }
    if let Some(binding) = view.recording.gain.binding.as_ref() {
        if view.recording.gain.mode == Mode::Ready {
            let read_gain = view
                .state
                .as_ref()
                .and_then(|state| state.gain_preview.as_ref().ok())
                .and_then(|preview| preview.value_at(track, view.cursor_position()));
            if let Some(gain) = read_gain {
                binding.entity.update(cx, |numeric, cx| {
                    if let Err(reason) = numeric.set_external_value(f64::from(gain) * 100.0, cx) {
                        view.error = Some(reason.to_string().into());
                    }
                });
            }
        }
        let enabled = view.recording.gain.mode == Mode::Touching
            || (view.recording.gain.mode == Mode::Ready && view.automation_record_armed());
        binding
            .entity
            .update(cx, |numeric, cx| numeric.set_enabled(enabled, cx));
        controls = controls.child(div().w(px(84.0)).h(px(20.0)).child(binding.entity.clone()));
    }
    controls
}
