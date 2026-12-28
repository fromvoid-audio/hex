//! Frozen, local-only report. Use numbered timing samples and numeric context
//! only, never document paths, track names, plug-in messages or raw logs.
use super::*;
use hex_audio::{audio_diagnostics::CallbackPhases, cpu_meter::DeadlineMiss};

pub(super) struct Report {
    text: String,
    copied: bool,
}

impl EditorView {
    pub(in crate::editor) fn open_miss_report(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(text) = self.miss_report_text(Some(cx)) else {
            return;
        };
        self.open_profiler_dialog(
            Some(Report {
                text,
                copied: false,
            }),
            window,
            cx,
        );
    }

    /// The full profiler includes its own detailed trace after this summary.
    pub(super) fn miss_report_text(&self, timing: Option<&App>) -> Option<String> {
        let status = self.audio_status()?;
        let output = self.audio.as_ref()?.control.output_identity();
        let source = Some(output.unwrap_or_default());
        let total = status.deadline_misses.load(Acquire);
        let count = self.diagnostics.cpu_meter.misses_since_reset(source, total);
        Some(report_text(
            status,
            total,
            count,
            self.device_panel.degraded_plugins.entries().len(),
            &status.cpu_meter.recent_misses(total, count),
            |miss| crate::diagnostics::miss_timing(timing?, output?, miss),
        ))
    }
}

pub(super) fn build_header() -> String {
    format!(
        "hex {} · {} {}\nsource {}",
        crate::build_info::label_text(),
        std::env::consts::OS,
        std::env::consts::ARCH,
        crate::build_info::current_identity().diagnostic_source
    )
}

pub(super) fn report_text(
    status: &hex_audio::prepared::Status,
    total: u64,
    count: u64,
    degraded: usize,
    recent: &[DeadlineMiss],
    timing: impl Fn(&DeadlineMiss) -> Option<(CallbackPhases, Option<u32>)>,
) -> String {
    let sample = status.cpu_meter.snapshot();

    let mut lines = vec![
        build_header(),
        format!("deadline misses since reset {count} · output total {total}"),
        format!(
            "callback peak {} ns · clock unavailable {}",
            status.callback_max_ns.load(Relaxed),
            sample.clock_unavailable
        ),
        format!(
            "audio rev {} · frame {} · playing {}",
            status.applied_revision.load(Relaxed),
            status.position.load(Relaxed),
            status.playing.load(Relaxed)
        ),
        format!(
            "render fault {} · device fault {}",
            status.render_fault.load(Acquire),
            status.device_fault.load(Acquire)
        ),
        format!(
            "starved callbacks {} · degraded plugins {degraded}",
            status.stream_starved_callbacks.load(Relaxed)
        ),
    ];
    if sample.frames > 0 && sample.rate > 0 {
        lines.push(format!(
            "latest buffer {} frames at {} hz",
            sample.frames, sample.rate
        ));
    }
    if let Some(fault) = status.render_fault_snapshot() {
        lines.push(format!(
            "render fault at frame {} · audio rev {}",
            fault.frame, fault.audio_revision
        ));
    }
    if recent.is_empty() {
        lines.push("no recent miss samples available".into());
    } else {
        lines.push(format!(
            "recent misses · {} shown · newest first",
            recent.len()
        ));
        for miss in recent {
            lines.push(format!(
                "#{} · {:.6} ms / {:.6} ms budget · +{} ns",
                miss.number,
                miss.elapsed_ns as f64 / 1_000_000.0,
                miss.deadline_ns as f64 / 1_000_000.0,
                miss.elapsed_ns.saturating_sub(miss.deadline_ns)
            ));
            lines.push(format!(
                "{} frames at {} hz · rev {} · {}",
                miss.frames,
                miss.rate,
                miss.revision,
                if miss.playing { "playing" } else { "stopped" }
            ));
            lines.push(format!(
                "end frame {} · performance frame {}",
                miss.arrangement_frame, miss.performance_frame
            ));
            // Two identical stopped blocks could both match one surviving trace.
            if recent.iter().any(|other| {
                other.number != miss.number
                    && *other
                        == DeadlineMiss {
                            number: other.number,
                            ..*miss
                        }
            }) {
                continue;
            }
            if let Some((phases, page_ins)) = timing(miss) {
                append_timing(&mut lines, phases, page_ins);
            }
        }
    }
    lines.join("\n")
}

fn append_timing(lines: &mut Vec<String>, phases: CallbackPhases, page_ins: Option<u32>) {
    let ms = |value: Option<u64>| {
        value.map_or_else(
            || "—".into(),
            |ns| format!("{:.3} ms", ns as f64 / 1_000_000.0),
        )
    };
    if phases.playing_at_entry != phases.playing_at_exit {
        lines.push(
            if phases.playing_at_exit {
                "playback started"
            } else {
                "playback stopped"
            }
            .into(),
        );
    }
    lines.push(format!(
        "cpu {} · setup {} · render {} · post {}",
        ms(phases.cpu_ns),
        ms(phases.begin_block_ns),
        ms(phases.render_ns),
        ms(phases.post_render_ns)
    ));
    if let Some(workers) = phases.workers {
        lines.push(format!(
            "worker wait {} · longest worker pause {}",
            ms(workers.join_ns),
            ms(workers.worker_paused_ns)
        ));
    }
    if let Some(count) = page_ins {
        lines.push(format!("process page-ins near callback {count}"));
    }
}

impl Report {
    pub(super) fn overlay(&self, view: &EditorView, cx: &mut Context<EditorView>) -> Stateful<Div> {
        let palette = theme::ActiveTheme::get(cx);
        let header = div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(div().flex_1().child(theme::text("audio diagnostics")))
            .child(
                hex_widgets::action(
                    theme::text(if self.copied { "copied" } else { "copy report" }),
                    theme::action_style(palette),
                )
                .id("miss-report-copy")
                .debug_selector(|| "miss-report-copy".into())
                .px(px(8.0))
                .h(px(24.0))
                .border_1()
                .border_color(rgb(palette.color(PaletteRole::Primary)))
                .text_xs()
                .on_click(cx.listener(|view, _, _, cx| {
                    if let Some(report) = view.diagnostics.cpu_profiler.report.as_mut() {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(report.text.clone()));
                        report.copied = true;
                        cx.notify();
                    }
                })),
            )
            .child(
                hex_widgets::action(theme::text("close"), theme::action_style(palette))
                    .id("miss-report-close")
                    .debug_selector(|| "miss-report-close".into())
                    .px(px(8.0))
                    .h(px(24.0))
                    .border_1()
                    .border_color(rgb(palette.color(PaletteRole::Border)))
                    .text_xs()
                    .on_click(
                        cx.listener(|view, _, window, cx| view.close_cpu_profiler(window, cx)),
                    ),
            );
        let content = div()
            .id("miss-report-details")
            .debug_selector(|| "miss-report-details".into())
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .text_xs()
            .children(self.text.lines().map(|line| {
                let mut row = div().flex_shrink_0().py(px(2.0));
                if line.starts_with('#') {
                    row = row
                        .mt(px(6.0))
                        .text_color(rgb(palette.color(PaletteRole::Warning)));
                }
                row.child(theme::text(line))
            }));
        view.profiler_dialog(
            header,
            content,
            "snapshot at open · copy to share · esc closes",
            cx,
        )
    }
}
