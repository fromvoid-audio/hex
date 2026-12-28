//! Sampler controls use original-file frames and the same value laws as a track sampler.
//! A pad edit replaces its enclosing rack, never the track instrument.
use super::*;
use crate::editor::sampler_parameter::{SAMPLER_INLINE_VALUE_WIDTH, sampler_config};
use hex_devices::sampler::state::{AuthoredMode, SamplerState};
use hex_engine::SamplerParameter::{self, *};
use std::collections::BTreeMap;

/// Frozen preview custody for an in-flight Drum Rack pad sampler parameter edit.
/// Retires atomically on exact terminal arrival, refusal, or project replacement.
pub(in crate::editor) struct PendingDrumSampler {
    device: DeviceId,
    pad: NonZeroU64,
    parameter: SamplerParameter,
    value: f64,
    expected_state: NativeDeviceState,
    receipt: crate::editor::pending_edit::Receipt,
}

impl PendingDrumSampler {
    pub(super) fn new(
        device: DeviceId,
        pad: NonZeroU64,
        parameter: SamplerParameter,
        value: f64,
        expected_state: NativeDeviceState,
        generation: u64,
    ) -> Self {
        Self {
            device,
            pad,
            parameter,
            value,
            expected_state,
            receipt: crate::editor::pending_edit::Receipt::new(generation),
        }
    }

    pub(in crate::editor) fn matches(&self, request: &Request) -> bool {
        self.receipt.is_queued()
            && matches!(
                request,
                Request::Edit(cmd)
                    if matches!(
                        cmd.as_device(),
                        Some(hex_project::DeviceCommand::ReplaceDeviceStateWithIdentityReservation {
                            device,
                            expected_state,
                            ..
                        }) if *device == self.device && *expected_state == self.expected_state
                    )
            )
    }

    pub(in crate::editor) fn submitted(&mut self, pending_count: usize) {
        self.receipt.submitted(pending_count);
    }

    pub(in crate::editor) fn observe(
        &mut self,
        generation: u64,
        event: &hex_session::service::Event,
    ) -> bool {
        self.receipt
            .observe(generation, event.project_replaced, event.request_complete)
            != crate::editor::pending_edit::Disposition::Waiting
    }

    pub(super) fn value_for(&self, target: Target, parameter: SamplerParameter) -> Option<f64> {
        (self.device == target.device && self.pad == target.pad && self.parameter == parameter)
            .then_some(self.value)
    }
}

pub(in crate::editor::device_panel) struct Controls {
    pub(super) target: Target,
    pub(super) voice: std::rc::Rc<rack::PadEditor>,
    frames: u64,
    fields: BTreeMap<SamplerParameter, (Entity<NumericControl>, Subscription)>,
}

/// Unified display value for a Drum Rack pad sampler control and its waveform
/// overview: active pointer drag -> frozen pending receipt -> live numeric drag -> canonical.
pub(in crate::editor::device_panel) fn display_value(
    view: &EditorView,
    target: Target,
    child: &NativeDeviceState,
    parameter: SamplerParameter,
    cx: &gpui::App,
) -> Option<f64> {
    if let Some((_, value)) =
        sampler_overview::pad_preview(view, target).filter(|(p, _)| *p == parameter)
    {
        return Some(value);
    }
    if let Some(value) = view
        .pending_edits
        .pending_drum_sampler
        .as_ref()
        .and_then(|pending| pending.value_for(target, parameter))
    {
        return Some(value);
    }
    if let Some(controls) = view.device_panel.drum_sample.as_ref()
        && controls.target.same_pad(target)
        && let Some((entity, _)) = controls.fields.get(&parameter)
        && entity.read(cx).is_interacting()
    {
        return Some(entity.read(cx).value());
    }
    hex_engine::sampler_parameter_value_on_control(parameter, child).ok()
}

impl Target {
    pub(super) fn same_pad(self, other: Self) -> bool {
        self.generation == other.generation && self.device == other.device && self.pad == other.pad
    }
}

impl Controls {
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn attack_entity_id(&self) -> Option<gpui::EntityId> {
        self.fields.get(&AttackMs).map(|(e, _)| e.entity_id())
    }

    #[allow(clippy::too_many_arguments)]
    fn field(
        &mut self,
        cx: &mut Context<EditorView>,
        preview: Option<(SamplerParameter, f64)>,
        pending_value: Option<f64>,
        p: SamplerParameter,
        frames: u64,
        revision: u64,
        busy: bool,
        a11y_guard: std::rc::Rc<dyn Fn(&gpui::App) -> bool>,
    ) -> gpui::AnyElement {
        let target = self.target;
        let child = &self.voice.child;
        let Ok(canonical) = hex_engine::sampler_parameter_value_on_control(p, child) else {
            return chain_render::sampler::empty_field(p);
        };
        let active = hex_engine::sampler_parameter_active_on_control(p, child).unwrap_or(false);
        let id = format!(
            "drum-sampler-{}-{}-{}",
            target.device.value(),
            target.pad,
            p.key()
        );
        let rotary = matches!(p, Gain | Transpose);
        let mut cell = div()
            .flex()
            .flex_col()
            .items_center()
            .w(px(SAMPLER_INLINE_VALUE_WIDTH))
            .flex_shrink_0()
            .debug_selector(move || id.clone());
        let value = preview
            .filter(|(parameter, _)| *parameter == p)
            .map(|(_, v)| v)
            .or(pending_value)
            .unwrap_or(canonical);
        if let Some(options) = crate::editor::sampler_parameter::discrete_options(p) {
            let enabled = active && !busy;
            let index = (value.round().max(0.0) as usize).min(options.len().saturating_sub(1));
            let next_value = ((index + 1) % options.len()) as f64;
            let mut style = theme::action_style(&*cx);
            if crate::editor::sampler_parameter::discrete_highlighted(p, index) {
                style.background = theme::color_in(&*cx, theme::PaletteRole::Secondary);
                style.text = theme::readable_text(style.background, style.text);
            }
            let toggle_id = format!(
                "drum-sampler-{}-toggle-{}-{}",
                p.key(),
                target.device.value(),
                target.pad
            );
            let selector = format!("sampler-{}-toggle", p.key());
            let button = hex_widgets::toggle_action(theme::text(options[index]), style)
                .id(ElementId::Name(toggle_id.into()))
                .debug_selector(move || selector.clone())
                .w_full()
                .text_size(px(10.))
                .when(!active, |b| b.opacity(0.5))
                .when(!enabled, |b| b.cursor_default())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, _, window, cx| {
                        cx.stop_propagation();
                        window.prevent_default();
                        if enabled
                            && !view.device_control_pending()
                            && let Some(current_target) =
                                view.device_panel.drum_sample.as_ref().map(|c| c.target)
                        {
                            view.focus.focus(window);
                            current_target.submit(view, p, next_value, cx);
                            cx.notify();
                        }
                    }),
                );
            if p == LoopEnabled {
                return cell
                    .justify_center()
                    .h(px(32.))
                    .child(button.h(px(22.)))
                    .into_any_element();
            }
            return cell
                .h(px(32.))
                .child(
                    div()
                        .h(px(16.))
                        .text_size(px(10.))
                        .line_height(px(16.))
                        .child(theme::text(p.label())),
                )
                .child(button.h(px(16.)))
                .into_any_element();
        }
        if !rotary {
            let label = if p == ReleaseMs && !active {
                "release off"
            } else {
                p.label()
            };
            cell = cell.child(div().text_size(px(10.)).child(theme::text(label)));
        }
        let (min, mut max) = p.bounds();
        if p.is_source_frame() {
            max = match p {
                StartFrame | LoopStartFrame => frames.saturating_sub(1),
                _ => frames,
            } as f64;
            if max <= min {
                return cell
                    .child(theme::text(format!("{value:.0}")))
                    .into_any_element();
            }
        }
        if let std::collections::btree_map::Entry::Vacant(entry) = self.fields.entry(p) {
            let key = format!("pad-{}-{}-{}", target.device.value(), target.pad, p.key());
            let Ok(config) = sampler_config(p, min, max, value, key, theme::control_style(&*cx))
            else {
                return cell.child(theme::text("unavailable")).into_any_element();
            };
            let entity = cx.new(|cx| NumericControl::from_config(cx, config));
            let subscription = cx.subscribe(
                &entity,
                move |view, emitter, event: &NumericControlEvent, cx| {
                    let Some(current) = view
                        .device_panel
                        .drum_sample
                        .as_ref()
                        .filter(|c| {
                            c.fields
                                .get(&p)
                                .is_some_and(|(field, _)| field.entity_id() == emitter.entity_id())
                        })
                        .map(|c| c.target)
                    else {
                        return;
                    };
                    match event.phase {
                        NumericEventPhase::Commit => {
                            current.submit(view, p, event.value, cx);
                            view.finish_sampler_drag();
                        }
                        NumericEventPhase::Change
                            if current.sampler(view).is_some()
                                && !view.device_control_pending() =>
                        {
                            view.audition_sampler_drag(
                                current.device,
                                hex_session::service::SamplerDrag::parameter(
                                    Some(current.pad),
                                    p,
                                    event.value,
                                ),
                            );
                        }
                        NumericEventPhase::Cancel | NumericEventPhase::Change => {
                            view.service.audition_sampler_edit(None)
                        }
                        NumericEventPhase::Begin => {}
                    }
                    cx.notify();
                },
            );
            entry.insert((entity, subscription));
        }
        if let Some((entity, _)) = self.fields.get(&p) {
            entity.update(cx, |widget, cx| {
                if let Ok(a11y_value) = widget.accessibility_value(canonical) {
                    widget.set_accessibility_binding(
                        gpui::AccessibilityBinding {
                            name: theme::text(p.label()),
                            revision,
                            value: a11y_value,
                            pending: pending_value.is_some(),
                            guard: a11y_guard,
                        },
                        cx,
                    );
                }
                let _ = widget.set_external_value(value, cx);
                let _ = widget.set_inline_value_width(SAMPLER_INLINE_VALUE_WIDTH, cx);
                widget
                    .set_availability(hex_widgets::ControlAvailability::for_edit(active, busy), cx);
            });
            cell = cell.child(entity.clone());
        }
        cell.into_any_element()
    }
}

pub(super) fn render(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    target: Target,
    voice: &std::rc::Rc<rack::PadEditor>,
) -> Div {
    let child = &voice.child;
    let active = theme::ActiveTheme::get(cx);
    let body = crate::device_composition::body(active);
    if hex_engine::is_empty_sampler_state_on_control(child) {
        return body.child(chain_render::sampler::compose(
            chain_render::sampler::controls(
                chain_render::sampler::empty_field,
                chain_render::sampler::SamplerModeLayout::Classic,
                chain_render::sampler::SamplerTab::Main,
                active,
            ),
            div()
                .flex_1()
                .min_h_0()
                .bg(rgb(active.color(Role::WaveBackground))),
            None,
            String::new(),
            "",
        ));
    }
    let Ok(authored) = SamplerState::from_native(child) else {
        return body.child(theme::text("sampler state unavailable"));
    };
    let Some(state) = view.state.as_ref() else {
        return body;
    };
    let revision = state.revision;
    let Some(asset) = child.asset_references().first().and_then(|r| {
        state
            .project
            .assets()
            .find(|a| a.id().value() == r.asset.value())
    }) else {
        return body.child(theme::text("sample unavailable"));
    };
    let frames = asset.source_frames();
    let name = asset
        .path()
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mode = match authored.mode {
        AuthoredMode::Classic { .. } => "classic",
        AuthoredMode::OneShot { .. } => "one-shot",
        AuthoredMode::Slice { .. } => "slice",
    };
    let busy = view.device_control_pending();
    let overview = sampler_overview::render_pad(view, target, child, &name, authored.reverse, cx);
    let preview = sampler_overview::pad_preview(view, target);
    let pending_snapshot = view
        .pending_edits
        .pending_drum_sampler
        .as_ref()
        .filter(|p| p.device == target.device && p.pad == target.pad)
        .map(|p| (p.parameter, p.value));
    let generation = view.project_generation;
    let owner = cx.entity().downgrade();
    let a11y_guard: std::rc::Rc<dyn Fn(&gpui::App) -> bool> = std::rc::Rc::new(move |app| {
        owner
            .read_with(app, |view, _| {
                view.project_generation == generation
                    && view
                        .state
                        .as_ref()
                        .is_some_and(|state| state.revision == revision)
                    && !view.device_control_pending()
                    && view.pending_edits.pending_drum_sampler.is_none()
            })
            .unwrap_or(false)
    });
    let tab = view
        .device_panel
        .sampler_tabs
        .get(&target.device)
        .copied()
        .unwrap_or_default();
    let mode_layout = match &authored.mode {
        AuthoredMode::Classic { .. } => chain_render::sampler::SamplerModeLayout::Classic,
        AuthoredMode::OneShot { .. } => chain_render::sampler::SamplerModeLayout::OneShot,
        AuthoredMode::Slice { starts, .. } => chain_render::sampler::SamplerModeLayout::Slice {
            count: starts.len(),
        },
    };
    let tabs = chain_render::sampler::tab_bar(target.device, tab, cx);
    let controls = view
        .device_panel
        .drum_sample
        .get_or_insert_with(|| Controls {
            target,
            voice: std::rc::Rc::clone(voice),
            frames,
            fields: BTreeMap::new(),
        });
    if !controls.target.same_pad(target) || controls.frames != frames {
        view.service.audition_sampler_edit(None);
        controls.fields.clear();
        controls.frames = frames;
    }
    controls.target = target;
    controls.voice = std::rc::Rc::clone(voice);
    let fields = chain_render::sampler::controls(
        |p| {
            let pending_val = pending_snapshot
                .filter(|(param, _)| *param == p)
                .map(|(_, v)| v);
            controls.field(
                cx,
                preview,
                pending_val,
                p,
                frames,
                revision,
                busy,
                a11y_guard.clone(),
            )
        },
        mode_layout,
        tab,
        active,
    );
    let direction = if authored.reverse {
        "reverse"
    } else {
        "forward"
    };
    let voice_info = format!(
        "pad {} · {direction} · root {}",
        super::super::note_name(target.receive_note),
        super::super::note_name(authored.root_note)
    );
    body.child(chain_render::sampler::compose(
        fields,
        overview,
        Some(tabs),
        voice_info,
        mode,
    ))
}
