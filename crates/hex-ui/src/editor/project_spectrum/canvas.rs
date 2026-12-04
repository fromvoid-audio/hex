//! Isolated live spectrum canvas entity and interactive crosshair readout.
use super::*;

/// Isolated live spectrum canvas entity so 60 Hz spectrum frames and 120 Hz
/// crosshair hover repaint only this small panel instead of `EditorView`.
pub(in crate::editor) struct ProjectSpectrumCanvas {
    editor: WeakEntity<EditorView>,
    layers: SpectrumPlotLayers,
    config: SpectrumPlotConfig,
    style: ControlStyle,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    hover_pos: Option<Point<Pixels>>,
}

impl ProjectSpectrumCanvas {
    pub(super) fn new(editor: WeakEntity<EditorView>, style: ControlStyle) -> Self {
        Self {
            editor,
            layers: SpectrumPlotLayers::default(),
            config: SpectrumPlotConfig {
                show_axes: true,
                peak_ribbon: true,
                ..Default::default()
            },
            style,
            bounds: Rc::new(Cell::new(None)),
            hover_pos: None,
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
        let (freq_text, note_text) = format_hz_and_note(hz)?;
        let primary_label: SharedString = format!("{freq_text} · {note_text}").into();

        let min_db = self.config.min_dbfs;
        let max_db = self.config.max_dbfs;
        let span_db = max_db - min_db;
        let cursor_db = min_db + norm_y * span_db;

        let primary_layer = self.layers.last();
        let trace_y = primary_layer
            .map(|layer| sample_normalized_curve(&layer.points, norm_x))
            .filter(|v| v.is_finite() && *v > 0.0);
        let peak_y = primary_layer
            .and_then(|layer| layer.peak.as_deref())
            .map(|peak| sample_normalized_curve(peak, norm_x))
            .filter(|v| v.is_finite() && *v > 0.0);

        let secondary_label: Option<SharedString> = match (trace_y, peak_y) {
            (Some(ty), Some(py)) if py > ty + 0.008 => {
                let live_db = min_db + ty * span_db;
                let pk_db = min_db + py * span_db;
                Some(format!("{live_db:.1} db · pk {pk_db:.1} db").into())
            }
            (Some(ty), _) => {
                let live_db = min_db + ty * span_db;
                Some(format!("{live_db:.1} db").into())
            }
            (None, Some(py)) => {
                let pk_db = min_db + py * span_db;
                Some(format!("{cursor_db:.1} db · pk {pk_db:.1} db").into())
            }
            (None, None) => Some(format!("{cursor_db:.1} db").into()),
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

impl Render for ProjectSpectrumCanvas {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut config = self.config.clone();
        config.crosshair = self.build_crosshair();
        let bounds_cell = Rc::clone(&self.bounds);
        let plot = layered_spectrum_plot_with_config(self.layers.clone(), config, self.style);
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
    }
}

/// Isolated live multiband scrolling waveform canvas entity so 60 Hz updates
/// repaint only this sub-pane without invalidating `EditorView` or the spectrum.
pub(in crate::editor) struct ProjectWaveformCanvas {
    data: MultibandWaveformData,
    palette: MultibandWaveformPalette,
    style: ControlStyle,
}

impl ProjectWaveformCanvas {
    pub(super) fn new(palette: MultibandWaveformPalette, style: ControlStyle) -> Self {
        Self {
            data: MultibandWaveformData {
                columns: Arc::from([]),
                capacity: MAIN_WAVEFORM_COLUMNS,
                label: Some(theme::text("main")),
            },
            palette,
            style,
        }
    }

    pub(super) fn sync(
        &mut self,
        data: MultibandWaveformData,
        palette: MultibandWaveformPalette,
        style: ControlStyle,
    ) -> bool {
        let same_data = Arc::ptr_eq(&self.data.columns, &data.columns)
            && self.data.capacity == data.capacity
            && self.data.label == data.label;
        if same_data && self.palette == palette && self.style == style {
            return false;
        }
        self.data = data;
        self.palette = palette;
        self.style = style;
        true
    }
}

impl Render for ProjectWaveformCanvas {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        multiband_waveform(self.data.clone(), self.palette, self.style)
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
            && self.data.rms_r.to_bits() == data.rms_r.to_bits();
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
