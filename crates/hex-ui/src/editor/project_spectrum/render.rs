//! GPUI panel rendering and floating analyzer controls for the project spectrum.
use super::*;

impl EditorView {
    fn control_button(
        id: &'static str,
        label: &'static str,
        tooltip_desc: &'static str,
        active: bool,
        style: ControlStyle,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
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
            .on_click(cx.listener(move |view, _, window, cx| {
                cx.stop_propagation();
                on_click(view, window, cx);
            }))
    }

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
        if self.device_panel.sample_recorder.visible {
            return self.sample_recorder_panel(height, cx);
        }
        let style = theme::device_style(theme::DeviceStyleRole::Display);
        let full_plot = self.project_spectrum_full_plot_visible(window, chrome);
        let options = self.device_panel.project_spectrum.options;
        let inner_w =
            (f32::from(window.bounds().size.width) - 2.0 * hex_widgets::PANEL_FRAME_INSET).max(0.0);
        let inner_h = (height - 2.0 * hex_widgets::PANEL_FRAME_INSET).max(0.0);
        let stereo_w = (inner_h + 18.0).clamp(104.0, 176.0).min(inner_w * 0.22);
        let remaining_w = (inner_w - stereo_w - 2.0).max(0.0);
        let waveform_w = (remaining_w * 0.36)
            .clamp(160.0, 560.0)
            .min(remaining_w * 0.45);
        let spectrum_w = (remaining_w - waveform_w).max(0.0);
        let show_analyzer_pills = full_plot && spectrum_w >= 420.0;

        let mut header = div()
            .debug_selector(|| "project-spectrum-controls".into())
            .h(px(22.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(2.0))
            .px_1();

        if show_analyzer_pills {
            let backdrop: Hsla = rgb(style.background).into();
            let slope_btn = Self::control_button(
                "project-spectrum-slope",
                options.slope.label(),
                "spectral tilt around 1 khz (0 / 3 / 4.5 / 6 db/oct)",
                false,
                style,
                |view, _, cx| view.cycle_project_spectrum_slope(cx),
                cx,
            );
            let smooth_btn = Self::control_button(
                "project-spectrum-smoothing",
                options.smoothing.label(),
                "frequency smoothing (1/12, 1/6, 1/3 oct, or erb auditory)",
                false,
                style,
                |view, _, cx| view.cycle_project_spectrum_smoothing(cx),
                cx,
            );
            let range_btn = Self::control_button(
                "project-spectrum-range",
                options.range.label(),
                "vertical db range (60 / 78 / 96 db; scroll plot to zoom)",
                false,
                style,
                |view, _, cx| view.cycle_project_spectrum_range(cx),
                cx,
            );
            let peak_btn = Self::control_button(
                "project-spectrum-peak",
                options.peak_mode.label(),
                "peak trace (decay / max hold / off; right-click plot resets)",
                options.peak_mode == PeakMode::Hold,
                style,
                |view, _, cx| view.cycle_project_spectrum_peak_mode(cx),
                cx,
            );
            let freeze_btn = Self::control_button(
                "project-spectrum-freeze",
                "frz",
                "freeze spectrum snapshot (or click plot)",
                options.frozen,
                style,
                |view, _, cx| view.toggle_project_spectrum_freeze(cx),
                cx,
            );
            let controls = div()
                .flex()
                .items_center()
                .gap(px(2.0))
                .children([slope_btn, smooth_btn, range_btn, peak_btn, freeze_btn]);
            header = header
                .bg(backdrop.opacity(0.78))
                .rounded_bl(px(3.0))
                .child(controls);
        }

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
                    .on_click(cx.listener(|view, _, _, cx| {
                        cx.stop_propagation();
                        view.toggle_project_spectrum(cx);
                    })),
            )
            .child(self.sample_recorder_mode_button(cx));

        if expanded && !full_plot {
            let (layers, _) = self.project_spectrum_layers_and_legend(std::time::Instant::now());
            let plot = layered_spectrum_plot(layers, style);
            header = header.child(
                div().flex_1().min_w_0().h(px(18.0)).child(
                    plot.id("project-spectrum-plot")
                        .debug_selector(|| "project-spectrum-plot".into()),
                ),
            );
        }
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
            let entity = match self.device_panel.project_spectrum.canvas.clone() {
                Some(existing) => existing,
                None => {
                    let weak = cx.entity().downgrade();
                    let created = cx.new(|_| ProjectSpectrumCanvas::new(weak, style));
                    self.device_panel.project_spectrum.canvas = Some(created.clone());
                    created
                }
            };
            let waveform_entity = match self.device_panel.project_spectrum.waveform_canvas.clone() {
                Some(existing) => existing,
                None => {
                    let palette = theme::multiband_waveform_palette();
                    let created = cx.new(|_| ProjectWaveformCanvas::new(palette, style));
                    self.device_panel.project_spectrum.waveform_canvas = Some(created.clone());
                    created
                }
            };
            let stereo_entity = match self.device_panel.project_spectrum.stereo_canvas.clone() {
                Some(existing) => existing,
                None => {
                    let colors = theme::meter_colors();
                    let created = cx.new(|_| ProjectStereoCanvas::new(colors, style));
                    self.device_panel.project_spectrum.stereo_canvas = Some(created.clone());
                    created
                }
            };
            self.sync_project_spectrum_canvas(now, cx);
            // Analyzer controls float over the quiet upper-right spectrum area;
            // they do not reserve a permanent title row above the data, and
            // occlude pointer input so clicks never bleed into the plot canvas.
            let header = header
                .absolute()
                .top_0()
                .right_0()
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation());
            let divider_color = theme::color(theme::PaletteRole::Border);
            let divider = || {
                div()
                    .w(px(1.0))
                    .h_full()
                    .flex_shrink_0()
                    .bg(rgb(divider_color))
            };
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
                            .child(waveform_entity),
                    )
                    .child(divider())
                    .child(
                        div()
                            .id("project-spectrum-plot")
                            .debug_selector(|| "project-spectrum-plot".into())
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .child(entity)
                            .child(header),
                    )
                    .child(divider())
                    .child(
                        div()
                            .id("project-insight-stereo")
                            .debug_selector(|| "project-insight-stereo".into())
                            .w(px(stereo_w))
                            .h_full()
                            .flex_shrink_0()
                            .child(stereo_entity),
                    ),
            );
        } else {
            panel = panel.child(header);
        }
        hex_widgets::panel_frame(theme::workspace_panel_style(), panel)
            .id("project-spectrum")
            .debug_selector(|| "project-spectrum".into())
            .h(px(height))
            .flex_shrink_0()
    }
}
