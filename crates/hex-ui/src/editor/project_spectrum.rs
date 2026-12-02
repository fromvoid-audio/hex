//! View-only project analyzer with Prism-inspired calibrated display,
//! interactive crosshair/note readout, display-side slope/smoothing/range/peak
//! controls, freeze capture, and an isolated canvas entity so 60 Hz spectrum
//! animation and crosshair movement repaint without invalidating `EditorView`.
//! Canonical selection/color stay in the project; audio owns real capture,
//! freshness, worker storage and retirement.
use super::EditorView;
use crate::theme;
use gpui::{
    Bounds, Context, CursorStyle, Entity, Hsla, IntoElement, MouseButton, MouseDownEvent,
    MouseMoveEvent, Pixels, Point, Render, ScrollDelta, ScrollWheelEvent, SharedString, WeakEntity,
    Window, canvas, div, prelude::*, px, rgb,
};
use hex_audio::spectrum::{
    FLOOR_DBFS, SPECTRUM_BANDS, SpectrumFrame, SpectrumSettings, band_center_hz,
};
use hex_audio::spectrum_worker::PublishedProjectSpectrum;
use hex_widgets::{
    ControlStyle, SpectrumPlotConfig, SpectrumPlotCrosshair, SpectrumPlotLayer, SpectrumPlotLayers,
    SpectrumPlotLegendItem, SplitterAxis, SplitterEvent, SplitterGesture, SplitterHandleConfig,
    SplitterInput, format_hz_and_note, layered_spectrum_plot, layered_spectrum_plot_with_config,
    spectrum_plot_bounds,
};
use std::{cell::Cell, rc::Rc, sync::Arc};

mod canvas;
mod controller;
mod layout;
mod presets;
mod processing;
mod render;
#[cfg(all(test, feature = "ui-test-support"))]
mod tests;

pub(super) use canvas::ProjectSpectrumCanvas;
#[cfg(all(test, feature = "ui-test-support"))]
use layout::bounded_height;
use presets::DisplayOptions;
pub(super) use presets::{PeakMode, RangePreset, SlopePreset, SmoothingPreset};
use processing::{
    map_bands_to_curve, process_display_bands, sample_normalized_curve, truncate_label,
};

const MIN_PLOT_HZ: f32 = 20.0;
const SLOPE_PIVOT_HZ: f32 = 1_000.0;
const KERNEL_SLOPE_DB_PER_OCT: f32 = SpectrumSettings::DEFAULT.slope_db_per_octave;
const MAX_LEGEND_TRACKS: usize = 3;

pub(super) struct ProjectSpectrumState {
    pub(super) expanded: bool,
    height: f32,
    pub(super) detail_height: Option<f32>,
    resize: Option<Resize>,
    result: Option<PublishedProjectSpectrum>,
    output_identity: Option<u64>,
    plot_cache: Option<PlotCache>,
    options: DisplayOptions,
    max_peak_dbfs: Option<[f32; SPECTRUM_BANDS]>,
    max_peak_epoch: u64,
    canvas: Option<Entity<ProjectSpectrumCanvas>>,
    tick_activity: bool,
}

impl ProjectSpectrumState {
    pub(super) fn resize_is_active(&self) -> bool {
        self.resize.is_some()
    }

    pub(super) fn take_tick_activity(&mut self) -> bool {
        std::mem::take(&mut self.tick_activity)
    }

    fn clear_max_peak(&mut self) {
        if self.max_peak_dbfs.take().is_some() {
            self.max_peak_epoch = self.max_peak_epoch.wrapping_add(1);
            self.plot_cache = None;
        }
    }
}

impl Default for ProjectSpectrumState {
    fn default() -> Self {
        Self {
            expanded: true,
            height: 120.0,
            detail_height: None,
            resize: None,
            result: None,
            output_identity: None,
            plot_cache: None,
            options: DisplayOptions::default(),
            max_peak_dbfs: None,
            max_peak_epoch: 0,
            canvas: None,
            tick_activity: false,
        }
    }
}

struct PlotCache {
    generation: u64,
    revision: u64,
    theme: hex_preferences::ThemePreferences,
    options: DisplayOptions,
    max_peak_epoch: u64,
    source: (
        std::time::Instant,
        std::time::Instant,
        u64,
        hex_audio::spectrum_worker::ProjectSelection,
    ),
    layers: SpectrumPlotLayers,
    legend: Vec<SpectrumPlotLegendItem>,
}

struct Resize {
    gesture: SplitterGesture,
    preferred: f32,
    original: f32,
    generation: u64,
}
