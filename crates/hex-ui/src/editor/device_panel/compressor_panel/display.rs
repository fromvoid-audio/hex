//! Interactive compressor displays (`Meters`, `Curve`, `Activity`)
//! with draggable Threshold and Output gain handles. The audible endpoint
//! supplies peak values; the editor owns the selected view, canonical parameter
//! gestures, and a bounded wall-clock activity window.

use super::super::device_meter::DynamicsReading;
use super::super::modulators::live_shape::{self, Shape, Subject};
use crate::{editor::EditorView, theme};
use gpui::{
    Bounds, Context, CursorStyle, Div, Entity, FocusHandle, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels, Point, Subscription, Window,
    canvas, div, point, prelude::*, px, relative, rgb,
};
use hex_devices::device_previews::CompressorTransferCurve;
use hex_engine::NativeDeviceClass;
use hex_project::DeviceId;
use hex_widgets::{ControlStyle, LevelMeterStyle, MeterColors, MeterLevel};
use std::{
    cell::Cell,
    collections::VecDeque,
    rc::Rc,
    time::{Duration, Instant},
};

const HISTORY_DURATION: Duration = Duration::from_secs(3);
const SAMPLE_INTERVAL: Duration = Duration::from_millis(33);
const MAX_SAMPLE_GAP: Duration = Duration::from_millis(250);
const REDUCTION_RANGE_DB: f32 = 36.0;
const FINE_DRAG_SCALE: f32 = 0.2;
const HANDLE_GRAB_TOLERANCE_PX: f32 = 8.0;

pub(super) const THRESHOLD_MIN_DB: f32 = -60.0;
pub(super) const THRESHOLD_MAX_DB: f32 = 0.0;
pub(super) const THRESHOLD_DEFAULT_DB: f32 = -18.0;
pub(super) const OUTPUT_MIN_DB: f32 = 0.0;
pub(super) const OUTPUT_MAX_DB: f32 = 24.0;
pub(super) const OUTPUT_DEFAULT_DB: f32 = 0.0;

pub(in crate::editor::device_panel) type Reading = DynamicsReading;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::editor::device_panel) enum Mode {
    Meters,
    #[default]
    Curve,
    Activity,
}

impl Mode {
    const ALL: [Self; 3] = [Self::Meters, Self::Curve, Self::Activity];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Meters => "meters",
            Self::Curve => "curve",
            Self::Activity => "activity",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HandleTarget {
    Threshold,
    Output,
}

impl HandleTarget {
    fn bounds_db(self) -> (f32, f32) {
        match self {
            Self::Threshold => (THRESHOLD_MIN_DB, THRESHOLD_MAX_DB),
            Self::Output => (OUTPUT_MIN_DB, OUTPUT_MAX_DB),
        }
    }

    pub(super) fn default_db(self) -> f32 {
        match self {
            Self::Threshold => THRESHOLD_DEFAULT_DB,
            Self::Output => OUTPUT_DEFAULT_DB,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HandlePhase {
    Begin,
    Change,
    Commit,
    Cancel,
    Reset,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct CompressorDisplayEvent {
    pub target: HandleTarget,
    pub phase: HandlePhase,
    pub value_db: f32,
}

impl gpui::EventEmitter<CompressorDisplayEvent> for CompressorDisplayView {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragAxis {
    Vertical,
    Horizontal,
}

#[derive(Clone, Copy, Debug)]
struct ActiveDrag {
    target: HandleTarget,
    axis: DragAxis,
    bounds: Bounds<Pixels>,
    last_cursor: Point<Pixels>,
    current_db: f32,
}

#[derive(Default)]
struct History {
    points: VecDeque<(Instant, Reading)>,
    last_update: Option<Instant>,
}

impl History {
    fn peak_reduction(&self) -> Option<f32> {
        self.points
            .iter()
            .map(|(_, reading)| reading.reduction)
            .reduce(f32::max)
    }

    fn update(&mut self, now: Instant, reading: Option<Reading>) {
        let Some(mut reading) = reading else {
            self.points.clear();
            self.last_update = None;
            return;
        };
        // Preserve the measured key and reduction peaks without the extra
        // visual release used by the stationary meter bars.
        [reading.detector, reading.reduction] = reading.activity;
        // This display belongs to one compressor. Parameter edits can replace
        // its meter endpoint while the same device continues playing.
        if self
            .last_update
            .is_some_and(|last| now.saturating_duration_since(last) > MAX_SAMPLE_GAP)
        {
            self.points.clear();
        }
        self.last_update = Some(now);
        while self
            .points
            .front()
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) > HISTORY_DURATION)
        {
            self.points.pop_front();
        }
        // Merge extra repaints into the current time bin, keeping its peaks.
        // The window and minimum spacing bound the buffer to 91 points.
        if let Some((at, last)) = self.points.back_mut()
            && now.saturating_duration_since(*at) < SAMPLE_INTERVAL
        {
            last.input = last.input.max(reading.input);
            last.output = last.output.max(reading.output);
            last.detector = last.detector.max(reading.detector);
            last.reduction = last.reduction.max(reading.reduction);
        } else {
            self.points.push_back((now, reading));
        }
    }
}

fn reading_bits_eq(a: Option<Reading>, b: Option<Reading>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.source == b.source
                && a.input.to_bits() == b.input.to_bits()
                && a.output.to_bits() == b.output.to_bits()
                && a.reduction.to_bits() == b.reduction.to_bits()
                && a.detector.to_bits() == b.detector.to_bits()
        }
        _ => false,
    }
}

fn option_f32_bits_eq(a: Option<f32>, b: Option<f32>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.to_bits() == b.to_bits(),
        _ => false,
    }
}

fn db_to_fraction(db: f32, min_db: f32, max_db: f32) -> f32 {
    let span = max_db - min_db;
    if !db.is_finite() || !span.is_finite() || span <= 0.0 {
        return 0.0;
    }
    ((db - min_db) / span).clamp(0.0, 1.0)
}

fn fraction_to_db(fraction: f32, min_db: f32, max_db: f32) -> f32 {
    if !fraction.is_finite() {
        return min_db;
    }
    (min_db + fraction.clamp(0.0, 1.0) * (max_db - min_db)).clamp(min_db, max_db)
}

fn curve_y_at_fraction(curve: &CompressorTransferCurve, x_fraction: f32) -> f32 {
    let x = x_fraction.clamp(0.0, 1.0);
    let max_index = curve.points.len().saturating_sub(1);
    if max_index == 0 {
        return 0.0;
    }
    let index = x * max_index as f32;
    let lower = (index.floor() as usize).min(max_index);
    let upper = (lower + 1).min(max_index);
    let y = curve.points[lower][1];
    (y + (curve.points[upper][1] - y) * index.fract()).clamp(0.0, 1.0)
}

/// Isolated GPUI entity for one Compressor's live display (`Meters`, `Curve`, or
/// `Activity`). Hosted in the sibling `PlaybackOverlayView` via
/// `EditorView::device_overlay_slot_or_inline` so 60–120 Hz meter, detector-dot,
/// and scrolling activity updates repaint only this display without re-executing
/// `EditorView::render`. Handle drag gestures emit typed events back to
/// `EditorView` for canonical `device_gesture` custody.
struct MeterIds {
    meters_selector: gpui::SharedString,
    in_meter: gpui::SharedString,
    gr_meter: gpui::SharedString,
    out_meter: gpui::SharedString,
    threshold_handle: gpui::SharedString,
    output_handle: gpui::SharedString,
    curve_threshold_handle: gpui::SharedString,
    activity_threshold_handle: gpui::SharedString,
}

impl MeterIds {
    fn new(device: DeviceId) -> Self {
        let raw = device.value();
        Self {
            meters_selector: format!("compressor-meters-{raw}").into(),
            in_meter: format!("compressor-in-meter-{raw}").into(),
            gr_meter: format!("compressor-gr-meter-{raw}").into(),
            out_meter: format!("compressor-out-meter-{raw}").into(),
            threshold_handle: format!("compressor-threshold-handle-{raw}").into(),
            output_handle: format!("compressor-output-handle-{raw}").into(),
            curve_threshold_handle: format!("compressor-curve-threshold-handle-{raw}").into(),
            activity_threshold_handle: format!("compressor-activity-threshold-handle-{raw}").into(),
        }
    }
}

pub(in crate::editor::device_panel) struct CompressorDisplayView {
    device: DeviceId,
    ids: MeterIds,
    mode: Mode,
    reading: Option<Reading>,
    history: History,
    now: Instant,
    threshold_db: Option<f32>,
    output_db: Option<f32>,
    curve: Option<Result<CompressorTransferCurve, String>>,
    meter_colors: MeterColors,
    target: Option<hex_widgets::MeterTargetSpec>,
    display_style: ControlStyle,
    text_color: u32,
    /// Modulated curve or threshold, then modulated output, over their settings.
    live: [Option<gpui::AnyView>; 2],
    in_meter_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    out_meter_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    curve_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    activity_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    drag: Option<ActiveDrag>,
    hovered: Option<HandleTarget>,
    #[cfg(all(test, feature = "ui-test-support"))]
    render_count: usize,
}

struct DisplaySnapshot {
    mode: Mode,
    reading: Option<Reading>,
    now: Instant,
    threshold_db: Option<f32>,
    output_db: Option<f32>,
    curve: Option<Result<CompressorTransferCurve, String>>,
    meter_colors: MeterColors,
    target: Option<hex_widgets::MeterTargetSpec>,
    display_style: ControlStyle,
    text_color: u32,
    live: [Option<gpui::AnyView>; 2],
}

impl CompressorDisplayView {
    fn new(device: DeviceId, snapshot: DisplaySnapshot) -> Self {
        let DisplaySnapshot {
            mode,
            reading,
            now,
            threshold_db,
            output_db,
            curve,
            meter_colors,
            target,
            display_style,
            text_color,
            live,
        } = snapshot;
        let mut history = History::default();
        history.update(now, reading);
        Self {
            device,
            ids: MeterIds::new(device),
            mode,
            reading,
            history,
            now,
            threshold_db,
            output_db,
            curve,
            meter_colors,
            target,
            display_style,
            text_color,
            live,
            in_meter_bounds: Rc::new(Cell::new(None)),
            out_meter_bounds: Rc::new(Cell::new(None)),
            curve_bounds: Rc::new(Cell::new(None)),
            activity_bounds: Rc::new(Cell::new(None)),
            drag: None,
            hovered: None,
            #[cfg(all(test, feature = "ui-test-support"))]
            render_count: 0,
        }
    }

    fn effective_db(&self, target: HandleTarget) -> Option<f32> {
        if let Some(drag) = self.drag
            && drag.target == target
        {
            return Some(drag.current_db);
        }
        match target {
            HandleTarget::Threshold => self.threshold_db,
            HandleTarget::Output => self.output_db,
        }
    }

    fn sync_render(&mut self, snapshot: DisplaySnapshot) -> bool {
        let DisplaySnapshot {
            mode,
            reading,
            now,
            threshold_db,
            output_db,
            curve,
            meter_colors,
            target,
            display_style,
            text_color,
            live,
        } = snapshot;
        let had_history = !self.history.points.is_empty();
        self.history.update(now, reading);
        let activity_scrolling = mode == Mode::Activity
            && (reading.is_some() || had_history || !self.history.points.is_empty());
        let changed = self.mode != mode
            || !reading_bits_eq(self.reading, reading)
            || !option_f32_bits_eq(self.threshold_db, threshold_db)
            || !option_f32_bits_eq(self.output_db, output_db)
            || self.curve != curve
            || self.meter_colors != meter_colors
            || !hex_widgets::MeterTargetSpec::same_bits(self.target, target)
            || self.display_style != display_style
            || self.text_color != text_color
            || self.live != live
            || activity_scrolling;
        self.mode = mode;
        self.reading = reading;
        self.now = now;
        self.threshold_db = threshold_db;
        self.output_db = output_db;
        self.curve = curve;
        self.meter_colors = meter_colors;
        self.target = target;
        self.display_style = display_style;
        self.text_color = text_color;
        self.live = live;
        changed
    }

    fn sync_live(
        &mut self,
        now: Instant,
        reading: Option<Reading>,
        meter_colors: MeterColors,
        target: Option<hex_widgets::MeterTargetSpec>,
        display_style: ControlStyle,
        text_color: u32,
    ) -> bool {
        let had_history = !self.history.points.is_empty();
        self.history.update(now, reading);
        let activity_scrolling = self.mode == Mode::Activity
            && (reading.is_some() || had_history || !self.history.points.is_empty());
        let changed = !reading_bits_eq(self.reading, reading)
            || self.meter_colors != meter_colors
            || !hex_widgets::MeterTargetSpec::same_bits(self.target, target)
            || self.display_style != display_style
            || self.text_color != text_color
            || activity_scrolling;
        self.reading = reading;
        self.now = now;
        self.meter_colors = meter_colors;
        self.target = target;
        self.display_style = display_style;
        self.text_color = text_color;
        changed
    }

    fn sync_target(&mut self, target: Option<hex_widgets::MeterTargetSpec>) -> bool {
        if hex_widgets::MeterTargetSpec::same_bits(self.target, target) {
            return false;
        }
        self.target = target;
        true
    }

    /// Release active pointer drag state without emitting `Cancel`.
    pub(in crate::editor::device_panel) fn release_pointer_capture(
        &mut self,
        cx: &mut Context<Self>,
    ) -> bool {
        let changed = self.drag.take().is_some();
        if changed {
            cx.notify();
        }
        changed
    }

    pub(in crate::editor::device_panel) fn cancel_drag(&mut self, cx: &mut Context<Self>) {
        if let Some(drag) = self.drag.take() {
            cx.emit(CompressorDisplayEvent {
                target: drag.target,
                phase: HandlePhase::Cancel,
                value_db: drag.current_db,
            });
            cx.notify();
        }
    }

    fn begin_handle_press(
        &mut self,
        target: HandleTarget,
        axis: DragAxis,
        bounds_cell: &Rc<Cell<Option<Bounds<Pixels>>>>,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.click_count >= 2 {
            self.drag = None;
            cx.emit(CompressorDisplayEvent {
                target,
                phase: HandlePhase::Reset,
                value_db: target.default_db(),
            });
            cx.notify();
            return;
        }
        let Some(bounds) = bounds_cell.get() else {
            return;
        };
        let Some(current_db) = self.effective_db(target) else {
            return;
        };
        let (min_db, max_db) = target.bounds_db();
        let current_db = current_db.clamp(min_db, max_db);
        let current_fraction = db_to_fraction(current_db, min_db, max_db);
        let (pointer_fraction, handle_distance) = match axis {
            DragAxis::Vertical => {
                if bounds.size.height <= px(0.0) {
                    return;
                }
                let fraction = (bounds.bottom() - event.position.y) / bounds.size.height;
                let handle_y = bounds.bottom() - bounds.size.height * current_fraction;
                (
                    fraction.clamp(0.0, 1.0),
                    (event.position.y - handle_y).abs(),
                )
            }
            DragAxis::Horizontal => {
                if bounds.size.width <= px(0.0) {
                    return;
                }
                let fraction = (event.position.x - bounds.left()) / bounds.size.width;
                let handle_x = bounds.left() + bounds.size.width * current_fraction;
                (
                    fraction.clamp(0.0, 1.0),
                    (event.position.x - handle_x).abs(),
                )
            }
        };
        // Grabbing directly on the handle starts without jumping; clicking
        // elsewhere on the meter or plot snaps straight to the pointer.
        let jumped_db = if handle_distance <= px(HANDLE_GRAB_TOLERANCE_PX) {
            None
        } else {
            Some(fraction_to_db(pointer_fraction, min_db, max_db))
        };
        let start_db = jumped_db.unwrap_or(current_db);
        let cursor = match axis {
            DragAxis::Vertical => CursorStyle::ResizeUpDown,
            DragAxis::Horizontal => CursorStyle::ResizeLeftRight,
        };
        let owner = cx.entity().downgrade();
        let cancelled = owner.clone();
        if !window.capture_pointer(
            cx.entity_id(),
            MouseButton::Left,
            cursor,
            move |event, _, cx| {
                let _ = owner.update(cx, |display, cx| {
                    if let Some(event) = event.downcast_ref::<MouseMoveEvent>() {
                        display.pointer_move(event, cx);
                    } else if let Some(event) = event.downcast_ref::<MouseUpEvent>() {
                        display.pointer_up(event, cx);
                    }
                });
            },
            move |_, cx| {
                let _ = cancelled.update(cx, |display, cx| display.cancel_drag(cx));
            },
            cx,
        ) {
            return;
        }
        self.drag = Some(ActiveDrag {
            target,
            axis,
            bounds,
            last_cursor: event.position,
            current_db: start_db,
        });
        cx.emit(CompressorDisplayEvent {
            target,
            phase: HandlePhase::Begin,
            value_db: current_db,
        });
        if let Some(next_db) = jumped_db
            && (next_db - current_db).abs() > f32::EPSILON
        {
            cx.emit(CompressorDisplayEvent {
                target,
                phase: HandlePhase::Change,
                value_db: next_db,
            });
        }
        cx.notify();
    }

    fn pointer_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(mut drag) = self.drag else {
            return;
        };
        let (min_db, max_db) = drag.target.bounds_db();
        let span = max_db - min_db;
        let delta_fraction = match drag.axis {
            DragAxis::Vertical => {
                if drag.bounds.size.height <= px(0.0) {
                    return;
                }
                (drag.last_cursor.y - event.position.y) / drag.bounds.size.height
            }
            DragAxis::Horizontal => {
                if drag.bounds.size.width <= px(0.0) {
                    return;
                }
                (event.position.x - drag.last_cursor.x) / drag.bounds.size.width
            }
        };
        if !delta_fraction.is_finite() {
            return;
        }
        let scale = if event.modifiers.shift {
            FINE_DRAG_SCALE
        } else {
            1.0
        };
        let next_db = (drag.current_db + delta_fraction * span * scale).clamp(min_db, max_db);
        drag.last_cursor = event.position;
        if (next_db - drag.current_db).abs() <= 1e-4 {
            self.drag = Some(drag);
            return;
        }
        drag.current_db = next_db;
        self.drag = Some(drag);
        cx.emit(CompressorDisplayEvent {
            target: drag.target,
            phase: HandlePhase::Change,
            value_db: next_db,
        });
        cx.notify();
    }

    fn pointer_up(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        if event.button != MouseButton::Left {
            return;
        }
        let Some(drag) = self.drag.take() else {
            return;
        };
        cx.emit(CompressorDisplayEvent {
            target: drag.target,
            phase: HandlePhase::Commit,
            value_db: drag.current_db,
        });
        cx.notify();
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in crate::editor) fn render_count(&self) -> usize {
        self.render_count
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in crate::editor) fn reading(&self) -> Option<Reading> {
        self.reading
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in crate::editor) fn history_len(&self) -> usize {
        self.history.points.len()
    }
}

impl gpui::Render for CompressorDisplayView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(all(test, feature = "ui-test-support"))]
        {
            self.render_count = self.render_count.saturating_add(1);
        }
        let reading = self.reading.unwrap_or_default();
        let threshold_db = self.effective_db(HandleTarget::Threshold);
        let output_db = self.effective_db(HandleTarget::Output);
        let active_target = self.drag.map(|drag| drag.target);
        let hovered_target = self.hovered;
        let content = match self.mode {
            Mode::Meters => {
                let selector = self.ids.meters_selector.clone();
                div()
                    .debug_selector(move || selector.to_string())
                    .flex()
                    .justify_center()
                    .size_full()
                    .gap(px(14.0))
                    .children(self.render_meters(
                        reading,
                        threshold_db,
                        output_db,
                        active_target,
                        hovered_target,
                        cx,
                    ))
            }
            Mode::Curve => {
                let curve = self.render_transfer(
                    threshold_db,
                    reading.detector,
                    active_target == Some(HandleTarget::Threshold),
                    hovered_target == Some(HandleTarget::Threshold),
                    cx,
                );
                div().flex().size_full().child(curve)
            }
            Mode::Activity => self.render_activity(
                threshold_db,
                active_target == Some(HandleTarget::Threshold),
                hovered_target == Some(HandleTarget::Threshold),
                cx,
            ),
        };
        let active_cursor = self.drag.map(|drag| match drag.axis {
            DragAxis::Vertical => CursorStyle::ResizeUpDown,
            DragAxis::Horizontal => CursorStyle::ResizeLeftRight,
        });
        let owner_id = cx.entity_id();
        content
            .relative()
            .font_family(theme::FONT_FAMILY)
            .text_size(px(8.0))
            .text_color(rgb(self.text_color))
            .when_some(active_cursor, |el, cursor| {
                el.child(
                    canvas(
                        |_, _, _| (),
                        move |_, _, window, _| {
                            window.renew_pointer_capture(owner_id, cursor);
                        },
                    )
                    .absolute()
                    .size_0(),
                )
            })
    }
}

impl CompressorDisplayView {
    fn render_meters(
        &self,
        reading: Reading,
        threshold_db: Option<f32>,
        output_db: Option<f32>,
        active_target: Option<HandleTarget>,
        hovered_target: Option<HandleTarget>,
        cx: &mut Context<Self>,
    ) -> [Div; 3] {
        let colors = self.meter_colors;
        let style = self.display_style;
        let level_style = LevelMeterStyle {
            background: style.rail,
            fill: colors.signal,
            above: colors.clipping,
        };
        let input_col = self.interactive_meter_column(
            "in",
            self.ids.in_meter.clone(),
            self.ids.threshold_handle.clone(),
            reading.input,
            HandleTarget::Threshold,
            threshold_db,
            colors.near_peak,
            active_target == Some(HandleTarget::Threshold),
            hovered_target == Some(HandleTarget::Threshold),
            Rc::clone(&self.in_meter_bounds),
            level_style,
            cx,
        );
        let gr_caption: gpui::SharedString =
            if !reading.reduction.is_finite() || reading.reduction <= 0.05 {
                gpui::SharedString::new_static("0.0")
            } else {
                format!("{:.1}", -reading.reduction).into()
            };
        let gr_col = meter_column(
            "gr",
            gr_caption,
            None,
            px(28.0),
            div()
                .w(px(10.0))
                .h_full()
                .child(hex_widgets::reduction_meter(
                    self.ids.gr_meter.clone(),
                    reading.reduction / REDUCTION_RANGE_DB,
                    LevelMeterStyle {
                        fill: theme::color_in(&*cx, theme::PaletteRole::WarmAccent),
                        ..level_style
                    },
                )),
        );
        let output_col = self.interactive_meter_column(
            "out",
            self.ids.out_meter.clone(),
            self.ids.output_handle.clone(),
            reading.output,
            HandleTarget::Output,
            output_db,
            style.accent,
            active_target == Some(HandleTarget::Output),
            hovered_target == Some(HandleTarget::Output),
            Rc::clone(&self.out_meter_bounds),
            level_style,
            cx,
        );
        [input_col, gr_col, output_col]
    }

    #[allow(clippy::too_many_arguments)]
    fn interactive_meter_column(
        &self,
        label: &str,
        meter_selector: gpui::SharedString,
        handle_selector: gpui::SharedString,
        peak: f32,
        target: HandleTarget,
        handle_db: Option<f32>,
        resting_color: u32,
        active: bool,
        hovered: bool,
        bounds_cell: Rc<Cell<Option<Bounds<Pixels>>>>,
        level_style: LevelMeterStyle,
        cx: &mut Context<Self>,
    ) -> Div {
        let colors = self.meter_colors;
        let style = self.display_style;
        let (min_db, max_db) = target.bounds_db();
        let handle_color = if active || hovered {
            style.accent
        } else {
            resting_color
        };
        let meter = hex_widgets::signal_meter_with_target(
            meter_selector,
            MeterLevel::fraction_from_amplitude(peak),
            LevelMeterStyle {
                fill: colors.color(MeterLevel::from_amplitude(peak, false)),
                ..level_style
            },
            self.target
                .and_then(|spec| spec.resolve_60db_amplitude(peak)),
        );
        let (caption, caption_color) = if active && let Some(db) = handle_db {
            let text: gpui::SharedString = match target {
                HandleTarget::Threshold => format!("{db:.1}").into(),
                HandleTarget::Output => format!("+{db:.1}").into(),
            };
            (text, Some(style.accent))
        } else {
            let amplitude_db = 20.0 * peak.log10();
            let text: gpui::SharedString = if amplitude_db.is_finite() {
                format!("{amplitude_db:.1}").into()
            } else {
                gpui::SharedString::new_static("−∞")
            };
            (text, None)
        };
        let bounds_for_probe = Rc::clone(&bounds_cell);
        let bounds_for_press = Rc::clone(&bounds_cell);
        let fraction = handle_db.map(|db| db_to_fraction(db, min_db, max_db));
        let interactive_well = div()
            .id(gpui::ElementId::Name(handle_selector.clone()))
            .relative()
            .w(px(24.0))
            .h_full()
            .flex()
            .cursor(CursorStyle::ResizeUpDown)
            .on_hover(cx.listener(move |display, is_hovered, _, cx| {
                let next = if *is_hovered {
                    Some(target)
                } else if display.hovered == Some(target) {
                    None
                } else {
                    display.hovered
                };
                if display.hovered != next {
                    display.hovered = next;
                    cx.notify();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |display, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    display.begin_handle_press(
                        target,
                        DragAxis::Vertical,
                        &bounds_for_press,
                        event,
                        window,
                        cx,
                    );
                }),
            )
            .child(
                div()
                    .relative()
                    .ml(px(2.0))
                    .w(px(10.0))
                    .h_full()
                    .child(meter.when_some(fraction, |meter, fraction| {
                        meter.child(
                            div()
                                .absolute()
                                .left_0()
                                .right_0()
                                .bottom(relative(fraction))
                                .h(px(if active || hovered { 1.5 } else { 1.0 }))
                                .bg(rgb(handle_color)),
                        )
                    }))
                    .children(self.live_layer(target))
                    .child(
                        canvas(
                            move |bounds, _, _| {
                                bounds_for_probe.set(Some(bounds));
                            },
                            |_, _, _, _| (),
                        )
                        .absolute()
                        .inset_0(),
                    ),
            )
            .when_some(fraction, |well, fraction| {
                well.child(
                    div()
                        .debug_selector(move || handle_selector.to_string())
                        .absolute()
                        .left(px(12.0))
                        .bottom(relative(fraction))
                        .mb(px(-6.0))
                        .w(px(12.0))
                        .h(px(12.0))
                        .flex()
                        .items_center()
                        .pl(px(1.0))
                        .child(left_triangle_handle(handle_color, active)),
                )
            });
        meter_column(label, caption, caption_color, px(34.0), interactive_well)
    }

    fn render_transfer(
        &self,
        threshold_db: Option<f32>,
        detector: f32,
        active: bool,
        hovered: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let device = self.device;
        let colors = self.meter_colors;
        let style = self.display_style;
        let graph = div()
            .debug_selector(move || format!("compressor-transfer-{}", device.value()))
            .h_full()
            .flex_1()
            .min_w_0();
        let Some(curve) = self.curve.as_ref() else {
            return graph;
        };
        let curve = match curve {
            Ok(curve) => curve,
            Err(error) => {
                return graph.child(theme::text(format!("preview unavailable · {error}")));
            }
        };
        let Some(plot) =
            hex_widgets::curve_plot(curve.points, style, hex_widgets::CurvePlotGrid::Horizontal)
        else {
            return graph;
        };
        let threshold_fraction =
            threshold_db.map(|db| db_to_fraction(db, THRESHOLD_MIN_DB, THRESHOLD_MAX_DB));
        let marker_color = theme::color_in(&*cx, theme::PaletteRole::WarmAccent);
        let knee_point = threshold_fraction.map(|x| [x, curve_y_at_fraction(curve, x)]);
        let handle_color = if active || hovered {
            style.accent
        } else {
            colors.near_peak
        };
        let bounds_for_probe = Rc::clone(&self.curve_bounds);
        let bounds_for_press = Rc::clone(&self.curve_bounds);
        let handle_selector = self.ids.curve_threshold_handle.clone();
        let marker = detector_marker(curve, detector);
        let points = curve.points;
        let plot = plot
            .id(("compressor-transfer-plot", device.value()))
            .overflow_hidden()
            .cursor(CursorStyle::ResizeLeftRight)
            .on_hover(cx.listener(|display, is_hovered, _, cx| {
                let next = if *is_hovered {
                    Some(HandleTarget::Threshold)
                } else if display.hovered == Some(HandleTarget::Threshold) {
                    None
                } else {
                    display.hovered
                };
                if display.hovered != next {
                    display.hovered = next;
                    cx.notify();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |display, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    display.begin_handle_press(
                        HandleTarget::Threshold,
                        DragAxis::Horizontal,
                        &bounds_for_press,
                        event,
                        window,
                        cx,
                    );
                }),
            )
            .child(
                canvas(
                    move |bounds, _, _| {
                        bounds_for_probe.set(Some(bounds));
                    },
                    move |bounds, _, window, _| {
                        let pos = |x: f32, y_up: f32| {
                            point(
                                bounds.origin.x + bounds.size.width * x,
                                bounds.origin.y + bounds.size.height * (1.0 - y_up),
                            )
                        };
                        // Shade the difference from unity, including makeup and dry/wet.
                        // The input spans -60..0 dB and the output spans -66..24 dB.
                        let unity_y = |x: f32| (6.0 + 60.0 * x) / 90.0;
                        let mut area = PathBuilder::fill();
                        area.move_to(pos(0.0, unity_y(0.0)));
                        for &[x, y] in &points {
                            area.line_to(pos(x, y));
                        }
                        area.line_to(pos(1.0, unity_y(1.0)));
                        area.close();
                        if let Ok(path) = area.build() {
                            window.paint_path(
                                path,
                                gpui::Hsla::from(rgb(style.accent)).opacity(0.16),
                            );
                        }
                        let mut unity = PathBuilder::stroke(px(0.7));
                        for i in 0..22 {
                            let x = i as f32 / 22.0;
                            let end = x + 0.5 / 22.0;
                            unity.move_to(pos(x, unity_y(x)));
                            unity.line_to(pos(end, unity_y(end)));
                        }
                        if let Ok(path) = unity.build() {
                            window
                                .paint_path(path, gpui::Hsla::from(rgb(style.muted)).opacity(0.55));
                        }
                        if let Some([x, y]) = marker {
                            let mut change = PathBuilder::stroke(px(1.0));
                            change.move_to(pos(x, unity_y(x)));
                            change.line_to(pos(x, y));
                            if let Ok(path) = change.build() {
                                window.paint_path(path, rgb(marker_color));
                            }
                        }
                        if let Some([x, y]) = knee_point {
                            let mut guide =
                                PathBuilder::stroke(px(if active || hovered { 1.0 } else { 0.5 }));
                            guide.move_to(pos(x, 0.0));
                            guide.line_to(pos(x, y));
                            if let Ok(path) = guide.build() {
                                window.paint_path(path, rgb(handle_color));
                            }
                        }
                    },
                )
                .absolute()
                .inset_0(),
            )
            .when_some(marker, |plot, [x, y]| {
                plot.child(
                    div()
                        .debug_selector(move || {
                            format!("compressor-detector-marker-{}", device.value())
                        })
                        .absolute()
                        .left(relative(x))
                        .top(relative(1.0 - y))
                        .ml(px(-2.5))
                        .mt(px(-2.5))
                        .size(px(5.0))
                        .rounded_full()
                        .bg(rgb(marker_color)),
                )
            })
            .when_some(knee_point, |plot, [x, y]| {
                plot.child(
                    div()
                        .debug_selector(move || handle_selector.to_string())
                        .absolute()
                        .left(relative(x))
                        .top(relative(1.0 - y))
                        .ml(px(-5.0))
                        .mt(px(-5.0))
                        .size(px(10.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .size(px(if active { 8.0 } else { 7.0 }))
                                .rounded_full()
                                .bg(rgb(handle_color))
                                .border_1()
                                .border_color(rgb(style.background)),
                        ),
                )
            })
            .children(self.live_layer(HandleTarget::Threshold));
        graph
            .flex()
            .flex_col()
            .child(plot.flex_1().min_h_0())
            .child(
                div()
                    .flex()
                    .justify_between()
                    .h(px(12.0))
                    .flex_shrink_0()
                    .items_center()
                    .text_color(rgb(style.muted))
                    .relative()
                    .child(theme::text("−60"))
                    .children(
                        [(0.25, "−45"), (0.5, "−30"), (0.75, "−15")].map(|(x, label)| {
                            div()
                                .absolute()
                                .left(relative(x))
                                .w(px(20.0))
                                .ml(px(-10.0))
                                .text_center()
                                .child(theme::text(label))
                        }),
                    )
                    .child(theme::text("0")),
            )
    }

    fn render_activity(
        &self,
        threshold_db: Option<f32>,
        active: bool,
        hovered: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let device = self.device;
        let colors = self.meter_colors;
        let style = self.display_style;
        let reduction = theme::color_in(&*cx, theme::PaletteRole::WarmAccent);
        let traces = [
            ("in", style.muted),
            ("out", colors.signal),
            ("key", style.accent),
            ("gr", reduction),
        ];
        let now = self.now;
        let points: Vec<_> = self
            .history
            .points
            .iter()
            .map(|(at, reading)| {
                let x = 1.0
                    - now.saturating_duration_since(*at).as_secs_f32()
                        / HISTORY_DURATION.as_secs_f32();
                let y = [
                    1.0 - MeterLevel::fraction_from_amplitude(reading.input),
                    1.0 - MeterLevel::fraction_from_amplitude(reading.output),
                    1.0 - MeterLevel::fraction_from_amplitude(reading.detector),
                    (reading.reduction / REDUCTION_RANGE_DB).clamp(0.0, 1.0),
                ];
                (x, y)
            })
            .collect();
        let threshold_fraction =
            threshold_db.map(|db| db_to_fraction(db, THRESHOLD_MIN_DB, THRESHOLD_MAX_DB));
        let handle_color = if active || hovered {
            style.accent
        } else {
            colors.near_peak
        };
        let bounds_for_probe = Rc::clone(&self.activity_bounds);
        let bounds_for_press = Rc::clone(&self.activity_bounds);
        let handle_selector = self.ids.activity_threshold_handle.clone();
        div()
            .debug_selector(move || format!("compressor-activity-{}", device.value()))
            .flex()
            .flex_col()
            .size_full()
            .child(
                div()
                    .flex()
                    .justify_between()
                    .flex_shrink_0()
                    .px(px(1.0))
                    .child(
                        div()
                            .flex()
                            .gap(px(3.0))
                            .children(traces.map(|(label, color)| {
                                div().text_color(rgb(color)).child(theme::text(label))
                            })),
                    )
                    .child(theme::text(self.history.peak_reduction().map_or_else(
                        || "3s · idle".to_owned(),
                        |peak| format!("3s peak {peak:.1}db"),
                    ))),
            )
            .child(
                div()
                    .id(("compressor-activity-canvas", device.value()))
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .bg(rgb(style.background))
                    .border_1()
                    .border_color(rgb(style.border))
                    .cursor(CursorStyle::ResizeUpDown)
                    .on_hover(cx.listener(|display, is_hovered, _, cx| {
                        let next = if *is_hovered {
                            Some(HandleTarget::Threshold)
                        } else if display.hovered == Some(HandleTarget::Threshold) {
                            None
                        } else {
                            display.hovered
                        };
                        if display.hovered != next {
                            display.hovered = next;
                            cx.notify();
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |display, event: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            display.begin_handle_press(
                                HandleTarget::Threshold,
                                DragAxis::Vertical,
                                &bounds_for_press,
                                event,
                                window,
                                cx,
                            );
                        }),
                    )
                    .child(
                        canvas(
                            move |bounds, _, _| {
                                bounds_for_probe.set(Some(bounds));
                            },
                            move |bounds, _, window, _| {
                                let position = |x, y| {
                                    point(
                                        bounds.origin.x + bounds.size.width * x,
                                        bounds.origin.y + bounds.size.height * y,
                                    )
                                };
                                let mut grid = PathBuilder::stroke(px(0.5));
                                for i in 1..6 {
                                    let x = i as f32 / 6.0;
                                    grid.move_to(position(x, 0.0));
                                    grid.line_to(position(x, 1.0));
                                }
                                for fraction in [0.2, 0.4, 0.6, 0.8] {
                                    grid.move_to(position(0.0, fraction));
                                    grid.line_to(position(1.0, fraction));
                                }
                                if let Ok(path) = grid.build() {
                                    window.paint_path(path, rgb(style.rail));
                                }
                                if let Some(fraction) = threshold_fraction {
                                    let y = 1.0 - fraction;
                                    let mut threshold =
                                        PathBuilder::stroke(px(if active || hovered {
                                            1.5
                                        } else {
                                            1.0
                                        }));
                                    threshold.move_to(position(0.0, y));
                                    threshold.line_to(position(1.0, y));
                                    if let Ok(path) = threshold.build() {
                                        window.paint_path(path, rgb(handle_color));
                                    }
                                }
                                // Attenuation hangs from unity while the key rises
                                // from silence. Their overlap shows the recovery tail.
                                if let (Some((first, _)), Some((last, _))) =
                                    (points.first(), points.last())
                                    && last > first
                                {
                                    for (lane, edge, color) in
                                        [(2, 1.0, style.accent), (3, 0.0, reduction)]
                                    {
                                        let mut area = PathBuilder::fill();
                                        area.move_to(position(*first, edge));
                                        for (x, y) in &points {
                                            area.line_to(position(*x, y[lane]));
                                        }
                                        area.line_to(position(*last, edge));
                                        area.close();
                                        if let Ok(path) = area.build() {
                                            window.paint_path(
                                                path,
                                                gpui::Hsla::from(rgb(color)).opacity(0.14),
                                            );
                                        }
                                    }
                                }
                                for (lane, (_, color)) in traces.into_iter().enumerate() {
                                    let mut trace =
                                        PathBuilder::stroke(px(if lane >= 2 { 1.6 } else { 1.0 }));
                                    for (index, (x, y)) in points.iter().enumerate() {
                                        if index == 0 {
                                            trace.move_to(position(*x, y[lane]));
                                        } else {
                                            trace.line_to(position(*x, y[lane]));
                                        }
                                    }
                                    if let Ok(path) = trace.build() {
                                        window.paint_path(path, rgb(color));
                                    }
                                }
                            },
                        )
                        .size_full(),
                    )
                    .when_some(threshold_fraction, |plot, fraction| {
                        plot.child(
                            div()
                                .debug_selector(move || handle_selector.to_string())
                                .absolute()
                                .right(px(0.0))
                                .bottom(relative(fraction))
                                .mb(px(-6.0))
                                .w(px(11.0))
                                .h(px(12.0))
                                .flex()
                                .items_center()
                                .justify_end()
                                .pr(px(1.0))
                                .child(left_triangle_handle(handle_color, active)),
                        )
                    })
                    .children(self.live_layer(HandleTarget::Threshold)),
            )
    }

    fn live_layer(&self, target: HandleTarget) -> Option<Div> {
        let index = usize::from(target == HandleTarget::Output);
        let live = self.live[index].clone()?;
        Some(div().absolute().inset_0().child(live))
    }
}

pub(in crate::editor::device_panel) fn left_triangle_handle(color: u32, emphasized: bool) -> Div {
    let width = if emphasized { 9.0 } else { 8.0 };
    let height = if emphasized { 9.0 } else { 8.0 };
    div().w(px(width)).h(px(height)).child(
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let mut triangle = PathBuilder::fill();
                triangle.move_to(point(bounds.left(), bounds.center().y));
                triangle.line_to(point(bounds.right(), bounds.top()));
                triangle.line_to(point(bounds.right(), bounds.bottom()));
                triangle.close();
                if let Ok(path) = triangle.build() {
                    window.paint_path(path, rgb(color));
                }
            },
        )
        .size_full(),
    )
}

fn meter_column(
    label: &str,
    reading: gpui::SharedString,
    caption_color: Option<u32>,
    width: Pixels,
    level: impl IntoElement,
) -> Div {
    div()
        .w(width)
        .flex_shrink_0()
        .h_full()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(2.0))
        .child(theme::text(label))
        .child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .justify_center()
                .child(level),
        )
        .child(
            div()
                .when_some(caption_color, |caption, color| {
                    caption.text_color(rgb(color))
                })
                .child(theme::text(reading)),
        )
}

fn detector_marker(curve: &CompressorTransferCurve, detector: f32) -> Option<[f32; 2]> {
    if !detector.is_finite() || detector < 0.001 {
        return None;
    }
    let x = MeterLevel::fraction_from_amplitude(detector);
    Some([x, curve_y_at_fraction(curve, x)])
}

pub(in crate::editor::device_panel) struct DisplayState {
    view: Entity<CompressorDisplayView>,
    _subscription: Subscription,
    focus: [FocusHandle; 3],
}

impl DisplayState {
    pub(in crate::editor::device_panel) fn entity_id(&self) -> gpui::EntityId {
        self.view.entity_id()
    }

    pub(in crate::editor::device_panel) fn release_pointer_capture(
        &self,
        cx: &mut Context<EditorView>,
    ) {
        self.view
            .update(cx, |display, cx| display.release_pointer_capture(cx));
    }

    pub(in crate::editor::device_panel) fn cancel_drag(&self, cx: &mut Context<EditorView>) {
        self.view.update(cx, |display, cx| display.cancel_drag(cx));
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
pub(in crate::editor::device_panel) fn view_for_test(
    view: &EditorView,
    device: DeviceId,
) -> Option<Entity<CompressorDisplayView>> {
    view.device_panel
        .compressor_displays
        .get(&device)
        .map(|state| state.view.clone())
}

/// Refresh all mounted Compressor display entities directly on tick/vsync
/// without forcing a full-window `EditorView::render`.
pub(in crate::editor::device_panel) fn tick_isolated(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
) {
    if !view.audio_detail.clip_view_open
        || !view.device_panel.active
        || view.device_panel.compressor_displays.is_empty()
    {
        return;
    }
    let mounted: Vec<_> = view
        .device_panel
        .compressor_displays
        .iter()
        .filter(|(id, _)| !view.device_panel.collapsed.contains(id))
        .map(|(&id, state)| (id, state.view.clone()))
        .collect();
    if mounted.is_empty() {
        return;
    }
    let active_theme = theme::ActiveTheme::get(cx);
    let now = Instant::now();
    let colors = theme::meter_colors(active_theme);
    let style = theme::device_style(active_theme, theme::DeviceStyleRole::Display);
    let target = theme::meter_target_spec(active_theme, style.rail, view.active_target_gain_db());
    let text_color = theme::color_in(active_theme, theme::PaletteRole::Text);
    let mut any_changed = false;
    for (id, entity) in mounted {
        let Some(device) = view
            .state
            .as_ref()
            .and_then(|state| state.project.device(id).cloned())
            .filter(|device| {
                hex_devices::effect_panel_type(device.state().type_id()).as_str()
                    == Ok("hex.compressor")
            })
        else {
            continue;
        };
        let reading = super::super::device_meter::dynamics_reading(view, &device);
        let changed = entity.update(cx, |display, cx| {
            let changed = display.sync_live(now, reading, colors, target, style, text_color);
            if changed {
                cx.notify();
            }
            changed
        });
        any_changed |= changed;
    }
    if any_changed {
        view.audio_pub.playback_subviews.mark_tick_activity();
    }
}

pub(in crate::editor::device_panel) fn sync_target_gain(
    view: &EditorView,
    cx: &mut Context<EditorView>,
) {
    if view.device_panel.compressor_displays.is_empty() {
        return;
    }
    let active_theme = theme::ActiveTheme::get(cx);
    let style = theme::device_style(active_theme, theme::DeviceStyleRole::Display);
    let target = theme::meter_target_spec(active_theme, style.rail, view.active_target_gain_db());
    for state in view.device_panel.compressor_displays.values() {
        state.view.update(cx, |display, cx| {
            if display.sync_target(target) {
                cx.notify();
            }
        });
    }
}

pub(super) fn mode_buttons(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    mode: Mode,
) -> Div {
    let mut row = div().flex().h(px(20.0)).flex_shrink_0();
    let Some(display) = view.device_panel.compressor_displays.get(&device) else {
        return row;
    };
    let active_theme = theme::ActiveTheme::get(cx);
    for (index, (target, focus)) in Mode::ALL.into_iter().zip(&display.focus).enumerate() {
        let click_focus = focus.clone();
        row = row.child(
            super::navigation::button(
                active_theme,
                device,
                super::navigation::Icon::View(target),
                mode == target,
            )
            .debug_selector(move || {
                format!("compressor-view-{}-{}", target.label(), device.value())
            })
            .track_focus(focus)
            .on_click(cx.listener(move |view, _, window, cx| {
                click_focus.focus(window);
                view.device_panel.compressor_modes.insert(device, target);
                cx.notify();
            }))
            .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                let modifiers = event.keystroke.modifiers;
                if modifiers.control || modifiers.alt || modifiers.platform || modifiers.shift {
                    return;
                }
                let next = match event.keystroke.key.as_str() {
                    "left" => (index + Mode::ALL.len() - 1) % Mode::ALL.len(),
                    "right" => (index + 1) % Mode::ALL.len(),
                    "enter" | "space" => index,
                    _ => return,
                };
                if let Some(display) = view.device_panel.compressor_displays.get(&device) {
                    display.focus[next].focus(window);
                    view.device_panel
                        .compressor_modes
                        .insert(device, Mode::ALL[next]);
                    cx.notify();
                    cx.stop_propagation();
                }
            })),
        );
    }
    row
}

#[allow(clippy::too_many_arguments)]
fn live_views(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    subject: Subject<'_>,
    mode: Mode,
) -> [Option<gpui::AnyView>; 2] {
    let level = |state: &_, parameter, target: HandleTarget| {
        let (min, max) = target.bounds_db();
        let db = live_shape::float(state, NativeDeviceClass::Effect, parameter)?;
        Some(db_to_fraction(db, min, max))
    };
    let main = live_shape::live_view(view, cx, subject, move |state| {
        let threshold = level(state, super::THRESHOLD, HandleTarget::Threshold)?;
        if mode != Mode::Curve {
            return Some(Shape::Levels(vec![threshold]));
        }
        let curve = hex_devices::device_previews::native_compressor_transfer_curve(state).ok()?;
        Some(Shape::Curve {
            node: Some([threshold, curve_y_at_fraction(&curve, threshold)]),
            points: curve.points.to_vec(),
        })
    });
    let output = (mode == Mode::Meters)
        .then(|| {
            live_shape::live_view(view, cx, subject, move |state| {
                level(state, super::OUTPUT, HandleTarget::Output)
                    .map(|level| Shape::Levels(vec![level]))
            })
        })
        .flatten();
    [main, output]
}

pub(super) fn render(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    subject: Subject<'_>,
    mode: Mode,
    reading: Option<Reading>,
    [threshold_db, output_db]: [Option<f32>; 2],
    curve: Option<Result<CompressorTransferCurve, String>>,
) -> Div {
    let device = subject.device();
    let live = live_views(view, cx, subject, mode);
    let active_theme = theme::ActiveTheme::get(cx);
    let now = Instant::now();
    let colors = theme::meter_colors(active_theme);
    let style = theme::device_style(active_theme, theme::DeviceStyleRole::Display);
    let target = theme::meter_target_spec(active_theme, style.rail, view.active_target_gain_db());
    let text_color = theme::color_in(active_theme, theme::PaletteRole::Text);
    let snapshot = DisplaySnapshot {
        mode,
        reading,
        now,
        threshold_db,
        output_db,
        curve,
        meter_colors: colors,
        target,
        display_style: style,
        text_color,
        live,
    };
    let display_entity = if let Some(existing) = view.device_panel.compressor_displays.get(&device)
    {
        let entity = existing.view.clone();
        entity.update(cx, |display, cx| {
            if display.sync_render(snapshot) {
                cx.notify();
            }
        });
        entity
    } else {
        let entity = cx.new(|_| CompressorDisplayView::new(device, snapshot));
        let generation = view.project_generation;
        let subscription = cx.subscribe(
            &entity,
            move |view, display, event: &CompressorDisplayEvent, cx| {
                if view.project_generation == generation {
                    super::handle_display_event(view, device, display.entity_id(), *event, cx);
                }
            },
        );
        view.device_panel.compressor_displays.insert(
            device,
            DisplayState {
                view: entity.clone(),
                _subscription: subscription,
                focus: std::array::from_fn(|_| cx.focus_handle().tab_index(0).tab_stop(true)),
            },
        );
        entity
    };
    div()
        .flex()
        .flex_1()
        .w_full()
        .h_full()
        .min_h_0()
        .overflow_hidden()
        .child(view.device_overlay_slot_or_inline(display_entity))
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;

    #[test]
    fn history_preserves_peaks_across_meter_changes_until_a_gap_or_stop() {
        let mut history = History::default();
        let start = Instant::now();
        let sample = Reading {
            input: 0.5,
            output: 0.25,
            reduction: 12.0,
            activity: [0.1, 6.0],
            ..Reading::default()
        };
        history.update(start, Some(sample));
        let transient = Reading {
            input: 0.25,
            output: 0.4,
            reduction: 11.0,
            activity: [0.9, 7.0],
            ..sample
        };
        history.update(start + Duration::from_millis(10), Some(transient));
        let (_, peak) = history.points[0];
        assert_eq!(peak.detector, 0.9);
        assert_eq!([peak.input, peak.output, peak.reduction], [0.5, 0.4, 7.0]);
        history.update(start + SAMPLE_INTERVAL, Some(sample));
        assert_eq!(history.peak_reduction(), Some(7.0));
        for index in 2..200 {
            history.update(start + SAMPLE_INTERVAL * index, Some(sample));
        }
        assert_eq!(history.points.len(), 91);
        assert_eq!(history.peak_reduction(), Some(6.0));
        let replacement = start + SAMPLE_INTERVAL * 200;
        history.update(
            replacement,
            Some(Reading {
                source: 1,
                ..transient
            }),
        );
        assert_eq!(history.points.len(), 91);
        assert_eq!(history.peak_reduction(), Some(7.0));

        let resumed = replacement + MAX_SAMPLE_GAP + SAMPLE_INTERVAL;
        history.update(resumed, Some(sample));
        assert_eq!(history.points.len(), 1);
        history.update(resumed + SAMPLE_INTERVAL, None);
        assert_eq!(history.peak_reduction(), None);
    }

    #[test]
    fn curve_marker_interpolates_at_the_live_detector_level() {
        let curve = CompressorTransferCurve {
            points: std::array::from_fn(|index| {
                let x = index as f32 / 128.0;
                [x, x * 0.5]
            }),
        };
        let [x, y] = detector_marker(&curve, 10.0_f32.powf(-29.0 / 20.0)).unwrap();
        assert!((x - 31.0 / 60.0).abs() < 1e-6);
        assert!((y - 31.0 / 120.0).abs() < 1e-6);
        assert_eq!(detector_marker(&curve, 0.0), None);
    }

    #[test]
    fn db_fraction_helpers_clamp_non_finite_and_out_of_range_inputs() {
        assert_eq!(
            db_to_fraction(-18.0, THRESHOLD_MIN_DB, THRESHOLD_MAX_DB),
            0.7
        );
        assert_eq!(
            db_to_fraction(f32::NAN, THRESHOLD_MIN_DB, THRESHOLD_MAX_DB),
            0.0
        );
        assert_eq!(fraction_to_db(0.5, OUTPUT_MIN_DB, OUTPUT_MAX_DB), 12.0);
        assert_eq!(
            fraction_to_db(f32::INFINITY, OUTPUT_MIN_DB, OUTPUT_MAX_DB),
            OUTPUT_MIN_DB
        );
    }

    #[test]
    fn sync_live_notifies_on_reading_and_activity_scroll_and_idles_when_stopped() {
        let start = Instant::now();
        let active_theme = theme::ActiveTheme::default();
        let colors = theme::meter_colors(active_theme);
        let style = theme::device_style(active_theme, theme::DeviceStyleRole::Display);
        let text_color = theme::color_in(active_theme, theme::PaletteRole::Text);
        let device = hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 8)
            .and_then(|mut editor| {
                let hex_project::Created::Track(track) =
                    editor.execute(hex_project::Command::from(
                        hex_project::TrackCommand::AddTrack { name: "c".into() },
                    ))?
                else {
                    unreachable!();
                };
                let hex_project::Created::Device(id) = editor.execute(
                    hex_project::Command::from(hex_project::DeviceCommand::InsertDevice {
                        track,
                        before: None,
                        state: hex_engine::default_native_device_state(
                            hex_lattice_contract::DeviceTypeId::from_static("hex.compressor"),
                        )
                        .unwrap(),
                    }),
                )?
                else {
                    unreachable!();
                };
                Ok(id)
            })
            .unwrap();

        let mut view = CompressorDisplayView::new(
            device,
            DisplaySnapshot {
                mode: Mode::Curve,
                reading: None,
                now: start,
                threshold_db: Some(-18.0),
                output_db: Some(0.0),
                curve: None,
                meter_colors: colors,
                target: None,
                display_style: style,
                text_color,
                live: [None, None],
            },
        );
        // Idle when stopped with no reading.
        assert!(!view.sync_live(
            start + SAMPLE_INTERVAL,
            None,
            colors,
            None,
            style,
            text_color,
        ));

        // New reading notifies; identical reading in Curve mode stays quiet.
        let reading = Reading {
            source: 7,
            input: 0.6,
            output: 0.3,
            reduction: 6.0,
            detector: 0.5,
            activity: [0.5, 6.0],
        };
        assert!(view.sync_live(
            start + SAMPLE_INTERVAL * 2,
            Some(reading),
            colors,
            None,
            style,
            text_color,
        ));
        assert!(!view.sync_live(
            start + SAMPLE_INTERVAL * 3,
            Some(reading),
            colors,
            None,
            style,
            text_color,
        ));

        // In Activity mode, steady readings still notify every frame so the 3 s trace scrolls.
        assert!(view.sync_render(DisplaySnapshot {
            mode: Mode::Activity,
            reading: Some(reading),
            now: start + SAMPLE_INTERVAL * 4,
            threshold_db: Some(-18.0),
            output_db: Some(0.0),
            curve: None,
            meter_colors: colors,
            target: None,
            display_style: style,
            text_color,
            live: [None, None],
        }));
        assert!(view.sync_live(
            start + SAMPLE_INTERVAL * 5,
            Some(reading),
            colors,
            None,
            style,
            text_color,
        ));
        assert!(view.history_len() >= 2);

        // Stop clears history and notifies once, then idles cleanly.
        assert!(view.sync_live(
            start + SAMPLE_INTERVAL * 6,
            None,
            colors,
            None,
            style,
            text_color,
        ));
        assert_eq!(view.history_len(), 0);
        assert!(!view.sync_live(
            start + SAMPLE_INTERVAL * 7,
            None,
            colors,
            None,
            style,
            text_color,
        ));
    }
}
