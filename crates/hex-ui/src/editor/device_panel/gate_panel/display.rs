//! Interactive Ableton-style Gate live activity & level display with draggable
//! Threshold (moving Return to preserve hysteresis), Return, and Floor handles.
//! Hosted in the sibling `PlaybackOverlayView` via
//! `EditorView::device_overlay_slot_or_inline` so 60–120 Hz meter/activity
//! updates repaint only this display without re-executing `EditorView::render`.

use super::super::compressor_panel::display::left_triangle_handle;
use super::super::device_meter::DynamicsReading;
use super::super::modulators::live_shape::{self, Shape, Subject};
use crate::{editor::EditorView, theme};
use gpui::{
    Bounds, Context, CursorStyle, Div, Entity, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, PathBuilder, Pixels, Point, Subscription, Window, canvas, div, point, prelude::*,
    px, relative, rgb,
};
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
const ACTIVITY_MIN_DB: f32 = -72.0;
const ACTIVITY_MAX_DB: f32 = 0.0;
const FLOOR_RANGE_DB: f32 = 80.0;
const FINE_DRAG_SCALE: f32 = 0.2;
const HANDLE_GRAB_TOLERANCE_PX: f32 = 8.0;

pub(super) const THRESHOLD_MIN_DB: f32 = -72.0;
pub(super) const THRESHOLD_MAX_DB: f32 = 0.0;
pub(super) const THRESHOLD_DEFAULT_DB: f32 = -40.0;
pub(super) const RETURN_MIN_DB: f32 = -84.0;
pub(super) const RETURN_DEFAULT_DB: f32 = -45.0;
pub(super) const FLOOR_MIN_DB: f32 = -80.0;
pub(super) const FLOOR_MAX_DB: f32 = 0.0;
pub(super) const FLOOR_DEFAULT_DB: f32 = -60.0;

pub(in crate::editor::device_panel) type Reading = DynamicsReading;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GateHandleTarget {
    Threshold,
    Return,
    Floor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GateHandlePhase {
    Begin,
    Change,
    Commit,
    Cancel,
    Reset,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct GateDisplayEvent {
    pub target: GateHandleTarget,
    pub phase: GateHandlePhase,
    pub threshold_db: f32,
    pub return_db: f32,
    pub floor_db: f32,
}

impl gpui::EventEmitter<GateDisplayEvent> for GateDisplayView {}

#[derive(Clone, Copy, Debug)]
struct ActiveDrag {
    target: GateHandleTarget,
    bounds: Bounds<Pixels>,
    last_cursor: Point<Pixels>,
    hysteresis_db: f32,
    threshold_db: f32,
    return_db: f32,
    floor_db: f32,
}

#[derive(Default)]
struct History {
    points: VecDeque<(Instant, Reading)>,
    last_update: Option<Instant>,
}

impl History {
    fn update(&mut self, now: Instant, reading: Option<Reading>) {
        let Some(reading) = reading else {
            self.points.clear();
            self.last_update = None;
            return;
        };
        if self
            .last_update
            .is_some_and(|last| now.saturating_duration_since(last) > MAX_SAMPLE_GAP)
            || self
                .points
                .back()
                .is_some_and(|(_, last)| last.source != reading.source)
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
        if let Some((at, last)) = self.points.back_mut()
            && now.saturating_duration_since(*at) < SAMPLE_INTERVAL
        {
            last.input = last.input.max(reading.input);
            last.output = last.output.max(reading.output);
            last.reduction = last.reduction.max(reading.reduction);
            last.detector = last.detector.max(reading.detector);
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

fn amplitude_to_gate_fraction(amplitude: f32) -> f32 {
    if !amplitude.is_finite() || amplitude <= 0.0 {
        return 0.0;
    }
    let db = 20.0 * amplitude.log10();
    db_to_fraction(db, ACTIVITY_MIN_DB, ACTIVITY_MAX_DB)
}

fn right_triangle_handle(color: u32, emphasized: bool) -> Div {
    let size = if emphasized { 9.0 } else { 8.0 };
    div().w(px(size)).h(px(size)).child(
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let mut triangle = PathBuilder::fill();
                triangle.move_to(point(bounds.right(), bounds.center().y));
                triangle.line_to(point(bounds.left(), bounds.top()));
                triangle.line_to(point(bounds.left(), bounds.bottom()));
                triangle.close();
                if let Ok(path) = triangle.build() {
                    window.paint_path(path, rgb(color));
                }
            },
        )
        .size_full(),
    )
}

fn live_layer(live: &Option<gpui::AnyView>) -> Option<Div> {
    let live = live.clone()?;
    Some(div().absolute().inset_0().child(live))
}

struct GateIds {
    activity: gpui::SharedString,
    in_meter: gpui::SharedString,
    gr_meter: gpui::SharedString,
    threshold_handle: gpui::SharedString,
    return_handle: gpui::SharedString,
    floor_handle: gpui::SharedString,
}

impl GateIds {
    fn new(device: DeviceId) -> Self {
        let raw = device.value();
        Self {
            activity: format!("gate-activity-{raw}").into(),
            in_meter: format!("gate-in-meter-{raw}").into(),
            gr_meter: format!("gate-gr-meter-{raw}").into(),
            threshold_handle: format!("gate-threshold-handle-{raw}").into(),
            return_handle: format!("gate-return-handle-{raw}").into(),
            floor_handle: format!("gate-floor-handle-{raw}").into(),
        }
    }
}

pub(in crate::editor::device_panel) struct GateDisplayView {
    device: DeviceId,
    ids: GateIds,
    reading: Option<Reading>,
    history: History,
    now: Instant,
    threshold_db: f32,
    return_db: f32,
    floor_db: f32,
    flip: bool,
    meter_colors: MeterColors,
    target: Option<hex_widgets::MeterTargetSpec>,
    display_style: ControlStyle,
    text_color: u32,
    /// Modulated thresholds over the activity plot, and the floor over its meter.
    live: [Option<gpui::AnyView>; 2],
    activity_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    floor_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    drag: Option<ActiveDrag>,
    hovered: Option<GateHandleTarget>,
}

pub(super) struct GateDisplaySnapshot {
    pub reading: Option<Reading>,
    pub now: Instant,
    pub threshold_db: f32,
    pub return_db: f32,
    pub floor_db: f32,
    pub flip: bool,
    pub meter_colors: MeterColors,
    pub target: Option<hex_widgets::MeterTargetSpec>,
    pub display_style: ControlStyle,
    pub text_color: u32,
    pub live: [Option<gpui::AnyView>; 2],
}

pub(super) fn live_views(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    subject: Subject<'_>,
) -> [Option<gpui::AnyView>; 2] {
    let value = |state: &_, id| live_shape::float(state, NativeDeviceClass::Effect, id);
    let activity = live_shape::live_view(view, cx, subject, move |state| {
        let level = |id| {
            Some(db_to_fraction(
                value(state, id)?,
                ACTIVITY_MIN_DB,
                ACTIVITY_MAX_DB,
            ))
        };
        Some(Shape::Levels(vec![
            level(super::THRESHOLD)?,
            level(super::RETURN)?,
            level(super::FLOOR)?,
        ]))
    });
    let floor = live_shape::live_view(view, cx, subject, move |state| {
        let floor = value(state, super::FLOOR)?;
        Some(Shape::Levels(vec![db_to_fraction(
            floor,
            FLOOR_MIN_DB,
            FLOOR_MAX_DB,
        )]))
    });
    [activity, floor]
}

impl GateDisplayView {
    fn new(device: DeviceId, snapshot: GateDisplaySnapshot) -> Self {
        let GateDisplaySnapshot {
            reading,
            now,
            threshold_db,
            return_db,
            floor_db,
            flip,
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
            ids: GateIds::new(device),
            reading,
            history,
            now,
            threshold_db,
            return_db,
            floor_db,
            flip,
            meter_colors,
            target,
            display_style,
            text_color,
            live,
            activity_bounds: Rc::new(Cell::new(None)),
            floor_bounds: Rc::new(Cell::new(None)),
            drag: None,
            hovered: None,
        }
    }

    fn effective_levels(&self) -> (f32, f32, f32) {
        if let Some(drag) = self.drag {
            (drag.threshold_db, drag.return_db, drag.floor_db)
        } else {
            (self.threshold_db, self.return_db, self.floor_db)
        }
    }

    fn sync_render(&mut self, snapshot: GateDisplaySnapshot) -> bool {
        let GateDisplaySnapshot {
            reading,
            now,
            threshold_db,
            return_db,
            floor_db,
            flip,
            meter_colors,
            target,
            display_style,
            text_color,
            live,
        } = snapshot;
        let had_history = !self.history.points.is_empty();
        self.history.update(now, reading);
        let scrolling = reading.is_some() || had_history || !self.history.points.is_empty();
        let changed = !reading_bits_eq(self.reading, reading)
            || self.threshold_db.to_bits() != threshold_db.to_bits()
            || self.return_db.to_bits() != return_db.to_bits()
            || self.floor_db.to_bits() != floor_db.to_bits()
            || self.flip != flip
            || self.meter_colors != meter_colors
            || !hex_widgets::MeterTargetSpec::same_bits(self.target, target)
            || self.display_style != display_style
            || self.text_color != text_color
            || self.live != live
            || scrolling;
        self.reading = reading;
        self.now = now;
        self.threshold_db = threshold_db;
        self.return_db = return_db;
        self.floor_db = floor_db;
        self.flip = flip;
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
        let scrolling = reading.is_some() || had_history || !self.history.points.is_empty();
        let changed = !reading_bits_eq(self.reading, reading)
            || self.meter_colors != meter_colors
            || !hex_widgets::MeterTargetSpec::same_bits(self.target, target)
            || self.display_style != display_style
            || self.text_color != text_color
            || scrolling;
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
            cx.emit(GateDisplayEvent {
                target: drag.target,
                phase: GateHandlePhase::Cancel,
                threshold_db: drag.threshold_db,
                return_db: drag.return_db,
                floor_db: drag.floor_db,
            });
            cx.notify();
        }
    }

    fn begin_handle_press(
        &mut self,
        target: GateHandleTarget,
        bounds_cell: &Rc<Cell<Option<Bounds<Pixels>>>>,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (cur_thresh, cur_ret, cur_floor) = self.effective_levels();
        if event.click_count >= 2 {
            self.drag = None;
            let (threshold_db, return_db, floor_db) = match target {
                GateHandleTarget::Threshold => {
                    let hysteresis = (cur_thresh - cur_ret).max(0.0);
                    let next_thresh = THRESHOLD_DEFAULT_DB;
                    let next_ret = (next_thresh - hysteresis).clamp(RETURN_MIN_DB, next_thresh);
                    (next_thresh, next_ret, cur_floor)
                }
                GateHandleTarget::Return => {
                    let next_ret = RETURN_DEFAULT_DB.clamp(RETURN_MIN_DB, cur_thresh);
                    (cur_thresh, next_ret, cur_floor)
                }
                GateHandleTarget::Floor => (cur_thresh, cur_ret, FLOOR_DEFAULT_DB),
            };
            cx.emit(GateDisplayEvent {
                target,
                phase: GateHandlePhase::Reset,
                threshold_db,
                return_db,
                floor_db,
            });
            cx.notify();
            return;
        }
        let Some(bounds) = bounds_cell.get() else {
            return;
        };
        if bounds.size.height <= px(0.0) {
            return;
        }
        let pointer_fraction =
            ((bounds.bottom() - event.position.y) / bounds.size.height).clamp(0.0, 1.0);
        let hysteresis_db = (cur_thresh - cur_ret).max(0.0);
        let (current_fraction, jumped) = match target {
            GateHandleTarget::Threshold => {
                let frac = db_to_fraction(cur_thresh, ACTIVITY_MIN_DB, ACTIVITY_MAX_DB);
                let handle_y = bounds.bottom() - bounds.size.height * frac;
                let jumped = if (event.position.y - handle_y).abs() <= px(HANDLE_GRAB_TOLERANCE_PX)
                {
                    None
                } else {
                    let next_thresh =
                        fraction_to_db(pointer_fraction, THRESHOLD_MIN_DB, THRESHOLD_MAX_DB);
                    let next_ret = (next_thresh - hysteresis_db).clamp(RETURN_MIN_DB, next_thresh);
                    Some((next_thresh, next_ret, cur_floor))
                };
                (frac, jumped)
            }
            GateHandleTarget::Return => {
                let frac = db_to_fraction(cur_ret, ACTIVITY_MIN_DB, ACTIVITY_MAX_DB);
                let handle_y = bounds.bottom() - bounds.size.height * frac;
                let jumped = if (event.position.y - handle_y).abs() <= px(HANDLE_GRAB_TOLERANCE_PX)
                {
                    None
                } else {
                    let next_ret =
                        fraction_to_db(pointer_fraction, ACTIVITY_MIN_DB, ACTIVITY_MAX_DB)
                            .clamp(RETURN_MIN_DB, cur_thresh);
                    Some((cur_thresh, next_ret, cur_floor))
                };
                (frac, jumped)
            }
            GateHandleTarget::Floor => {
                let frac = db_to_fraction(cur_floor, FLOOR_MIN_DB, FLOOR_MAX_DB);
                let handle_y = bounds.bottom() - bounds.size.height * frac;
                let jumped = if (event.position.y - handle_y).abs() <= px(HANDLE_GRAB_TOLERANCE_PX)
                {
                    None
                } else {
                    let next_floor = fraction_to_db(pointer_fraction, FLOOR_MIN_DB, FLOOR_MAX_DB);
                    Some((cur_thresh, cur_ret, next_floor))
                };
                (frac, jumped)
            }
        };
        let _ = current_fraction;
        let (start_thresh, start_ret, start_floor) =
            jumped.unwrap_or((cur_thresh, cur_ret, cur_floor));
        let owner = cx.entity().downgrade();
        let cancelled = owner.clone();
        if !window.capture_pointer(
            cx.entity_id(),
            MouseButton::Left,
            CursorStyle::ResizeUpDown,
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
            bounds,
            last_cursor: event.position,
            hysteresis_db,
            threshold_db: start_thresh,
            return_db: start_ret,
            floor_db: start_floor,
        });
        cx.emit(GateDisplayEvent {
            target,
            phase: GateHandlePhase::Begin,
            threshold_db: cur_thresh,
            return_db: cur_ret,
            floor_db: cur_floor,
        });
        if let Some((next_thresh, next_ret, next_floor)) = jumped
            && ((next_thresh - cur_thresh).abs() > f32::EPSILON
                || (next_ret - cur_ret).abs() > f32::EPSILON
                || (next_floor - cur_floor).abs() > f32::EPSILON)
        {
            cx.emit(GateDisplayEvent {
                target,
                phase: GateHandlePhase::Change,
                threshold_db: next_thresh,
                return_db: next_ret,
                floor_db: next_floor,
            });
        }
        cx.notify();
    }

    fn pointer_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(mut drag) = self.drag else {
            return;
        };
        if drag.bounds.size.height <= px(0.0) {
            return;
        }
        let delta_fraction = (drag.last_cursor.y - event.position.y) / drag.bounds.size.height;
        if !delta_fraction.is_finite() {
            return;
        }
        let scale = if event.modifiers.shift {
            FINE_DRAG_SCALE
        } else {
            1.0
        };
        drag.last_cursor = event.position;
        let mut changed = false;
        match drag.target {
            GateHandleTarget::Threshold => {
                let span = THRESHOLD_MAX_DB - THRESHOLD_MIN_DB;
                let next_thresh = (drag.threshold_db + delta_fraction * span * scale)
                    .clamp(THRESHOLD_MIN_DB, THRESHOLD_MAX_DB);
                let next_ret = (next_thresh - drag.hysteresis_db).clamp(RETURN_MIN_DB, next_thresh);
                if (next_thresh - drag.threshold_db).abs() > 1e-4
                    || (next_ret - drag.return_db).abs() > 1e-4
                {
                    drag.threshold_db = next_thresh;
                    drag.return_db = next_ret;
                    changed = true;
                }
            }
            GateHandleTarget::Return => {
                let span = ACTIVITY_MAX_DB - ACTIVITY_MIN_DB;
                let next_ret = (drag.return_db + delta_fraction * span * scale)
                    .clamp(RETURN_MIN_DB, drag.threshold_db);
                if (next_ret - drag.return_db).abs() > 1e-4 {
                    drag.return_db = next_ret;
                    changed = true;
                }
            }
            GateHandleTarget::Floor => {
                let span = FLOOR_MAX_DB - FLOOR_MIN_DB;
                let next_floor = (drag.floor_db + delta_fraction * span * scale)
                    .clamp(FLOOR_MIN_DB, FLOOR_MAX_DB);
                if (next_floor - drag.floor_db).abs() > 1e-4 {
                    drag.floor_db = next_floor;
                    changed = true;
                }
            }
        }
        self.drag = Some(drag);
        if changed {
            cx.emit(GateDisplayEvent {
                target: drag.target,
                phase: GateHandlePhase::Change,
                threshold_db: drag.threshold_db,
                return_db: drag.return_db,
                floor_db: drag.floor_db,
            });
            cx.notify();
        }
    }

    fn pointer_up(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        if event.button != MouseButton::Left {
            return;
        }
        let Some(drag) = self.drag.take() else {
            return;
        };
        self.drag = None;
        cx.emit(GateDisplayEvent {
            target: drag.target,
            phase: GateHandlePhase::Commit,
            threshold_db: drag.threshold_db,
            return_db: drag.return_db,
            floor_db: drag.floor_db,
        });
        cx.notify();
    }
}

impl gpui::Render for GateDisplayView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let reading = self.reading.unwrap_or_default();
        let (threshold_db, return_db, floor_db) = self.effective_levels();
        let colors = self.meter_colors;
        let style = self.display_style;
        let active_target = self.drag.map(|drag| drag.target);
        let hovered_target = self.hovered;

        let thresh_frac = db_to_fraction(threshold_db, ACTIVITY_MIN_DB, ACTIVITY_MAX_DB);
        let ret_frac = db_to_fraction(return_db, ACTIVITY_MIN_DB, ACTIVITY_MAX_DB);
        let floor_frac_activity = db_to_fraction(floor_db, ACTIVITY_MIN_DB, ACTIVITY_MAX_DB);
        let floor_frac_meter = db_to_fraction(floor_db, FLOOR_MIN_DB, FLOOR_MAX_DB);

        let thresh_active = active_target == Some(GateHandleTarget::Threshold);
        let thresh_hot = thresh_active || hovered_target == Some(GateHandleTarget::Threshold);
        let ret_active = active_target == Some(GateHandleTarget::Return);
        let ret_hot = ret_active || hovered_target == Some(GateHandleTarget::Return);
        let floor_active = active_target == Some(GateHandleTarget::Floor);
        let floor_hot = floor_active || hovered_target == Some(GateHandleTarget::Floor);

        let thresh_color = if thresh_hot {
            style.accent
        } else {
            colors.near_peak
        };
        let ret_color = if ret_hot { style.accent } else { colors.signal };
        let floor_color = if floor_hot { style.accent } else { style.muted };

        let header_status: gpui::SharedString = match active_target {
            Some(GateHandleTarget::Threshold) => format!("thresh {threshold_db:.1} db").into(),
            Some(GateHandleTarget::Return) => format!("return {return_db:.1} db").into(),
            Some(GateHandleTarget::Floor) => format!("floor {floor_db:.1} db").into(),
            None => {
                if reading.reduction.is_finite() && reading.reduction > 0.5 {
                    format!("gr -{:.1} db", reading.reduction).into()
                } else if self.flip {
                    gpui::SharedString::new_static("flip")
                } else {
                    gpui::SharedString::new_static("3 s")
                }
            }
        };

        let key_peak = if reading.detector > 0.0 {
            reading.detector
        } else {
            reading.input
        };
        let level_style = LevelMeterStyle {
            background: style.rail,
            fill: colors.signal,
            above: colors.clipping,
        };
        let in_meter = hex_widgets::signal_meter_with_target(
            self.ids.in_meter.clone(),
            amplitude_to_gate_fraction(key_peak),
            LevelMeterStyle {
                fill: colors.color(MeterLevel::from_amplitude(key_peak, false)),
                ..level_style
            },
            self.target
                .and_then(|spec| spec.resolve_60db_amplitude(key_peak)),
        )
        .child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom(relative(thresh_frac))
                .h(px(1.0))
                .bg(rgb(thresh_color)),
        )
        .child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom(relative(ret_frac))
                .h(px(1.0))
                .bg(rgb(ret_color)),
        );

        let now = self.now;
        let points: Vec<_> = self
            .history
            .points
            .iter()
            .map(|(at, sample)| {
                let x = 1.0
                    - now.saturating_duration_since(*at).as_secs_f32()
                        / HISTORY_DURATION.as_secs_f32();
                let key = if sample.detector > 0.0 {
                    sample.detector
                } else {
                    sample.input
                };
                let y = [
                    1.0 - amplitude_to_gate_fraction(key),
                    1.0 - amplitude_to_gate_fraction(sample.output),
                    (sample.reduction / FLOOR_RANGE_DB).clamp(0.0, 1.0),
                ];
                (x, y)
            })
            .collect();
        let activity_probe = Rc::clone(&self.activity_bounds);
        let activity_press_plot = Rc::clone(&self.activity_bounds);
        let activity_selector = self.ids.activity.clone();
        let thresh_handle_selector = self.ids.threshold_handle.clone();
        let ret_handle_selector = self.ids.return_handle.clone();
        let floor_handle_selector = self.ids.floor_handle.clone();
        let floor_probe = Rc::clone(&self.floor_bounds);
        let floor_press = Rc::clone(&self.floor_bounds);
        let device_raw = self.device.value();

        let activity_plot = div()
            .id(("gate-activity-canvas", device_raw))
            .debug_selector(move || activity_selector.to_string())
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(rgb(style.background))
            .border_1()
            .border_color(rgb(style.border))
            .cursor(CursorStyle::ResizeUpDown)
            .on_hover(cx.listener(|display, is_hovered, _, cx| {
                let next = if *is_hovered {
                    Some(GateHandleTarget::Threshold)
                } else if matches!(
                    display.hovered,
                    Some(GateHandleTarget::Threshold | GateHandleTarget::Return)
                ) {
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
                    let target = activity_press_plot
                        .get()
                        .filter(|bounds| event.position.x <= bounds.left() + px(16.0))
                        .map_or(GateHandleTarget::Threshold, |_| GateHandleTarget::Return);
                    display.begin_handle_press(target, &activity_press_plot, event, window, cx);
                }),
            )
            .child(
                canvas(
                    move |bounds, _, _| {
                        activity_probe.set(Some(bounds));
                    },
                    move |bounds, _, window, _| {
                        let position = |x: f32, y: f32| {
                            point(
                                bounds.origin.x + bounds.size.width * x,
                                bounds.origin.y + bounds.size.height * y,
                            )
                        };
                        let y_thresh = 1.0 - thresh_frac;
                        let y_ret = 1.0 - ret_frac;
                        let y_floor = 1.0 - floor_frac_activity;

                        // Subtle shaded hysteresis zone between Threshold and Return.
                        if y_ret > y_thresh {
                            let band_bounds =
                                Bounds::from_corners(position(0.0, y_thresh), position(1.0, y_ret));
                            window.paint_quad(gpui::fill(
                                band_bounds,
                                gpui::Hsla::from(rgb(thresh_color)).opacity(2.0 / 15.0),
                            ));
                        }
                        // Subtle shaded floor zone below Floor level.
                        if y_floor < 1.0 {
                            let floor_bounds =
                                Bounds::from_corners(position(0.0, y_floor), position(1.0, 1.0));
                            window.paint_quad(gpui::fill(
                                floor_bounds,
                                gpui::Hsla::from(rgb(style.rail)).opacity(4.0 / 15.0),
                            ));
                        }

                        // Grid lines (-18, -36, -54 dB).
                        let mut grid = PathBuilder::stroke(px(0.5));
                        for fraction in [0.25, 0.5, 0.75] {
                            grid.move_to(position(0.0, fraction));
                            grid.line_to(position(1.0, fraction));
                        }
                        if let Ok(path) = grid.build() {
                            window.paint_path(path, rgb(style.rail));
                        }

                        // Floor line.
                        let mut floor_line =
                            PathBuilder::stroke(px(if floor_hot { 1.5 } else { 0.75 }));
                        floor_line.move_to(position(0.0, y_floor));
                        floor_line.line_to(position(1.0, y_floor));
                        if let Ok(path) = floor_line.build() {
                            window.paint_path(path, rgb(floor_color));
                        }

                        // Return (close threshold) line.
                        let mut ret_line = PathBuilder::stroke(px(if ret_hot { 1.5 } else { 0.9 }));
                        ret_line.move_to(position(0.0, y_ret));
                        ret_line.line_to(position(1.0, y_ret));
                        if let Ok(path) = ret_line.build() {
                            window.paint_path(path, rgb(ret_color));
                        }

                        // Threshold (open threshold) line.
                        let mut thresh_line =
                            PathBuilder::stroke(px(if thresh_hot { 1.5 } else { 1.0 }));
                        thresh_line.move_to(position(0.0, y_thresh));
                        thresh_line.line_to(position(1.0, y_thresh));
                        if let Ok(path) = thresh_line.build() {
                            window.paint_path(path, rgb(thresh_color));
                        }

                        // Live scrolling traces: key/in, gated out, gain reduction.
                        let trace_colors = [style.muted, colors.signal, colors.near_peak];
                        for (lane, color) in trace_colors.into_iter().enumerate() {
                            let mut trace = PathBuilder::stroke(px(1.0));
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
            // Left-edge Return (hysteresis) handle — distinct side from Threshold so
            // both remain independently grabbable even at 0 dB hysteresis.
            .child(
                div()
                    .debug_selector(move || ret_handle_selector.to_string())
                    .absolute()
                    .left(px(0.0))
                    .bottom(relative(ret_frac))
                    .mb(px(-6.0))
                    .w(px(12.0))
                    .h(px(12.0))
                    .flex()
                    .items_center()
                    .pl(px(1.0))
                    .child(right_triangle_handle(ret_color, ret_active)),
            )
            // Right-edge Threshold handle.
            .child(
                div()
                    .debug_selector(move || thresh_handle_selector.to_string())
                    .absolute()
                    .right(px(0.0))
                    .bottom(relative(thresh_frac))
                    .mb(px(-6.0))
                    .w(px(12.0))
                    .h(px(12.0))
                    .flex()
                    .items_center()
                    .justify_end()
                    .pr(px(1.0))
                    .child(left_triangle_handle(thresh_color, thresh_active)),
            )
            .children(live_layer(&self.live[0]));

        let floor_gr_strip = div()
            .id(("gate-floor-strip", device_raw))
            .relative()
            .w(px(22.0))
            .flex_shrink_0()
            .h_full()
            .flex()
            .cursor(CursorStyle::ResizeUpDown)
            .on_hover(cx.listener(|display, is_hovered, _, cx| {
                let next = if *is_hovered {
                    Some(GateHandleTarget::Floor)
                } else if display.hovered == Some(GateHandleTarget::Floor) {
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
                        GateHandleTarget::Floor,
                        &floor_press,
                        event,
                        window,
                        cx,
                    );
                }),
            )
            .child(
                div()
                    .relative()
                    .w(px(10.0))
                    .h_full()
                    .child(
                        hex_widgets::reduction_meter(
                            self.ids.gr_meter.clone(),
                            (reading.reduction / FLOOR_RANGE_DB).clamp(0.0, 1.0),
                            LevelMeterStyle {
                                fill: colors.near_peak,
                                ..level_style
                            },
                        )
                        .child(
                            div()
                                .absolute()
                                .left_0()
                                .right_0()
                                .bottom(relative(floor_frac_meter))
                                .h(px(if floor_hot { 1.5 } else { 1.0 }))
                                .bg(rgb(floor_color)),
                        ),
                    )
                    .children(live_layer(&self.live[1]))
                    .child(
                        canvas(
                            move |bounds, _, _| {
                                floor_probe.set(Some(bounds));
                            },
                            |_, _, _, _| (),
                        )
                        .absolute()
                        .inset_0(),
                    ),
            )
            .child(
                div()
                    .debug_selector(move || floor_handle_selector.to_string())
                    .absolute()
                    .left(px(10.0))
                    .bottom(relative(floor_frac_meter))
                    .mb(px(-6.0))
                    .w(px(12.0))
                    .h(px(12.0))
                    .flex()
                    .items_center()
                    .pl(px(1.0))
                    .child(left_triangle_handle(floor_color, floor_active)),
            );

        let owner_id = cx.entity_id();
        let dragging = self.drag.is_some();
        div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .gap(px(2.0))
            .font_family(theme::FONT_FAMILY)
            .text_size(px(8.0))
            .text_color(rgb(self.text_color))
            .when(dragging, |el| {
                el.child(
                    canvas(
                        |_, _, _| (),
                        move |_, _, window, _| {
                            window.renew_pointer_capture(owner_id, CursorStyle::ResizeUpDown);
                        },
                    )
                    .absolute()
                    .size_0(),
                )
            })
            .child(
                div()
                    .h(px(12.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(2.0))
                    .child(
                        div()
                            .flex()
                            .gap(px(6.0))
                            .child(div().text_color(rgb(thresh_color)).child(theme::text("th")))
                            .child(div().text_color(rgb(ret_color)).child(theme::text("ret")))
                            .child(div().text_color(rgb(floor_color)).child(theme::text("flr"))),
                    )
                    .child(
                        div()
                            .when(active_target.is_some(), |el| {
                                el.text_color(rgb(style.accent))
                            })
                            .child(theme::text(header_status)),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .gap(px(3.0))
                    .child(div().w(px(10.0)).flex_shrink_0().h_full().child(in_meter))
                    .child(activity_plot)
                    .child(floor_gr_strip),
            )
            .child(
                div()
                    .h(px(10.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(1.0))
                    .text_color(rgb(style.muted))
                    .child(theme::text("in"))
                    .child(theme::text("activity"))
                    .child(theme::text("flr")),
            )
    }
}

pub(in crate::editor::device_panel) struct GateDisplayState {
    view: Entity<GateDisplayView>,
    _subscription: Subscription,
}

impl GateDisplayState {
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

pub(in crate::editor::device_panel) fn tick_isolated(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
) {
    if !view.audio_detail.clip_view_open
        || !view.device_panel.active
        || view.device_panel.gate_displays.is_empty()
    {
        return;
    }
    let mounted: Vec<_> = view
        .device_panel
        .gate_displays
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
                hex_devices::effect_panel_type(device.state().type_id()).as_str() == Ok("hex.gate")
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
    if view.device_panel.gate_displays.is_empty() {
        return;
    }
    let active_theme = theme::ActiveTheme::get(cx);
    let style = theme::device_style(active_theme, theme::DeviceStyleRole::Display);
    let target = theme::meter_target_spec(active_theme, style.rail, view.active_target_gain_db());
    for state in view.device_panel.gate_displays.values() {
        state.view.update(cx, |display, cx| {
            if display.sync_target(target) {
                cx.notify();
            }
        });
    }
}

pub(super) fn render(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    snapshot: GateDisplaySnapshot,
) -> Div {
    let display_entity = if let Some(existing) = view.device_panel.gate_displays.get(&device) {
        let entity = existing.view.clone();
        entity.update(cx, |display, cx| {
            if display.sync_render(snapshot) {
                cx.notify();
            }
        });
        entity
    } else {
        let entity = cx.new(|_| GateDisplayView::new(device, snapshot));
        let generation = view.project_generation;
        let subscription = cx.subscribe(
            &entity,
            move |view, display, event: &GateDisplayEvent, cx| {
                if view.project_generation == generation {
                    super::handle_display_event(view, device, display.entity_id(), *event, cx);
                }
            },
        );
        view.device_panel.gate_displays.insert(
            device,
            GateDisplayState {
                view: entity.clone(),
                _subscription: subscription,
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
    fn gate_scale_helpers_map_and_clamp_safely() {
        assert_eq!(db_to_fraction(-36.0, ACTIVITY_MIN_DB, ACTIVITY_MAX_DB), 0.5);
        assert_eq!(
            db_to_fraction(f32::NAN, ACTIVITY_MIN_DB, ACTIVITY_MAX_DB),
            0.0
        );
        assert_eq!(fraction_to_db(0.25, FLOOR_MIN_DB, FLOOR_MAX_DB), -60.0);
        assert_eq!(amplitude_to_gate_fraction(0.0), 0.0);
        assert!((amplitude_to_gate_fraction(1.0) - 1.0).abs() < 1e-6);
    }
}
