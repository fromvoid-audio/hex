//! Rendered modal overlay for the audio CPU performance profiler.
use super::*;

impl EditorView {
    pub(in crate::editor) fn cpu_profiler_overlay(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        if !self.diagnostics.cpu_profiler.open {
            return None;
        }
        if let Some(report) = &self.diagnostics.cpu_profiler.report {
            return Some(report.overlay(self, cx));
        }
        let active_theme = theme::ActiveTheme::get(cx);
        let now = Instant::now();
        let bg = active_theme.color(PaletteRole::Background);
        let surface = active_theme.color(PaletteRole::Surface);
        let border = active_theme.color(PaletteRole::Border);
        let text = active_theme.color(PaletteRole::Text);
        let muted = active_theme.color(PaletteRole::Muted);
        let secondary = active_theme.color(PaletteRole::Secondary);
        let error = active_theme.color(PaletteRole::Error);
        let warning = active_theme.color(PaletteRole::Warning);
        let success = active_theme.color(PaletteRole::Success);

        let avg_pct = self.diagnostics.cpu_meter.average_percent();
        let peak_pct = self.diagnostics.cpu_meter.peak_percent();
        let over_budget = self.diagnostics.cpu_meter.over_budget_count();
        let frames = self.diagnostics.cpu_meter.frames();
        let rate = self.diagnostics.cpu_meter.sample_rate();
        let budget_ms = self.diagnostics.cpu_meter.buffer_budget_ms();
        let max_callback_ns = self
            .audio_status()
            .map_or(0, |status| status.callback_max_ns.load(Relaxed));
        let disk_underruns = self
            .audio_status()
            .map_or(0, |status| status.stream_starved_callbacks.load(Relaxed));
        let degraded_entries = self.device_panel.degraded_plugins.entries();
        let degraded_count = degraded_entries.len();

        let verdict = performance_verdict(
            avg_pct,
            peak_pct,
            over_budget,
            disk_underruns,
            degraded_count,
        );
        let severity = performance_severity(
            avg_pct,
            peak_pct,
            over_budget,
            disk_underruns,
            degraded_count,
        );
        let (verdict_border, verdict_text) = match severity {
            PerformanceSeverity::Critical => (error, error),
            PerformanceSeverity::Warning => (warning, warning),
            PerformanceSeverity::Healthy => (border, success),
            PerformanceSeverity::Offline => (border, muted),
        };

        let header = div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .pb(px(6.0))
            .border_b_1()
            .border_color(rgb(border))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap(px(2.0))
                    .child(theme::text("performance profiler"))
                    .child(
                        div()
                            .id("cpu-profiler-verdict")
                            .debug_selector(|| "cpu-profiler-verdict".into())
                            .px(px(6.0))
                            .py(px(2.0))
                            .border_1()
                            .border_color(rgb(verdict_border))
                            .text_xs()
                            .text_color(rgb(verdict_text))
                            .child(theme::text(verdict)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        hex_widgets::action(
                            theme::text(if self.diagnostics.cpu_profiler.copied_at.is_some() {
                                "copied"
                            } else {
                                "copy report"
                            }),
                            theme::action_style(active_theme),
                        )
                        .id("cpu-profiler-copy")
                        .debug_selector(|| "cpu-profiler-copy".into())
                        .h(px(22.0))
                        .px(px(7.0))
                        .border_1()
                        .border_color(rgb(border))
                        .text_xs()
                        .on_click(cx.listener(|view, _, _, cx| view.copy_performance_report(cx))),
                    )
                    .child(
                        hex_widgets::action(
                            theme::text("reset"),
                            theme::action_style(active_theme),
                        )
                        .id("cpu-profiler-reset")
                        .debug_selector(|| "cpu-profiler-reset".into())
                        .h(px(22.0))
                        .px(px(7.0))
                        .border_1()
                        .border_color(rgb(border))
                        .text_xs()
                        .on_click(cx.listener(|view, _, _, cx| view.reset_cpu_profiler(cx))),
                    )
                    .child(
                        hex_widgets::action(
                            theme::text("close"),
                            theme::action_style(active_theme),
                        )
                        .id("cpu-profiler-close")
                        .debug_selector(|| "cpu-profiler-close".into())
                        .h(px(22.0))
                        .px(px(7.0))
                        .border_1()
                        .border_color(rgb(border))
                        .text_xs()
                        .on_click(
                            cx.listener(|view, _, window, cx| view.close_cpu_profiler(window, cx)),
                        ),
                    ),
            );

        let avg_label = avg_pct.map_or_else(|| "—".to_owned(), format_pct);
        let peak_label = if avg_pct.is_some() {
            format_pct(peak_pct)
        } else {
            "—".to_owned()
        };
        let budget_label = budget_ms.map_or_else(|| "—".to_owned(), format_ms);
        let budget_sub = if frames > 0 && rate > 0 {
            format!("{frames} spl · {rate} hz")
        } else {
            "output unavailable".to_owned()
        };
        let worst_label = if max_callback_ns > 0 {
            format_ms_from_ns(max_callback_ns)
        } else {
            "—".to_owned()
        };
        let over_sub = if over_budget == 1 {
            "1 over budget".to_owned()
        } else {
            format!("{over_budget} over budget")
        };

        let stat_tile = |id: &'static str,
                         title: &'static str,
                         value: String,
                         sub: String,
                         accent: Option<u32>| {
            div()
                .id(id)
                .debug_selector(move || id.into())
                .flex_1()
                .min_w(px(0.0))
                .p(px(6.0))
                .border_1()
                .border_color(rgb(accent.unwrap_or(border)))
                .bg(rgb(bg))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(muted))
                        .child(theme::text(title)),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(accent.unwrap_or(text)))
                        .child(theme::text(value)),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(accent.unwrap_or(muted)))
                        .child(theme::text(sub)),
                )
        };

        let avg_accent = avg_pct.and_then(|v| {
            if v >= 100.0 {
                Some(error)
            } else if v >= 70.0 {
                Some(warning)
            } else {
                None
            }
        });
        let peak_accent = if peak_pct >= 100.0 {
            Some(error)
        } else if peak_pct >= 75.0 {
            Some(warning)
        } else {
            None
        };
        let row = div().flex().gap(px(6.0)).children([
            stat_tile(
                "cpu-profiler-avg",
                "avg load",
                avg_label,
                "100 ms window".to_owned(),
                avg_accent,
            ),
            stat_tile(
                "cpu-profiler-peak",
                "peak load",
                peak_label,
                "since reset".to_owned(),
                peak_accent,
            ),
            stat_tile(
                "cpu-profiler-budget",
                "buffer budget",
                budget_label,
                budget_sub,
                None,
            ),
            stat_tile(
                "cpu-profiler-worst",
                "worst callback",
                worst_label,
                over_sub,
                (over_budget > 0).then_some(error),
            ),
        ]);

        // Optional fault/cause banners (degraded VST3s or disk streaming underruns).
        let mut group = div().flex().flex_col().gap(px(4.0));
        let mut has_alerts = false;
        if disk_underruns > 0 {
            has_alerts = true;
            let unit = if disk_underruns == 1 {
                "callback"
            } else {
                "callbacks"
            };
            group = group.child(
                div()
                    .px(px(7.0))
                    .py(px(4.0))
                    .border_1()
                    .border_color(rgb(error))
                    .bg(rgb(bg))
                    .text_xs()
                    .text_color(rgb(error))
                    .child(theme::text(format!(
                        "disk streaming underrun · {disk_underruns} {unit} starved for audio pages"
                    ))),
            );
        }
        for (device_id, reason) in degraded_entries {
            has_alerts = true;
            let name = find_device_metadata(self, *device_id)
                .map(|m| format!("{} ({})", m.name, m.owner_label))
                .unwrap_or_else(|| format!("device {device_id}"));
            group = group.child(
                div()
                    .px(px(7.0))
                    .py(px(4.0))
                    .border_1()
                    .border_color(rgb(error))
                    .bg(rgb(bg))
                    .text_xs()
                    .text_color(rgb(error))
                    .child(theme::text(format!("degraded vst3 · {name} · {reason}"))),
            );
        }

        // Live 48-sample load & spike sparkline.
        let history = self.diagnostics.cpu_meter.history();
        let ceiling = history.chart_ceiling_pct();
        let chart_height = 60.0_f32;
        let budget_line_bottom = (100.0 / ceiling).clamp(0.0, 1.0) * chart_height;
        let mut bars = div()
            .id("cpu-profiler-sparkline")
            .debug_selector(|| "cpu-profiler-sparkline".into())
            .relative()
            .w_full()
            .h(px(chart_height))
            .bg(rgb(bg))
            .border_1()
            .border_color(rgb(border))
            .px(px(4.0))
            .flex()
            .items_end()
            .gap(px(2.0));
        if history.is_empty() {
            bars = bars.justify_center().items_center().child(
                div()
                    .text_xs()
                    .text_color(rgb(muted))
                    .child(theme::text("waiting for audio callbacks…")),
            );
        } else {
            let empty_slots = HISTORY_CAPACITY.saturating_sub(history.samples().len());
            for _ in 0..empty_slots {
                bars = bars.child(div().flex_1().h(px(1.0)));
            }
            for point in history.samples() {
                let spike_h =
                    ((point.spike_pct / ceiling).clamp(0.0, 1.0) * (chart_height - 4.0)).max(1.0);
                let avg_h =
                    ((point.average_pct / ceiling).clamp(0.0, 1.0) * (chart_height - 4.0)).max(1.0);
                let spiked = point.spike_pct >= 100.0 || point.missed_callbacks > 0;
                let spike_color = if spiked {
                    error
                } else if point.spike_pct >= 75.0 {
                    warning
                } else {
                    success
                };
                let avg_color = if point.average_pct >= 100.0 {
                    error
                } else if point.average_pct >= 70.0 {
                    warning
                } else {
                    success
                };
                bars = bars.child(
                    div()
                        .flex_1()
                        .h_full()
                        .relative()
                        .flex()
                        .items_end()
                        .child(
                            div()
                                .w_full()
                                .h(px(spike_h))
                                .bg(rgb(spike_color))
                                .opacity(if spiked { 0.85 } else { 0.32 }),
                        )
                        .child(
                            div()
                                .absolute()
                                .bottom_0()
                                .left_0()
                                .right_0()
                                .h(px(avg_h))
                                .bg(rgb(avg_color)),
                        ),
                );
            }
            bars = bars.child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom(px(budget_line_bottom.min(chart_height - 1.0)))
                    .h(px(1.0))
                    .bg(rgb(warning))
                    .opacity(0.55),
            );
        }

        let graph = div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .text_color(rgb(muted))
                    .child(theme::text("callback timeline · avg + spike"))
                    .child(theme::text(format!(
                        "line = 100% budget · scale {}",
                        format_pct(f64::from(ceiling))
                    ))),
            )
            .child(bars);

        // Ranked Tracks & Returns impact section.
        let ranked_tracks = self
            .diagnostics
            .cpu_profiler
            .tracks
            .ranked(now, MAX_TRACK_ROWS);
        let mut tracks_rows = div()
            .id("cpu-profiler-tracks")
            .debug_selector(|| "cpu-profiler-tracks".into())
            .flex()
            .flex_col()
            .gap(px(3.0));
        if !self.diagnostics.cpu_profiler.playing {
            tracks_rows = tracks_rows.child(
                div()
                    .text_xs()
                    .text_color(rgb(muted))
                    .py(px(4.0))
                    .child(theme::text("press space to measure live track impact")),
            );
        } else if ranked_tracks.is_empty() {
            tracks_rows = tracks_rows.child(
                div()
                    .text_xs()
                    .text_color(rgb(muted))
                    .py(px(4.0))
                    .child(theme::text("sampling active tracks…")),
            );
        } else {
            let max_track = ranked_tracks.iter().fold(10.0_f32, |acc, row| {
                acc.max(row.current_pct).max(row.peak_pct)
            });
            for (idx, row_item) in ranked_tracks.iter().enumerate() {
                let (label, owner, kind_tag) = match row_item.key {
                    TrackOwnerKey::Track(id) => {
                        let found = self
                            .state
                            .as_ref()
                            .and_then(|s| s.project.tracks().iter().find(|t| t.id().value() == id));
                        let name = found
                            .map(|t| t.name().to_owned())
                            .unwrap_or_else(|| format!("track {id}"));
                        (name, found.map(|t| DeviceOwner::Track(t.id())), "track")
                    }
                    TrackOwnerKey::Return(id) => {
                        let found = self.state.as_ref().and_then(|s| {
                            s.project
                                .return_tracks()
                                .iter()
                                .find(|r| r.id().value() == id)
                        });
                        let name = found
                            .map(|r| r.name().to_owned())
                            .unwrap_or_else(|| format!("return {id}"));
                        (name, found.map(|r| DeviceOwner::Return(r.id())), "return")
                    }
                };
                let bar_frac = (row_item.current_pct / max_track).clamp(0.0, 1.0);
                let high = row_item.current_pct >= 25.0 || row_item.peak_pct >= 50.0;
                let mut row = div()
                    .id(("cpu-profiler-track-row", idx))
                    .debug_selector(move || format!("cpu-profiler-track-row-{idx}"))
                    .px(px(6.0))
                    .py(px(3.0))
                    .bg(rgb(bg))
                    .border_1()
                    .border_color(rgb(border))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .text_xs();
                if let Some(owner) = owner {
                    row = row
                        .hover(|h| h.border_color(rgb(secondary)))
                        .cursor_pointer()
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.select_profiler_owner(owner, window, cx);
                        }));
                }
                tracks_rows =
                    tracks_rows.child(
                        row.child(
                            div()
                                .w(px(148.0))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_color(rgb(text))
                                .child(theme::text(label)),
                        )
                        .child(
                            div()
                                .w(px(44.0))
                                .text_color(rgb(muted))
                                .child(theme::text(kind_tag)),
                        )
                        .child(
                            div().flex_1().h(px(6.0)).bg(rgb(surface)).child(
                                div()
                                    .h_full()
                                    .w(px((bar_frac * 150.0).max(2.0)))
                                    .bg(rgb(if high { warning } else { secondary })),
                            ),
                        )
                        .child(
                            div()
                                .w(px(44.0))
                                .text_right()
                                .text_color(rgb(if high { warning } else { text }))
                                .child(theme::text(format_pct(f64::from(row_item.current_pct)))),
                        )
                        .child(
                            div().w(px(52.0)).text_right().text_color(rgb(muted)).child(
                                theme::text(format!(
                                    "pk {}",
                                    format_pct(f64::from(row_item.peak_pct))
                                )),
                            ),
                        ),
                    );
                if let TrackOwnerKey::Track(id) = row_item.key
                    && let Some(detail) = self.diagnostics.cpu_profiler.breakdowns.get(&id)
                {
                    tracks_rows = tracks_rows.child(
                        div()
                            .px(px(6.0))
                            .text_xs()
                            .text_color(rgb(muted))
                            .child(theme::text(detail.summary())),
                    );
                }
            }
        }
        let tracks_section = div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(muted))
                    .child(theme::text("tracks & returns · audio-thread share")),
            )
            .children([tracks_rows]);

        // Ranked Devices impact section.
        let ranked_devices = self
            .diagnostics
            .cpu_profiler
            .devices
            .ranked(now, MAX_DEVICE_ROWS);
        let observation = self
            .audio_pub
            .audible_playback
            .as_ref()
            .and_then(|p| p.observation.as_ref());
        let mut device_rows = div()
            .id("cpu-profiler-devices")
            .debug_selector(|| "cpu-profiler-devices".into())
            .flex()
            .flex_col()
            .gap(px(3.0));
        if !self.diagnostics.cpu_profiler.playing {
            device_rows = device_rows.child(
                div()
                    .text_xs()
                    .text_color(rgb(muted))
                    .py(px(4.0))
                    .child(theme::text("press space to measure live device impact")),
            );
        } else if ranked_devices.is_empty() {
            device_rows = device_rows.child(
                div()
                    .text_xs()
                    .text_color(rgb(muted))
                    .py(px(4.0))
                    .child(theme::text("no active devices sampled yet")),
            );
        } else {
            let max_device = ranked_devices.iter().fold(5.0_f32, |acc, row| {
                acc.max(row.current_pct).max(row.peak_pct)
            });
            for (idx, row_item) in ranked_devices.iter().enumerate() {
                let device_id = row_item.key;
                let meta = find_device_metadata(self, device_id);
                let obs_entry = observation.and_then(|obs| {
                    obs.device_render_work_meters()
                        .find(|entry| entry.device_id == device_id)
                });
                let degraded = self.device_panel.degraded_plugins.contains(device_id);
                let is_vst3 = meta.as_ref().is_some_and(|m| m.is_vst3)
                    || obs_entry.is_some_and(|e| e.processing == PreparedDeviceProcessing::Foreign);
                let latency = obs_entry
                    .and_then(|e| e.latency_frames)
                    .filter(|&frames| frames > 0);
                let name = meta
                    .as_ref()
                    .map(|m| m.name.clone())
                    .unwrap_or_else(|| format!("device {device_id}"));
                let owner_label = meta
                    .as_ref()
                    .map(|m| m.owner_label.clone())
                    .unwrap_or_else(|| "—".to_owned());
                let owner = meta.as_ref().map(|m| m.owner);
                let tag = if degraded {
                    "degraded".to_owned()
                } else if let Some(spl) = latency {
                    if is_vst3 {
                        format!("vst3 · {spl} spl")
                    } else {
                        format!("{spl} spl")
                    }
                } else if is_vst3 {
                    "vst3".to_owned()
                } else {
                    "native".to_owned()
                };
                let bar_frac = (row_item.current_pct / max_device).clamp(0.0, 1.0);
                let high = row_item.current_pct >= 15.0 || row_item.peak_pct >= 30.0;
                let emphasis = if degraded {
                    Some(error)
                } else if high {
                    Some(warning)
                } else {
                    None
                };
                let mut row = div()
                    .id(("cpu-profiler-device-row", idx))
                    .debug_selector(move || format!("cpu-profiler-device-row-{idx}"))
                    .px(px(6.0))
                    .py(px(3.0))
                    .bg(rgb(bg))
                    .border_1()
                    .border_color(rgb(if degraded { error } else { border }))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .text_xs();
                if let Some(owner) = owner {
                    row = row
                        .cursor_pointer()
                        .hover(|h| h.border_color(rgb(secondary)))
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.select_profiler_owner(owner, window, cx);
                        }));
                }
                device_rows =
                    device_rows.child(
                        row.child(
                            div()
                                .w(px(148.0))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_color(rgb(if degraded { error } else { text }))
                                .child(theme::text(name)),
                        )
                        .child(
                            div()
                                .w(px(76.0))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_color(rgb(muted))
                                .child(theme::text(owner_label)),
                        )
                        .child(
                            div()
                                .w(px(74.0))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_color(rgb(if degraded { error } else { muted }))
                                .child(theme::text(tag)),
                        )
                        .child(
                            div().flex_1().h(px(6.0)).bg(rgb(surface)).child(
                                div()
                                    .h_full()
                                    .w(px((bar_frac * 96.0).max(2.0)))
                                    .bg(rgb(emphasis.unwrap_or(secondary))),
                            ),
                        )
                        .child(
                            div()
                                .w(px(40.0))
                                .text_right()
                                .text_color(rgb(emphasis.unwrap_or(text)))
                                .child(theme::text(format_pct(f64::from(row_item.current_pct)))),
                        )
                        .child(
                            div().w(px(50.0)).text_right().text_color(rgb(muted)).child(
                                theme::text(format!(
                                    "pk {}",
                                    format_pct(f64::from(row_item.peak_pct))
                                )),
                            ),
                        ),
                    );
            }
        }
        let devices_section = div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(div().text_xs().text_color(rgb(muted)).child(theme::text(
                "devices · audio-thread share (click row to inspect)",
            )))
            .children([device_rows]);

        let mut content = div()
            .id("cpu-profiler-scroll")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .track_scroll(&self.diagnostics.cpu_profiler.scroll)
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(row);
        if has_alerts {
            content = content.child(group);
        }
        content = content
            .child(graph)
            .children([tracks_section, devices_section]);

        let footer = "measures local audio-thread callback time · vst3 worker dsp runs out of process · esc closes";
        Some(self.profiler_dialog(header, content, footer, cx))
    }

    pub(super) fn profiler_dialog(
        &self,
        header: Div,
        content: Stateful<Div>,
        footer: &'static str,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let surface = active_theme.color(PaletteRole::Surface);
        let border = active_theme.color(PaletteRole::Border);
        let text = active_theme.color(PaletteRole::Text);
        let muted = active_theme.color(PaletteRole::Muted);
        let card = div()
            .id("cpu-profiler-modal")
            .debug_selector(|| "cpu-profiler-modal".into())
            .track_focus(&self.diagnostics.cpu_profiler.focus)
            .key_context("hex_cpu_profiler")
            .w(px(560.0))
            .max_h(px(580.0))
            .p(px(12.0))
            .bg(rgb(surface))
            .border_1()
            .border_color(rgb(border))
            .text_color(rgb(text))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
            .child(header)
            .child(content)
            .child(
                div()
                    .flex_shrink_0()
                    .pt(px(6.0))
                    .border_t_1()
                    .border_color(rgb(border))
                    .text_xs()
                    .text_color(rgb(muted))
                    .child(theme::text(footer)),
            );

        div()
            .modal_mouse()
            .id("cpu-profiler-backdrop")
            .debug_selector(|| "cpu-profiler-backdrop".into())
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::modal_backdrop(active_theme))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, window, cx| {
                    cx.stop_propagation();
                    view.close_cpu_profiler(window, cx);
                }),
            )
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
            .child(card)
    }
}
