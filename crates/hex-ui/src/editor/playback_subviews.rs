//! Isolated GPUI `Entity` subviews for 60 Hz playback-driven surfaces.
//!
//! Transport position readout, CPU meter, status-bar output meter, Arrangement
//! and Piano Roll playhead overlays, and Console/Arrangement track meters live
//! in dedicated GPUI entities hosted by [`PlaybackOverlayView`] as a sibling of
//! cached [`EditorView`] under [`EditorWindowRoot`].
//!
//! On steady playback ticks, [`EditorView::tick`] updates only the affected
//! playback subview entities and skips `cx.notify()` on `EditorView`. GPUI then
//! replays `EditorView`'s cached scene without re-executing `EditorView::render`,
//! repainting only the dirty playback subviews at their measured slot bounds.
//! When `EditorView` is mounted directly (without `EditorWindowRoot`) or while a
//! foreground modal/drag is active, the same isolated subviews render inline so
//! z-order and nested `ClipContents` caching remain intact.
use super::{EditorView, drag::LaneBounds, viewport::Viewport};
use crate::output_meter::{
    HEIGHT as OUTPUT_METER_HEIGHT, MeterInput, MeterReading, WIDTH as OUTPUT_METER_WIDTH,
};
use crate::theme;
use gpui::{
    AnyElement, AnyView, Bounds, ContentMask, Context, Div, Entity, IntoElement, MouseButton,
    Pixels, Render, SharedString, Subscription, WeakEntity, Window, canvas, div, point, prelude::*,
    px, rgb, size,
};
use hex_preferences::ThemePreferences;
use hex_project::{ReturnId, TrackId};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

const CPU_METER_WIDTH: f32 = 74.0;
const CPU_METER_HEIGHT: f32 = super::header::CONTROL_SIZE;

#[derive(Clone, Copy, Debug)]
pub(super) struct ArrangementPlayheadSlot {
    pub(super) body: LaneBounds,
    pub(super) main_top: f32,
    pub(super) header_width: f32,
    pub(super) viewport: Viewport,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PianoRollPlayheadSlot {
    pub(super) bounds: Bounds<Pixels>,
    pub(super) beat_start: i128,
    pub(super) raw_span: u64,
    pub(super) clip_mask: Bounds<Pixels>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum MeterTarget {
    ArrangementTrack { id: TrackId, height: f32 },
    ConsoleTrack { id: TrackId, height: f32 },
    ConsoleReturn { id: ReturnId, height: f32 },
    ConsoleMain { height: f32 },
    Return { id: ReturnId, height: f32 },
    Main { height: f32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum PeakReadoutTarget {
    Track(TrackId),
    Return(ReturnId),
    Main,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PeakReadoutSlot {
    pub(super) target: PeakReadoutTarget,
    pub(super) bounds: Bounds<Pixels>,
    pub(super) clip_mask: Bounds<Pixels>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct MeterSlot {
    pub(super) target: MeterTarget,
    pub(super) bounds: Bounds<Pixels>,
    pub(super) clip_mask: Bounds<Pixels>,
}

#[derive(Clone, Debug)]
pub(super) struct EditCursorLineSlot {
    pub(super) selector: String,
    pub(super) bounds: Bounds<Pixels>,
    pub(super) clip_mask: Bounds<Pixels>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct AudioDetailPlayheadSlot {
    pub(super) selector: &'static str,
    pub(super) bounds: Bounds<Pixels>,
    pub(super) clip_mask: Bounds<Pixels>,
    pub(super) color: u32,
    pub(super) clamp_right_edge: bool,
}

#[derive(Clone)]
pub(super) struct DeviceOverlaySlot {
    pub(super) view: AnyView,
    pub(super) bounds: Bounds<Pixels>,
    pub(super) clip_mask: Bounds<Pixels>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct LockedMarkerSlot {
    pub(super) edge: hex_widgets::TimeMarkerEdge,
    pub(super) bounds: Bounds<Pixels>,
    pub(super) clip_mask: Bounds<Pixels>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct FocalHeaderSlot {
    pub(super) track_id: TrackId,
    pub(super) bounds: Bounds<Pixels>,
    pub(super) clip_mask: Bounds<Pixels>,
}

#[derive(Default)]
pub(super) struct PlaybackOverlaySlots {
    pub(super) position_readout: Option<Bounds<Pixels>>,
    pub(super) metronome: Option<Bounds<Pixels>>,
    pub(super) cpu_meter: Option<Bounds<Pixels>>,
    pub(super) output_meter: Option<Bounds<Pixels>>,
    pub(super) arrangement_body: Option<LaneBounds>,
    pub(super) arrangement_body_clip: Option<Bounds<Pixels>>,
    pub(super) arrangement_main_top: Option<f32>,
    pub(super) arrangement_header_width: f32,
    pub(super) arrangement_viewport: Option<Viewport>,
    pub(super) arrangement_ruler_bounds: Option<Bounds<Pixels>>,
    pub(super) arrangement_ruler_clip: Option<Bounds<Pixels>>,
    pub(super) clip_editor_start_active: bool,
    pub(super) piano_roll_playhead: Option<PianoRollPlayheadSlot>,
    pub(super) audio_detail_playhead: Option<AudioDetailPlayheadSlot>,
    pub(super) meters: Vec<MeterSlot>,
    pub(super) console_loops: Vec<PlacedConsoleLoop>,
    pub(super) peak_readouts: Vec<PeakReadoutSlot>,
    pub(super) focal_headers: Vec<FocalHeaderSlot>,
    pub(super) device_overlays: Vec<DeviceOverlaySlot>,
    pub(super) edit_cursor_lines: Vec<EditCursorLineSlot>,
    pub(super) locked_markers: Vec<LockedMarkerSlot>,
}

impl PlaybackOverlaySlots {
    pub(super) fn begin_render(&mut self) {
        self.position_readout = None;
        self.metronome = None;
        self.cpu_meter = None;
        self.output_meter = None;
        self.arrangement_body = None;
        self.arrangement_body_clip = None;
        self.arrangement_main_top = None;
        self.arrangement_viewport = None;
        self.arrangement_ruler_bounds = None;
        self.arrangement_ruler_clip = None;
        self.clip_editor_start_active = false;
        self.piano_roll_playhead = None;
        self.audio_detail_playhead = None;
        self.meters.clear();
        self.console_loops.clear();
        self.peak_readouts.clear();
        self.focal_headers.clear();
        self.device_overlays.clear();
        self.edit_cursor_lines.clear();
        self.locked_markers.clear();
    }

    pub(super) fn arrangement_playhead(&self) -> Option<ArrangementPlayheadSlot> {
        Some(ArrangementPlayheadSlot {
            body: self.arrangement_body?,
            main_top: self.arrangement_main_top?,
            header_width: self.arrangement_header_width,
            viewport: self.arrangement_viewport?,
        })
    }
}

impl PlaybackOverlaySlots {
    /// Window position of the Arrangement playhead, if it is in view.
    pub(super) fn arrangement_playhead_x(&self, frame: u64) -> Option<f32> {
        let slot = self.arrangement_playhead()?;
        let width = slot.body.width - slot.header_width;
        let fraction = slot.viewport.fraction(frame)?;
        (width.is_finite() && width > 0.0)
            .then(|| slot.body.left + width * fraction.clamp(0.0, 1.0))
    }

    /// Window position of the Piano Roll playhead, if it is in view.
    pub(super) fn piano_roll_playhead_x(&self, beat: u64) -> Option<f32> {
        let slot = self.piano_roll_playhead?;
        let width = f32::from(slot.bounds.size.width);
        let offset = i128::from(beat) - slot.beat_start;
        if !width.is_finite() || width <= 0.0 || !(0..i128::from(slot.raw_span)).contains(&offset) {
            return None;
        }
        let fraction = (offset as f64 / slot.raw_span as f64) as f32;
        Some(f32::from(slot.bounds.origin.x) + fraction * width)
    }

    /// Window position of the audio clip playhead, if it is in view.
    pub(super) fn audio_detail_playhead_x(&self, fraction: f32) -> Option<f32> {
        let slot = self.audio_detail_playhead?;
        let width = f32::from(slot.bounds.size.width);
        (fraction.is_finite() && width.is_finite() && width > 0.0)
            .then(|| f32::from(slot.bounds.origin.x) + width * fraction.clamp(0.0, 1.0))
    }
}

mod console_loops;
mod editor_sync;
mod live_meters;
mod playhead_views;
mod transport_views;

pub(super) use console_loops::{
    ConsoleLoopPlace, ConsoleLoopSlot, ConsoleLoopsView, LABEL_WIDTH as CONSOLE_LOOP_LABEL_WIDTH,
    PlacedConsoleLoop,
};
pub(super) use live_meters::LiveMetersView;
pub(super) use playhead_views::{
    ArrangementEditCursorView, ArrangementPlayheadView, AudioDetailPlayheadView,
    DeviceOverlaysView, FocalHeadersView, PianoRollPlayheadView,
};
pub(super) use transport_views::{
    CpuMeterView, MetronomeBeatPhase, MetronomeView, MetronomeVisualState, OutputMeterView,
    TransportReadoutView, metronome_beat_phase,
};

/// Sibling playback overlay hosting all isolated 60 Hz playback entities.
pub(super) struct PlaybackOverlayView {
    position_readout: Entity<TransportReadoutView>,
    metronome: Entity<MetronomeView>,
    cpu_meter: Entity<CpuMeterView>,
    output_meter: Entity<OutputMeterView>,
    arrangement_edit_cursor: Entity<ArrangementEditCursorView>,
    arrangement_playhead: Entity<ArrangementPlayheadView>,
    piano_roll_playhead: Entity<PianoRollPlayheadView>,
    audio_detail_playhead: Entity<AudioDetailPlayheadView>,
    focal_headers: Entity<FocalHeadersView>,
    live_meters: Entity<LiveMetersView>,
    console_loops: Entity<ConsoleLoopsView>,
    device_overlays: Entity<DeviceOverlaysView>,
}

impl Render for PlaybackOverlayView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().absolute().inset_0().children([
            self.arrangement_edit_cursor.clone().into_any_element(),
            self.arrangement_playhead.clone().into_any_element(),
            self.piano_roll_playhead.clone().into_any_element(),
            self.audio_detail_playhead.clone().into_any_element(),
            self.focal_headers.clone().into_any_element(),
            self.live_meters.clone().into_any_element(),
            self.console_loops.clone().into_any_element(),
            self.device_overlays.clone().into_any_element(),
            self.position_readout.clone().into_any_element(),
            self.metronome.clone().into_any_element(),
            self.cpu_meter.clone().into_any_element(),
            self.output_meter.clone().into_any_element(),
        ])
    }
}

/// Thin window root that caches `EditorView` alongside the sibling
/// [`PlaybackOverlayView`] so 60 Hz playback subview updates never re-execute
/// `EditorView::render`.
pub(crate) struct EditorWindowRoot {
    editor: Entity<EditorView>,
    overlay: Entity<PlaybackOverlayView>,
    use_sibling_overlay: Rc<Cell<bool>>,
    cache_editor_view: Rc<Cell<bool>>,
    window_controls: crate::window_chrome::WindowsControlHitboxCache,
    overlay_epoch: u64,
    _editor_observer: Subscription,
}

impl EditorWindowRoot {
    pub(crate) fn new(editor: Entity<EditorView>, cx: &mut Context<Self>) -> Self {
        let (overlay, use_sibling_overlay, cache_editor_view, window_controls) =
            editor.update(cx, |view, cx| {
                view.audio_pub.playback_subviews.hosted = true;
                view.refresh_sibling_overlay_flag();
                view.sync_all_playback_subviews(cx, false);
                (
                    view.audio_pub.playback_subviews.overlay.clone(),
                    Rc::clone(&view.audio_pub.playback_subviews.use_sibling_overlay),
                    Rc::clone(&view.audio_pub.playback_subviews.cache_editor_view),
                    view.audio_pub.playback_subviews.window_controls.clone(),
                )
            });
        let _editor_observer = cx.observe(&editor, |root, editor, cx| {
            root.overlay_epoch = root.overlay_epoch.wrapping_add(1);
            editor.update(cx, |view, cx| {
                view.refresh_sibling_overlay_flag();
                view.sync_all_playback_subviews(cx, false);
            });
        });
        Self {
            editor,
            overlay,
            use_sibling_overlay,
            cache_editor_view,
            window_controls,
            overlay_epoch: 0,
            _editor_observer,
        }
    }

    pub(super) fn editor_entity(&self) -> Entity<EditorView> {
        self.editor.clone()
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn editor(&self) -> Entity<EditorView> {
        self.editor.clone()
    }
}

impl Render for EditorWindowRoot {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.window_controls.begin_frame();
        let use_overlay = self.use_sibling_overlay.get();
        let cache_editor = self.cache_editor_view.get();
        let editor_element: AnyElement = if cache_editor {
            let mut style = div().size_full();
            AnyView::from(self.editor.clone())
                .cached(style.style().clone())
                .into_any_element()
        } else {
            self.editor.clone().into_any_element()
        };
        let mut root = div()
            .size_full()
            .relative()
            .capture_action(cx.listener(|root, _: &super::SearchBrowser, window, cx| {
                let _scope = crate::diagnostics::action_scope(cx, "hex_editor::SearchBrowser");
                root.editor
                    .update(cx, |view, cx| view.search_browser(window, cx));
                cx.stop_propagation();
            }))
            .children([editor_element]);
        if use_overlay {
            let mut overlay_style = div().absolute().inset_0();
            root = root.children([AnyView::from(self.overlay.clone())
                .cached_with_epoch(overlay_style.style().clone(), self.overlay_epoch)
                .into_any_element()]);
        }
        root.children(self.window_controls.replay_if_cached())
    }
}

/// Owned by [`EditorView`]; creates and synchronizes all isolated 60 Hz subviews.
pub(super) struct PlaybackSubviews {
    pub(super) slots: Rc<RefCell<PlaybackOverlaySlots>>,
    pub(super) use_sibling_overlay: Rc<Cell<bool>>,
    pub(super) cache_editor_view: Rc<Cell<bool>>,
    pub(super) window_controls: crate::window_chrome::WindowsControlHitboxCache,
    pub(super) hosted: bool,
    pub(super) position_readout: Entity<TransportReadoutView>,
    pub(super) metronome: Entity<MetronomeView>,
    pub(super) cpu_meter: Entity<CpuMeterView>,
    pub(super) output_meter: Entity<OutputMeterView>,
    pub(super) arrangement_edit_cursor: Entity<ArrangementEditCursorView>,
    pub(super) arrangement_playhead: Entity<ArrangementPlayheadView>,
    pub(super) piano_roll_playhead: Entity<PianoRollPlayheadView>,
    pub(super) audio_detail_playhead: Entity<AudioDetailPlayheadView>,
    pub(super) focal_headers: Entity<FocalHeadersView>,
    pub(super) live_meters: Entity<LiveMetersView>,
    pub(super) console_loops: Entity<ConsoleLoopsView>,
    pub(super) device_overlays_focus: gpui::FocusHandle,
    pub(super) overlay: Entity<PlaybackOverlayView>,
    tick_activity: Cell<bool>,
}

impl PlaybackSubviews {
    pub(super) fn new(editor: WeakEntity<EditorView>, cx: &mut Context<EditorView>) -> Self {
        let active_theme = theme::ActiveTheme::get(cx);
        let slots = Rc::new(RefCell::new(PlaybackOverlaySlots::default()));
        let use_sibling_overlay = Rc::new(Cell::new(false));
        let cache_editor_view = Rc::new(Cell::new(false));
        let position_readout = cx.new(|_| {
            TransportReadoutView::new(
                Rc::clone(&slots),
                Rc::clone(&use_sibling_overlay),
                active_theme,
            )
        });
        let metronome = cx.new(|_| {
            MetronomeView::new(
                editor.clone(),
                Rc::clone(&slots),
                Rc::clone(&use_sibling_overlay),
                active_theme,
            )
        });
        let cpu_meter = cx.new(|_| {
            CpuMeterView::new(
                editor.clone(),
                Rc::clone(&slots),
                Rc::clone(&use_sibling_overlay),
                active_theme,
            )
        });
        let output_meter = cx.new(|_| {
            OutputMeterView::new(
                editor.clone(),
                Rc::clone(&slots),
                Rc::clone(&use_sibling_overlay),
                active_theme,
            )
        });
        let arrangement_edit_cursor = cx.new(|_| {
            ArrangementEditCursorView::new(editor.clone(), Rc::clone(&slots), active_theme)
        });
        let arrangement_playhead = cx.new(|_| ArrangementPlayheadView::new(Rc::clone(&slots)));
        let piano_roll_playhead =
            cx.new(|_| PianoRollPlayheadView::new(Rc::clone(&slots), active_theme));
        let audio_detail_playhead = cx.new(|_| AudioDetailPlayheadView::new(Rc::clone(&slots)));
        let focal_headers = cx.new(|_| FocalHeadersView::new(Rc::clone(&slots)));
        let live_meters = cx.new(|_| LiveMetersView::new(Rc::clone(&slots), active_theme));
        let console_loops = cx.new(|_| ConsoleLoopsView::new(Rc::clone(&slots)));
        let device_overlays_focus = cx.focus_handle();
        let device_overlays = cx.new(|_| {
            DeviceOverlaysView::new(editor, Rc::clone(&slots), device_overlays_focus.clone())
        });
        let overlay = cx.new(|_| PlaybackOverlayView {
            position_readout: position_readout.clone(),
            metronome: metronome.clone(),
            cpu_meter: cpu_meter.clone(),
            output_meter: output_meter.clone(),
            arrangement_edit_cursor: arrangement_edit_cursor.clone(),
            arrangement_playhead: arrangement_playhead.clone(),
            piano_roll_playhead: piano_roll_playhead.clone(),
            audio_detail_playhead: audio_detail_playhead.clone(),
            focal_headers: focal_headers.clone(),
            live_meters: live_meters.clone(),
            console_loops: console_loops.clone(),
            device_overlays,
        });
        Self {
            slots,
            use_sibling_overlay,
            cache_editor_view,
            window_controls: crate::window_chrome::WindowsControlHitboxCache::default(),
            hosted: false,
            position_readout,
            metronome,
            cpu_meter,
            output_meter,
            arrangement_edit_cursor,
            arrangement_playhead,
            piano_roll_playhead,
            audio_detail_playhead,
            focal_headers,
            live_meters,
            console_loops,
            device_overlays_focus,
            overlay,
            tick_activity: Cell::new(false),
        }
    }

    pub(super) fn begin_editor_render(&self) {
        if let Ok(mut slots) = self.slots.try_borrow_mut() {
            slots.begin_render();
        }
    }

    pub(super) fn take_tick_activity(&self) -> bool {
        self.tick_activity.replace(false)
    }

    pub(super) fn mark_tick_activity(&self) {
        self.tick_activity.set(true);
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn subview_render_counts(&self, cx: &gpui::App) -> SubviewRenderCounts {
        SubviewRenderCounts {
            position_readout: self.position_readout.read(cx).render_count,
            metronome: self.metronome.read(cx).render_count,
            cpu_meter: self.cpu_meter.read(cx).render_count,
            output_meter: self.output_meter.read(cx).render_count,
            arrangement_edit_cursor: self.arrangement_edit_cursor.read(cx).render_count,
            arrangement_playhead: self.arrangement_playhead.read(cx).render_count,
            piano_roll_playhead: self.piano_roll_playhead.read(cx).render_count,
            audio_detail_playhead: self.audio_detail_playhead.read(cx).render_count,
            focal_headers: self.focal_headers.read(cx).render_count,
            live_meters: self.live_meters.read(cx).render_count,
        }
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SubviewRenderCounts {
    pub(super) position_readout: usize,
    pub(super) metronome: usize,
    pub(super) cpu_meter: usize,
    pub(super) output_meter: usize,
    pub(super) arrangement_edit_cursor: usize,
    pub(super) arrangement_playhead: usize,
    pub(super) piano_roll_playhead: usize,
    pub(super) audio_detail_playhead: usize,
    pub(super) focal_headers: usize,
    pub(super) live_meters: usize,
}

fn reading_bits_eq(a: MeterReading, b: MeterReading) -> bool {
    a.level[0].to_bits() == b.level[0].to_bits()
        && a.level[1].to_bits() == b.level[1].to_bits()
        && a.peak_hold[0].to_bits() == b.peak_hold[0].to_bits()
        && a.peak_hold[1].to_bits() == b.peak_hold[1].to_bits()
        && a.clipped == b.clipped
}

fn meter_well_width() -> f32 {
    2.0 * hex_widgets::STEREO_PEAK_BAR_WIDTH + hex_widgets::STEREO_PEAK_BAR_GAP
}

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "playback_subviews_ui_test.rs"]
mod tests;
