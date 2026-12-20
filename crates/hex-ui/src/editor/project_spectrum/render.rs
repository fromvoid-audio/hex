//! GPUI panel rendering and floating analyzer controls for the project spectrum.
use super::*;

pub(super) enum Mode {
    Spectrum,
    Reference,
    Recorder,
}

// Keep the same two hit targets when either label changes to “spectrum”.
pub(super) fn mode_buttons(
    editor: WeakEntity<EditorView>,
    mode: Mode,
    cx: &gpui::App,
) -> gpui::Div {
    let button = |id: &'static str, label, tooltip| {
        super::super::waveform::button(cx, label, tooltip, (id, 0))
            .w(px(76.0))
            .flex_shrink_0()
            .whitespace_nowrap()
            .debug_selector(move || id.into())
    };
    let recorder = editor.clone();
    let in_recorder = matches!(mode, Mode::Recorder);
    let in_reference = matches!(mode, Mode::Reference);
    div()
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap(px(2.0))
        .h(px(22.0))
        .child(
            button(
                "sample-recorder-mode",
                if in_recorder { "spectrum" } else { "recorder" },
                "switch spectrum and recorder",
            )
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                let _ = recorder.update(cx, |view, cx| {
                    view.device_panel.reference_player.visible = false;
                    view.device_panel.sample_recorder.visible = !in_recorder;
                    view.tick_project_spectrum(cx);
                    cx.notify();
                });
            }),
        )
        .child(
            button(
                "reference-player-mode",
                if in_reference {
                    "spectrum"
                } else {
                    "reference"
                },
                if in_reference {
                    "switch back to spectrum analyzer"
                } else {
                    "open reference track player"
                },
            )
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                let _ = editor.update(cx, |view, cx| {
                    if in_reference {
                        view.open_project_spectrum_mode(cx);
                    } else {
                        view.open_reference_player(cx);
                    }
                });
            }),
        )
}

impl EditorView {
    pub(in crate::editor) fn project_spectrum_panel(
        &mut self,
        window: &Window,
        chrome: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        if self
            .device_panel
            .project_spectrum
            .resize
            .as_ref()
            .is_some_and(|r| {
                r.generation != self.project_generation
                    || !r.gesture.matches_window(window)
                    || !self.focus.is_focused(window)
            })
        {
            self.cancel_project_spectrum_resize(cx);
        }
        let expanded = self.device_panel.project_spectrum.expanded;
        let height = self.project_spectrum_height(window, chrome);
        let active_theme = theme::ActiveTheme::get(cx);
        let style = theme::device_style(active_theme, theme::DeviceStyleRole::Display);
        let listening = super::canvas::ListeningControls {
            band: self.spectrum_monitor_band(),
            mono: self
                .state
                .as_ref()
                .is_some_and(|state| state.project.main_mono()),
        };
        let full_plot = self.project_spectrum_full_plot_visible(window, chrome);
        let options = self.device_panel.project_spectrum.options;
        let inner_w =
            (f32::from(window.bounds().size.width) - 2.0 * hex_widgets::PANEL_FRAME_INSET).max(0.0);
        let inner_h = (height - 2.0 * hex_widgets::PANEL_FRAME_INSET).max(0.0);
        let stereo_w = (inner_h + 18.0).clamp(104.0, 176.0).min(inner_w * 0.22);
        let editor = cx.entity().downgrade();
        let right_inset = stereo_w + 1.0;
        if self.device_panel.sample_recorder.visible {
            let modes = mode_buttons(editor, Mode::Recorder, cx)
                .mr(px(right_inset + hex_widgets::PANEL_FRAME_INSET));
            return self.sample_recorder_panel(height, modes, cx);
        }
        let remaining_w = (inner_w - stereo_w - 2.0).max(0.0);
        let waveform_w = (remaining_w * 0.36)
            .clamp(160.0, 560.0)
            .min(remaining_w * 0.45);
        let spectrum_w = (remaining_w - waveform_w).max(0.0);
        let show_analyzer_pills = full_plot && spectrum_w >= 420.0;

        let mut panel = div()
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .text_xs();
        if full_plot {
            let now = std::time::Instant::now();
            let waveform_entity = match self.device_panel.project_spectrum.waveform_canvas.clone() {
                Some(existing) => existing,
                None => {
                    let palette = theme::multiband_waveform_palette(active_theme);
                    let created = cx.new(|_| ProjectWaveformCanvas::new(palette, style));
                    self.device_panel.project_spectrum.waveform_canvas = Some(created.clone());
                    created
                }
            };
            let stereo_entity = match self.device_panel.project_spectrum.stereo_canvas.clone() {
                Some(existing) => existing,
                None => {
                    let colors = theme::meter_colors(active_theme);
                    let created = cx.new(|_| ProjectStereoCanvas::new(colors, style));
                    self.device_panel.project_spectrum.stereo_canvas = Some(created.clone());
                    created
                }
            };
            let center = if self.device_panel.reference_player.visible {
                self.reference_player_panel(mode_buttons(editor, Mode::Reference, cx), cx)
                    .into_any_element()
            } else {
                let entity = match self.device_panel.project_spectrum.canvas.clone() {
                    Some(existing) => existing,
                    None => {
                        let weak = cx.entity().downgrade();
                        let created = cx.new(|_| ProjectSpectrumCanvas::new(weak, style));
                        self.device_panel.project_spectrum.canvas = Some(created.clone());
                        created
                    }
                };
                let controls_entity =
                    match self.device_panel.project_spectrum.controls_canvas.clone() {
                        Some(existing) => existing,
                        None => {
                            let weak = cx.entity().downgrade();
                            let created =
                                cx.new(|_| ProjectSpectrumControlsCanvas::new(weak, style));
                            self.device_panel.project_spectrum.controls_canvas =
                                Some(created.clone());
                            created
                        }
                    };
                let has_reference = self.has_reference_track();
                let monitor_reference = self.device_panel.reference_player.monitor_reference;
                controls_entity.update(cx, |view, cx| {
                    if view.sync(
                        expanded,
                        show_analyzer_pills,
                        options,
                        listening,
                        has_reference.then_some(monitor_reference),
                        style,
                    ) {
                        cx.notify();
                    }
                });
                let spectrum_view = self.device_overlay_slot_or_inline(entity);
                let controls_view = self.device_overlay_slot_or_inline(controls_entity);

                div()
                    .id("project-spectrum-plot")
                    .debug_selector(|| "project-spectrum-plot".into())
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .children([
                        spectrum_view,
                        div()
                            .absolute()
                            .inset_0()
                            .children([controls_view])
                            .into_any_element(),
                    ])
                    .into_any_element()
            };
            self.sync_project_spectrum_canvas_with_notify(now, false, cx);
            let divider_color = active_theme.color(theme::PaletteRole::Border);
            // Host all live insight canvases (waveform, spectrum, floating controls,
            // stereo meter) in the sibling `PlaybackOverlayView` so 60–120 Hz updates
            // and crosshair hover never mark `EditorView` dirty or break its scene cache.
            let waveform_view = self.device_overlay_slot_or_inline(waveform_entity);
            let stereo_view = self.device_overlay_slot_or_inline(stereo_entity);
            panel = panel.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .flex()
                    .child(
                        div()
                            .id("project-insight-waveform")
                            .debug_selector(|| "project-insight-waveform".into())
                            .w(px(waveform_w))
                            .h_full()
                            .flex_shrink_0()
                            .children([waveform_view]),
                    )
                    .child(
                        div()
                            .w(px(1.0))
                            .h_full()
                            .flex_shrink_0()
                            .bg(rgb(divider_color)),
                    )
                    .child(center)
                    .child(
                        div()
                            .w(px(1.0))
                            .h_full()
                            .flex_shrink_0()
                            .bg(rgb(divider_color)),
                    )
                    .child(
                        div()
                            .id("project-insight-stereo")
                            .debug_selector(|| "project-insight-stereo".into())
                            .w(px(stereo_w))
                            .h_full()
                            .flex_shrink_0()
                            .children([stereo_view]),
                    ),
            );
        } else {
            let mut header = div()
                .debug_selector(|| "project-spectrum-controls".into())
                .h(px(22.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(px(2.0))
                .px_1()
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
                        .on_click(cx.listener(|view, _, _, cx| {
                            cx.stop_propagation();
                            view.toggle_project_spectrum(cx);
                        })),
                );

            if expanded {
                header = header.child(ProjectSpectrumControlsCanvas::listening_controls(
                    editor.clone(),
                    listening,
                    style,
                ));
                let (layers, _) = self
                    .project_spectrum_layers_and_legend(std::time::Instant::now(), active_theme);
                let mut config = self.project_spectrum_config(Vec::new());
                config.show_axes = false;
                config.badge = None;
                config.peak_ribbon = false;
                let plot = super::canvas::interactive_plot(
                    layers,
                    config,
                    style,
                    editor.clone(),
                    self.device_panel.project_spectrum.compact_drag.clone(),
                );
                header = header.child(
                    div().flex_1().min_w_0().h(px(18.0)).child(
                        plot.id("project-spectrum-plot")
                            .debug_selector(|| "project-spectrum-plot".into()),
                    ),
                );
            }
            panel = panel.child(
                header.child(
                    mode_buttons(editor, Mode::Spectrum, cx)
                        .ml_auto()
                        .mr(px(right_inset)),
                ),
            );
        }
        hex_widgets::panel_frame(theme::workspace_panel_style(active_theme), panel)
            .id("project-spectrum")
            .debug_selector(|| "project-spectrum".into())
            .h(px(height))
            .flex_shrink_0()
    }
}
