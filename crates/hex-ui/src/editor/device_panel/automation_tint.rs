//! Active and overridden visual accents for live and committed device automation.
use super::{DeviceId, EditorView, NativeDeviceClass, theme};
use gpui::{div, prelude::*, px, rgb};
use hex_lattice_contract::{DeviceAutomationTarget, ParameterId};
use hex_project::{AutomationReadSelection, Device, DeviceAutomation, ElementColor};
use hex_widgets::ControlStyle;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum State {
    None,
    Active,
    Overridden,
}

pub(super) fn native_device(
    view: &EditorView,
    id: DeviceId,
    class: NativeDeviceClass,
) -> Option<&Device> {
    super::super::device_action_owner::device_in_panel(
        view.device_panel.owner?,
        view.automation_read_project()?,
        id,
        class,
    )
}

pub(super) fn authored(
    device: Option<&Device>,
    target: DeviceAutomationTarget,
) -> Option<&DeviceAutomation> {
    device?
        .playback_automation_target(target)
        .filter(|lane| lane.point_count() != 0)
}

pub(super) fn state(
    view: &EditorView,
    device: Option<&Device>,
    target: DeviceAutomationTarget,
    vst3_class: Option<[u8; 16]>,
) -> State {
    let Some(device) = device else {
        return State::None;
    };
    if view.has_recorded_parameter_preview(device, target)
        || (target == DeviceAutomationTarget::HostBypass
            && view.recording.console_automation.is_lane_latched(
                hex_session::automation_pass::AutomationPassLaneKey::NativeDevice {
                    device: device.id(),
                    target,
                },
            ))
    {
        return State::Active;
    }
    let preview = view.tracks.automation_view.devices.parameter_preview(
        view.project_generation,
        device,
        target,
        vst3_class,
    );
    if matches!(preview, Some([])) {
        return State::None;
    }
    let Some(lane) = authored(Some(device), target)
        .filter(|lane| vst3_class.is_none_or(|class| lane.vst3_class == Some(class)))
    else {
        return if preview.is_some() {
            State::Active
        } else {
            State::None
        };
    };
    match view.pending_device_automation_read_selection(
        device.id(),
        target,
        lane.vst3_class,
        lane.read_selection,
    ) {
        AutomationReadSelection::Authored => State::Active,
        AutomationReadSelection::Base => State::Overridden,
    }
}

pub(super) fn graph_accent(
    theme: impl theme::ThemeSource,
    view: &EditorView,
    device: Option<&Device>,
    parameters: impl IntoIterator<Item = ParameterId>,
) -> Option<u32> {
    parameters
        .into_iter()
        .any(|parameter| {
            state(
                view,
                device,
                DeviceAutomationTarget::Parameter(parameter),
                None,
            ) == State::Active
        })
        .then(|| theme::element_colors(theme, ElementColor::Red).accent)
}

pub(super) fn style(
    theme: impl theme::ThemeSource,
    mut style: ControlStyle,
    state: State,
) -> ControlStyle {
    if state == State::Active {
        let red = theme::element_colors(theme, ElementColor::Red);
        style.accent = red.accent;
        style.accent_text = red.accent_text;
    }
    style
}

pub(super) fn mark<T: Styled + ParentElement>(
    theme: impl theme::ThemeSource,
    control: T,
    state: State,
) -> T {
    let dot_color = match state {
        State::None => return control,
        State::Active => theme::element_colors(theme, ElementColor::Red).accent,
        State::Overridden => theme::color_in(theme, theme::PaletteRole::Muted),
    };
    control.relative().child(
        div()
            .debug_selector(|| "device-automation-indicator".to_string())
            .absolute()
            .top(px(1.0))
            .right(px(1.0))
            .size(px(4.0))
            .rounded_full()
            .bg(rgb(dot_color)),
    )
}
