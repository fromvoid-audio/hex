//! Bottom status bar, project title, and disk-overload indicator rendering.

use super::super::EditorView;
use crate::theme;
use gpui::{Context, div, prelude::*, px, relative, rgb};
use std::sync::atomic::Ordering::Relaxed;

/// Status-bar disk-overload slot; fits the four-character `disk` label.
pub(in crate::editor) const DISK_OVERLOAD_WIDTH: f32 = 32.0;

impl EditorView {
    fn project_title_label(&self) -> gpui::Stateful<gpui::Div> {
        let title = super::super::header::project_title(
            self.state()
                .and_then(|state| state.document_path.as_deref()),
        );
        let full_title = theme::text(&title);
        div()
            .id("project-title-label")
            .debug_selector(|| "project-title-label".into())
            .max_w(px(120.0))
            .min_w_0()
            .flex_shrink_0()
            .line_clamp(1)
            .text_ellipsis()
            .tooltip(move |_, cx| {
                cx.new(|_| super::super::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: full_title.clone(),
                })
                .into()
            })
            .child(theme::text(title))
    }

    /// Live readout for an active automation node drag (device parameter or
    /// track gain), rendered in the bottom status bar in real time.
    pub(in crate::editor) fn automation_drag_status(&self) -> Option<String> {
        if let Some(status) = self.tracks.automation_view.devices.active_drag_status() {
            return Some(status);
        }
        if let Some((gain, snap)) = self.tracks.gain_lane.active_drag_value() {
            let value = super::super::gain_lane::format_gain_db(gain);
            let suffix = match snap {
                Some(snap) if snap.target.is_some() => " · snapped",
                Some(_) => " · snap",
                None => "",
            };
            return Some(format!("gain · {value}{suffix}"));
        }
        None
    }

    pub(super) fn status_bar(&mut self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let unsaved = self.state.as_ref().is_some_and(|state| state.unsaved);
        let mut unsaved_slot = div()
            .id("editor-unsaved-status")
            .debug_selector(|| "editor-unsaved-status".into())
            .w(px(10.0))
            .flex_shrink_0()
            .text_center();
        if unsaved {
            unsaved_slot = unsaved_slot
                .text_color(rgb(active_theme.color(theme::PaletteRole::Warning)))
                .tooltip(|_, cx| {
                    cx.new(|_| super::super::transport::MiniTooltip {
                        kind: crate::tooltips::Kind::Identification,
                        description: theme::text("unsaved changes"),
                    })
                    .into()
                })
                .child(theme::text("*"));
        }
        let mut bar = div()
            .id("editor-status-bar")
            .debug_selector(|| "editor-status-bar".into())
            .h(px(22.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(6.0))
            .px_2()
            .border_t_1()
            .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
            .bg(rgb(active_theme.color(theme::PaletteRole::Surface)))
            .text_xs()
            .child(self.browser_toggle_button(cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .flex_shrink_0()
                    .child(self.project_title_label())
                    .child(unsaved_slot),
            )
            .child(status_divider(active_theme));
        if let Some((key, target)) = self.refused_parameter_preview() {
            let (id, label) = if matches!(
                target,
                hex_session::device_gesture::GestureTarget::PluginParameter { .. }
            ) {
                ("cancel-refused-vst3", "esc · cancel vst3 edit")
            } else {
                ("cancel-refused-native", "esc · cancel device edit")
            };
            bar = bar.child(
                div()
                    .id(id)
                    .debug_selector(move || id.into())
                    .flex_shrink_0()
                    .cursor_pointer()
                    .px_1()
                    .rounded(px(2.0))
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Warning)))
                    .hover(move |style| {
                        style.bg(rgb(active_theme.color(theme::PaletteRole::Hover)))
                    })
                    .child(theme::text(label))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        cx.stop_propagation();
                        if view.refused_parameter_preview() == Some((key, target)) {
                            view.cancel_refused_parameter_preview();
                            cx.notify();
                        }
                    })),
            );
        }
        let node_value = self.automation_value_control(cx);
        let scan_status = self.plugin_scan_status();
        let plugin_status = self
            .device_panel
            .pending_plugin_effect
            .as_ref()
            .map(|pending| pending.status.as_str())
            .or(scan_status.as_deref());
        let drag_status = self.automation_drag_status();
        let mut showing_export_progress = false;
        if let Some(drag_status) = drag_status
            && plugin_status.is_none()
            && !self.persistence.export_pending
        {
            bar = bar.child(
                div()
                    .id("editor-status-message")
                    .debug_selector(|| "editor-status-message".into())
                    .flex_1()
                    .min_w(px(50.0))
                    .truncate()
                    .tooltip({
                        let message = drag_status.clone();
                        move |_, cx| {
                            cx.new(|_| super::super::transport::MiniTooltip {
                                kind: crate::tooltips::Kind::Identification,
                                description: theme::text(&message),
                            })
                            .into()
                        }
                    })
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Text)))
                    .child(
                        div()
                            .debug_selector(|| "editor-automation-drag-value".into())
                            .truncate()
                            .child(theme::text(drag_status)),
                    ),
            );
        } else if let Some(error) = &self.error
            && plugin_status.is_none()
        {
            bar = bar.child(
                div()
                    .id("editor-status-message")
                    .debug_selector(|| "editor-status-message".into())
                    .flex_1()
                    .min_w(px(50.0))
                    .truncate()
                    .tooltip({
                        let message = error.clone();
                        move |_, cx| {
                            cx.new(|_| super::super::display_error::ErrorTooltip(message.clone()))
                                .into()
                        }
                    })
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Error)))
                    .child(error.display_text()),
            );
        } else if plugin_status.is_none()
            && let Some(export_progress_indicator) = self.export_progress_indicator(cx)
        {
            bar = bar.child(export_progress_indicator);
            showing_export_progress = true;
        } else if plugin_status.is_none()
            && let Some(control) = node_value
        {
            bar = bar.child(control);
        } else {
            let device_message = (self.audio_detail.clip_view_open && self.device_panel.active)
                .then_some(self.device_panel.message.as_deref())
                .flatten();
            let history = self
                .history_feedback
                .as_ref()
                .map(|(message, _)| message.as_str());
            let status = plugin_status
                .or(history)
                .or(device_message)
                .unwrap_or(&self.status);
            let status_color =
                if plugin_status.is_none() && (history.is_some() || device_message.is_some()) {
                    theme::PaletteRole::Primary
                } else {
                    theme::PaletteRole::Muted
                };
            let feedback_paint = self
                .device_panel
                .pending_plugin_effect
                .as_ref()
                .and_then(|pending| pending.trace.as_ref())
                .filter(|trace| !trace.feedback_painted())
                .map(|trace| {
                    let trace = std::rc::Rc::clone(trace);
                    gpui::canvas(
                        |_, _, _| (),
                        move |bounds, (), window, _| {
                            if bounds.intersects(&window.content_mask().bounds) {
                                trace.record_feedback_paint();
                            }
                        },
                    )
                    .absolute()
                    .inset_0()
                });
            bar = bar.child(
                div()
                    .id("editor-status-message")
                    .debug_selector(|| "editor-status-message".into())
                    .flex_1()
                    .min_w(px(50.0))
                    .truncate()
                    .tooltip({
                        let message = status.to_owned();
                        move |_, cx| {
                            cx.new(|_| super::super::transport::MiniTooltip {
                                kind: crate::tooltips::Kind::Identification,
                                description: message.clone().into(),
                            })
                            .into()
                        }
                    })
                    .relative()
                    .text_color(rgb(active_theme.color(status_color)))
                    .child(theme::text(status))
                    .children(feedback_paint),
            );
        }
        if let Some(control) = &self.persistence.bounce_control {
            let phase = if control.is_cancelled() {
                "cancelling bounce".to_owned()
            } else if self.persistence.bounce_fraction == 1.0 {
                "finishing bounce".to_owned()
            } else {
                "bouncing audio · escape cancels".to_owned()
            };
            bar = bar.child(
                div()
                    .id("bounce-status-progress")
                    .debug_selector(|| "bounce-status-progress".into())
                    .w(px(96.0))
                    .h(px(4.0))
                    .flex_shrink_0()
                    .overflow_hidden()
                    .bg(rgb(active_theme.color(theme::PaletteRole::Border)))
                    .tooltip(move |_, cx| {
                        let phase = phase.clone();
                        cx.new(|_| super::super::transport::MiniTooltip {
                            kind: crate::tooltips::Kind::Identification,
                            description: theme::text(phase),
                        })
                        .into()
                    })
                    .when(self.persistence.bounce_fraction > 0.0, |bar| {
                        bar.child(
                            div()
                                .debug_selector(|| "bounce-progress-fill".into())
                                .w(relative(self.persistence.bounce_fraction))
                                .h_full()
                                .bg(rgb(active_theme.color(theme::PaletteRole::Primary))),
                        )
                    }),
            );
        }
        if self.plugin_latency_check_pending() {
            bar = bar.child(
                div()
                    .id("plugin-latency-check")
                    .debug_selector(|| "plugin-latency-check".into())
                    .px_1()
                    .flex_shrink_0()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Text)))
                    .tooltip(|_, cx| {
                        cx.new(|_| super::super::transport::MiniTooltip {
                            kind: crate::tooltips::Kind::Identification,
                            description: theme::text(
                                "a plug-in requested a latency check · stop playback to refresh",
                            ),
                        })
                        .into()
                    })
                    .child(theme::text("latency check")),
            );
        }
        let offline = self
            .state
            .as_ref()
            .map_or(0, |state| state.project.offline_assets().count());
        if offline > 0 {
            bar = bar.child(
                div()
                    .id("missing-media-indicator")
                    .debug_selector(|| "missing-media-indicator".into())
                    .px_1()
                    .flex_shrink_0()
                    .cursor_pointer()
                    .on_click(cx.listener(|view, _, _, cx| view.missing_media_show_offline(cx)))
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Warning)))
                    .tooltip(|_, cx| {
                        cx.new(|_| super::super::transport::MiniTooltip {
                            kind: crate::tooltips::Kind::Identification,
                            description: theme::text(
                                "these files were missing when the project opened; \
                                 their clips play silence. click to relink them",
                            ),
                        })
                        .into()
                    })
                    .child(theme::text(format!("missing files: {offline}"))),
            );
        }
        if let Some(label) = self.update_label() {
            bar = bar.child(
                div()
                    .id("local-update-status")
                    .px_1()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                    .child(theme::text(label)),
            );
        }
        if let Some(failure) = self.diagnostics.recovery_failure.as_ref().cloned() {
            let can_restart = failure.can_restart();
            bar = bar.child(
                div()
                    .id("automatic-recovery-unavailable")
                    .debug_selector(|| "automatic-recovery-unavailable".into())
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Warning)))
                    .child(theme::text(if can_restart {
                        "recovery unavailable"
                    } else {
                        "recovery needs attention"
                    }))
                    .tooltip(move |_, cx| {
                        cx.new(|_| super::super::display_error::RecoveryTooltip {
                            failure: std::sync::Arc::clone(&failure),
                        })
                        .into()
                    }),
            );
            if can_restart {
                bar = bar.child(
                    div()
                        .id("restart-automatic-recovery")
                        .debug_selector(|| "restart-automatic-recovery".into())
                        .px_1()
                        .cursor_pointer()
                        .text_color(rgb(active_theme.color(theme::PaletteRole::Primary)))
                        .child(theme::text("start fresh recovery"))
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.restart_recovery_dialog(window, cx)
                        })),
                );
            }
        }
        if let Some((label, detail)) = self.interrupted_take_status() {
            bar = bar.child(
                status_badge(
                    "incomplete-audio-take",
                    active_theme.color(theme::PaletteRole::Warning),
                    label,
                    detail,
                )
                .cursor_pointer()
                .on_click(cx.listener(|view, _, _, cx| view.save_interrupted_take(cx))),
            );
        }
        if let Some((label, actionable)) = self.automation_recovery_status() {
            bar = bar.child(
                div()
                    .id("automation-take-recovery")
                    .debug_selector(|| "automation-take-recovery".into())
                    .px_1()
                    .flex_shrink_0()
                    .text_color(rgb(active_theme.color(if actionable {
                        theme::PaletteRole::Warning
                    } else {
                        theme::PaletteRole::Muted
                    })))
                    .when(actionable, |item| {
                        item.cursor_pointer().on_click(
                            cx.listener(|view, _, _, cx| view.start_automation_recovery(cx)),
                        )
                    })
                    .child(theme::text(label)),
            );
        }
        let pending_commands = self
            .worker_requests_pending
            .saturating_add(self.pending_requests.len());
        let hide_live_preview_pending = self.active_preview_gesture()
            && self.pending_requests.is_empty()
            && pending_commands <= 1;
        let show_pending = pending_commands > 0 && !hide_live_preview_pending;
        let recovery_pending = self.audio_pub.recovery.generation().is_some();
        let activity = [
            recovery_pending.then_some(("recovery", "audio recovery pending")),
            (self.persistence.export_pending && !showing_export_progress)
                .then_some(("export", "export pending")),
            self.persistence
                .saving_project
                .then_some(("save", "save pending")),
            show_pending.then_some(("syncing", "commands pending")),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
        if !activity.is_empty() {
            let activity_label = activity
                .iter()
                .map(|(short, _)| *short)
                .collect::<Vec<_>>()
                .join(" · ");
            let full_status = activity
                .iter()
                .map(|(_, full)| *full)
                .collect::<Vec<_>>()
                .join(" · ");
            bar = bar.child(status_badge(
                "editor-activity-status",
                if recovery_pending {
                    active_theme.color(theme::PaletteRole::Secondary)
                } else {
                    active_theme.color(theme::PaletteRole::Muted)
                },
                activity_label,
                full_status,
            ));
        }
        if let Some(status) = self.audio_status() {
            let applied_audio = status.applied_revision.load(Relaxed);
            let source = self
                .audio
                .as_ref()
                .map(|audio| audio.control.output_identity().unwrap_or_default());
            let misses = self
                .diagnostics
                .cpu_meter
                .misses_since_reset(source, status.deadline_misses.load(Relaxed));
            let callback_us = status.callback_max_ns.load(Relaxed) / 1_000;
            let render_fault = status.render_fault.load(Relaxed);
            if let Some((alert_label, diagnostic)) =
                format_audio_alert(applied_audio, misses, callback_us, render_fault)
            {
                bar = bar.child(
                    status_badge(
                        "editor-audio-diagnostics",
                        active_theme.color(audio_alert_role(render_fault)),
                        alert_label,
                        format!("{diagnostic} · click to view and copy the audio report"),
                    )
                    .cursor_pointer()
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.open_miss_report(window, cx);
                    })),
                );
            }
        }
        if let Some(badge) = self.recording.health.badge.as_ref() {
            let shown = badge.overload;
            let role = if badge.warning {
                theme::PaletteRole::Warning
            } else {
                theme::PaletteRole::Muted
            };
            bar = bar.child(
                status_badge(
                    "console-recording-headroom",
                    active_theme.color(role),
                    badge.label.clone(),
                    badge.detail.clone(),
                )
                .cursor_pointer()
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.copy_performance_report(cx);
                    view.recording.health.acknowledge(shown);
                    if view.tick_console_health(cx) {
                        cx.notify();
                    }
                })),
            );
        }
        if let Some(disk_alert) = disk_overload_slot(
            active_theme,
            &self.surfaces.transport.read(cx).state.disk_overload,
        ) {
            bar = bar.child(disk_alert);
        }
        bar = bar
            .child(status_divider(active_theme))
            .child(self.controller_input_row(cx))
            .child(status_divider(active_theme))
            .child(self.status_output_meter_element(cx))
            .child(status_divider(active_theme));
        bar.child(super::super::device_panel::bottom_bar(self, cx))
    }
}

fn status_divider(theme: impl theme::ThemeSource) -> gpui::Div {
    div()
        .w(px(1.0))
        .h(px(11.0))
        .flex_shrink_0()
        .bg(rgb(theme::color_in(theme, theme::PaletteRole::Border)))
}

/// Compact disk-overload alert shown only while starvation is active. Its label
/// and tooltip are lowercase app text through `theme::text`.
fn disk_overload_slot(
    theme: impl theme::ThemeSource,
    state: &super::super::disk_overload::DiskOverload,
) -> Option<gpui::Stateful<gpui::Div>> {
    if !state.shown() {
        return None;
    }
    let description = super::super::disk_overload::description(state.count());
    Some(
        div()
            .id("editor-disk-overload")
            .debug_selector(|| "editor-disk-overload".into())
            .w(px(DISK_OVERLOAD_WIDTH))
            .h_full()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .truncate()
            .tooltip(move |_, cx| {
                cx.new(|_| super::super::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: theme::text(&description),
                })
                .into()
            })
            .text_color(rgb(theme::color_in(theme, theme::PaletteRole::Error)))
            .child(
                div()
                    .debug_selector(|| "editor-disk-overload-lit".into())
                    .child(theme::text("disk")),
            ),
    )
}

fn status_badge(
    id: &'static str,
    color: u32,
    label: String,
    full_status: String,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .debug_selector(move || id.into())
        .flex_shrink_0()
        .px(px(4.0))
        .text_color(rgb(color))
        .tooltip(move |_, cx| {
            cx.new(|_| super::super::transport::MiniTooltip {
                kind: crate::tooltips::Kind::Identification,
                description: theme::text(&full_status),
            })
            .into()
        })
        .child(theme::text(label))
}

/// Semantic palette role for the status-bar audio diagnostics badge: hard render
/// faults map to `Error`, while deadline misses without a render fault map to `Warning`.
fn audio_alert_role(render_fault: bool) -> theme::PaletteRole {
    if render_fault {
        theme::PaletteRole::Error
    } else {
        theme::PaletteRole::Warning
    }
}

/// Pure formatting for the status-bar audio alert badge. Returns `None` during
/// healthy operation so internal revision/callback counters stay out of the bar,
/// and surfaces concise alerts for deadline misses or render faults.
fn format_audio_alert(
    applied_audio: u64,
    misses: u64,
    callback_us: u64,
    render_fault: bool,
) -> Option<(String, String)> {
    if !render_fault && misses == 0 {
        return None;
    }
    let tooltip = format!(
        "rev {applied_audio} · cb {callback_us}µs · miss {misses}{}",
        if render_fault { " · render fault" } else { "" }
    );
    let label = if render_fault {
        if misses > 0 {
            format!("render fault · miss {misses}")
        } else {
            "render fault".to_owned()
        }
    } else {
        format!("miss {misses}")
    };
    Some((label, tooltip))
}

#[cfg(test)]
mod tests {
    use super::super::super::gain_lane::format_gain_db;
    use super::{audio_alert_role, format_audio_alert};
    use crate::theme::PaletteRole;

    #[test]
    fn gain_db_formatting_covers_silence_unity_boost_and_non_finite() {
        assert_eq!(format_gain_db(0.0), "-inf db");
        assert_eq!(format_gain_db(-0.5), "-inf db");
        assert_eq!(format_gain_db(f32::NAN), "-inf db");
        assert_eq!(format_gain_db(f32::INFINITY), "-inf db");
        assert_eq!(format_gain_db(1.0), "0.0 db");
        assert_eq!(format_gain_db(0.9999), "0.0 db");
        assert_eq!(format_gain_db(0.5), "-6.0 db");
        assert_eq!(format_gain_db(2.0), "+6.0 db");
    }

    #[test]
    fn audio_alert_is_hidden_when_healthy_and_surfaces_misses_and_render_faults() {
        assert_eq!(format_audio_alert(560, 0, 142, false), None);
        assert_eq!(
            format_audio_alert(560, 12, 6400, false),
            Some((
                "miss 12".to_owned(),
                "rev 560 · cb 6400µs · miss 12".to_owned(),
            ))
        );
        assert_eq!(
            format_audio_alert(560, 0, 0, true),
            Some((
                "render fault".to_owned(),
                "rev 560 · cb 0µs · miss 0 · render fault".to_owned(),
            ))
        );
        assert_eq!(
            format_audio_alert(560, 3, 7200, true),
            Some((
                "render fault · miss 3".to_owned(),
                "rev 560 · cb 7200µs · miss 3 · render fault".to_owned(),
            ))
        );
        assert_eq!(audio_alert_role(false), PaletteRole::Warning);
        assert_eq!(audio_alert_role(true), PaletteRole::Error);
    }
}
