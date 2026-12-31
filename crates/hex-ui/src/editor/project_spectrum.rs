//! Project analyzer and temporary mix/reference listening controls with a calibrated display,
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
use hex_audio::reference_player::{MonitorBand, MonitorSelection};
use hex_audio::spectrum::{
    FLOOR_DBFS, SPECTRUM_BANDS, SpectrumFrame, SpectrumSettings, band_center_hz,
};
use hex_audio::spectrum_worker::{MAIN_WAVEFORM_COLUMNS, MainInsight, PublishedProjectSpectrum};
use hex_widgets::{
    ControlStyle, MeterColors, MultibandWaveformData, MultibandWaveformPalette,
    MultibandWaveformSample, SpectrumPlotConfig, SpectrumPlotCrosshair, SpectrumPlotLayer,
    SpectrumPlotLayers, SpectrumPlotLegendItem, SpectrumPlotResponse, SplitterEvent,
    SplitterGesture, SplitterInput, StereoMeterData, format_hz_and_note,
    layered_spectrum_plot_with_config, multiband_waveform, spectrum_plot_bounds, stereo_meter,
};
use std::{cell::Cell, rc::Rc, sync::Arc};

mod bass;
mod canvas;
mod controller;
mod layout;
mod presets;
mod processing;
mod render;
mod spectrogram;
mod terrain;
#[cfg(all(test, feature = "ui-test-support"))]
mod tests;
mod window;

pub(super) use canvas::{
    ProjectSpectrumCanvas, ProjectSpectrumControlsCanvas, ProjectStereoCanvas,
    ProjectWaveformCanvas,
};
#[cfg(all(test, feature = "ui-test-support"))]
use layout::bounded_height;
use presets::DisplayOptions;
pub(super) use presets::{PeakMode, RangePreset, SlopePreset, SmoothingPreset};
use processing::{
    map_bands_to_curve, process_display_bands, sample_normalized_curve, truncate_label,
};
use window::Floating;

const MIN_PLOT_HZ: f32 = 20.0;
const SLOPE_PIVOT_HZ: f32 = 1_000.0;
const KERNEL_SLOPE_DB_PER_OCT: f32 = SpectrumSettings::DEFAULT.slope_db_per_octave;
const MAX_LEGEND_TRACKS: usize = 3;

/// A time range highlights edit targets without selecting a new analyzer input.
/// Retain only the track identities. Audio keeps publishing fresh frames.
struct RangeSpectrumSource {
    generation: u64,
    revision: u64,
    ids: Rc<[u64]>,
}

/// Reuse the canonical selection across poll, vsync and plot assembly.
/// A revision change can remove selected IDs before selection reconciliation.
struct SpectrumSelection {
    generation: u64,
    revision: u64,
    selection: super::selection::TrackSelection,
    ids: Rc<[u64]>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Panel {
    Spectrum,
    Terrain,
    Spectrogram,
}

pub(super) struct ProjectSpectrumState {
    selection_cache: Option<SpectrumSelection>,
    range_source: Option<RangeSpectrumSource>,
    /// Visibility of the entire top workspace pane, including recorder mode.
    pub(super) visible: bool,
    pub(super) expanded: bool,
    height: f32,
    other_height: f32,
    panel: Panel,
    mounted: Panel,
    terrain: Option<Entity<terrain::Terrain>>,
    spectrogram: Option<Entity<spectrogram::Spectrogram>>,
    pub(super) detail_height: Option<f32>,
    waveform_width: Option<f32>,
    highlight_selected: bool,
    resize: Option<Resize>,
    result: Option<PublishedProjectSpectrum>,
    awaiting_selection: bool,
    output_identity: Option<u64>,
    plot_cache: Option<PlotCache>,
    compact_drag: canvas::ListeningDrag,
    response_cache: Option<(MonitorSelection, u32, f32, SpectrumPlotResponse)>,
    insight_cache: Option<InsightCache>,
    main_overlay: Option<MainOverlaySource>,
    options: DisplayOptions,
    max_peak_dbfs: Option<[f32; SPECTRUM_BANDS]>,
    max_peak_epoch: u64,
    canvas: Option<Entity<ProjectSpectrumCanvas>>,
    controls_canvas: Option<Entity<ProjectSpectrumControlsCanvas>>,
    waveform_canvas: Option<Entity<ProjectWaveformCanvas>>,
    stereo_canvas: Option<Entity<ProjectStereoCanvas>>,
    tick_activity: bool,
}

impl ProjectSpectrumState {
    fn set_panel(&mut self, panel: Panel) {
        if self.panel == panel {
            return;
        }
        // The two history displays share the taller workspace height.
        if self.panel == Panel::Spectrum || panel == Panel::Spectrum {
            std::mem::swap(&mut self.height, &mut self.other_height);
        }
        self.panel = panel;
        self.mounted = Panel::Spectrum;
    }

    pub(super) fn resize_is_active(&self) -> bool {
        self.resize.is_some()
    }

    pub(super) fn take_tick_activity(&mut self) -> bool {
        std::mem::take(&mut self.tick_activity)
    }

    pub(in crate::editor) fn invalidate_display_caches(&mut self) {
        self.plot_cache = None;
        self.insight_cache = None;
        self.clear_max_peak();
    }

    pub(in crate::editor) fn set_compare_reference(&mut self, compare: bool) {
        if self.options.compare_reference != compare {
            self.options.compare_reference = compare;
            self.plot_cache = None;
            self.clear_max_peak();
        }
    }

    pub(in crate::editor) fn latest_published(&self) -> Option<&PublishedProjectSpectrum> {
        self.result.as_ref()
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
            selection_cache: None,
            range_source: None,
            visible: true,
            expanded: true,
            height: 120.0,
            other_height: 300.0,
            panel: Panel::Spectrum,
            mounted: Panel::Spectrum,
            terrain: None,
            spectrogram: None,
            detail_height: None,
            waveform_width: None,
            highlight_selected: false,
            resize: None,
            result: None,
            awaiting_selection: false,
            output_identity: None,
            plot_cache: None,
            compact_drag: Default::default(),
            response_cache: None,
            insight_cache: None,
            main_overlay: None,
            options: DisplayOptions::default(),
            max_peak_dbfs: None,
            max_peak_epoch: 0,
            canvas: None,
            controls_canvas: None,
            waveform_canvas: None,
            stereo_canvas: None,
            tick_activity: false,
        }
    }
}

struct PlotCache {
    legend_ids: Rc<[u64]>,
    tracks_match: bool,
    generation: u64,
    revision: u64,
    theme: hex_preferences::ThemePreferences,
    options: DisplayOptions,
    monitor_reference: bool,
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

/// Only reuse the main mix for the exact selection and audio revision
/// whose solo membership the editor has already verified.
#[derive(PartialEq, Eq)]
struct MainOverlaySource {
    output: Option<u64>,
    generation: u64,
    selection_token: u64,
    audio_revision: u64,
}

struct InsightCache {
    highlight_selected: bool,
    tracks_match: bool,
    source_ptr: *const MainInsight,
    monitor_reference: bool,
    waveform: MultibandWaveformData,
    stereo: StereoMeterData,
}

enum Preference {
    Height(f32),
    WaveformWidth(Option<f32>),
}

struct Resize {
    gesture: SplitterGesture,
    preferred: Preference,
    original: f32,
    generation: u64,
}
