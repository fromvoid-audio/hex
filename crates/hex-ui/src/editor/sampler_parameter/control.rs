//! Sampler inline parameter numeric widget construction and event dispatch.
use super::*;

pub(in crate::editor) fn discrete_options(
    parameter: SamplerParameter,
) -> Option<&'static [&'static str]> {
    Some(match parameter {
        SamplerParameter::GrainEnabled => &["off", "on"],
        SamplerParameter::LoopEnabled => &["loop off", "loop on"],
        SamplerParameter::Mode => &["classic", "one-shot", "slice"],
        SamplerParameter::Gate => &["gate", "trigger"],
        SamplerParameter::Reverse => &["forward", "reverse"],
        SamplerParameter::LoopMode => &["forward", "ping-pong"],
        SamplerParameter::CrossfadeLaw => &["linear", "eq-power"],
        SamplerParameter::DownPitchInterp => &["linear", "cubic"],
        SamplerParameter::VoiceMode => &["poly", "mono", "legato"],
        SamplerParameter::ChokeSelf => &["choke off", "choke on"],
        SamplerParameter::SustainLoopReleaseTail => &["tail off", "tail on"],
        SamplerParameter::FilterMode => &["off", "lp", "hp", "bp", "notch"],
        SamplerParameter::LfoShape => &["sine", "tri", "saw", "sqr"],
        SamplerParameter::LfoRetrigger => &["free", "retrig"],
        _ => return None,
    })
}

pub(in crate::editor) fn discrete_highlighted(parameter: SamplerParameter, index: usize) -> bool {
    match parameter {
        SamplerParameter::GrainEnabled
        | SamplerParameter::LoopEnabled
        | SamplerParameter::Reverse
        | SamplerParameter::ChokeSelf
        | SamplerParameter::SustainLoopReleaseTail
        | SamplerParameter::LfoRetrigger => index == 1,
        SamplerParameter::FilterMode => index > 0,
        _ => false,
    }
}

fn is_envelope_time_ms(parameter: SamplerParameter) -> bool {
    matches!(
        parameter,
        SamplerParameter::AttackMs
            | SamplerParameter::DecayMs
            | SamplerParameter::ReleaseMs
            | SamplerParameter::AmpHoldMs
            | SamplerParameter::FadeInMs
            | SamplerParameter::FadeOutMs
            | SamplerParameter::FilterAttackMs
            | SamplerParameter::FilterDecayMs
            | SamplerParameter::FilterReleaseMs
            | SamplerParameter::PitchEnvAttackMs
            | SamplerParameter::PitchEnvDecayMs
            | SamplerParameter::GlideMs
    )
}

fn format_midi_note(value: f64) -> String {
    let pitch = value.round().clamp(0.0, 127.0) as u8;
    format!(
        "{} ({pitch})",
        crate::editor::device_panel::note_name(pitch)
    )
}

fn parse_midi_note(text: &str) -> Option<f64> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(number) = trimmed.parse::<i32>()
        && (0..=127).contains(&number)
    {
        return Some(f64::from(number));
    }
    let lower = trimmed.to_ascii_lowercase();
    let token = lower.split_whitespace().next()?;
    let mut chars = token.chars().peekable();
    let base: i32 = match chars.next()? {
        'c' => 0,
        'd' => 2,
        'e' => 4,
        'f' => 5,
        'g' => 7,
        'a' => 9,
        'b' => 11,
        _ => return None,
    };
    let accidental = match chars.peek().copied() {
        Some('#') => {
            chars.next();
            1
        }
        Some('b') => {
            chars.next();
            -1
        }
        _ => 0,
    };
    let octave: i32 = chars.collect::<String>().parse().ok()?;
    let midi = (octave + 2) * 12 + base + accidental;
    (0..=127).contains(&midi).then_some(f64::from(midi))
}

fn format_envelope_ms(ms: f64) -> String {
    if !ms.is_finite() {
        return theme::text("0.0 ms").to_string();
    }
    if ms >= 1_000.0 {
        format!("{:.2} s", ms / 1_000.0)
    } else if ms < 10.0 {
        format!("{ms:.2} ms")
    } else {
        format!("{ms:.1} ms")
    }
}

fn parse_envelope_ms(text: &str, current: Option<f64>) -> Option<f64> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(body) = lower.strip_suffix("ms") {
        return body.trim().parse::<f64>().ok().filter(|v| v.is_finite());
    }
    if let Some(body) = lower.strip_suffix('s') {
        return body
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .map(|secs| secs * 1_000.0);
    }
    let number = trimmed.parse::<f64>().ok().filter(|v| v.is_finite())?;
    if current.is_some_and(|v| v >= 1_000.0) {
        Some(number * 1_000.0)
    } else {
        Some(number)
    }
}

impl EditorView {
    pub(in crate::editor) fn sampler_parameter_control(
        &mut self,
        owner: hex_session::service::SamplerParameterOwner,
        device: &hex_project::Device,
        parameter: SamplerParameter,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let rotary = matches!(
            parameter,
            SamplerParameter::Gain | SamplerParameter::Transpose
        );
        let value = match self.sampler_display_value(owner, device, parameter, cx) {
            Ok(value) => value,
            Err(_) => {
                return div()
                    .id((parameter.control_id(), device.id().value()))
                    .debug_selector(move || format!("sampler-{}-control", parameter.key()))
                    .w(gpui::px(SAMPLER_INLINE_VALUE_WIDTH))
                    .h(gpui::px(32.0))
                    .flex_shrink_0()
                    .opacity(0.5)
                    .text_size(gpui::px(10.0))
                    .line_height(gpui::px(16.0))
                    .child(div().child(theme::text(parameter.label())))
                    .child(div().child(theme::text("—")))
                    .into_any_element();
            }
        };
        let canonical = hex_engine::sampler_parameter_value_on_control(parameter, device.state())
            .unwrap_or(value);
        let Some(state) = self.state.as_ref() else {
            return div().into_any_element();
        };
        let revision = state.revision;
        let target = Target::new(
            self.project_generation,
            revision,
            owner,
            device.id(),
            parameter,
        );
        let active = hex_engine::sampler_parameter_active_on_control(parameter, device.state())
            .unwrap_or(false)
            && self.tracks.gain_lane.draft.is_none()
            && !self.tracks.gain_lane.numeric_draft_active();
        let busy = self.device_control_pending();
        let root = div()
            .id((parameter.control_id(), device.id().value()))
            .debug_selector(move || format!("sampler-{}-control", parameter.key()))
            .flex_shrink_0();
        if let Some(options) = discrete_options(parameter) {
            let enabled = active && !busy;
            let index = (value.round().max(0.0) as usize).min(options.len().saturating_sub(1));
            let next_value = ((index + 1) % options.len()) as f64;
            let mut style = theme::action_style(&*cx);
            if discrete_highlighted(parameter, index) {
                style.background = theme::color_in(&*cx, theme::PaletteRole::Secondary);
                style.text = theme::readable_text(style.background, style.text);
            }
            let selector = format!("sampler-{}-toggle", parameter.key());
            let id = format!("{selector}-{}", device.id().value());
            let button = hex_widgets::toggle_action(theme::text(options[index]), style)
                .id(gpui::ElementId::Name(id.into()))
                .debug_selector(move || selector.clone())
                .w_full()
                .text_size(gpui::px(10.))
                .when(!active, |b| b.opacity(0.5))
                .when(!enabled, |b| b.cursor_default())
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |view, _, window, cx| {
                        cx.stop_propagation();
                        window.prevent_default();
                        if enabled && target.current(view) && !view.device_control_pending() {
                            view.focus.focus(window);
                            view.submit_sampler_parameter(target, next_value);
                            cx.notify();
                        }
                    }),
                );
            if parameter == SamplerParameter::LoopEnabled {
                return root
                    .w(gpui::px(SAMPLER_INLINE_VALUE_WIDTH))
                    .h(gpui::px(32.))
                    .flex()
                    .flex_col()
                    .justify_center()
                    .child(button.h(gpui::px(22.)))
                    .into_any_element();
            }
            return root
                .w(gpui::px(SAMPLER_INLINE_VALUE_WIDTH))
                .h(gpui::px(32.))
                .flex()
                .flex_col()
                .child(
                    div()
                        .h(gpui::px(16.))
                        .text_size(gpui::px(10.))
                        .line_height(gpui::px(16.))
                        .child(theme::text(parameter.label())),
                )
                .child(button.h(gpui::px(16.)))
                .into_any_element();
        }
        // Original-file frames only: project-rate playback frames are a
        // different coordinate system. This hint never grants admission; the
        // actual retained PCM preparer validates the candidate before commit.
        let (min, mut max) = parameter.bounds();
        if parameter.is_source_frame() {
            let frames = device
                .state()
                .asset_references()
                .first()
                .and_then(|reference| {
                    state
                        .project
                        .assets()
                        .find(|asset| asset.id().value() == reference.asset.value())
                })
                .filter(|asset| self.sampler_source_overview(asset).is_some())
                .map(|asset| asset.source_frames());
            let Some(frames) =
                frames.filter(|n| *n > 0 && *n <= SamplerParameter::EndFrame.bounds().1 as u64)
            else {
                return root
                    .w(gpui::px(SAMPLER_INLINE_VALUE_WIDTH))
                    .h(gpui::px(32.0))
                    .opacity(0.5)
                    .text_size(gpui::px(10.0))
                    .line_height(gpui::px(16.0))
                    .child(div().child(theme::text(parameter.label())))
                    .child(div().child(theme::text("—")))
                    .into_any_element();
            };
            max = match parameter {
                SamplerParameter::StartFrame | SamplerParameter::LoopStartFrame => {
                    (frames - 1) as f64
                }
                _ => frames as f64,
            };
            if min == max {
                // A one-frame source has no editable endpoints.
                return root
                    .w(gpui::px(SAMPLER_INLINE_VALUE_WIDTH))
                    .h(gpui::px(32.0))
                    .opacity(0.5)
                    .text_size(gpui::px(10.0))
                    .line_height(gpui::px(16.0))
                    .child(div().child(theme::text(parameter.label())))
                    .child(div().child(theme::text(format!("{value:.0}"))))
                    .into_any_element();
            }
        }
        if self
            .device_panel
            .sampler_parameter
            .controls
            .get(&parameter)
            .is_none_or(|c| {
                c.target.generation != target.generation
                    || c.target.owner != target.owner
                    || c.target.device != target.device
                    || c.bounds != (min, max)
            })
        {
            if let Some(control) = self
                .device_panel
                .sampler_parameter
                .controls
                .remove(&parameter)
            {
                if control.gesture.is_some() {
                    self.service.audition_sampler_edit(None);
                }
                self.device_panel
                    .sampler_parameter
                    .retired_focus
                    .push(control.focus);
            }
            let config = sampler_config(
                parameter,
                min,
                max,
                value,
                format!("sampler-{}-{}", parameter.key(), device.id().value()),
                crate::theme::control_style(&*cx),
            );
            let config = match config {
                Ok(config) => config,
                Err(_) => {
                    return root
                        .w(gpui::px(SAMPLER_INLINE_VALUE_WIDTH))
                        .h(gpui::px(32.0))
                        .opacity(0.5)
                        .text_size(gpui::px(10.0))
                        .line_height(gpui::px(16.0))
                        .child(div().child(theme::text(parameter.label())))
                        .child(div().child(theme::text("—")))
                        .into_any_element();
                }
            };
            let entity = cx.new(|cx| NumericControl::from_config(cx, config));
            let edit_state = entity.read(cx).edit_state();
            let focus = entity.read(cx).focus_handle(cx);
            let subscription = cx.subscribe(
                &entity,
                move |view, emitter, event: &NumericControlEvent, cx| {
                    let Some(control) = view
                        .device_panel
                        .sampler_parameter
                        .controls
                        .get_mut(&parameter)
                        .filter(|c| c.entity.entity_id() == emitter.entity_id())
                    else {
                        return;
                    };
                    match event.phase {
                        NumericEventPhase::Begin => control.gesture = Some(control.target),
                        NumericEventPhase::Cancel => {
                            control.gesture = None;
                            view.service.audition_sampler_edit(None);
                        }
                        NumericEventPhase::Commit => {
                            let captured = control.gesture.take().unwrap_or(control.target);
                            view.submit_sampler_parameter(captured, event.value);
                            view.finish_sampler_drag();
                        }
                        NumericEventPhase::Change => {
                            let captured = control.gesture;
                            if let Some(target) = captured
                                .filter(|t| t.current(view) && !view.device_control_pending())
                            {
                                view.audition_sampler_drag(
                                    target.device,
                                    hex_session::service::SamplerDrag::parameter(
                                        None,
                                        parameter,
                                        event.value,
                                    ),
                                );
                            } else {
                                view.service.audition_sampler_edit(None);
                            }
                        }
                    }
                    cx.notify();
                },
            );
            self.device_panel.sampler_parameter.controls.insert(
                parameter,
                Control {
                    target,
                    bounds: (min, max),
                    gesture: None,
                    focus,
                    entity,
                    edit_state,
                    _subscription: subscription,
                },
            );
        }
        if let Some(control) = self
            .device_panel
            .sampler_parameter
            .controls
            .get_mut(&parameter)
        {
            control.target = target;
        }
        let pending = self
            .device_panel
            .sampler_parameter
            .pending
            .as_ref()
            .is_some_and(|p| {
                matches!(
                    p.target,
                    PendingTarget::Parameter(t)
                        if t.owner == owner && t.device == device.id() && t.parameter == parameter
                )
            });
        let generation = self.project_generation;
        let owner_entity = cx.entity().downgrade();
        let a11y_guard: std::rc::Rc<dyn Fn(&gpui::App) -> bool> = std::rc::Rc::new(move |app| {
            owner_entity
                .read_with(app, |view, _| {
                    view.project_generation == generation
                        && view
                            .state
                            .as_ref()
                            .is_some_and(|state| state.revision == revision)
                        && !view.device_control_pending()
                        && !view.sampler_parameter_pending()
                        && target.current(view)
                })
                .unwrap_or(false)
        });
        let availability = hex_widgets::ControlAvailability::for_edit(active, busy);
        let Some(control) = self.device_panel.sampler_parameter.controls.get(&parameter) else {
            return div().into_any_element();
        };
        let entity = control.entity.clone();
        entity.update(cx, |widget, cx| {
            if let Ok(a11y_value) = widget.accessibility_value(canonical) {
                widget.set_accessibility_binding(
                    gpui::AccessibilityBinding {
                        name: theme::text(parameter.label()),
                        revision,
                        value: a11y_value,
                        pending,
                        guard: a11y_guard,
                    },
                    cx,
                );
            }
            let _ = widget.set_external_value(value, cx);
            let _ = widget.set_inline_value_width(SAMPLER_INLINE_VALUE_WIDTH, cx);
            widget.set_availability(availability, cx);
        });
        if rotary {
            return root.child(entity).into_any_element();
        }
        let label = div()
            .h(gpui::px(16.))
            .text_size(gpui::px(10.))
            .line_height(gpui::px(16.))
            .child(theme::text(
                if parameter == SamplerParameter::ReleaseMs && !active {
                    "release off"
                } else {
                    parameter.label()
                },
            ));
        root.w(gpui::px(SAMPLER_INLINE_VALUE_WIDTH))
            .flex()
            .flex_col()
            .child(label)
            .child(div().w_full().h(gpui::px(16.)).child(entity))
            .into_any_element()
    }
}

pub(in crate::editor) fn sampler_config(
    parameter: SamplerParameter,
    min: f64,
    max: f64,
    value: f64,
    id: String,
    style: hex_widgets::ControlStyle,
) -> Result<NumericControlConfig, hex_widgets::NumericError> {
    let rotary = matches!(
        parameter,
        SamplerParameter::Gain | SamplerParameter::Transpose
    );
    let scale = if parameter == SamplerParameter::Gain {
        NumericScale::LinearAmplitudeDecibels
    } else if matches!(
        parameter,
        SamplerParameter::FilterCutoffHz | SamplerParameter::LfoRateHz
    ) {
        NumericScale::Logarithmic
    } else if min < 0.0 {
        NumericScale::Bipolar
    } else {
        NumericScale::Linear
    };
    let precision = if parameter.is_integer() {
        0
    } else if matches!(
        parameter,
        SamplerParameter::Gain
            | SamplerParameter::SustainPercent
            | SamplerParameter::FilterSustainPercent
    ) {
        1
    } else {
        2
    };
    let env_time = is_envelope_time_ms(parameter);
    NumericSpec::new(
        min,
        max,
        if matches!(
            parameter,
            SamplerParameter::EndFrame | SamplerParameter::LoopEndFrame
        ) {
            max
        } else {
            parameter.default_value()
        },
        scale,
        precision,
        if parameter == SamplerParameter::Gain {
            None
        } else {
            parameter.unit().map(Arc::<str>::from)
        },
    )
    .and_then(|spec| {
        if parameter.is_integer() {
            spec.with_integer_values()
        } else if parameter == SamplerParameter::Transpose {
            spec.with_keyboard_steps(1.0, 0.1)
        } else {
            Ok(spec)
        }
    })
    .map(|spec| {
        if parameter == SamplerParameter::SyncBeats {
            spec.with_codec(
                |v| {
                    if v == 0. {
                        theme::text("off").to_string()
                    } else {
                        format!("{v:.4}")
                            .trim_end_matches('0')
                            .trim_end_matches('.')
                            .to_owned()
                    }
                },
                |text| {
                    if text.trim().eq_ignore_ascii_case("off") {
                        Some(0.)
                    } else {
                        text.trim().parse().ok()
                    }
                },
            )
            .with_keyboard_stepper(|current, delta| Some((current + delta * 0.25).clamp(0., 64.)))
        } else if env_time {
            let log_span = (max + 1.0).ln();
            spec.with_contextual_codec(format_envelope_ms, parse_envelope_ms)
                .with_keyboard_stepper(move |current, delta| {
                    if log_span <= 0.0 {
                        return Some(current);
                    }
                    let norm = (current.max(0.0) + 1.0).ln() / log_span;
                    let next = ((norm + delta / 120.0).clamp(0.0, 1.0) * log_span).exp_m1();
                    Some(next.clamp(min, max))
                })
        } else if matches!(
            parameter,
            SamplerParameter::RootNote | SamplerParameter::SliceBaseNote
        ) {
            spec.with_codec(format_midi_note, parse_midi_note)
        } else if parameter == SamplerParameter::LoopEnabled {
            spec.with_codec(
                |value| theme::text(if value == 1.0 { "on" } else { "off" }).to_string(),
                |text| {
                    let text = text.trim();
                    if text.eq_ignore_ascii_case("on") || text == "1" {
                        Some(1.0)
                    } else if text.eq_ignore_ascii_case("off") || text == "0" {
                        Some(0.0)
                    } else {
                        None
                    }
                },
            )
        } else {
            spec
        }
    })
    .and_then(|spec| {
        NumericControlConfig::new(
            id,
            theme::text(parameter.label()),
            NumericControlKind::HorizontalSlider,
            spec,
            value,
            style,
        )
        .and_then(|config| {
            let config = config.with_presentation(if rotary {
                NumericControlPresentation::WideMicroDial
            } else {
                NumericControlPresentation::InlineValue
            });
            if env_time {
                config.with_stepper_value_drag()
            } else if parameter.is_envelope() {
                config.with_value_drag_steps(1.0, 0.1)
            } else {
                Ok(config)
            }
        })
    })
}
