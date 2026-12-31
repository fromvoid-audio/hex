//! Isolated live spectrum canvas entity and interactive crosshair readout.
use super::*;

#[derive(Default)]
struct CrosshairLabelCache {
    primary_key: Option<(u32, u32, u32)>,
    primary_label: SharedString,
    secondary_key: Option<[Option<i32>; 4]>,
    secondary_label: SharedString,
}

fn quantize_db_tenths(db: f32) -> i32 {
    if !db.is_finite() {
        return i32::MIN;
    }
    let t = (db * 10.0).round() as i32;
    if t == 0 { 0 } else { t }
}

/// Isolated live spectrum canvas entity so 60 Hz spectrum frames and 120 Hz
/// crosshair hover repaint only this small panel instead of `EditorView`.
pub(in crate::editor) struct ProjectSpectrumCanvas {
    editor: WeakEntity<EditorView>,
    pub(super) bass: super::bass::BassDisplay,
    layers: SpectrumPlotLayers,
    config: SpectrumPlotConfig,
    style: ControlStyle,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    hover_pos: Option<Point<Pixels>>,
    listening_drag: ListeningDrag,
    crosshair_cache: std::cell::RefCell<CrosshairLabelCache>,
}

impl ProjectSpectrumCanvas {
    pub(super) fn new(editor: WeakEntity<EditorView>, style: ControlStyle) -> Self {
        Self {
            editor,
            bass: Default::default(),
            layers: SpectrumPlotLayers::default(),
            config: SpectrumPlotConfig {
                show_axes: true,
                peak_ribbon: true,
                ..Default::default()
            },
            style,
            bounds: Rc::new(Cell::new(None)),
            hover_pos: None,
            listening_drag: Default::default(),
            crosshair_cache: std::cell::RefCell::new(CrosshairLabelCache::default()),
        }
    }

    pub(super) fn sync(
        &mut self,
        layers: SpectrumPlotLayers,
        config: SpectrumPlotConfig,
        style: ControlStyle,
    ) -> bool {
        let same_layers = self.layers.len() == layers.len()
            && std::ptr::eq(self.layers.as_ptr(), layers.as_ptr());
        if same_layers && self.config == config && self.style == style {
            return false;
        }
        self.layers = layers;
        self.config = config;
        self.style = style;
        true
    }

    pub(super) fn build_crosshair(&self) -> Option<SpectrumPlotCrosshair> {
        let pos = self.hover_pos?;
        let bounds = self.bounds.get()?;
        let plot = spectrum_plot_bounds(bounds, self.config.show_axes);
        let plot_w = f32::from(plot.size.width);
        let plot_h = f32::from(plot.size.height);
        if plot_w <= 0.0 || plot_h <= 0.0 {
            return None;
        }
        let rel_x = f32::from(pos.x - plot.left());
        let rel_y = f32::from(pos.y - plot.top());
        if rel_x < 0.0 || rel_x > plot_w || rel_y < 0.0 || rel_y > plot_h {
            return None;
        }
        let norm_x = (rel_x / plot_w).clamp(0.0, 1.0);
        let norm_y = (1.0 - rel_y / plot_h).clamp(0.0, 1.0);
        let min_hz = self.config.min_hz.max(1.0);
        let max_hz = self.config.max_hz.max(min_hz + 1.0);
        let hz = min_hz * (max_hz / min_hz).powf(norm_x);
        let primary_key = (norm_x.to_bits(), min_hz.to_bits(), max_hz.to_bits());
        let primary_label = {
            let mut cache = self.crosshair_cache.borrow_mut();
            if cache.primary_key == Some(primary_key) {
                cache.primary_label.clone()
            } else {
                let (freq_text, note_text) = format_hz_and_note(hz)?;
                let formatted: SharedString = format!("{freq_text} · {note_text}").into();
                cache.primary_key = Some(primary_key);
                cache.primary_label = formatted.clone();
                formatted
            }
        };

        let min_db = self.config.min_dbfs;
        let max_db = self.config.max_dbfs;
        let span_db = max_db - min_db;
        let cursor_db = min_db + norm_y * span_db;

        let primary_layer = self.layers.last();
        let trace_y = primary_layer
            .map(|layer| {
                sample_normalized_curve(layer.trace.as_deref().unwrap_or(&layer.points), norm_x)
            })
            .filter(|v| v.is_finite() && *v > 0.0);
        let peak_y = primary_layer
            .and_then(|layer| layer.peak.as_deref())
            .map(|peak| sample_normalized_curve(peak, norm_x))
            .filter(|v| v.is_finite() && *v > 0.0);

        let (live_db, pk_db) = match (trace_y, peak_y) {
            (Some(ty), Some(py)) if py > ty + 0.008 => {
                (Some(min_db + ty * span_db), Some(min_db + py * span_db))
            }
            (Some(ty), _) => (Some(min_db + ty * span_db), None),
            (None, Some(py)) => (None, Some(min_db + py * span_db)),
            (None, None) => (None, None),
        };
        let cut_db = self
            .config
            .response
            .as_ref()
            .map(|response| sample_normalized_curve(&response.curve_db, norm_x));
        let secondary_key =
            [live_db, pk_db, Some(cursor_db), cut_db].map(|db| db.map(quantize_db_tenths));
        let secondary_label: Option<SharedString> = {
            let mut cache = self.crosshair_cache.borrow_mut();
            if cache.secondary_key == Some(secondary_key) {
                Some(cache.secondary_label.clone())
            } else {
                let formatted: SharedString = match (live_db, pk_db) {
                    (Some(live_db), Some(pk_db)) => {
                        format!("{live_db:.1} db · pk {pk_db:.1} db").into()
                    }
                    (Some(live_db), None) => format!("{live_db:.1} db").into(),
                    (None, Some(pk_db)) => format!("{cursor_db:.1} db · pk {pk_db:.1} db").into(),
                    (None, None) => format!("{cursor_db:.1} db").into(),
                };
                let formatted = if let Some(cut) = cut_db {
                    let cut = if cut > -0.05 { 0.0 } else { cut };
                    format!("{formatted} · filter {cut:.1} db").into()
                } else {
                    formatted
                };
                cache.secondary_key = Some(secondary_key);
                cache.secondary_label = formatted.clone();
                Some(formatted)
            }
        };

        let dot_color = primary_layer.map_or(self.style.accent, |layer| layer.color);
        Some(SpectrumPlotCrosshair {
            x: norm_x,
            y: norm_y,
            trace_y,
            peak_y: peak_y.filter(|py| trace_y.is_none_or(|ty| *py > ty + 0.015)),
            color: dot_color,
            primary_label,
            secondary_label,
        })
    }
}

/// Keep the grab through repaints and pointer excursions outside the plot.
#[derive(Clone, Default)]
pub(super) struct ListeningDrag(Rc<Cell<Option<Grip>>>);

#[derive(Clone, Copy)]
enum Grip {
    Lower,
    Upper,
    Sweep {
        origin: Pixels,
        width: Pixels,
        edges: [f32; 2],
    },
}

impl Grip {
    fn moved(
        self,
        current: MonitorSelection,
        pointer: Pixels,
        plot: Bounds<Pixels>,
        max_hz: f32,
    ) -> Option<MonitorSelection> {
        let (mut low, mut high) = current.cutoffs_hz();
        let min = MIN_PLOT_HZ as u16;
        let max = max_hz as u16;
        let hz = |x: f32| (MIN_PLOT_HZ * (max_hz / MIN_PLOT_HZ).powf(x)).round() as u16;
        let at_pointer =
            || hz((f32::from(pointer - plot.left()) / f32::from(plot.size.width)).clamp(0., 1.));
        match self {
            Self::Lower => {
                let value = at_pointer().min(high.unwrap_or(max).min(max).saturating_sub(1));
                low = (value > min).then_some(value);
            }
            Self::Upper => {
                let value = at_pointer().max(low.unwrap_or(min) + 1);
                high = (value < max).then_some(value);
            }
            Self::Sweep {
                origin,
                width,
                edges: [left, right],
            } => {
                // Translate the original log-frequency span as a unit. Rounding each
                // incremental move instead would gradually change the bandwidth.
                let shift =
                    (f32::from(pointer - origin) / f32::from(width)).clamp(-left, 1. - right);
                let lower = hz(left + shift).min(max - 1);
                let upper = hz(right + shift).max(lower + 1);
                low = (lower > min).then_some(lower);
                high = (upper < max).then_some(upper);
            }
        }
        current.with_cutoffs(low, high).ok()
    }
}

pub(super) fn interactive_plot(
    layers: SpectrumPlotLayers,
    config: SpectrumPlotConfig,
    style: ControlStyle,
    editor: WeakEntity<EditorView>,
    drag: ListeningDrag,
) -> gpui::Div {
    let axes = config.show_axes;
    let max = config.max_hz;
    let edges = config
        .response
        .as_ref()
        .and_then(|response| response.outer_edges());
    // Only the two outside cutoffs are editable. A gap has fixed inner edges.
    let contiguous = config
        .response
        .as_ref()
        .is_some_and(|r| r.passbands.len() == 1);
    let plot = layered_spectrum_plot_with_config(layers, config, style);
    let Some(edges) = edges else {
        drag.0.set(None);
        return plot;
    };
    plot.child(
        canvas(
            move |bounds, window, _| {
                let plot = spectrum_plot_bounds(bounds, axes);
                let [left, right] = edges.map(|x| plot.left() + plot.size.width * x);
                let middle = (left + right) * 0.5;
                // Split overlapping hit areas so either edge of a narrow range stays reachable.
                let mut handle = |start, end| {
                    window.insert_hitbox(
                        Bounds::new(
                            gpui::point(start, plot.top()),
                            gpui::size(end - start, plot.size.height),
                        ),
                        gpui::HitboxBehavior::Normal,
                    )
                };
                let lower = handle(left - px(6.), (left + px(6.)).min(middle));
                let upper = handle((right - px(6.)).max(middle), right + px(6.));
                let sweep = (contiguous && left < right && edges != [0., 1.]).then(|| {
                    // Reserve the middle row for resizing even on very narrow bands.
                    let width = px(24.).min(plot.size.width);
                    let height = px(14.).min(plot.size.height * 0.4);
                    let x = (middle - width * 0.5)
                        .max(plot.left())
                        .min(plot.right() - width);
                    window.insert_hitbox(
                        Bounds::new(
                            gpui::point(x, plot.bottom() - height),
                            gpui::size(width, height),
                        ),
                        gpui::HitboxBehavior::Normal,
                    )
                });
                (plot, lower, upper, sweep)
            },
            move |_, (plot, left, right, sweep), window, _| {
                if plot.size.width <= px(0.) {
                    return;
                }
                for hit in [&left, &right] {
                    window.set_cursor_style(CursorStyle::ResizeLeftRight, hit);
                }
                if let Some(hit) = &sweep {
                    window.set_cursor_style(CursorStyle::OpenHand, hit);
                    let size = gpui::size(px(16.).min(hit.size.width), px(4.).min(hit.size.height));
                    let grip = Bounds::centered_at(hit.center(), size);
                    window.paint_quad(gpui::fill(grip.dilate(px(1.)), rgb(style.background)));
                    window.paint_quad(gpui::fill(grip, rgb(style.accent)));
                }
                let start = drag.clone();
                window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                    if event.button != MouseButton::Left {
                        return;
                    }
                    if phase.capture() {
                        start.0.set(None);
                        return;
                    }
                    let grip = if sweep.as_ref().is_some_and(|hit| hit.is_hovered(window)) {
                        Grip::Sweep {
                            origin: event.position.x,
                            width: plot.size.width,
                            edges,
                        }
                    } else if left.is_hovered(window) {
                        Grip::Lower
                    } else if right.is_hovered(window) {
                        Grip::Upper
                    } else {
                        return;
                    };
                    start.0.set(Some(grip));
                    cx.stop_propagation();
                });
                let finish = drag.clone();
                window.on_mouse_event(move |event: &gpui::MouseUpEvent, phase, _, _| {
                    if phase.capture() && event.button == MouseButton::Left {
                        finish.0.set(None);
                    }
                });
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if !phase.capture() {
                        return;
                    }
                    let Some(grip) = drag.0.get() else {
                        return;
                    };
                    if event.pressed_button != Some(MouseButton::Left) {
                        drag.0.set(None);
                        return;
                    }
                    cx.stop_propagation();
                    let _ = editor.update(cx, |view, cx| {
                        let Some(current) = view.spectrum_monitor_band() else {
                            return;
                        };
                        if let Some(next) = grip.moved(current, event.position.x, plot, max)
                            && current != next
                            && let Some(audio) = &view.audio
                            && audio.control.set_monitor_selection(next).is_ok()
                        {
                            cx.notify();
                        }
                    });
                });
            },
        )
        .absolute()
        .inset_0(),
    )
}

impl Render for ProjectSpectrumCanvas {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(chart) = self.bass.render(self.style) {
            let editor = self.editor.clone();
            return chart
                .id("project-spectrum-canvas")
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    cx.stop_propagation();
                    let _ = editor.update(cx, |view, cx| view.toggle_project_spectrum_freeze(cx));
                })
                .into_any_element();
        }
        let mut config = self.config.clone();
        config.crosshair = self.build_crosshair();
        let bounds_cell = Rc::clone(&self.bounds);
        let plot = interactive_plot(
            self.layers.clone(),
            config,
            self.style,
            self.editor.clone(),
            self.listening_drag.clone(),
        );
        let editor_click = self.editor.clone();
        let editor_right = self.editor.clone();
        let editor_wheel = self.editor.clone();

        div()
            .id("project-spectrum-canvas")
            .relative()
            .size_full()
            .cursor(CursorStyle::Crosshair)
            .child(plot)
            .child(
                canvas(
                    move |bounds, _, _| {
                        bounds_cell.set(Some(bounds));
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if this.hover_pos != Some(event.position) {
                    this.hover_pos = Some(event.position);
                    cx.notify();
                }
            }))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !hovered && this.hover_pos.take().is_some() {
                    cx.notify();
                }
            }))
            .on_mouse_down(MouseButton::Left, move |_: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                let _ = editor_click.update(cx, |view, cx| {
                    view.toggle_project_spectrum_freeze(cx);
                });
            })
            .on_mouse_down(MouseButton::Right, move |_: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                let _ = editor_right.update(cx, |view, cx| {
                    view.reset_project_spectrum_peaks(cx);
                });
            })
            .on_scroll_wheel(move |event: &ScrollWheelEvent, _, cx| {
                let dy = match event.delta {
                    ScrollDelta::Lines(delta) => delta.y,
                    ScrollDelta::Pixels(delta) => f32::from(delta.y) / 16.0,
                };
                if dy.abs() < 0.05 {
                    return;
                }
                cx.stop_propagation();
                let _ = editor_wheel.update(cx, |view, cx| {
                    view.zoom_project_spectrum_range(dy > 0.0, cx);
                });
            })
            .into_any_element()
    }
}

/// Phase-locked horizontal scroll smoother for `ProjectWaveformCanvas`.
///
/// Decouples display vsync cadence (60 / 120 Hz ProMotion) from audio callback
/// block cadence (e.g. 128/256/512 frames) by maintaining a small (~0.8 column,
/// ~6.7 ms) de-jitter cushion behind the newest committed audio column. Every
/// vsync advances at constant column velocity without stalling between callbacks,
/// jumping on multi-column bursts, or exposing an empty right-edge gap.
struct WaveformScrollPll {
    displayed_head: f64,
    last_frame_at: std::time::Instant,
    target_head: f64,
    target_at: std::time::Instant,
    active: bool,
}

impl WaveformScrollPll {
    const COLUMNS_PER_SEC: f64 = hex_audio::spectrum_worker::MAIN_WAVEFORM_COLUMNS_PER_SEC as f64;
    /// De-jitter cushion in columns (~6.7 ms at 120 cols/s) absorbing 256–512
    /// frame audio buffers without starving the right edge on 120 Hz vsyncs.
    const CUSHION_COLUMNS: f64 = 0.8;
    const CORRECTION_TAU_SEC: f64 = 0.07;
    const MAX_EXTRAPOLATION_SEC: f64 = 0.04;

    fn new() -> Self {
        let now = std::time::Instant::now();
        Self {
            displayed_head: 0.0,
            last_frame_at: now,
            target_head: 0.0,
            target_at: now,
            active: false,
        }
    }

    fn reset(&mut self) {
        self.active = false;
    }

    /// Observe a new or unchanged snapshot at `now` and return the smoothed
    /// `sub_column_phase` relative to `column_cursor` (clamped to `-2.0..=1.0`).
    fn update(
        &mut self,
        column_cursor: u64,
        raw_phase: f32,
        now: std::time::Instant,
        live_playing: bool,
        new_snapshot: bool,
    ) -> f32 {
        let raw_phase = if raw_phase.is_finite() {
            raw_phase.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if column_cursor <= 1 || !live_playing {
            self.active = false;
            return raw_phase;
        }
        let incoming_target = column_cursor as f64 + f64::from(raw_phase);
        if new_snapshot || !self.active {
            self.target_head = incoming_target;
            self.target_at = now;
        }
        let ideal_now = self.target_head
            + now
                .saturating_duration_since(self.target_at)
                .as_secs_f64()
                .min(Self::MAX_EXTRAPOLATION_SEC)
                * Self::COLUMNS_PER_SEC
            - Self::CUSHION_COLUMNS;

        if !self.active || (ideal_now - self.displayed_head).abs() > 8.0 {
            self.displayed_head = ideal_now;
            self.last_frame_at = now;
            self.active = true;
        } else {
            let dt = now
                .saturating_duration_since(self.last_frame_at)
                .as_secs_f64()
                .clamp(0.0, 0.05);
            self.last_frame_at = now;
            let free_advance = self.displayed_head + dt * Self::COLUMNS_PER_SEC;
            let err = ideal_now - free_advance;
            let alpha = 1.0 - (-dt / Self::CORRECTION_TAU_SEC).exp();
            let corrected = free_advance + err * alpha;
            // Stay strictly monotonic forward while audio streams, and clamp
            // within [-2.0, +1.0] columns of `column_cursor` so the rightmost
            // committed column always reaches the right edge of the plot.
            let min_head = (column_cursor as f64 - 2.0).max(self.displayed_head);
            let max_head = column_cursor as f64 + 1.0;
            self.displayed_head = corrected.clamp(min_head.min(max_head), max_head);
        }
        ((self.displayed_head - column_cursor as f64) as f32).clamp(-2.0, 1.0)
    }
}

/// Isolated live multiband scrolling waveform canvas entity so 60–120 Hz updates
/// repaint only this sub-pane without invalidating `EditorView` or the spectrum.
pub(in crate::editor) struct ProjectWaveformCanvas {
    editor: WeakEntity<EditorView>,
    data: MultibandWaveformData,
    palette: MultibandWaveformPalette,
    style: ControlStyle,
    scroll_pll: WaveformScrollPll,
    raw_phase: f32,
}

impl ProjectWaveformCanvas {
    pub(super) fn new(
        editor: WeakEntity<EditorView>,
        palette: MultibandWaveformPalette,
        style: ControlStyle,
    ) -> Self {
        Self {
            editor,
            data: MultibandWaveformData {
                columns: Arc::from([]),
                capacity: MAIN_WAVEFORM_COLUMNS,
                column_cursor: 0,
                sub_column_phase: 0.0,
                label: Some(theme::text("main")),
                threshold_dbfs: Some(hex_preferences::DEFAULT_WAVEFORM_THRESHOLD_DBFS),
            },
            palette,
            style,
            scroll_pll: WaveformScrollPll::new(),
            raw_phase: 0.0,
        }
    }

    pub(super) fn sync(
        &mut self,
        mut data: MultibandWaveformData,
        palette: MultibandWaveformPalette,
        style: ControlStyle,
        now: std::time::Instant,
        live_playing: bool,
    ) -> bool {
        let source_changed = self.data.label != data.label;
        let new_snapshot = source_changed
            || !Arc::ptr_eq(&self.data.columns, &data.columns)
            || self.data.column_cursor != data.column_cursor
            || self.raw_phase.to_bits() != data.sub_column_phase.to_bits();
        self.raw_phase = data.sub_column_phase;
        if source_changed || data.columns.is_empty() {
            self.scroll_pll.reset();
        }
        if !data.columns.is_empty() {
            data.sub_column_phase = self.scroll_pll.update(
                data.column_cursor,
                data.sub_column_phase,
                now,
                live_playing,
                new_snapshot,
            );
        }
        let same_data = Arc::ptr_eq(&self.data.columns, &data.columns)
            && self.data.capacity == data.capacity
            && self.data.column_cursor == data.column_cursor
            && self.data.sub_column_phase.to_bits() == data.sub_column_phase.to_bits()
            && self.data.label == data.label
            && self.data.threshold_dbfs.map(f32::to_bits) == data.threshold_dbfs.map(f32::to_bits);
        if same_data && self.palette == palette && self.style == style {
            return false;
        }
        self.data = data;
        self.palette = palette;
        self.style = style;
        true
    }

    /// Advance the smooth scroll phase on vsync frames that fall between audio
    /// callbacks so 120 Hz ProMotion displays glide continuously without stalls.
    pub(super) fn advance_scroll(&mut self, now: std::time::Instant, live_playing: bool) -> bool {
        if self.data.columns.is_empty() || self.data.column_cursor <= 1 || !live_playing {
            return false;
        }
        let next_phase =
            self.scroll_pll
                .update(self.data.column_cursor, self.raw_phase, now, true, false);
        if (next_phase - self.data.sub_column_phase).abs() < 1.0e-4 {
            return false;
        }
        self.data.sub_column_phase = next_phase;
        true
    }
}

impl Render for ProjectWaveformCanvas {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let editor = self.editor.clone();
        let enabled = editor.upgrade().is_some_and(|view| {
            view.read(cx)
                .device_panel
                .project_spectrum
                .highlight_selected
        });
        let theme = theme::ActiveTheme::get(cx);
        let (bg, fg) = crate::editor::track_gain::activator_colors(theme, enabled);
        let highlight = crate::editor::waveform::toggle_button_with_style(
            "highlight",
            "highlight selected track",
            ("waveform-highlight-selected", 0),
            theme::action_style(theme).with_state_colors(bg, fg),
        )
        .debug_selector(|| "waveform-highlight-selected".into())
        .w(px(74.))
        .flex_shrink_0()
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            let _ = editor.update(cx, |view, cx| {
                let spectrum = &mut view.device_panel.project_spectrum;
                spectrum.highlight_selected = !spectrum.highlight_selected;
                let canvas = spectrum.waveform_canvas.clone();
                view.sync_project_spectrum_canvas(std::time::Instant::now(), cx);
                if let Some(canvas) = canvas {
                    canvas.update(cx, |_, cx| cx.notify());
                }
            });
        });
        multiband_waveform(self.data.clone(), self.palette, self.style).child(
            div()
                .flex()
                .items_center()
                .gap(px(2.))
                .child(highlight)
                .child(super::render::mode_button(
                    self.editor.clone(),
                    super::render::Mode::Waveform,
                    cx,
                ))
                .absolute()
                .top_0()
                .right(px(4.0))
                .text_xs(),
        )
    }
}

/// Isolated live compact stereo meter canvas entity (goniometer + correlation + L/R bars).
pub(in crate::editor) struct ProjectStereoCanvas {
    data: StereoMeterData,
    colors: MeterColors,
    style: ControlStyle,
}

impl ProjectStereoCanvas {
    pub(super) fn new(colors: MeterColors, style: ControlStyle) -> Self {
        Self {
            data: StereoMeterData::default(),
            colors,
            style,
        }
    }

    pub(super) fn sync(
        &mut self,
        data: StereoMeterData,
        colors: MeterColors,
        style: ControlStyle,
    ) -> bool {
        let same_data = Arc::ptr_eq(&self.data.scope_points, &data.scope_points)
            && self.data.correlation.to_bits() == data.correlation.to_bits()
            && self.data.balance.to_bits() == data.balance.to_bits()
            && self.data.peak_l.to_bits() == data.peak_l.to_bits()
            && self.data.peak_r.to_bits() == data.peak_r.to_bits()
            && self.data.rms_l.to_bits() == data.rms_l.to_bits()
            && self.data.rms_r.to_bits() == data.rms_r.to_bits()
            && hex_widgets::MeterTargetSpec::same_bits(self.data.target, data.target);
        if same_data && self.colors == colors && self.style == style {
            return false;
        }
        self.data = data;
        self.colors = colors;
        self.style = style;
        true
    }
}

impl Render for ProjectStereoCanvas {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        stereo_meter(self.data.clone(), self.colors, self.style)
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct ListeningControls {
    pub(super) band: Option<MonitorSelection>,
    pub(super) mono: bool,
}

/// Isolated floating spectrum controls strip hosted above `ProjectSpectrumCanvas`
/// in the sibling playback overlay so live spectrum frames never invalidate
/// `EditorView` while controls stay clickable above the plot.
pub(in crate::editor) struct ProjectSpectrumControlsCanvas {
    editor: WeakEntity<EditorView>,
    expanded: bool,
    show_analyzer_pills: bool,
    options: DisplayOptions,
    listening: ListeningControls,
    monitor_reference: Option<bool>,
    style: ControlStyle,
}

impl ProjectSpectrumControlsCanvas {
    pub(super) fn new(editor: WeakEntity<EditorView>, style: ControlStyle) -> Self {
        Self {
            editor,
            expanded: true,
            show_analyzer_pills: false,
            options: DisplayOptions::default(),
            listening: ListeningControls::default(),
            monitor_reference: None,
            style,
        }
    }

    pub(super) fn sync(
        &mut self,
        expanded: bool,
        show_analyzer_pills: bool,
        options: DisplayOptions,
        listening: ListeningControls,
        monitor_reference: Option<bool>,
        style: ControlStyle,
    ) -> bool {
        if self.expanded == expanded
            && self.show_analyzer_pills == show_analyzer_pills
            && self.options == options
            && self.listening == listening
            && self.monitor_reference == monitor_reference
            && self.style == style
        {
            return false;
        }
        self.expanded = expanded;
        self.show_analyzer_pills = show_analyzer_pills;
        self.options = options;
        self.listening = listening;
        self.monitor_reference = monitor_reference;
        self.style = style;
        true
    }

    pub(super) fn listening_controls(
        editor: WeakEntity<EditorView>,
        listening: ListeningControls,
        style: ControlStyle,
    ) -> gpui::Div {
        let mono = Self::pill_button(
            "project-spectrum-mono",
            "mono",
            "sum mix and reference to mono (saved with project)",
            listening.mono,
            style,
            editor.clone(),
            |view, _, cx| {
                view.toggle_main_mono();
                cx.notify();
            },
        );
        let row = div()
            .flex()
            .items_center()
            .gap(px(2.0))
            .px_1()
            .h(px(20.0))
            .bg(Hsla::from(rgb(style.background)).opacity(0.78))
            .rounded_bl(px(3.0))
            .text_color(rgb(style.muted))
            .text_size(px(8.5))
            .whitespace_nowrap()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation());
        let Some(active) = listening.band else {
            return row.child(mono);
        };
        let buttons = [
            (
                MonitorBand::Full,
                "project-spectrum-listen-full",
                "full",
                "restore full-range monitoring",
            ),
            (
                MonitorBand::Sub,
                "project-spectrum-listen-sub",
                "sub",
                shortcut!("listen below 60 hz · ", cmd, "-click to combine bands"),
            ),
            (
                MonitorBand::Low,
                "project-spectrum-listen-low",
                "low",
                shortcut!(
                    "listen from 60 to 250 hz · ",
                    cmd,
                    "-click to combine bands"
                ),
            ),
            (
                MonitorBand::Mid,
                "project-spectrum-listen-mid",
                "mid",
                shortcut!(
                    "listen from 250 hz to 2 khz · ",
                    cmd,
                    "-click to combine bands"
                ),
            ),
            (
                MonitorBand::Presence,
                "project-spectrum-listen-presence",
                "presence",
                shortcut!("listen from 2 to 6 khz · ", cmd, "-click to combine bands"),
            ),
            (
                MonitorBand::High,
                "project-spectrum-listen-high",
                "high",
                shortcut!("listen above 6 khz · ", cmd, "-click to combine bands"),
            ),
        ];
        row.child(if active.band() == MonitorBand::Full {
            div().child(theme::text("listen"))
        } else {
            let range = active
                .ranges()
                .map(|(low, high)| match (low, high) {
                    (Some(lo), Some(hi)) => format!("{lo}–{hi} hz"),
                    (Some(lo), None) => format!(">{lo} hz"),
                    (None, Some(hi)) => format!("<{hi} hz"),
                    _ => "full range".to_string(),
                })
                .collect::<Vec<_>>()
                .join(" + ");
            div()
                .debug_selector(|| "project-spectrum-listening-range".into())
                .text_color(rgb(style.accent))
                .child(theme::text(range))
        })
        .children(buttons.into_iter().map(|(band, id, label, tooltip)| {
            let modified = active.contains(band) && active.modified();
            let mut style = style;
            if modified {
                // Keep the edited preset distinct even with a warm theme accent.
                let amber = 0xffb65c;
                style.accent = if theme::contrast_ratio(style.accent, amber) > 1.4 {
                    amber
                } else {
                    0x9567df
                };
                style.accent_text = theme::readable_text(style.accent, style.accent_text);
            }
            Self::pill_button(
                id,
                label,
                if modified {
                    "restore preset cutoffs"
                } else {
                    tooltip
                },
                active.contains(band),
                style,
                editor.clone(),
                move |view, combine, cx| view.toggle_spectrum_band(band, combine, cx),
            )
        }))
        .child(mono)
    }

    fn pill_button(
        id: &'static str,
        label: &'static str,
        tooltip_desc: &'static str,
        active: bool,
        style: ControlStyle,
        editor: WeakEntity<EditorView>,
        on_click: impl Fn(&mut EditorView, bool, &mut Context<EditorView>) + 'static,
    ) -> gpui::Stateful<gpui::Div> {
        let bg: Hsla = if active {
            rgb(style.accent).into()
        } else {
            Hsla::from(rgb(style.raised)).opacity(0.65)
        };
        let fg = if active {
            rgb(style.accent_text)
        } else {
            rgb(style.muted)
        };
        div()
            .id(id)
            .debug_selector(move || id.into())
            .h(px(16.0))
            .px(px(4.0))
            .rounded(px(2.0))
            .bg(bg)
            .text_color(fg)
            .text_size(px(8.5))
            .line_height(px(16.0))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(move |s| {
                if active {
                    s
                } else {
                    s.bg(rgb(style.hover)).text_color(rgb(style.text))
                }
            })
            .child(theme::text(label))
            .tooltip(move |_, cx| {
                cx.new(|_| super::super::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: tooltip_desc.into(),
                })
                .into()
            })
            .on_click(move |event, _, cx| {
                cx.stop_propagation();
                let _ = editor.update(cx, |view, cx| {
                    on_click(view, event.modifiers().secondary(), cx)
                });
            })
    }
}

impl Render for ProjectSpectrumControlsCanvas {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let style = self.style;
        let options = self.options;
        let expanded = self.expanded;

        let mut header = div()
            .debug_selector(|| "project-spectrum-controls".into())
            .h(px(22.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(2.0))
            .px_1()
            .text_xs();

        if self.show_analyzer_pills {
            let backdrop: Hsla = rgb(style.background).into();
            let slope_btn = Self::pill_button(
                "project-spectrum-slope",
                options.slope.label(),
                "spectral tilt around 1 khz (0 / 3 / 4.5 / 6 db/oct)",
                false,
                style,
                self.editor.clone(),
                |view, _, cx| view.cycle_project_spectrum_slope(cx),
            );
            let smooth_btn = Self::pill_button(
                "project-spectrum-smoothing",
                options.smoothing.label(),
                "frequency smoothing (1/24, 1/12, 1/6, 1/3 oct, or erb auditory)",
                false,
                style,
                self.editor.clone(),
                |view, _, cx| view.cycle_project_spectrum_smoothing(cx),
            );
            let range_btn = Self::pill_button(
                "project-spectrum-range",
                options.range.label(),
                "vertical db range (60 / 78 / 96 db; scroll plot to zoom)",
                false,
                style,
                self.editor.clone(),
                |view, _, cx| view.cycle_project_spectrum_range(cx),
            );
            let peak_btn = Self::pill_button(
                "project-spectrum-peak",
                options.peak_mode.label(),
                "spectrum line (5s rms / max hold / off / peak decay; right-click resets peaks)",
                options.peak_mode == PeakMode::Hold,
                style,
                self.editor.clone(),
                |view, _, cx| view.cycle_project_spectrum_peak_mode(cx),
            );
            let freeze_btn = Self::pill_button(
                "project-spectrum-freeze",
                "frz",
                "freeze spectrum snapshot (or click plot)",
                options.frozen,
                style,
                self.editor.clone(),
                |view, _, cx| view.toggle_project_spectrum_freeze(cx),
            );
            let mut controls = div()
                .flex()
                .items_center()
                .gap(px(2.0))
                .child(Self::pill_button(
                    "project-spectrum-view",
                    options.view.label(),
                    "cycle spectrum, harmonic balance and four-beat sub history",
                    options.view != super::bass::View::Spectrum,
                    style,
                    self.editor.clone(),
                    |view, _, cx| view.cycle_spectrum_view(cx),
                ))
                .when(options.view == super::bass::View::Spectrum, |row| {
                    row.children([slope_btn, smooth_btn, range_btn, peak_btn])
                })
                .child(freeze_btn);
            if let Some(monitor_reference) = self.monitor_reference {
                let compare_btn = Self::pill_button(
                    "project-spectrum-compare",
                    "cmp",
                    "overlay reference track spectrum alongside master",
                    options.compare_reference,
                    style,
                    self.editor.clone(),
                    |view, _, cx| view.toggle_reference_spectrum_compare(cx),
                );
                let ab_btn = Self::pill_button(
                    "project-spectrum-ab",
                    if monitor_reference { "ref" } else { "mix" },
                    "toggle reference / mix monitoring (shift+r)",
                    monitor_reference,
                    style,
                    self.editor.clone(),
                    |view, _, cx| view.toggle_reference_audition(cx),
                );
                controls = controls.children([compare_btn, ab_btn]);
            }
            header = header
                .bg(backdrop.opacity(0.78))
                .rounded_bl(px(3.0))
                .child(controls);
        }

        let editor_toggle = self.editor.clone();
        header = header
            .child(
                div()
                    .id("project-spectrum-toggle")
                    .debug_selector(|| "project-spectrum-toggle".into())
                    .w(px(20.0))
                    .h(px(20.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .child(theme::text(if expanded { "−" } else { "+" }))
                    .tooltip(move |_, cx| {
                        cx.new(|_| super::super::transport::MiniTooltip {
                            kind: crate::tooltips::Kind::Identification,
                            description: if expanded {
                                "collapse spectrum".into()
                            } else {
                                "expand spectrum".into()
                            },
                        })
                        .into()
                    })
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        let _ = editor_toggle.update(cx, |view, cx| {
                            view.toggle_project_spectrum(cx);
                        });
                    }),
            )
            .child(super::render::mode_button(
                self.editor.clone(),
                super::render::Mode::Spectrum,
                cx,
            ))
            .absolute()
            .top_0()
            .right_0()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation());

        div().relative().size_full().child(header).child(
            Self::listening_controls(self.editor.clone(), self.listening, style)
                .absolute()
                .top(px(22.0))
                .right_0(),
        )
    }
}

#[cfg(test)]
mod pll_tests {
    use super::WaveformScrollPll;
    use std::time::{Duration, Instant};

    #[test]
    fn scroll_pll_glides_monotonically_across_120hz_vsyncs_under_512_frame_audio_buffers() {
        let mut pll = WaveformScrollPll::new();
        let start = Instant::now();
        let vsync_step = Duration::from_nanos(8_333_333); // 120 Hz ProMotion
        let audio_step_sec = 512.0 / 48_000.0; // 10.667 ms (~1.28 columns per callback)

        let mut last_audio_idx: i64 = -1;
        let mut cursor: u64 = 512;
        let mut raw_phase: f32 = 0.0;
        let mut prev_world_head: Option<f64> = None;

        for frame in 0..60_u32 {
            let now = start + vsync_step * frame;
            let elapsed_sec = (now - start).as_secs_f64();
            let audio_idx = (elapsed_sec / audio_step_sec).floor() as i64;
            let new_snapshot = audio_idx > last_audio_idx;
            if new_snapshot {
                last_audio_idx = audio_idx;
                let total_cols = 512.0 + (audio_idx as f64) * audio_step_sec * 120.0;
                cursor = total_cols.floor() as u64;
                raw_phase = (total_cols - cursor as f64) as f32;
            }
            let smoothed = pll.update(cursor, raw_phase, now, true, new_snapshot);
            assert!(
                (-2.0..=1.0).contains(&smoothed),
                "frame {frame}: phase {smoothed} must stay in [-2.0, 1.0] to prevent right-edge gaps"
            );
            let world_head = cursor as f64 + f64::from(smoothed);
            if let Some(prev) = prev_world_head {
                let delta = world_head - prev;
                assert!(
                    delta > 0.5 && delta < 1.5,
                    "frame {frame}: expected smooth ~1.0 col/vsync advance, got delta={delta:.4}"
                );
            }
            prev_world_head = Some(world_head);
        }
    }
}
