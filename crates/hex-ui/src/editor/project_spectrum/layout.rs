//! Responsive layout sizing and horizontal and vertical splitter resize handling for the project spectrum panel.
use super::*;

pub(super) const WAVEFORM_DIVIDER: f32 = 5.0;
/// Height the lower panel keeps when nothing else fits.
const MIN_DETAIL_HEIGHT: f32 = 48.0;

pub(super) fn panel_widths(window: &Window, height: f32) -> (f32, f32) {
    let inner_w =
        (f32::from(window.bounds().size.width) - 2.0 * hex_widgets::PANEL_FRAME_INSET).max(0.0);
    let inner_h = (height - 2.0 * hex_widgets::PANEL_FRAME_INSET).max(0.0);
    let stereo_w = (inner_h + 18.0).clamp(104.0, 176.0).min(inner_w * 0.22);
    (
        (inner_w - stereo_w - WAVEFORM_DIVIDER - 1.0).max(0.0),
        stereo_w,
    )
}

pub(super) fn waveform_width(available: f32, preferred: Option<f32>) -> f32 {
    // Preserve the automatic split until the first drag. Reserve room for listening controls.
    let max = (available - 320.0).max(available * 0.4);
    preferred
        .unwrap_or((available * 0.36).min(560.0))
        .clamp(200.0_f32.min(max), max)
}

pub(super) fn bounded_height(requested: f32, viewport: gpui::Size<Pixels>) -> f32 {
    // Supported minimum editor is 540px. Reserve toolbar/status, detail/mixer/
    // routing rows and usable workspace; the graph itself retains 72px or more.
    let extra_toolbar = super::super::header::toolbar_height(f32::from(viewport.width))
        - super::super::header::TOOLBAR_HEIGHT;
    let panel_chrome =
        2.0 * (2.0 * hex_widgets::PANEL_FRAME_INSET + super::super::workspace_view::PANEL_GUTTER);
    let max = (f32::from(viewport.height)
        - 394.0
        - super::super::arrangement::BOTTOM_RULER_HEIGHT
        - panel_chrome
        - extra_toolbar)
        .clamp(72.0, 300.0);
    if requested.is_finite() {
        requested.clamp(72.0, max)
    } else {
        120.0_f32.min(max)
    }
}

impl EditorView {
    pub(in crate::editor) fn project_spectrum_chrome(
        &self,
        window: &Window,
        cx: &gpui::App,
    ) -> f32 {
        let returns = self
            .state
            .as_ref()
            .map_or(0, |state| state.project.return_tracks().len());
        let grid_chrome = match self.mode {
            crate::editor::EditorMode::Arrangement => {
                // Arrangement header, main track, its beat ruler and pinned returns.
                42.0 + 44.0
                    + super::super::arrangement::BOTTOM_RULER_HEIGHT
                    + super::super::return_tracks::section_height(returns)
            }
            crate::editor::EditorMode::Session => {
                use hex_ui_model::console_mixer_layout::{
                    MIN_FADER_HEIGHT, RESIZE_HANDLE_HEIGHT, STOP_ROW_HEIGHT,
                };
                let scrollbar = if self.console_max_scroll_px() > 0.5 {
                    hex_ui_model::console_mixer_layout::HORIZONTAL_SCROLLBAR_HEIGHT
                } else {
                    0.0
                };
                super::super::session_grid::SESSION_TOOLBAR_HEIGHT
                    + scrollbar
                    + super::super::session_grid::TRACK_HEADER_HEIGHT
                    + self.console_mixer_sections_above_fader(returns, cx)
                    + STOP_ROW_HEIGHT
                    + RESIZE_HANDLE_HEIGHT
                    + MIN_FADER_HEIGHT
            }
        };
        // Status bar is shared by both workspaces.
        22.0 + grid_chrome
            + super::super::header::toolbar_height(f32::from(window.viewport_size().width))
            + self.workspace_panel_chrome()
    }

    pub(super) fn project_spectrum_compact(&self, window: &Window, chrome: f32) -> bool {
        self.device_panel.project_spectrum.expanded
            && self.device_panel.project_spectrum.panel != Panel::Spectrogram
            && !self.device_panel.reference_player.visible
            && self
                .device_panel
                .project_spectrum
                .detail_height
                .is_some_and(|detail| {
                    f32::from(window.viewport_size().height) - chrome - detail - 60.0 < 72.0
                })
    }

    pub(in crate::editor) fn project_spectrum_full_plot_visible(
        &self,
        window: &Window,
        chrome: f32,
    ) -> bool {
        !self.device_panel.sample_recorder.visible
            && self.device_panel.project_spectrum.expanded
            && !self.project_spectrum_compact(window, chrome)
    }

    pub(super) fn project_spectrum_height(&self, window: &Window, chrome: f32) -> f32 {
        if !self.device_panel.project_spectrum.visible {
            return 0.0;
        }
        if !self.device_panel.project_spectrum.expanded
            || self.project_spectrum_compact(window, chrome)
        {
            return 22.0 + 2.0 * hex_widgets::PANEL_FRAME_INSET;
        }
        let viewport = f32::from(window.viewport_size().height);
        let desired = bounded_height(
            self.device_panel.project_spectrum.height,
            window.viewport_size(),
        );
        // Keep complete populated details whenever a useful graph fits. At the
        // minimum window, the detail viewport scrolls instead of crushing tracks.
        let reserved = match self.device_panel.project_spectrum.detail_height {
            Some(detail) => detail + 60.0,
            None if self.mode == crate::editor::EditorMode::Session => {
                let empty_detail = if self.audio_detail.clip_view_open {
                    MIN_DETAIL_HEIGHT
                } else {
                    0.0
                };
                empty_detail + hex_ui_model::console_mixer_layout::MIN_SCENE_GRID_HEIGHT
            }
            None => return desired,
        };
        desired.min((viewport - chrome - reserved).max(72.0))
    }

    /// Empty space yields to the timeline; real controls remain scrollable.
    pub(in crate::editor) fn project_spectrum_detail_height(
        &self,
        window: &Window,
        preferred: f32,
        chrome: f32,
    ) -> f32 {
        let viewport = f32::from(window.viewport_size().height);
        let workspace = if self.mode == crate::editor::EditorMode::Session {
            hex_ui_model::console_mixer_layout::MIN_SCENE_GRID_HEIGHT
        } else if self.device_panel.project_spectrum.detail_height.is_some()
            && (!self.device_panel.project_spectrum.visible
                || !self.device_panel.project_spectrum.expanded
                || self.project_spectrum_compact(window, chrome))
        {
            44.0
        } else {
            60.0
        };
        preferred.min(
            (viewport - chrome - self.project_spectrum_height(window, chrome) - workspace)
                .max(MIN_DETAIL_HEIGHT),
        )
    }

    pub(in crate::editor) fn cancel_project_spectrum_resize(
        &mut self,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(resize) = self.device_panel.project_spectrum.resize.take() {
            match resize.preferred {
                Preference::Height(height) => self.device_panel.project_spectrum.height = height,
                Preference::WaveformWidth(width) => {
                    self.device_panel.project_spectrum.waveform_width = width
                }
            }
            cx.notify();
            true
        } else {
            false
        }
    }

    fn resize_project_spectrum(
        &mut self,
        delta: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(resize) = self.device_panel.project_spectrum.resize.as_ref() else {
            return false;
        };
        if resize.generation != self.project_generation
            || !resize.gesture.matches_window(window)
            || !self.focus.is_focused(window)
        {
            return self.cancel_project_spectrum_resize(cx);
        }
        let requested = resize.original + delta;
        match resize.preferred {
            Preference::Height(_) => {
                self.device_panel.project_spectrum.height =
                    bounded_height(requested, window.viewport_size())
            }
            Preference::WaveformWidth(_) => {
                let available = self.waveform_available_width(window, cx);
                self.device_panel.project_spectrum.waveform_width =
                    Some(waveform_width(available, Some(requested)));
            }
        }
        cx.notify();
        true
    }

    pub(in crate::editor) fn project_spectrum_splitter_input(
        &self,
        cx: &Context<Self>,
    ) -> SplitterInput<Self> {
        SplitterInput::new(
            cx.entity(),
            Self::spectrum_resize_gesture,
            Self::project_spectrum_splitter_event,
        )
    }

    fn spectrum_resize_gesture(&self) -> Option<SplitterGesture> {
        self.device_panel
            .project_spectrum
            .resize
            .as_ref()
            .map(|r| r.gesture)
    }

    fn waveform_available_width(&self, window: &Window, cx: &gpui::App) -> f32 {
        let height = self.project_spectrum_height(window, self.project_spectrum_chrome(window, cx));
        panel_widths(window, height).0
    }

    fn begin_spectrum_resize(
        &mut self,
        gesture: SplitterGesture,
        preferred: Preference,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.cancel_clip_detail_resize(cx);
        window.focus(&self.focus);
        let original = match preferred {
            Preference::Height(height) => bounded_height(height, window.viewport_size()),
            Preference::WaveformWidth(width) => {
                waveform_width(self.waveform_available_width(window, cx), width)
            }
        };
        self.device_panel.project_spectrum.resize = Some(Resize {
            gesture,
            preferred,
            original,
            generation: self.project_generation,
        });
        cx.notify();
        true
    }

    pub(super) fn waveform_splitter_input(&self, cx: &Context<Self>) -> SplitterInput<Self> {
        SplitterInput::new(
            cx.entity(),
            Self::spectrum_resize_gesture,
            |view, event, window, cx| {
                if let SplitterEvent::Begin(gesture) = event {
                    view.begin_spectrum_resize(
                        gesture,
                        Preference::WaveformWidth(
                            view.device_panel.project_spectrum.waveform_width,
                        ),
                        window,
                        cx,
                    )
                } else {
                    view.project_spectrum_splitter_event(event, window, cx)
                }
            },
        )
    }

    pub(in crate::editor) fn project_spectrum_splitter_event(
        &mut self,
        event: SplitterEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match event {
            SplitterEvent::Begin(gesture) => self.begin_spectrum_resize(
                gesture,
                Preference::Height(self.device_panel.project_spectrum.height),
                window,
                cx,
            ),
            SplitterEvent::Change(delta) | SplitterEvent::Commit(delta) => {
                if self.device_panel.project_spectrum.resize.is_none() {
                    return false;
                }
                self.resize_project_spectrum(delta, window, cx);
                if matches!(event, SplitterEvent::Commit(_)) {
                    self.device_panel.project_spectrum.resize = None;
                    cx.notify();
                }
                true
            }
            SplitterEvent::Cancel(_) => self.cancel_project_spectrum_resize(cx),
        }
    }

    pub(in crate::editor) fn project_spectrum_pointer_events(
        &self,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        self.project_spectrum_splitter_input(cx).pointer_layer()
    }
}
