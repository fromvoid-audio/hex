//! Arrangement clip, browser-audio, and native-device drag coordination.

mod alignment;
mod browser_audio;
mod clip;
mod drop;
mod geometry;
mod hit_test;
mod landmarks;
mod logic;
mod native_device;
mod payloads;

#[cfg(all(test, feature = "ui-test-support"))]
pub(super) use geometry::ClipSnapEdge;
pub(super) use geometry::{LaneBounds, clip_snap_edge, grab_offset_from_pointer};
pub(super) use landmarks::Landmarks;
#[cfg(all(test, feature = "ui-test-support"))]
pub(super) use logic::ClipPointerKey;
pub(super) use logic::{
    ClipDrag, ClipDropDestination, ClipPosition, DropPreview, MoveAudition, PointerDown,
    group_position, preview_for, rectangle_part,
};
pub(super) use payloads::{
    BrowserAudioDrag, BrowserDropDestination, EffectBusDropSlot, NativeDeviceDrag,
    NativeDeviceDragSource, NativeDeviceDropTarget, PluginDrag, ReturnDeviceDropTarget,
    browser_start, copy_cursor,
};

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "group_drag_ui_test.rs"]
pub(super) mod group_drag_ui_test;
