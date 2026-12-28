//! Arrangement time selection, range movement and worker clipboard routing.

mod clipboard;
mod convert;
mod duplicate;
mod duplicate_history;
mod gestures;
mod hit_test;
mod move_gesture;
mod overlay;

use super::{EditorView, pending_edit::Receipt};
pub(super) use duplicate_history::TimeDuplicate;
use hex_project::{ClipId, TrackId};
use hex_widgets::RangeSelectionZones;
use std::time::Instant;

pub(super) const SELECTION_HANDLE_FRACTION: f32 = hex_widgets::RANGE_HANDLE_FRACTION;

/// Other modifier chords retain their existing section/loop editing meanings.
pub(super) fn is_extent_selection_click(modifiers: gpui::Modifiers) -> bool {
    modifiers.shift && !modifiers.platform && !modifiers.alt && !modifiers.control
}

/// Height of the area that moves a clip or a selected range: the painted clip
/// header, which keeps its height at every track zoom. The rest is body.
pub(super) fn header_hit_height(row_height: f32) -> f32 {
    super::clip_name::CLIP_NAME_HEIGHT.min(row_height).max(0.0)
}

/// Main sections and group overview blocks paint a bar that grows with the
/// row, but never gets shorter than a clip header. Their hit tests match it.
pub(super) fn block_bar_height(row_height: f32) -> f32 {
    RangeSelectionZones::new(row_height, super::clip_name::CLIP_NAME_HEIGHT)
        .map_or(0.0, RangeSelectionZones::handle_height)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TimeSelection {
    // An empty project's Main range has no ordinary track anchors.
    pub(super) anchor_track: Option<TrackId>,
    pub(super) end_track: Option<TrackId>,
    pub(super) anchor_frame: u64,
    pub(super) end_frame: u64,
}

#[derive(Clone, Debug)]
pub(super) struct TimeSelectionGesture {
    // The highlighted span is provisional until release. Keep capture and
    // analysis on the previous selection while the pointer crosses tracks.
    pub(super) monitor_track: Option<TrackId>,
    pub(super) spectrum_ids: std::rc::Rc<[u64]>,
    pub selection: TimeSelection,
    pub generation: u64,
    pub revision: u64,
    pub moved: bool,
    // The tail keeps its own timeline projection. An unmoved press leaves
    // the existing point-click path and selection in charge.
    pub(super) tail_press: Option<(f32, f32)>,
    // Top locator-strip presses keep the locator strip's painted timeline projection.
    pub(super) locator_strip_press: bool,
    // A beat ruler press becomes a project range when it moves. Only a
    // stationary release performs this click. Set together with `tail_press`.
    pub(super) ruler_click: Option<super::scrub::RulerClick>,
    // Drawn in Main: the range selects scenes and never names a track.
    pub(super) scenes: bool,
    // Plain lower-body Main clicks place the section cursor on release without
    // interfering with all-track range drags started on the same press.
    pub(super) main_lane_click_beat: Option<hex_project::BeatTime>,
    pub(super) pointer_x: f32,
    pub(super) pointer_y: f32,
    pub(super) free_modifier: bool,
    pub(super) mute_brush: bool,
    pub(super) last_tick: Instant,
}

#[derive(Clone, Debug)]
pub(super) struct TimeRangeMoveGesture {
    range: hex_project::TimeRange,
    pub(super) generation: u64,
    pub(super) revision: u64,
    grab_frame_offset: u64,
    grab_track_offset: usize,
    from_group_lane: bool,
    pub(super) copy_modifier: bool,
    pub(super) pointer_x: f32,
    pub(super) pointer_y: f32,
    pub(super) free_modifier: bool,
    pub(super) last_tick: Instant,
    preview: Option<TimeRangeMovePreview>,
}

#[cfg(all(test, feature = "ui-test-support"))]
impl TimeRangeMoveGesture {
    pub(super) fn preview_existing_tracks(&self) -> Option<(TrackId, TrackId)> {
        match self.preview.as_ref()?.destination {
            TimeRangeMoveDestination::ExistingTracks {
                first_track,
                last_track,
                ..
            } => Some((first_track, last_track)),
            TimeRangeMoveDestination::NewTracks { .. } => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum TimeRangeMoveDestination {
    ExistingTracks {
        first_track: TrackId,
        last_track: TrackId,
        first_index: usize,
        last_index: usize,
    },
    NewTracks {
        before_track: Option<TrackId>,
        insertion_line_y: f32,
    },
}

#[derive(Clone, Debug, PartialEq)]
struct TimeRangeMovePreview {
    destination: TimeRangeMoveDestination,
    start_frame: u64,
    end_frame: u64,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct TimeRangeMoveDisplay<'a> {
    pub source: &'a hex_project::TimeRange,
    pub destination_first_index: usize,
    pub destination_last_index: usize,
    pub destination_start: u64,
    pub destination_end: u64,
    pub copy_modifier: bool,
}

#[derive(Debug)]
pub(super) enum PendingTimeRangeDestination {
    Existing {
        range: hex_project::TimeRange,
        first_index: usize,
        last_index: usize,
    },
    NewTracks {
        before_track: Option<TrackId>,
        insertion_line_y: f32,
        start_frame: u64,
        end_frame: u64,
    },
}

#[derive(Debug)]
pub(super) struct PendingTimeRangeMove {
    pub(super) receipt: Receipt,
    pub source: hex_project::TimeRange,
    pub destination: PendingTimeRangeDestination,
    pub project_scope: bool,
    pub source_revision: u64,
    pub selection_intent_epoch: u64,
    pub copy_modifier: bool,
    pub(super) keyboard: Option<KeyboardTimeCopy>,
}

#[derive(Debug)]
pub(super) struct KeyboardTimeCopy {
    recovery_attempted: bool,
    /// Cancellation drops future repeats while retaining the released copy.
    repeats: Option<u8>,
}

#[cfg(all(test, feature = "ui-test-support"))]
mod convert_tests;

#[cfg(all(test, feature = "ui-test-support"))]
mod duplicate_tests;

#[cfg(all(test, feature = "ui-test-support"))]
mod retained_duplicate_tests;

#[cfg(all(test, feature = "ui-test-support"))]
mod shift_click_tests;

#[cfg(all(test, feature = "ui-test-support"))]
mod group_head_edits;
