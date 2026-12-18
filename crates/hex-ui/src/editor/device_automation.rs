//! Transient lane presentation over canonical device envelopes. Selecting or
//! revealing a parameter never authors points. The worker validates source
//! stamps and owns history; released curves retain their exact ordered receipt.
//! Provider descriptors and typed host gains have separate value metadata;
//! reserved widget keys are translated only by the shared binding edge.
//! A press on the curve adds or moves a point. Empty space selects a time
//! range within one lane. Dragging a selected point moves the selected group,
//! and each edit replaces the lane in one undoable request.
#[cfg(all(test, feature = "ui-test-support"))]
pub(super) mod host_tests;
mod lanes;
mod lifecycle;
mod menu;
mod model;
mod paint;
pub(super) mod plot_geometry;
mod range_edit;
mod read_selection;
pub(super) mod status;
#[cfg(test)]
mod tests;
mod transform_box;
#[cfg(all(test, not(feature = "ui-test-support")))]
#[path = "device_automation/unit_tests.rs"]
mod unit_tests;
mod vst3;
mod vst3_input;

use super::pending_edit::{Disposition, Receipt};
use super::{EditorView, ViewState, device_panel::DevicePanelOwner as Owner};
use crate::context_menu::{MenuItem, PopupMenu};
use gpui::{Context, Pixels, Point, SharedString, Window};
use hex_engine::NativeDeviceClass;
use hex_lattice_contract::{
    DeviceAutomationTarget, DeviceTypeId, HostGain, ParameterDescriptor, ParameterKind,
    ParameterSemantics, ParameterValue,
};
use hex_project::{
    AutomationInterpolation, AutomationPoint, AutomationValue, BeatTime, Device, DeviceAutomation,
    DeviceId, Project,
};
use hex_session::service::{Event, PluginParameterRow, Request, vst3_automation_class};

pub(super) use lanes::{Action, CurveDraft, Draft, Lanes, MarqueeDraft, Selection};
use lanes::{Pending, PointKey, RangeSelection, SnapState, SnapTarget};
#[cfg(all(test, feature = "ui-test-support"))]
use model::TargetKey;
pub(super) use model::{Entry, Target};
use model::{EntryMetadata, automation_extent, lane_owner, owner_exists};
pub(super) use model::{device_display_name, devices};
pub(super) use paint::{
    SNAP_HOVER_RADIUS, overlay, paint_snap_feedback, reconcile_visible_windows, rows,
};
pub(super) use range_edit::RangeEdit;

pub(super) const LANE_HEIGHT: f32 = 64.0;
