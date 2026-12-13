//! Compact Operator composition backed by the shared device control entities.
use super::{
    ControlPresentation, ControlText, DeviceControlIdentity, EditorView, ParameterKey,
    effective_parameter_value, finalize_controls, parameter_control_with_presentation,
};
use crate::diagnostics::ActionTraceContext as _;
use crate::theme;
use gpui::{Context, Div, ElementId, Stateful, div, prelude::*, px, rgb};
use hex_engine::{NativeDeviceClass, NativeDeviceParameterView, NativeDeviceView};
use hex_lattice_contract::{ParameterId, ParameterValue};
use hex_project::DeviceId;

pub(super) mod algorithms;
mod body;
pub(super) mod context;
mod controls;
pub(super) mod envelope;
pub(super) mod filter_response;
mod global;
pub(super) mod harmonics;
mod lfo_editor;
pub(super) mod oscillator_options;
mod pages;
mod pitch_page;
pub(super) mod preview;
pub(super) mod routing_picker;
mod shell;
#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests;
pub(super) mod waveform_editor;

pub(super) use body::render_body;
use controls::{
    OperatorBinding, compact_control, compact_control_with_codec, detail_caption, detail_field,
    section_title, shell_control, value, waveform_cycle,
};
pub(super) use controls::{choice_order, display_style};
pub(super) use pages::{filter_summary, lfo_summary};
#[cfg(all(test, feature = "ui-test-support"))]
pub(super) use shell::toggle_enable;

pub(super) const OPERATOR_FRAME_WIDTH: f32 = crate::device_composition::VECTOR_WIDTH;
// Two compact control columns with a narrow power/identity column.
const SHELL_WIDTH: f32 = crate::device_composition::VECTOR_SHELL_WIDTH;

pub(super) fn detail_width(page: OperatorPage) -> f32 {
    if matches!(
        page,
        OperatorPage::Routing | OperatorPage::Lfo | OperatorPage::Pitch
    ) {
        crate::device_composition::VECTOR_ADVANCED_DETAIL_WIDTH
    } else {
        crate::device_composition::VECTOR_DETAIL_WIDTH
    }
}

pub(super) fn frame_width(state: OperatorPanelState) -> f32 {
    OPERATOR_FRAME_WIDTH
        + if state.page == OperatorPage::Oscillator {
            crate::device_composition::VECTOR_WAVEFORM_WIDTH
        } else {
            0.0
        }
        + detail_width(state.page)
        - crate::device_composition::VECTOR_DETAIL_WIDTH
        + if state.options_open {
            crate::device_composition::VECTOR_OPTIONS_WIDTH
        } else {
            0.0
        }
}

// Retain the implementation while these additional harmonic tools are dormant.
const SHOW_HARMONIC_TOOLS: bool = false;

gpui::actions!(
    hex_operator,
    [
        ActivateRouting,
        RoutingSettings,
        CloseRouting,
        NextRouting,
        PreviousRouting,
        ActivateSection,
        ActivatePower,
        ToggleOptions
    ]
);

pub(in crate::editor) fn bind_keys(cx: &mut gpui::App) {
    cx.bind_keys([
        gpui::KeyBinding::new("enter", ToggleOptions, Some("hex_operator_options")),
        gpui::KeyBinding::new("enter", ActivateSection, Some("hex_operator_section")),
        gpui::KeyBinding::new("enter", ActivatePower, Some("hex_operator_power")),
        gpui::KeyBinding::new("enter", ActivateRouting, Some("hex_operator_routing")),
        gpui::KeyBinding::new("alt-enter", RoutingSettings, Some("hex_operator_routing")),
        gpui::KeyBinding::new("escape", CloseRouting, Some("hex_operator_routing_open")),
        gpui::KeyBinding::new("down", NextRouting, Some("hex_operator_routing_open")),
        gpui::KeyBinding::new("right", NextRouting, Some("hex_operator_routing_open")),
        gpui::KeyBinding::new("up", PreviousRouting, Some("hex_operator_routing_open")),
        gpui::KeyBinding::new("left", PreviousRouting, Some("hex_operator_routing_open")),
    ]);
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct OperatorPanelState {
    pub(super) selected_operator: usize,
    pub(super) page: OperatorPage,
    pub(super) options_open: bool,
    pub(super) armed_fm_source: Option<usize>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) enum OperatorPage {
    /// The oscillator envelope plus the optional right-side waveform workspace.
    Oscillator,
    #[default]
    Envelope,
    Pitch,
    Routing,
    Lfo,
    Filter,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum NavigationTarget {
    Oscillator(usize),
    Page(OperatorPage),
    Algorithm(u32),
    Options,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Section {
    Oscillator(usize),
    Preview(&'static str),
    Detail,
}

fn navigation_focus(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    target: NavigationTarget,
) -> gpui::FocusHandle {
    view.device_panel
        .operator_navigation_focus
        .entry((device, target))
        .or_insert_with(|| cx.focus_handle().tab_index(0).tab_stop(true))
        .clone()
}

const fn id(value: u32) -> ParameterId {
    ParameterId::from_static(value)
}

fn submit_parameter(view: &mut EditorView, key: ParameterKey, value: ParameterValue) -> bool {
    if let Some(model) = super::drum_panel::voice::model(view, key.device) {
        let Ok(next) = hex_devices::native_leaf_instrument_registry()
            .and_then(|r| r.patch_parameter(model.state(), key.parameter, value))
        else {
            return false;
        };
        return super::drum_panel::voice::submit_state(view, key.device, next);
    }
    view.enqueue_device_barrier(hex_session::service::Request::SetDeviceParameter {
        device: key.device,
        parameter: key.parameter,
        value,
    })
}
