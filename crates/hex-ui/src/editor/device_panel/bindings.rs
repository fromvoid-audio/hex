//! Persistent host bindings shared by specialized and descriptor-driven panels.
//! Session gestures, canonical edits and app lifecycle remain with their owners.
use super::super::{
    EditorMode, device_action_owner::device_in_panel,
    native_automation_recording::automation_target,
};
use super::gesture_adapter::{
    NumericGestureLease, dispatch_bound_numeric_gesture, owns_native_automation,
    owns_numeric_gesture,
};
use super::*;
use std::{cell::Cell, rc::Rc};

mod controls;
pub(super) use controls::{cancel_control, fence_finished_delivery};
use controls::{create_parameter_control, unsupported_parameter};
pub(super) struct BindingPolicy {
    pub(super) tab_navigation: bool,
    pub(super) toggle_appearance: ToggleAppearance,
    pub(super) choice_order: Option<Vec<u32>>,
}

pub(super) type BindingPolicyFactory = fn(
    &EditorView,
    ParameterKey,
    DeviceControlIdentity,
    ParameterDescriptor,
    ControlPresentation,
    ControlText,
) -> BindingPolicy;
#[derive(Clone)]
pub(super) struct BindingPresentation {
    pub(super) kind: ControlPresentation,
    pub(super) text: ControlText,
    pub(super) label_override: Option<gpui::SharedString>,
    pub(super) policy: BindingPolicyFactory,
    pub(super) compact_toggle_width: f32,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct CapturedBinding {
    pub(super) pad: Option<drum_panel::voice::Address>,
    generation: u64,
    owner: Option<DevicePanelOwner>,
    key: ParameterKey,
    identity: DeviceControlIdentity,
    descriptor: ParameterDescriptor,
    package_sha256: Option<[u8; 32]>,
}

fn device_package_sha256(state: &NativeDeviceState) -> Option<[u8; 32]> {
    hex_lattice_contract::package_abi::PackageIdentityEnvelope::decode_with_raw_state(
        state.payload(),
    )
    .ok()
    .map(|(env, _)| env.package_sha256)
}

fn current_device_package_sha256(
    view: &EditorView,
    key: ParameterKey,
    identity: DeviceControlIdentity,
) -> Option<[u8; 32]> {
    let state = view.state.as_ref()?;
    let device = view
        .device_panel
        .owner
        .and_then(|owner| device_in_panel(owner, &state.project, key.device, identity.class))?;
    device_package_sha256(device.state())
}

impl CapturedBinding {
    pub(super) fn capture(
        view: &EditorView,
        key: ParameterKey,
        identity: DeviceControlIdentity,
        descriptor: ParameterDescriptor,
    ) -> Self {
        Self {
            pad: drum_panel::voice::address(view, key.device),
            generation: view.project_generation,
            owner: view.device_panel.owner,
            key,
            identity,
            descriptor,
            package_sha256: current_device_package_sha256(view, key, identity),
        }
    }

    /// A set of separately positioned buttons can share one choice lane.
    pub(super) fn commit_choice(
        self,
        view: &mut EditorView,
        choice: u32,
        cx: &mut Context<EditorView>,
    ) {
        let value = ParameterValue::Choice(choice);
        if !self.current(view, true)
            || self.descriptor.validate(value).is_err()
            || !finalize_controls(view, cx)
        {
            cx.notify();
            return;
        }
        if let Some(pad) = self.pad {
            pad.change(view, self.key, value, NumericEventPhase::Commit, cx);
        } else {
            view.remember_automation_parameter(
                self.key.device,
                automation_target(self.key.parameter),
            );
            controls::apply_discrete_parameter(view, self.key, value);
        }
        cx.notify();
    }

    fn accepts_event(self, view: &EditorView, require_enabled: bool) -> bool {
        self.current(view, require_enabled)
            && (!require_enabled
                || view
                    .device_panel
                    .views
                    .get(&self.key.device)
                    .and_then(|(_, _, result)| result.as_ref().ok())
                    .is_none_or(|metadata| {
                        utility_panel::Modes::for_panel(view, self.key.device, metadata)
                            .allows(self.key.parameter)
                    }))
    }
    pub(super) fn current(self, view: &EditorView, require_enabled: bool) -> bool {
        if self.generation != view.project_generation || self.owner != view.device_panel.owner {
            return false;
        }
        if let Some(pad) = self.pad {
            return pad.current(view, self.key.device)
                && drum_panel::voice::model(view, self.key.device)
                    .is_some_and(|model| model.state().type_id() == self.identity.type_id);
        }
        let Some(state) = view.state.as_ref() else {
            return false;
        };
        let Some(device) = self.owner.and_then(|owner| {
            device_in_panel(owner, &state.project, self.key.device, self.identity.class)
        }) else {
            return false;
        };
        if device.state().type_id() != self.identity.type_id {
            return false;
        }
        if device_package_sha256(device.state()) != self.package_sha256 {
            return false;
        }
        // Reserved trims are owned by the host and are absent from the
        // provider descriptor inventory.
        let kind = automation_target(self.key.parameter);
        if matches!(
            kind,
            hex_lattice_contract::DeviceAutomationTarget::HostInputGain
                | hex_lattice_contract::DeviceAutomationTarget::HostOutputGain
        ) {
            return hex_engine::native_parameter_input_target(
                &state.project,
                self.key.device,
                kind,
            )
            .is_ok();
        }
        if let Some((class, cached_state, cached_view)) =
            view.device_panel.views.get(&self.key.device)
            && *class == self.identity.class
            && cached_state == device.state()
        {
            return cached_view.as_ref().ok().is_some_and(|metadata| {
                metadata.parameters.iter().any(|parameter| {
                    parameter.descriptor == self.descriptor
                        && (!require_enabled || parameter.enabled)
                })
            });
        }
        hex_engine::native_device_view_for_class(self.identity.class, device.state()).is_ok_and(
            |metadata| {
                metadata.parameters.iter().any(|parameter| {
                    parameter.descriptor == self.descriptor
                        && (!require_enabled || parameter.enabled)
                })
            },
        )
    }
}

/// Route a graph shortcut through its mounted choice control's binding.
pub(super) fn set_graph_choice(
    view: &mut EditorView,
    key: ParameterKey,
    choice: u32,
    graph: gpui::EntityId,
    cx: &mut Context<EditorView>,
) {
    let Some(ParameterControl::Choice {
        entity,
        binding,
        values,
        ..
    }) = view.device_panel.controls.get(&key)
    else {
        return;
    };
    let binding = *binding;
    if !binding.accepts_event(view, true)
        || !values.contains(&choice)
        || values.get(entity.read(cx).selected()) == Some(&choice)
        || view.device_panel.gesture.snapshot().is_some()
        || !finalize_controls_except_graph(view, cx, graph)
    {
        return;
    }
    let value = ParameterValue::Choice(choice);
    if let Some(pad) = binding.pad {
        pad.change(view, key, value, NumericEventPhase::Commit, cx);
    } else {
        view.remember_automation_parameter(key.device, automation_target(key.parameter));
        controls::apply_discrete_parameter(view, key, value);
        cx.notify();
    }
}

pub(super) enum ParameterControl {
    Float {
        lease: NumericGestureLease,
        delivery_fence: Rc<Cell<u64>>,
        entity: Entity<NumericControl>,
        _subscription: Subscription,
        binding: CapturedBinding,
        tab_navigation: bool,
    },
    Bool {
        entity: Entity<Toggle>,
        _subscription: Subscription,
        binding: CapturedBinding,
        tab_navigation: bool,
    },
    Choice {
        entity: Entity<Selector>,
        _subscription: Subscription,
        binding: CapturedBinding,
        tab_navigation: bool,
        values: Vec<u32>,
    },
}

pub(super) fn parameter_control_matches_identity(
    control: &ParameterControl,
    identity: DeviceControlIdentity,
) -> bool {
    let binding = control.binding();
    binding.identity.class == identity.class && binding.identity.type_id == identity.type_id
}

impl ParameterControl {
    pub(super) fn metadata(
        &self,
    ) -> (
        NativeDeviceClass,
        hex_lattice_contract::DeviceTypeId,
        ParameterDescriptor,
    ) {
        let binding = self.binding();
        (
            binding.identity.class,
            binding.identity.type_id,
            binding.descriptor,
        )
    }
    pub(super) fn binding(&self) -> CapturedBinding {
        match self {
            Self::Float { binding, .. }
            | Self::Bool { binding, .. }
            | Self::Choice { binding, .. } => *binding,
        }
    }
}

fn parameter_style(
    theme: impl theme::ThemeSource,
    presentation: ControlPresentation,
) -> ControlStyle {
    theme::device_style(
        theme,
        match presentation {
            ControlPresentation::GraphicDial => theme::DeviceStyleRole::GraphicDial,
            ControlPresentation::GraphValue => theme::DeviceStyleRole::GraphValue,
            ControlPresentation::InlineValue => theme::DeviceStyleRole::Readout,
            _ => theme::DeviceStyleRole::Control,
        },
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ControlPresentation {
    Standard,
    CompactDial,
    GroupedDial(DialLayout),
    CenteredCompactDial,
    GraphicDial,
    MicroDial,
    WideMicroDial,
    FilledSlider,
    BipolarSlider,
    FilledVerticalSlider,
    InlineValue,
    GraphValue,
    MeterFader,
    ChoiceDial,
    CompactButton,
    /// Integer-valued positions in a continuous automation lane.
    ScalarButton,
    ScalarSelector(&'static [&'static str]),
    CompactSelector,
    CompactConfirmSelector,
    CompactWideSelector,
    CompactSegments {
        columns: usize,
    },
    WideSegments {
        columns: usize,
    },
}

// The binding and automation target retain their canonical descriptor. Only
// the widget and its accessibility readout use the discrete interpretation.
impl ControlPresentation {
    fn widget(self) -> Self {
        match self {
            Self::ScalarButton => Self::CompactButton,
            Self::ScalarSelector(_) => Self::CompactSelector,
            other => other,
        }
    }

    fn widget_kind(self, kind: ParameterKind) -> ParameterKind {
        match self {
            Self::ScalarButton => ParameterKind::Bool,
            Self::ScalarSelector(labels) => ParameterKind::Choice { labels },
            _ => kind,
        }
    }

    fn widget_value(self, value: ParameterValue) -> ParameterValue {
        match (self, value) {
            (Self::ScalarButton, ParameterValue::Float(v)) => ParameterValue::Bool(v >= 0.5),
            (Self::ScalarSelector(_), ParameterValue::Float(v)) => {
                ParameterValue::Choice(v.round() as u32)
            }
            _ => value,
        }
    }

    fn authored(self, value: ParameterValue) -> ParameterValue {
        match (self, value) {
            (Self::ScalarButton, ParameterValue::Bool(v)) => ParameterValue::Float(f32::from(v)),
            (Self::ScalarSelector(_), ParameterValue::Choice(v)) => ParameterValue::Float(v as f32),
            _ => value,
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct ControlText {
    pub(super) label: Option<&'static str>,
    pub(super) codec: Option<numeric_display::NumericDisplayCodec>,
}

pub(crate) fn effective_parameter_value(
    view: &mut EditorView,
    key: ParameterKey,
    canonical_value: ParameterValue,
) -> ParameterValue {
    drum_panel::voice::draft(view, key)
        .or_else(|| parameter_display_override(view, key))
        .or_else(|| view.device_panel.playback_values.native(key))
        .unwrap_or(canonical_value)
}

/// The in-flight gesture value, else the admitted manual value awaiting its
/// barrier. Bound controls and automation lanes share this display source.
pub(crate) fn parameter_display_override(
    view: &mut EditorView,
    key: ParameterKey,
) -> Option<ParameterValue> {
    let pending_value = view.device_panel.pending_values.get(&key).copied();
    if pending_value.is_some()
        && view.worker_requests_pending == 0
        && view.pending_requests.is_empty()
        && view.device_panel.gesture_barriers.is_empty()
        && view.device_panel.gesture.snapshot().is_none()
    {
        view.device_panel.pending_values.remove(&key);
    }
    current_override(view, key)
}

pub(super) fn current_override(view: &EditorView, key: ParameterKey) -> Option<ParameterValue> {
    if let Some(value) = view
        .recording
        .native_automation
        .value(GestureTarget::DeviceParameter {
            device: key.device,
            parameter: key.parameter,
        })
    {
        return Some(value);
    }
    let gesture_value =
        view.device_panel
            .gesture
            .snapshot()
            .and_then(|snapshot| match snapshot.target {
                GestureTarget::DeviceParameterSnapshot { device }
                    if device == key.device
                        && snapshot.key.generation == view.project_generation =>
                {
                    snapshot.parameters.and_then(|parameters| {
                        parameters
                            .entries()
                            .iter()
                            .find(|(id, _)| *id == key.parameter)
                            .map(|(_, value)| *value)
                    })
                }
                GestureTarget::DeviceParameter { device, parameter }
                    if device == key.device && parameter == key.parameter =>
                {
                    Some(snapshot.value)
                }
                GestureTarget::PadFilter { .. }
                    if drum_panel::voice::address(view, key.device)
                        .is_some_and(|a| a.filter_target() == snapshot.target) =>
                {
                    use hex_devices::filter::parameter::{CUTOFF, RESONANCE};
                    match key.parameter {
                        CUTOFF => Some(snapshot.value),
                        RESONANCE => snapshot.secondary_value,
                        _ => None,
                    }
                }
                GestureTarget::DeviceParameterPair { device, first, .. }
                    if device == key.device && first == key.parameter =>
                {
                    Some(snapshot.value)
                }
                GestureTarget::DeviceParameterPair { device, second, .. }
                    if device == key.device && second == key.parameter =>
                {
                    snapshot.secondary_value
                }
                _ => None,
            });
    gesture_value.or_else(|| view.device_panel.pending_values.get(&key).copied())
}

pub(super) fn render_parameter(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    identity: DeviceControlIdentity,
    parameter: &NativeDeviceParameterView,
    rendering: BindingPresentation,
) -> Div {
    let configuration = rendering.clone();
    let BindingPresentation {
        kind: presentation,
        text: _,
        label_override: _,
        policy: _,
        compact_toggle_width,
    } = rendering;

    let key = ParameterKey {
        device,
        parameter: parameter.descriptor.id,
    };
    let automation_state = super::automation_tint::state(
        view,
        super::automation_tint::native_device(view, device, identity.class),
        automation_target(key.parameter),
        None,
    );
    let active_theme = theme::ActiveTheme::get(cx);
    let style = super::automation_tint::style(
        active_theme,
        parameter_style(active_theme, presentation),
        automation_state,
    );
    let descriptor = parameter.descriptor;
    let target = automation_target(key.parameter);
    let value = if target.is_host_gain() {
        parameter_display_override(view, key)
            .or_else(|| {
                let owner = view.device_panel.owner?;
                view.device_panel
                    .playback_values
                    .trim(owner, key, identity, target)
            })
            .unwrap_or(parameter.value)
    } else {
        effective_parameter_value(view, key, parameter.value)
    };
    let enabled = parameter.enabled;
    let compatible = matches!(
        (descriptor.kind, value),
        (ParameterKind::Float { .. }, ParameterValue::Float(_))
            | (ParameterKind::Bool, ParameterValue::Bool(_))
            | (ParameterKind::Choice { .. }, ParameterValue::Choice(_))
    );
    if !compatible {
        if let Some(mut control) = view.device_panel.controls.remove(&key) {
            cancel_control(view, cx, key, &mut control);
        }
        return unsupported_parameter(active_theme, descriptor.label.as_str());
    }
    let pad = drum_panel::voice::address(view, device);
    let current_package_sha256 = current_device_package_sha256(view, key, identity);
    let matching = view.device_panel.controls.get(&key).is_some_and(|control| {
        let binding = control.binding();
        binding.pad == pad
            && binding.generation == view.project_generation
            && binding.owner == view.device_panel.owner
            && binding.identity.class == identity.class
            && binding.identity.type_id == identity.type_id
            && binding.descriptor == descriptor
            && binding.package_sha256 == current_package_sha256
    });
    if !matching {
        if let Some(mut old) = view.device_panel.controls.remove(&key) {
            cancel_control(view, cx, key, &mut old);
        }
        if create_parameter_control(view, cx, key, identity, parameter, configuration).is_none() {
            return unsupported_parameter(active_theme, descriptor.label.as_str());
        }
    }
    let tab_navigation = match view.device_panel.controls.get(&key) {
        Some(
            ParameterControl::Float { tab_navigation, .. }
            | ParameterControl::Bool { tab_navigation, .. }
            | ParameterControl::Choice { tab_navigation, .. },
        ) => *tab_navigation,
        None => false,
    };
    // Semantic queries describe acknowledged canonical values, not effective painted drafts.
    let revision = view.state.as_ref().map_or(0, |state| state.revision);
    let generation = view.project_generation;
    let owner = cx.entity().downgrade();
    let pending = view.device_control_pending()
        || view.device_panel.gesture.snapshot().is_some()
        || !view.device_panel.gesture_barriers.is_empty()
        || view.device_panel.pending_values.contains_key(&key);
    let guard: std::rc::Rc<dyn Fn(&gpui::App) -> bool> = std::rc::Rc::new(move |app| {
        owner
            .read_with(app, |view, _| {
                view.project_generation == generation
                    && view
                        .state
                        .as_ref()
                        .is_some_and(|state| state.revision == revision)
                    && !view.device_control_pending()
                    && view.device_panel.gesture.snapshot().is_none()
                    && view.device_panel.gesture_barriers.is_empty()
                    && !view.device_panel.pending_values.contains_key(&key)
                    && view.device_panel.controls.contains_key(&key)
            })
            .unwrap_or(false)
    });
    let widget_kind = presentation.widget_kind(descriptor.kind);
    let canonical_value = presentation.widget_value(parameter.value);
    let value = presentation.widget_value(value);
    let presentation = presentation.widget();
    let rendered = match view.device_panel.controls.get(&key) {
        Some(ParameterControl::Float { entity, .. }) => {
            if let ParameterValue::Float(value) = value {
                entity.update(cx, |control, cx| {
                    let _ = control.set_external_style(style, cx);
                    if let ParameterValue::Float(canonical) = canonical_value
                        && let Ok(value) = control.accessibility_value(f64::from(canonical))
                    {
                        control.set_accessibility_binding(
                            gpui::AccessibilityBinding {
                                name: theme::text(descriptor.label),
                                revision,
                                value,
                                pending,
                                guard: guard.clone(),
                            },
                            cx,
                        );
                    }
                    control.set_enabled(enabled, cx);
                    control.set_tab_navigation(tab_navigation, cx);
                    let _ = control.set_external_value(f64::from(value), cx);
                });
            } else {
                entity.update(cx, |control, cx| {
                    let _ = control.set_external_style(style, cx);
                    if let ParameterValue::Float(canonical) = canonical_value
                        && let Ok(value) = control.accessibility_value(f64::from(canonical))
                    {
                        control.set_accessibility_binding(
                            gpui::AccessibilityBinding {
                                name: theme::text(descriptor.label),
                                revision,
                                value,
                                pending,
                                guard: guard.clone(),
                            },
                            cx,
                        );
                    }
                    control.set_enabled(enabled, cx);
                    control.set_tab_navigation(tab_navigation, cx);
                });
            }
            let (width, height) = match presentation {
                ControlPresentation::GroupedDial(_) => (44.0, 87.0),
                ControlPresentation::GraphicDial => (
                    hex_widgets::GRAPHIC_DIAL_WIDTH,
                    hex_widgets::GRAPHIC_DIAL_HEIGHT,
                ),
                ControlPresentation::CompactDial | ControlPresentation::CenteredCompactDial => (
                    hex_widgets::COMPACT_DIAL_WIDTH,
                    hex_widgets::COMPACT_DIAL_HEIGHT,
                ),
                ControlPresentation::MicroDial => (
                    hex_widgets::MICRO_DIAL_WIDTH,
                    hex_widgets::MICRO_DIAL_HEIGHT,
                ),
                ControlPresentation::WideMicroDial => (
                    hex_widgets::WIDE_MICRO_DIAL_WIDTH,
                    hex_widgets::MICRO_DIAL_HEIGHT,
                ),
                ControlPresentation::InlineValue | ControlPresentation::GraphValue => (
                    hex_widgets::INLINE_VALUE_WIDTH,
                    hex_widgets::INLINE_VALUE_HEIGHT,
                ),
                ControlPresentation::MeterFader => (60.0, 154.0),
                ControlPresentation::FilledSlider | ControlPresentation::BipolarSlider => {
                    (60.0, 18.0)
                }
                ControlPresentation::FilledVerticalSlider => (12.0, 32.0),
                _ => (136.0, 26.0),
            };
            div().w(px(width)).h(px(height)).child(entity.clone())
        }
        Some(ParameterControl::Bool { entity, .. }) => {
            if let ParameterValue::Bool(value) = value {
                entity.update(cx, |control, cx| {
                    let _ = control.set_external_style(style, cx);
                    if let ParameterValue::Bool(canonical) = canonical_value {
                        control.set_accessibility_binding(
                            gpui::AccessibilityBinding {
                                name: theme::text(descriptor.label),
                                revision,
                                value: gpui::AccessibilityValue::Toggle(canonical),
                                pending,
                                guard: guard.clone(),
                            },
                            cx,
                        );
                    }
                    control.set_enabled(enabled, cx);
                    control.set_tab_navigation(tab_navigation, cx);
                    control.set_checked(value, cx);
                });
            } else {
                entity.update(cx, |control, cx| {
                    let _ = control.set_external_style(style, cx);
                    if let ParameterValue::Bool(canonical) = canonical_value {
                        control.set_accessibility_binding(
                            gpui::AccessibilityBinding {
                                name: theme::text(descriptor.label),
                                revision,
                                value: gpui::AccessibilityValue::Toggle(canonical),
                                pending,
                                guard: guard.clone(),
                            },
                            cx,
                        );
                    }
                    control.set_enabled(enabled, cx);
                    control.set_tab_navigation(tab_navigation, cx);
                });
            }
            let (width, height) = if presentation == ControlPresentation::CompactButton {
                (compact_toggle_width, 14.0)
            } else {
                (136.0, 22.0)
            };
            div().w(px(width)).h(px(height)).child(entity.clone())
        }
        Some(ParameterControl::Choice { entity, values, .. }) => {
            if let ParameterValue::Choice(value) = value {
                entity.update(cx, |control, cx| {
                    let _ = control.set_external_style(style, cx);
                    if let (ParameterValue::Choice(canonical), ParameterKind::Choice { labels }) =
                        (canonical_value, widget_kind)
                    {
                        control.set_accessibility_binding(
                            gpui::AccessibilityBinding {
                                name: theme::text(descriptor.label),
                                revision,
                                value: gpui::AccessibilityValue::Choice {
                                    selected: canonical as usize,
                                    options: labels.iter().map(theme::text).collect(),
                                },
                                pending,
                                guard: guard.clone(),
                            },
                            cx,
                        );
                    }
                    control.set_enabled(enabled, cx);
                    control.set_tab_navigation(tab_navigation, cx);
                    control.set_confirm_on_enter(
                        presentation == ControlPresentation::CompactConfirmSelector,
                        cx,
                    );
                    if let Some(index) = values.iter().position(|candidate| *candidate == value) {
                        let _ = control.set_selected(index, cx);
                    }
                });
            } else {
                entity.update(cx, |control, cx| {
                    let _ = control.set_external_style(style, cx);
                    if let (ParameterValue::Choice(canonical), ParameterKind::Choice { labels }) =
                        (canonical_value, widget_kind)
                    {
                        control.set_accessibility_binding(
                            gpui::AccessibilityBinding {
                                name: theme::text(descriptor.label),
                                revision,
                                value: gpui::AccessibilityValue::Choice {
                                    selected: canonical as usize,
                                    options: labels.iter().map(theme::text).collect(),
                                },
                                pending,
                                guard: guard.clone(),
                            },
                            cx,
                        );
                    }
                    control.set_enabled(enabled, cx);
                    control.set_tab_navigation(tab_navigation, cx);
                    control.set_confirm_on_enter(
                        presentation == ControlPresentation::CompactConfirmSelector,
                        cx,
                    );
                });
            }
            let (width, height) = match presentation {
                ControlPresentation::ChoiceDial => (64.0, 52.0),
                ControlPresentation::CompactSelector
                | ControlPresentation::CompactConfirmSelector => (64.0, 14.0),
                ControlPresentation::CompactWideSelector => (120.0, 14.0),
                ControlPresentation::CompactSegments { columns }
                | ControlPresentation::WideSegments { columns } => {
                    let width = if matches!(presentation, ControlPresentation::WideSegments { .. })
                    {
                        236.0
                    } else {
                        64.0
                    };
                    (
                        width,
                        values.len().div_ceil(columns.max(1)) as f32 * 16.0 - 2.0,
                    )
                }
                _ => (136.0, 22.0),
            };
            div().w(px(width)).h(px(height)).child(entity.clone())
        }
        None => unsupported_parameter(active_theme, descriptor.label.as_str()),
    };
    if pad.is_some() {
        return rendered;
    }
    let pointer_binding = CapturedBinding {
        pad,
        generation,
        owner: view.device_panel.owner,
        key,
        identity,
        descriptor,
        package_sha256: current_package_sha256,
    };
    parameter_pointer_target(
        super::automation_tint::mark(active_theme, rendered, automation_state),
        pointer_binding,
        revision,
        enabled,
        None,
        cx,
    )
}

pub(super) fn parameter_pointer_target(
    element: Div,
    pointer_binding: CapturedBinding,
    revision: u64,
    enabled: bool,
    label_focus: Option<gpui::FocusHandle>,
    cx: &mut Context<EditorView>,
) -> Div {
    let key = pointer_binding.key;
    element.capture_any_mouse_down(cx.listener(
        move |view, event: &gpui::MouseDownEvent, window, cx| {
            let left = event.button == gpui::MouseButton::Left;
            if (!left && event.button != gpui::MouseButton::Right)
                || (left && !enabled)
                || view
                    .state
                    .as_ref()
                    .is_none_or(|state| state.revision != revision)
                || !pointer_binding.accepts_event(view, left)
            {
                return;
            }
            let target = automation_target(key.parameter);
            if left {
                if let Some(focus) = &label_focus {
                    focus.focus(window);
                    cx.stop_propagation();
                }
                view.map_native_knob(match view.device_panel.controls.get(&key) {
                    Some(ParameterControl::Float { entity, .. }) => Some(entity.downgrade()),
                    _ => None,
                });
                // This press selects view state before the child decides
                // whether a value-edit gesture has actually begun.
                if view.remember_automation_parameter(key.device, target) {
                    if view.tracks.automation_view.enabled && view.mode == EditorMode::Arrangement {
                        view.tracks.scroll.remeasure();
                    }
                    cx.notify();
                }
            } else if view.open_parameter_automation_menu(
                event.position,
                key.device,
                target,
                window,
                cx,
            ) {
                cx.stop_propagation();
            }
        },
    ))
}
