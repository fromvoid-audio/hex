//! In-window drag payload, drop destination, and cursor-style types.

use super::geometry::{LaneBounds, drop_start};
use super::logic::{ClipPosition, DropPreview, preview_for};
use crate::editor::browser::PreviewSlot;
use crate::editor::drag_autoscroll::DragScroll;
use crate::editor::musical_time::SnapGrid;
use crate::editor::viewport::Viewport;
use hex_project::{Project, TrackId};
use std::cell::Cell;
use std::rc::Rc;

/// In-window drag payload for library audio, a retained take, or a project asset.
#[derive(Clone)]
pub(in crate::editor) struct BrowserAudioDrag {
    pub(in crate::editor) project_generation: u64,
    pub(in crate::editor) revision: u64,
    pub(in crate::editor) browser_generation: Option<u64>,
    pub(in crate::editor) sample_rate: u32,
    pub(in crate::editor) path: std::path::PathBuf,
    pub(in crate::editor) project_asset: Option<hex_project::AssetId>,
    pub(in crate::editor) label: String,
    pub(in crate::editor) viewport_start: u64,
    pub(in crate::editor) viewport_length: u64,
    pub(in crate::editor) scroll: DragScroll,
    pub(in crate::editor) snap_grid: SnapGrid,
    pub(in crate::editor) snap_modifier: Rc<Cell<bool>>,
    pub(in crate::editor) copy_modifier: Rc<Cell<bool>>,
    pub(in crate::editor) waveform_slot: PreviewSlot,
    pub(in crate::editor) preview: Rc<Cell<Option<DropPreview>>>,
    pub(in crate::editor) destination: Rc<Cell<Option<BrowserDropDestination>>>,
    pub(in crate::editor) insertion_line_y: Rc<Cell<Option<f32>>>,
    pub(in crate::editor) lane_hovered: Rc<Cell<bool>>,
    pub(in crate::editor) last_pointer: Rc<Cell<Option<(f32, f32)>>>,
}

impl BrowserAudioDrag {
    pub(in crate::editor) fn viewport(&self) -> Viewport {
        self.scroll.get().viewport.unwrap_or(Viewport {
            start: self.viewport_start,
            length: self.viewport_length,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) struct NativeDeviceDropTarget {
    pub(in crate::editor) track: TrackId,
    /// Section of the track device chain (`Main` or far-right `Out`).
    pub(in crate::editor) section: hex_project::DeviceChainSection,
    /// Canonical ordered-chain node before which the device should land.
    /// `None` appends existing devices; new browser instruments default to front.
    pub(in crate::editor) before: Option<hex_project::DeviceId>,
    /// Exact occupied slot for a browser instrument or a compatible VST3 pad.
    pub(in crate::editor) replace: Option<hex_project::DeviceId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::editor) enum PluginDrag {
    Vst3(std::sync::Arc<hex_plugin_catalog::PluginSelection>),
    Clap(std::sync::Arc<hex_plugin_catalog::ClapEffectSelection>),
}
impl PluginDrag {
    pub(in crate::editor) fn role(&self) -> hex_plugin_catalog::PluginRole {
        match self {
            Self::Vst3(selection) => selection.role,
            Self::Clap(_) => hex_plugin_catalog::PluginRole::Effect,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::editor) enum NativeDeviceDragSource {
    Preset {
        path: std::path::PathBuf,
        generation: u64,
    },
    Browser {
        class: hex_engine::NativeDeviceClass,
        type_id: hex_lattice_contract::DeviceTypeId,
    },
    PluginEffect(PluginDrag),
    Existing {
        device: hex_project::DeviceId,
        class: hex_engine::NativeDeviceClass,
        type_id: hex_lattice_contract::DeviceTypeId,
    },
}

impl NativeDeviceDragSource {
    pub(in crate::editor) fn is_catalog_vst3_effect(&self) -> bool {
        matches!(self, Self::PluginEffect(selection) if selection.role() == hex_plugin_catalog::PluginRole::Effect)
    }
    pub(in crate::editor) fn is_catalog_vst3_instrument(&self) -> bool {
        matches!(self, Self::PluginEffect(selection) if selection.role() == hex_plugin_catalog::PluginRole::Instrument)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum EffectBusDropSlot {
    Before(Option<hex_project::DeviceId>),
    Replace(hex_project::DeviceId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) struct ReturnDeviceDropTarget {
    pub(in crate::editor) owner: crate::editor::device_panel::EffectBusOwner,
    pub(in crate::editor) section: hex_project::DeviceChainSection,
    pub(in crate::editor) slot: EffectBusDropSlot,
}

impl ReturnDeviceDropTarget {
    pub(in crate::editor) fn anchor(self) -> Option<hex_project::DeviceId> {
        match self.slot {
            EffectBusDropSlot::Before(before) => before,
            EffectBusDropSlot::Replace(device) => Some(device),
        }
    }
}

/// Metadata-only payload shared by catalog drops and ordered-chain moves.
#[derive(Clone, Debug)]
pub(in crate::editor) struct NativeDeviceDrag {
    pub(in crate::editor) project_generation: u64,
    pub(in crate::editor) revision: u64,
    pub(in crate::editor) source: NativeDeviceDragSource,
    pub(in crate::editor) destination: Rc<Cell<Option<NativeDeviceDropTarget>>>,
    pub(in crate::editor) return_destination: Rc<Cell<Option<ReturnDeviceDropTarget>>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum BrowserDropDestination {
    Console(hex_session::import_batch::ConsoleDestination),
    AudioEvent {
        clip: hex_project::ClipId,
        start: i64,
    },
    ExistingTrack {
        track: TrackId,
        start: u64,
    },
    NewTrack {
        before_track: Option<TrackId>,
        start: u64,
    },
}

pub(in crate::editor) struct BrowserDropCandidate<'a> {
    pub project: &'a Project,
    pub viewport_start: u64,
    pub viewport_length: u64,
    pub snap_grid: SnapGrid,
    pub snap_modifier: bool,
    pub pointer_x: f32,
    pub lane: LaneBounds,
    pub duration: u64,
    pub target_track: TrackId,
}

pub(in crate::editor) fn browser_candidate(
    candidate: BrowserDropCandidate<'_>,
) -> Option<DropPreview> {
    let start = browser_start(
        candidate.project,
        candidate.viewport_start,
        candidate.viewport_length,
        candidate
            .snap_grid
            .with_platform_modifier(candidate.snap_modifier),
        candidate.pointer_x,
        candidate.lane,
    )?;
    preview_for(
        candidate.project,
        candidate.target_track,
        ClipPosition::Audio {
            start,
            duration: candidate.duration,
        },
    )
}

pub(in crate::editor) fn browser_start(
    project: &Project,
    viewport_start: u64,
    viewport_length: u64,
    snap_grid: SnapGrid,
    pointer_x: f32,
    lane: LaneBounds,
) -> Option<u64> {
    let pointer_frame = drop_start(pointer_x, lane, viewport_start, viewport_length, 0)?;
    snap_grid.snap_frame(
        project,
        pointer_frame,
        Viewport {
            start: viewport_start,
            length: viewport_length,
        },
        lane.width,
    )
}

pub(in crate::editor) fn copy_cursor(copy: bool) -> gpui::CursorStyle {
    if copy {
        gpui::CursorStyle::DragCopy
    } else {
        gpui::CursorStyle::Arrow
    }
}
