//! Bounded read-only overlaid spectrum plot with calibrated logarithmic Hz and
//! dBFS grids, peak ribbons, and interactive crosshair readout.
//! Product owns identities, units, signal processing and colors.
mod axes;
mod overlays;
#[cfg(test)]
mod tests;

use crate::ControlStyle;
use crate::spectrum_painter::{self, Layer as SpectrumLayer, Pass as SpectrumPass};
use gpui::{Bounds, Pixels, SharedString, canvas, div, point, prelude::*, px, rgb, size};
use std::{ops::Deref, sync::Arc};

/// All 256 track layers plus the master and the independent reference.
pub const MAX_SPECTRUM_PLOT_LAYERS: usize = 258;
const MAX_POINTS: usize = 256;

pub(super) const AXIS_LEFT_INSET: f32 = 6.0;
pub(super) const AXIS_RIGHT_INSET: f32 = 34.0;
pub(super) const AXIS_TOP_INSET: f32 = 6.0;
pub(super) const AXIS_BOTTOM_INSET: f32 = 18.0;
const COMPACT_INSET: f32 = 4.0;
const MIN_AXES_HEIGHT: f32 = 48.0;

#[derive(Clone, Debug, PartialEq)]
pub struct SpectrumPlotLayer {
    /// Live fill geometry. Also stroked unless a separate trace is supplied.
    pub points: Vec<[f32; 2]>,
    /// Independent line geometry drawn above all fills, replacing the live outline.
    pub trace: Option<Vec<[f32; 2]>>,
    /// Optional held-peak curve drawn as a thin line above the fill.
    pub peak: Option<Vec<[f32; 2]>>,
    pub color: u32,
}

/// Validated immutable curves. Cloning shares all point storage, so an
/// unchanged render does not allocate or revalidate every member's points.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SpectrumPlotLayers(Arc<[SpectrumPlotLayer]>);

impl SpectrumPlotLayers {
    pub fn new(layers: Vec<SpectrumPlotLayer>) -> Option<Self> {
        let invalid = |points: &[[f32; 2]]| {
            !(2..=MAX_POINTS).contains(&points.len())
                || points.iter().any(|[x, y]| {
                    !x.is_finite()
                        || !y.is_finite()
                        || !(0.0..=1.0).contains(x)
                        || !(0.0..=1.0).contains(y)
                })
                || !points.windows(2).all(|p| p[0][0] <= p[1][0])
        };
        if layers.len() > MAX_SPECTRUM_PLOT_LAYERS
            || layers.iter().any(|layer| {
                invalid(&layer.points)
                    || layer.trace.as_deref().is_some_and(invalid)
                    || layer.peak.as_deref().is_some_and(invalid)
            })
        {
            return None;
        }
        Some(Self(layers.into()))
    }
}

impl Deref for SpectrumPlotLayers {
    type Target = [SpectrumPlotLayer];
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// Interactive hover crosshair and readout painted inside the spectrum canvas.
#[derive(Clone, Debug, PartialEq)]
pub struct SpectrumPlotCrosshair {
    /// Normalized horizontal position in `0.0..=1.0`.
    pub x: f32,
    /// Normalized vertical pointer position in `0.0..=1.0` (`0` = floor, `1` = ceiling).
    pub y: f32,
    /// Optional normalized live curve level at `x` for the curve-snapped dot.
    pub trace_y: Option<f32>,
    /// Optional normalized held-peak level at `x` for the peak ring marker.
    pub peak_y: Option<f32>,
    /// Accent color for the curve-snapped marker.
    pub color: u32,
    /// Primary lowercase readout line (e.g. `440 hz · a4 +0c`).
    pub primary_label: SharedString,
    /// Optional secondary lowercase readout line (e.g. `-14.2 db · pk -8.4 db`).
    pub secondary_label: Option<SharedString>,
}

/// Compact upper-left color swatch + lowercase label for overlaid layers.
#[derive(Clone, Debug, PartialEq)]
pub struct SpectrumPlotLegendItem {
    pub label: SharedString,
    pub color: u32,
}

/// Display-only configuration for [`layered_spectrum_plot_with_config`].
#[derive(Clone, Debug, PartialEq)]
pub struct SpectrumPlotConfig {
    /// Minimum plotted frequency in Hz (`> 0`).
    pub min_hz: f32,
    /// Maximum plotted frequency in Hz (`> min_hz`).
    pub max_hz: f32,
    /// Bottom dBFS boundary (e.g. `-72.0` or `-96.0`).
    pub min_dbfs: f32,
    /// Top dBFS boundary (e.g. `6.0` or `0.0`).
    pub max_dbfs: f32,
    /// Show calibrated frequency/dB margins and labels when panel height permits.
    pub show_axes: bool,
    /// Paint a translucent ribbon between the primary peak and live curves.
    pub peak_ribbon: bool,
    /// Optional listening response, independent of the measured signal.
    pub response: Option<SpectrumPlotResponse>,
    /// Optional interactive crosshair and floating frequency/note/dB readout.
    pub crosshair: Option<SpectrumPlotCrosshair>,
    /// Optional subtle status pill in the upper-left (e.g. `frozen`).
    pub badge: Option<SharedString>,
    /// Optional compact colored layer legend chips in the upper-left.
    pub legend: Vec<SpectrumPlotLegendItem>,
}

/// A control-side filter curve in normalized log-frequency x and relative dB.
#[derive(Clone, Debug, PartialEq)]
pub struct SpectrumPlotResponse {
    /// Ordered, non-overlapping intervals normalized to the log-frequency axis.
    pub passbands: Arc<[[f32; 2]]>,
    pub curve_db: Arc<[[f32; 2]]>,
}

impl SpectrumPlotResponse {
    pub fn outer_edges(&self) -> Option<[f32; 2]> {
        Some([self.passbands.first()?[0], self.passbands.last()?[1]])
    }
}

impl Default for SpectrumPlotConfig {
    fn default() -> Self {
        Self {
            min_hz: 20.0,
            max_hz: 20_000.0,
            min_dbfs: -96.0,
            max_dbfs: 0.0,
            show_axes: false,
            peak_ribbon: false,
            response: None,
            crosshair: None,
            badge: None,
            legend: Vec::new(),
        }
    }
}

fn uses_axes(bounds: Bounds<Pixels>, show_axes: bool) -> bool {
    show_axes && f32::from(bounds.size.height) >= MIN_AXES_HEIGHT
}

/// Exact inner curve rectangle inside the spectrum canvas bounds, shared
/// between rendering and pointer-to-frequency/dB coordinate conversion.
pub fn spectrum_plot_bounds(bounds: Bounds<Pixels>, show_axes: bool) -> Bounds<Pixels> {
    let use_axes = uses_axes(bounds, show_axes);
    let (left, right, top, bottom) = if use_axes {
        (
            AXIS_LEFT_INSET,
            AXIS_RIGHT_INSET,
            AXIS_TOP_INSET,
            AXIS_BOTTOM_INSET,
        )
    } else {
        (COMPACT_INSET, COMPACT_INSET, COMPACT_INSET, COMPACT_INSET)
    };
    Bounds::new(
        bounds.origin + point(px(left), px(top)),
        size(
            (bounds.size.width - px(left + right)).max(px(0.0)),
            (bounds.size.height - px(top + bottom)).max(px(0.0)),
        ),
    )
}

/// Format a frequency in Hz into lowercase frequency and equal-temperament
/// musical note + cents strings (A4 = 440 Hz), e.g. `("440 hz", "a4 +0c")`.
pub fn format_hz_and_note(hz: f32) -> Option<(String, String)> {
    if !hz.is_finite() || hz <= 0.0 {
        return None;
    }
    let freq_text = if hz < 100.0 {
        format!("{hz:.1} hz")
    } else if hz < 1_000.0 {
        format!("{hz:.0} hz")
    } else if hz < 10_000.0 {
        format!("{:.2} khz", hz / 1_000.0)
    } else {
        format!("{:.1} khz", hz / 1_000.0)
    };
    const NOTES: [&str; 12] = [
        "c", "c#", "d", "d#", "e", "f", "f#", "g", "g#", "a", "a#", "b",
    ];
    let midi_float = 69.0 + 12.0 * (f64::from(hz) / 440.0).log2();
    let nearest = midi_float.round();
    let cents = ((midi_float - nearest) * 100.0).round() as i32;
    let midi = nearest as i32;
    let note_index = midi.rem_euclid(12) as usize;
    let octave = midi.div_euclid(12) - 1;
    let note_text = if cents >= 0 {
        format!("{}{octave} +{cents}c", NOTES[note_index])
    } else {
        format!("{}{octave} {cents}c", NOTES[note_index])
    };
    Some((freq_text, note_text))
}

fn prepare_layers(
    plot: Bounds<Pixels>,
    layers: &SpectrumPlotLayers,
) -> Option<spectrum_painter::PreparedSpectrum<'_>> {
    let top = layers.len().saturating_sub(1);
    let spectra = layers
        .iter()
        .enumerate()
        .map(|(index, layer)| SpectrumLayer {
            points: &layer.points,
            peak: layer.peak.as_deref(),
            color: layer.color,
            stroke_width: if index == top {
                spectrum_painter::PRIMARY_TRACE_WIDTH
            } else {
                spectrum_painter::SECONDARY_TRACE_WIDTH
            },
        });
    spectrum_painter::PreparedSpectrum::new(plot, spectra)
}

/// Transparent, edge-to-edge spectra for a host that supplies its own axes
/// and response graphics. Use the same fills and traces as the standalone plot.
pub fn spectrum_overlay(layers: SpectrumPlotLayers) -> gpui::Div {
    div().size_full().child(
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                if let Some(mut prepared) = prepare_layers(bounds, &layers) {
                    prepared.paint_pass(SpectrumPass::Fill, window);
                    prepared.paint_pass(SpectrumPass::Peak, window);
                    prepared
                        .paint_traces(layers.iter().map(|layer| layer.trace.as_deref()), window);
                }
            },
        )
        .size_full(),
    )
}

/// Paint every supplied independent layer in order, with the final layer above
/// the others, using calibrated studio axes, optional peak ribbon,
/// and optional interactive crosshair readout.
pub fn layered_spectrum_plot_with_config(
    layers: SpectrumPlotLayers,
    config: SpectrumPlotConfig,
    style: ControlStyle,
) -> gpui::Div {
    div()
        .relative()
        .size_full()
        .bg(rgb(style.background))
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, cx| {
                    let use_axes = uses_axes(bounds, config.show_axes);
                    let plot = spectrum_plot_bounds(bounds, use_axes);
                    if plot.size.width <= px(0.0) || plot.size.height <= px(0.0) {
                        return;
                    }
                    let mut prepared = prepare_layers(plot, &layers);
                    // 1. Gradient fills under every curve.
                    if let Some(prepared) = prepared.as_ref() {
                        prepared.paint_pass(SpectrumPass::Fill, window);
                    }
                    // 2. Calibrated logarithmic Hz + dBFS grid & axis labels (one layer).
                    axes::paint_grid_and_axes(bounds, plot, &config, use_axes, style, window, cx);
                    // 3–5. Finish live geometry before reusing its buffers for independent lines.
                    if let Some(prepared) = prepared.as_mut() {
                        if config.peak_ribbon {
                            prepared.paint_primary_peak_ribbon(window);
                        }
                        prepared.paint_pass(SpectrumPass::Peak, window);
                        prepared.paint_traces(
                            layers.iter().map(|layer| layer.trace.as_deref()),
                            window,
                        );
                    }
                    if let Some(response) = &config.response {
                        overlays::paint_response(plot, response, &config, style, window);
                    }
                    // 6. Optional frozen badge, layer legend, crosshair & readout pill.
                    overlays::paint_overlays(bounds, plot, &config, style, window, cx);
                },
            )
            .size_full(),
        )
}

/// Paint every supplied independent layer in order, with the final layer above
/// the others. No summation, domain conversion, signal processing or selection.
pub fn layered_spectrum_plot(layers: SpectrumPlotLayers, style: ControlStyle) -> gpui::Div {
    layered_spectrum_plot_with_config(layers, SpectrumPlotConfig::default(), style)
}
