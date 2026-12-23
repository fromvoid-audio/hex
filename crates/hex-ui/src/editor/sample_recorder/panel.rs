//! Sample recorder dock panel view and action buttons.
use super::*;

impl EditorView {
    pub(in crate::editor) fn sample_recorder_panel(
        &self,
        height: f32,
        modes: Div,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let waveform = self.take_waveform_panel(cx);
        let waveform_open = waveform.is_some();
        let phase = self.device_panel.sample_recorder.phase;
        let label = match phase {
            Some(Phase::Preparing) => "preparing",
            Some(Phase::Capturing) => "recording",
            Some(Phase::Finishing) => "finishing",
            None => "ready",
        };
        div()
            .id("sample-recorder")
            .debug_selector(|| "sample-recorder".into())
            .h(px(height.max(90.0)))
            .flex_shrink_0()
            .min_h_0()
            .flex()
            .flex_col()
            .text_xs()
            .border_b_1()
            .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
            .child(
                div()
                    .mt(px(hex_widgets::PANEL_FRAME_INSET))
                    .h(px(22.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_1()
                    .bg(rgb(active_theme.color(theme::PaletteRole::Surface)))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .child(theme::text("sample recorder")),
                    )
                    .child(
                        button(
                            active_theme,
                            if phase.is_some() { "stop" } else { "record" },
                            "start or stop sample recording",
                            ("sample-record", 0),
                        )
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.sample_record_or_stop();
                            cx.notify();
                        })),
                    )
                    .child(
                        button(
                            active_theme,
                            if matches!(
                                self.device_panel.sample_recorder.rolling_source,
                                Some(RollingSource::Track(_))
                            ) {
                                "isolated"
                            } else {
                                "isolate"
                            },
                            shortcut!(
                                "isolate selected track for 60s ram recorder (",
                                cmd,
                                "-shift-i)"
                            ),
                            ("rolling-isolate", 0),
                        )
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.toggle_rolling_isolation();
                            cx.notify();
                        })),
                    )
                    .child(
                        button(
                            active_theme,
                            "keep 60s",
                            shortcut!(
                                "keep latest 60s rolling ram audio capture (",
                                cmd,
                                "-shift-k)"
                            ),
                            ("rolling-keep", 0),
                        )
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.keep_rolling_capture();
                            cx.notify();
                        })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(theme::text(format!(
                                "{label} · {} armed · {}",
                                self.device_panel.sample_recorder.armed.len(),
                                self.rolling_status_label()
                            ))),
                    )
                    .child(modes),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .flex_1()
                    .min_h_0()
                    .children(waveform)
                    .child(
                        div()
                            .id("sample-take-list")
                            .when(waveform_open, |list| list.w(px(168.0)).flex_shrink_0())
                            .when(!waveform_open, |list| list.flex_1())
                            .min_h_0()
                            .overflow_y_scroll()
                            .px_1()
                            .children(
                                self.device_panel
                                    .sample_recorder
                                    .error
                                    .as_ref()
                                    .map(|error| div().child(theme::text(error))),
                            )
                            .children(
                                self.device_panel
                                    .sample_recorder
                                    .recent
                                    .iter()
                                    .enumerate()
                                    .map(|(index, row)| {
                                        let seconds = row.take.frames as f64
                                            / f64::from(row.take.sample_rate);
                                        let open = row.clone();
                                        div()
                                            .id(gpui::SharedString::from(
                                                row.take.path.to_string_lossy().into_owned(),
                                            ))
                                            .debug_selector(move || {
                                                format!("recorded-take-{index}")
                                            })
                                            .cursor_pointer()
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                view.open_recorded_take(open.clone(), cx)
                                            }))
                                            .child(theme::text(format!(
                                                "{} · {seconds:.2} s",
                                                hex_session::service::text::verbatim(&row.name)
                                            )))
                                    }),
                            ),
                    ),
            )
    }
}
