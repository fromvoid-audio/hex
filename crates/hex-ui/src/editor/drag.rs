//! Arrangement clip, browser-audio, and native-device drag coordination.

mod browser_audio;
mod clip;
mod geometry;
mod hit_test;
mod lane_bounds;
mod logic;
mod native_device;
mod payloads;

pub(super) use geometry::{LaneBounds, clip_snap_edge, grab_offset_from_pointer};
#[cfg(all(test, feature = "ui-test-support"))]
pub(super) use lane_bounds::ClipSnapEdge;
#[cfg(all(test, feature = "ui-test-support"))]
pub(super) use logic::ClipPointerKey;
pub(super) use logic::{
    ClipDrag, ClipDropDestination, ClipPosition, DropPreview, MoveAudition, PointerDown,
    group_position, preview_for, rectangle_part,
};
pub(super) use payloads::{
    BrowserAudioDrag, BrowserDropDestination, EffectBusDropSlot, NativeDeviceDrag,
    NativeDeviceDragSource, NativeDeviceDropTarget, ReturnDeviceDropTarget, browser_start,
    copy_cursor,
};

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "group_drag_ui_test.rs"]
pub(super) mod group_drag_ui_test;
