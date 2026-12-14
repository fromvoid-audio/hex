//! Sampler inline parameter numeric widget construction and event dispatch.
use super::*;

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
            Err(error) => {
                return div()
                    .child(theme::text(error.to_string()))
                    .into_any_element();
            }
        };
        let Some(state) = self.state.as_ref() else {
            return div().into_any_element();
        };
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
                return div()
                    .child(theme::text("source frame bounds unavailable"))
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
                return div()
                    .w_full()
                    .min_w_0()
                    .h(gpui::px(26.0))
                    .child(theme::text(format!(
                        "{} {value:.0} frames",
                        parameter.label()
                    )))
                    .into_any_element();
            }
        }
        let target = Target::new(
            self.project_generation,
            state.revision,
            owner,
            device.id(),
            parameter,
        );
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
                    return div()
                        .child(theme::text("sampler control unavailable"))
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
                    let captured = match event.phase {
                        NumericEventPhase::Begin => {
                            control.gesture = Some(control.target);
                            None
                        }
                        NumericEventPhase::Cancel => {
                            control.gesture = None;
                            None
                        }
                        NumericEventPhase::Commit => {
                            control.gesture.take().or(Some(control.target))
                        }
                        NumericEventPhase::Change => None,
                    };
                    if let Some(captured) = captured {
                        view.submit_sampler_parameter(captured, event.value);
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
        let active = hex_engine::sampler_parameter_active_on_control(parameter, device.state())
            .unwrap_or(false)
            && self.tracks.gain_lane.draft.is_none()
            && !self.tracks.gain_lane.numeric_draft_active();
        let busy = self.edit_pending();
        let availability = hex_widgets::ControlAvailability::for_edit(active, busy);
        let Some(control) = self.device_panel.sampler_parameter.controls.get(&parameter) else {
            return div().into_any_element();
        };
        let entity = control.entity.clone();
        entity.update(cx, |widget, cx| {
            let _ = widget.set_external_value(value, cx);
            let _ = widget.set_inline_value_width(SAMPLER_INLINE_VALUE_WIDTH, cx);
            widget.set_availability(availability, cx);
        });
        let root = div()
            .id((
                match parameter {
                    SamplerParameter::AttackMs => "sampler-attack-control",
                    SamplerParameter::DecayMs => "sampler-decay-control",
                    SamplerParameter::SustainPercent => "sampler-sustain-control",
                    SamplerParameter::ReleaseMs => "sampler-release-control",
                    SamplerParameter::Gain => "sampler-gain-control",
                    SamplerParameter::Pan => "sampler-pan-control",
                    SamplerParameter::Transpose => "sampler-pitch-control",
                    SamplerParameter::DetuneCents => "sampler-detune-control",
                    SamplerParameter::RootNote => "sampler-root-note-control",
                    SamplerParameter::VelocityAmount => "sampler-velocity-control",
                    SamplerParameter::Voices => "sampler-voices-control",
                    SamplerParameter::Mode => "sampler-mode-control",
                    SamplerParameter::Gate => "sampler-gate-control",
                    SamplerParameter::Reverse => "sampler-reverse-control",
                    SamplerParameter::StartFrame => "sampler-start-control",
                    SamplerParameter::EndFrame => "sampler-end-control",
                    SamplerParameter::LoopEnabled => "sampler-loop-control",
                    SamplerParameter::LoopStartFrame => "sampler-loop-start-control",
                    SamplerParameter::LoopEndFrame => "sampler-loop-end-control",
                    SamplerParameter::LoopCrossfadeMs => "sampler-loop-crossfade-control",
                    SamplerParameter::SliceBaseNote => "sampler-slice-base-note-control",
                },
                device.id().value(),
            ))
            .debug_selector(move || format!("sampler-{}-control", parameter.key()))
            .flex_shrink_0();
        if rotary {
            return root.child(entity).into_any_element();
        }
        let label = if parameter == SamplerParameter::LoopEnabled {
            let enabled = active && !busy;
            let mut style = theme::action_style(&*cx);
            if value == 1. {
                style.background = theme::color_in(&*cx, theme::PaletteRole::Secondary);
                style.text = theme::readable_text(style.background, style.text);
            }
            hex_widgets::toggle_action(theme::text("loop"), style)
                .id(("sampler-loop-toggle", device.id().value()))
                .debug_selector(|| "sampler-loop-toggle".into())
                .w_full()
                .h(gpui::px(16.))
                .text_size(gpui::px(10.))
                .when(!enabled, |b| b.opacity(0.5).cursor_default())
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |view, _, window, cx| {
                        cx.stop_propagation();
                        window.prevent_default();
                        if enabled && target.current(view) && !view.edit_pending() {
                            view.focus.focus(window);
                            view.submit_sampler_parameter(target, 1. - value);
                            cx.notify();
                        }
                    }),
                )
                .into_any_element()
        } else {
            div()
                .h(gpui::px(16.))
                .text_size(gpui::px(10.))
                .line_height(gpui::px(16.))
                .child(theme::text(
                    if parameter == SamplerParameter::ReleaseMs && !active {
                        "release off"
                    } else {
                        parameter.label()
                    },
                ))
                .into_any_element()
        };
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
        if min < 0.0 {
            NumericScale::Bipolar
        } else {
            NumericScale::Linear
        },
        if parameter.is_integer() {
            0
        } else if parameter.is_envelope() {
            6
        } else {
            2
        },
        parameter.unit().map(Arc::<str>::from),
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
        if parameter == SamplerParameter::LoopEnabled {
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
            if parameter.is_envelope() {
                config.with_value_drag_steps(1.0, 0.1)
            } else {
                Ok(config)
            }
        })
    })
}
