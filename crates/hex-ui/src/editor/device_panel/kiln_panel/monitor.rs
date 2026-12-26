//! Solo and Delta are four mutually exclusive taps on the original monitor lane.
use super::super::{automation_tint, bindings};
use super::*;
use hex_widgets::{Toggle, ToggleAppearance, ToggleChanged, ToggleConfig};

pub(super) struct Button {
    entity: gpui::Entity<Toggle>,
    _subscription: gpui::Subscription,
}

pub(super) fn buttons(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    model: &NativeDeviceView,
    selected: Option<ParameterValue>,
    single: bool,
) -> [Div; 4] {
    let parameter = ParameterId::from_static(2);
    let Some(row) = model
        .parameters
        .iter()
        .find(|row| row.descriptor.id == parameter)
    else {
        return std::array::from_fn(|_| div());
    };
    let key = ParameterKey { device, parameter };
    let identity = DeviceControlIdentity {
        class: NativeDeviceClass::Effect,
        type_id: model.type_id,
    };
    let binding = bindings::CapturedBinding::capture(view, key, identity, row.descriptor);
    let active = theme::ActiveTheme::get(cx);
    let tint = automation_tint::state(
        view,
        automation_tint::native_device(view, device, identity.class),
        DeviceAutomationTarget::Parameter(parameter),
        None,
    );
    let style = automation_tint::style(
        active,
        theme::device_style(active, theme::DeviceStyleRole::Control),
        tint,
    );
    let revision = view.state.as_ref().map_or(0, |state| state.revision);
    let pending =
        view.device_control_pending() || view.device_panel.pending_values.contains_key(&key);
    let owner = cx.weak_entity();
    let generation = view.project_generation;
    let panel_owner = view.device_panel.owner;
    let guard: std::rc::Rc<dyn Fn(&gpui::App) -> bool> = std::rc::Rc::new(move |app| {
        owner
            .read_with(app, |view, _| {
                view.state.as_ref().is_some_and(|s| s.revision == revision)
                    && !view.device_control_pending()
                    && !view.device_panel.pending_values.contains_key(&key)
                    && view.project_generation == generation
                    && view.device_panel.owner == panel_owner
                    && view
                        .device_panel
                        .kiln_panels
                        .get(&device)
                        .is_some_and(|panel| panel.monitor == Some(binding))
            })
            .unwrap_or(false)
    });
    let Some(panel) = view.device_panel.kiln_panels.get_mut(&device) else {
        return std::array::from_fn(|_| div());
    };
    if panel.monitor != Some(binding) {
        panel.monitor = Some(binding);
        panel.buttons = std::array::from_fn(|_| None);
    }
    std::array::from_fn(|index| {
        let choice = index as u32 + 1;
        let name = ["solo a", "solo b", "solo c", "delta"][index];
        let action = ["solo-a", "solo-b", "solo-c", "delta"][index];
        let checked = selected == Some(ParameterValue::Choice(choice));
        // A saved B/C solo must remain possible to release in Single.
        let enabled = row.enabled && (checked || !single || !matches!(choice, 2 | 3));
        if panel.buttons[index].is_none() {
            let Ok(config) = ToggleConfig::new(
                format!("kiln-{action}-{}", device.value()),
                theme::text(if choice == 4 { "delta" } else { "solo" }),
                checked,
                style,
            ) else {
                return div();
            };
            let entity = cx.new(|cx| {
                Toggle::from_config(cx, config.with_appearance(ToggleAppearance::CompactButton))
            });
            let subscription = cx.subscribe(&entity, move |view, _, event: &ToggleChanged, cx| {
                binding.commit_choice(view, if event.checked { choice } else { 0 }, cx);
            });
            panel.buttons[index] = Some(Button {
                entity,
                _subscription: subscription,
            });
        }
        let Some(button) = &panel.buttons[index] else {
            return div();
        };
        button.entity.update(cx, |toggle, cx| {
            let _ = toggle.set_external_style(style, cx);
            toggle.set_checked(checked, cx);
            toggle.set_enabled(enabled, cx);
            toggle.set_tab_navigation(true, cx);
            toggle.set_accessibility_binding(
                gpui::AccessibilityBinding {
                    name: theme::text(name),
                    revision,
                    value: gpui::AccessibilityValue::Toggle(
                        row.value == ParameterValue::Choice(choice),
                    ),
                    pending,
                    guard: guard.clone(),
                },
                cx,
            );
        });
        let content = div()
            .w(px(if choice == 4 { 60. } else { 31. }))
            .h(px(14.))
            .child(button.entity.clone());
        bindings::parameter_pointer_target(
            automation_tint::mark(active, content, tint),
            binding,
            revision,
            enabled,
            None,
            cx,
        )
    })
}
