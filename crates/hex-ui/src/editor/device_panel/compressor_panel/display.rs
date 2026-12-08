//! Read-only Compressor displays. The audible endpoint supplies peak values;
//! the editor owns the selected view and a bounded, wall-clock activity window.

use crate::{editor::EditorView, theme};
use gpui::{
    Context, Div, Entity, FocusHandle, KeyDownEvent, PathBuilder, canvas, div, point, prelude::*,
    px, relative, rgb,
};
use hex_devices::device_previews::CompressorTransferCurve;
use hex_project::DeviceId;
use hex_widgets::{ControlStyle, LevelMeterStyle, MeterColors, MeterLevel};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const HISTORY_DURATION: Duration = Duration::from_secs(3);
const SAMPLE_INTERVAL: Duration = Duration::from_millis(33);
const MAX_SAMPLE_GAP: Duration = Duration::from_millis(250);
const REDUCTION_RANGE_DB: f32 = 36.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::editor::device_panel) enum Mode {
    Meters,
    #[default]
    Curve,
    Activity,
}

impl Mode {
    const ALL: [Self; 3] = [Self::Meters, Self::Curve, Self::Activity];

    fn label(self) -> &'static str {
        match self {
            Self::Meters => "meters",
            Self::Curve => "curve",
            Self::Activity => "activity",
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(in crate::editor::device_panel) struct Reading {
    /// Identity of the borrowed audible endpoint. No reference is retained.
    pub source: usize,
    pub input: f32,
    pub output: f32,
    pub reduction: f32,
    pub detector: f32,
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
        // Merge extra repaints into the current time bin, keeping its peaks.
        // The window and minimum spacing bound the buffer to 91 points.
        if let Some((at, last)) = self.points.back_mut()
            && now.saturating_duration_since(*at) < SAMPLE_INTERVAL
        {
            last.input = last.input.max(reading.input);
            last.output = last.output.max(reading.output);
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

/// Isolated GPUI entity for one Compressor's live display (`Meters`, `Curve`, or
/// `Activity`). Hosted in the sibling `PlaybackOverlayView` via
/// `EditorView::device_overlay_slot_or_inline` so 60–120 Hz meter, detector-dot,
/// and scrolling activity updates repaint only this display without re-executing
/// `EditorView::render`.
struct MeterIds {
    meters_selector: gpui::SharedString,
    in_meter: gpui::SharedString,
    gr_meter: gpui::SharedString,
    out_meter: gpui::SharedString,
}

impl MeterIds {
    fn new(device: DeviceId) -> Self {
        let raw = device.value();
        Self {
            meters_selector: format!("compressor-meters-{raw}").into(),
            in_meter: format!("compressor-in-meter-{raw}").into(),
            gr_meter: format!("compressor-gr-meter-{raw}").into(),
            out_meter: format!("compressor-out-meter-{raw}").into(),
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
    curve: Option<Result<CompressorTransferCurve, String>>,
    meter_colors: MeterColors,
    target: Option<hex_widgets::MeterTargetSpec>,
    display_style: ControlStyle,
    text_color: u32,
    #[cfg(all(test, feature = "ui-test-support"))]
    render_count: usize,
}

struct DisplaySnapshot {
    mode: Mode,
    reading: Option<Reading>,
    now: Instant,
    threshold_db: Option<f32>,
    curve: Option<Result<CompressorTransferCurve, String>>,
    meter_colors: MeterColors,
    target: Option<hex_widgets::MeterTargetSpec>,
    display_style: ControlStyle,
    text_color: u32,
}

impl CompressorDisplayView {
    fn new(device: DeviceId, snapshot: DisplaySnapshot) -> Self {
        let DisplaySnapshot {
            mode,
            reading,
            now,
            threshold_db,
            curve,
            meter_colors,
            target,
            display_style,
            text_color,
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
            curve,
            meter_colors,
            target,
            display_style,
            text_color,
            #[cfg(all(test, feature = "ui-test-support"))]
            render_count: 0,
        }
    }

    fn sync_render(&mut self, snapshot: DisplaySnapshot) -> bool {
        let DisplaySnapshot {
            mode,
            reading,
            now,
            threshold_db,
            curve,
            meter_colors,
            target,
            display_style,
            text_color,
        } = snapshot;
        let had_history = !self.history.points.is_empty();
        self.history.update(now, reading);
        let activity_scrolling = mode == Mode::Activity
            && (reading.is_some() || had_history || !self.history.points.is_empty());
        let changed = self.mode != mode
            || !reading_bits_eq(self.reading, reading)
            || !option_f32_bits_eq(self.threshold_db, threshold_db)
            || self.curve != curve
            || self.meter_colors != meter_colors
            || !hex_widgets::MeterTargetSpec::same_bits(self.target, target)
            || self.display_style != display_style
            || self.text_color != text_color
            || activity_scrolling;
        self.mode = mode;
        self.reading = reading;
        self.now = now;
        self.threshold_db = threshold_db;
        self.curve = curve;
        self.meter_colors = meter_colors;
        self.target = target;
        self.display_style = display_style;
        self.text_color = text_color;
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
    fn render(&mut self, _: &mut gpui::Window, _: &mut Context<Self>) -> impl IntoElement {
        #[cfg(all(test, feature = "ui-test-support"))]
        {
            self.render_count = self.render_count.saturating_add(1);
        }
        let reading = self.reading.unwrap_or_default();
        let content = match self.mode {
            Mode::Meters => {
                let selector = self.ids.meters_selector.clone();
                div()
                    .debug_selector(move || selector.to_string())
                    .flex()
                    .justify_center()
                    .size_full()
                    .gap(px(14.0))
                    .children(meters(
                        &self.ids,
                        reading,
                        self.threshold_db,
                        self.meter_colors,
                        self.target,
                        self.display_style,
                    ))
            }
            Mode::Curve => {
                let [input, reduction, output] = meters(
                    &self.ids,
                    reading,
                    self.threshold_db,
                    self.meter_colors,
                    self.target,
                    self.display_style,
                );
                div().flex().size_full().gap(px(4.0)).children([
                    input,
                    transfer(
                        self.device,
                        self.curve.as_ref(),
                        reading.detector,
                        self.meter_colors,
                        self.display_style,
                    ),
                    reduction,
                    output,
                ])
            }
            Mode::Activity => activity(
                self.device,
                &self.history,
                self.now,
                self.threshold_db,
                self.meter_colors,
                self.display_style,
            ),
        };
        content
            .font_family(theme::FONT_FAMILY)
            .text_size(px(8.0))
            .text_color(rgb(self.text_color))
    }
}

pub(in crate::editor::device_panel) struct DisplayState {
    view: Entity<CompressorDisplayView>,
    focus: [FocusHandle; 3],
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
            .filter(|device| device.state().type_id().as_str() == Ok("hex.compressor"))
        else {
            continue;
        };
        let reading = super::super::device_meter::compressor_reading(view, &device);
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
    let mut row = div().flex().gap(px(3.0)).h(px(15.0)).flex_shrink_0();
    let Some(display) = view.device_panel.compressor_displays.get(&device) else {
        return row;
    };
    let active_theme = theme::ActiveTheme::get(cx);
    for (index, (target, focus)) in Mode::ALL.into_iter().zip(&display.focus).enumerate() {
        let mut style = theme::action_style(active_theme);
        let focus_color = theme::color_in(active_theme, theme::PaletteRole::Primary);
        if mode == target {
            let accent = theme::color_in(active_theme, theme::PaletteRole::Secondary);
            style = style.with_state_colors(accent, theme::readable_text(accent, style.text));
        }
        let click_focus = focus.clone();
        row = row.child(
            hex_widgets::device_segment(theme::text(target.label()), style)
                .id((target.label(), device.value()))
                .debug_selector(move || {
                    format!("compressor-view-{}-{}", target.label(), device.value())
                })
                .w_auto()
                .h_full()
                .px(px(6.0))
                .border_1()
                .border_color(rgb(style.background))
                .focus(move |button| button.border_color(rgb(focus_color)))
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

pub(super) fn render(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    mode: Mode,
    reading: Option<Reading>,
    threshold_db: Option<f32>,
    curve: Option<Result<CompressorTransferCurve, String>>,
) -> Div {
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
        curve,
        meter_colors: colors,
        target,
        display_style: style,
        text_color,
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
        view.device_panel.compressor_displays.insert(
            device,
            DisplayState {
                view: entity.clone(),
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

fn meters(
    ids: &MeterIds,
    reading: Reading,
    threshold_db: Option<f32>,
    colors: MeterColors,
    target: Option<hex_widgets::MeterTargetSpec>,
    style: ControlStyle,
) -> [Div; 3] {
    let level_style = LevelMeterStyle {
        background: style.rail,
        fill: colors.signal,
        above: colors.clipping,
    };
    let level = |label, selector: gpui::SharedString, peak, threshold: Option<f32>| {
        let meter = hex_widgets::signal_meter_with_target(
            selector,
            MeterLevel::fraction_from_amplitude(peak),
            LevelMeterStyle {
                fill: colors.color(MeterLevel::from_amplitude(peak, false)),
                ..level_style
            },
            target.and_then(|spec| spec.resolve_60db_amplitude(peak)),
        );
        let amplitude_db = 20.0 * peak.log10();
        let caption: gpui::SharedString = if amplitude_db.is_finite() {
            format!("{amplitude_db:.1}").into()
        } else {
            gpui::SharedString::new_static("−∞")
        };
        meter_column(
            label,
            caption,
            meter.when_some(threshold, |meter, db| {
                meter.child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom(relative(((db + 60.0) / 60.0).clamp(0.0, 1.0)))
                        .h(px(1.0))
                        .bg(rgb(colors.near_peak)),
                )
            }),
        )
    };
    let gr_caption: gpui::SharedString =
        if !reading.reduction.is_finite() || reading.reduction <= 0.05 {
            gpui::SharedString::new_static("0.0")
        } else {
            format!("{:.1}", -reading.reduction).into()
        };
    [
        level("in", ids.in_meter.clone(), reading.input, threshold_db),
        meter_column(
            "gr",
            gr_caption,
            hex_widgets::reduction_meter(
                ids.gr_meter.clone(),
                reading.reduction / REDUCTION_RANGE_DB,
                LevelMeterStyle {
                    fill: colors.near_peak,
                    ..level_style
                },
            ),
        ),
        level("out", ids.out_meter.clone(), reading.output, None),
    ]
}

fn meter_column(label: &str, reading: gpui::SharedString, level: Div) -> Div {
    div()
        .w(px(32.0))
        .flex_shrink_0()
        .h_full()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(2.0))
        .child(theme::text(label))
        .child(div().w(px(10.0)).flex_1().min_h_0().child(level))
        .child(theme::text(reading))
}

fn transfer(
    device: DeviceId,
    curve: Option<&Result<CompressorTransferCurve, String>>,
    detector: f32,
    colors: MeterColors,
    style: ControlStyle,
) -> Div {
    let graph = div()
        .debug_selector(move || format!("compressor-transfer-{}", device.value()))
        .h_full()
        .flex_1()
        .min_w_0();
    let Some(curve) = curve else {
        return graph;
    };
    let curve = match curve {
        Ok(curve) => curve,
        Err(error) => return graph.child(theme::text(format!("preview unavailable · {error}"))),
    };
    let Some(plot) =
        hex_widgets::curve_plot(curve.points, style, hex_widgets::CurvePlotGrid::Horizontal)
    else {
        return graph;
    };
    let plot =
        plot.overflow_hidden()
            .when_some(detector_marker(curve, detector), |plot, [x, y]| {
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
                        .bg(rgb(colors.near_peak)),
                )
            });
    graph.child(plot)
}

fn detector_marker(curve: &CompressorTransferCurve, detector: f32) -> Option<[f32; 2]> {
    if !detector.is_finite() || detector < 0.001 {
        return None;
    }
    let x = MeterLevel::fraction_from_amplitude(detector);
    let index = x * (curve.points.len() - 1) as f32;
    let lower = index.floor() as usize;
    let upper = (lower + 1).min(curve.points.len() - 1);
    let y = curve.points[lower][1];
    Some([x, y + (curve.points[upper][1] - y) * index.fract()])
}

fn activity(
    device: DeviceId,
    history: &History,
    now: Instant,
    threshold_db: Option<f32>,
    colors: MeterColors,
    style: ControlStyle,
) -> Div {
    let traces = [
        ("in", style.muted),
        ("out", colors.signal),
        ("gr", colors.near_peak),
    ];
    let points: Vec<_> = history
        .points
        .iter()
        .map(|(at, reading)| {
            let x = 1.0
                - now.saturating_duration_since(*at).as_secs_f32() / HISTORY_DURATION.as_secs_f32();
            let y = [
                1.0 - MeterLevel::fraction_from_amplitude(reading.input),
                1.0 - MeterLevel::fraction_from_amplitude(reading.output),
                (reading.reduction / REDUCTION_RANGE_DB).clamp(0.0, 1.0),
            ];
            (x, y)
        })
        .collect();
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
                .px(px(3.0))
                .child(div().flex().gap(px(8.0)).children(
                    traces.map(|(label, color)| {
                        div().text_color(rgb(color)).child(theme::text(label))
                    }),
                ))
                .child(theme::text("3 s")),
        )
        .child(
            div()
                .flex_1()
                .min_h_0()
                .bg(rgb(style.background))
                .border_1()
                .border_color(rgb(style.border))
                .child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, window, _| {
                            let position = |x, y| {
                                point(
                                    bounds.origin.x + bounds.size.width * x,
                                    bounds.origin.y + bounds.size.height * y,
                                )
                            };
                            let mut grid = PathBuilder::stroke(px(0.5));
                            for fraction in [0.25, 0.5, 0.75] {
                                grid.move_to(position(0.0, fraction));
                                grid.line_to(position(1.0, fraction));
                            }
                            if let Ok(path) = grid.build() {
                                window.paint_path(path, rgb(style.rail));
                            }
                            if let Some(db) = threshold_db {
                                let y = (-db / 60.0).clamp(0.0, 1.0);
                                let mut threshold = PathBuilder::stroke(px(0.5));
                                threshold.move_to(position(0.0, y));
                                threshold.line_to(position(1.0, y));
                                if let Ok(path) = threshold.build() {
                                    window.paint_path(path, rgb(style.border));
                                }
                            }
                            for (lane, (_, color)) in traces.into_iter().enumerate() {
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
                ),
        )
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;

    #[test]
    fn history_combines_peaks_and_retires_unavailable_or_replaced_audio() {
        let mut history = History::default();
        let start = Instant::now();
        let sample = Reading {
            input: 0.5,
            output: 0.25,
            reduction: 6.0,
            ..Reading::default()
        };
        history.update(start, Some(sample));
        let transient = Reading {
            input: 0.25,
            output: 0.4,
            reduction: 7.0,
            ..sample
        };
        history.update(start + Duration::from_millis(10), Some(transient));
        let (_, peak) = history.points[0];
        assert_eq!([peak.input, peak.output, peak.reduction], [0.5, 0.4, 7.0]);
        for index in 1..200 {
            history.update(start + SAMPLE_INTERVAL * index, Some(sample));
        }
        assert_eq!(history.points.len(), 91);
        let replacement = start + SAMPLE_INTERVAL * 200;
        history.update(
            replacement,
            Some(Reading {
                source: 1,
                ..sample
            }),
        );
        assert_eq!(history.points.len(), 1);
        history.update(replacement + SAMPLE_INTERVAL, None);
        assert!(history.points.is_empty());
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
                curve: None,
                meter_colors: colors,
                target: None,
                display_style: style,
                text_color,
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
            curve: None,
            meter_colors: colors,
            target: None,
            display_style: style,
            text_color,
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
