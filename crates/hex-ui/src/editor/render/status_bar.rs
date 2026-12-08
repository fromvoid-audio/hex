//! Bottom status bar, project title, and disk-overload indicator rendering.

use super::super::EditorView;
use crate::theme;
use gpui::{Context, Window, div, prelude::*, px, relative, rgb};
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
            .w(px(120.0))
            .min_w(px(32.0))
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

    pub(super) fn status_bar(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let mut bar = div()
            .id("editor-status-bar")
            .debug_selector(|| "editor-status-bar".into())
            .h(px(22.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .border_t_1()
            .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
            .bg(rgb(active_theme.color(theme::PaletteRole::Surface)))
            .text_xs()
            .child(self.browser_toggle_button(cx))
            .child(self.project_title_label());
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
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Primary)))
                    .child(error.display_text()),
            );
        } else if plugin_status.is_none()
            && let Some(export_progress_indicator) = self.export_progress_indicator(cx)
        {
            bar = bar.child(export_progress_indicator);
            showing_export_progress = true;
        } else {
            let device_message = (self.audio_detail.clip_view_open && self.device_panel.active)
                .then_some(self.device_panel.message.as_deref())
                .flatten();
            let status = plugin_status.or(device_message).unwrap_or(&self.status);
            let status_color = if plugin_status.is_none() && device_message.is_some() {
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
        if self.persistence.bounce_control.is_some() || !self.persistence.queued_bounces.is_empty()
        {
            let phase = if let Some(control) = &self.persistence.bounce_control {
                if control.is_cancelled() {
                    "cancelling bounce".to_owned()
                } else if !self.persistence.queued_bounces.is_empty() {
                    self.active_bounce_status()
                } else if self.persistence.bounce_fraction == 1.0 {
                    "finishing bounce".to_owned()
                } else {
                    "bouncing audio · escape cancels".to_owned()
                }
            } else {
                self.active_bounce_status()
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
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Primary)))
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
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Primary)))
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
        if let Some((label, actionable)) = self.automation_recovery_status() {
            bar = bar.child(
                div()
                    .id("automation-take-recovery")
                    .debug_selector(|| "automation-take-recovery".into())
                    .px_1()
                    .flex_shrink_0()
                    .text_color(rgb(active_theme.color(if actionable {
                        theme::PaletteRole::Primary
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
        bar = bar.child(self.controller_input_row(cx));
        let unsaved = self.state.as_ref().is_some_and(|state| state.unsaved);
        let revision_label = self.audio_pub.audio_admission.label();
        let pending_commands = self
            .worker_requests_pending
            .saturating_add(self.pending_requests.len());
        let hide_live_preview_pending = self.active_preview_gesture()
            && self.pending_requests.is_empty()
            && pending_commands <= 1;
        let revision_label = if pending_commands == 0 || hide_live_preview_pending {
            revision_label
        } else {
            format!("{revision_label} · ctl {pending_commands} pending")
        };
        bar = bar.child(
            div()
                .id("editor-revision-status")
                .debug_selector(|| "editor-revision-status".into())
                .w(px(176.0))
                .min_w(px(64.0))
                .truncate()
                .text_right()
                .tooltip({
                    let description = self.audio_pub.audio_admission.description();
                    move |_, cx| {
                        cx.new(|_| super::super::transport::MiniTooltip {
                            kind: crate::tooltips::Kind::Identification,
                            description: description.clone().into(),
                        })
                        .into()
                    }
                })
                .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                .child(theme::text(revision_label)),
        );
        let recovery_pending = self.audio_pub.recovery.generation().is_some();
        let activity = [
            recovery_pending.then_some("audio recovery pending"),
            (self.persistence.export_pending && !showing_export_progress)
                .then_some("export pending"),
            self.persistence.saving_project.then_some("save pending"),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
        let activity_label = activity
            .iter()
            .map(|label| match *label {
                "audio recovery pending" => "recovery",
                "export pending" => "export",
                "save pending" => "save",
                _ => "",
            })
            .collect::<Vec<_>>()
            .join(" · ");
        bar = bar
            .child(status_slot(
                "editor-activity-status",
                104.0,
                if recovery_pending {
                    active_theme.color(theme::PaletteRole::Secondary)
                } else {
                    active_theme.color(theme::PaletteRole::Muted)
                },
                activity_label,
                activity.join(" · "),
            ))
            .child(status_slot(
                "editor-unsaved-status",
                54.0,
                active_theme.color(theme::PaletteRole::Primary),
                if unsaved { "unsaved *" } else { "" }.to_owned(),
                if unsaved {
                    "unsaved changes".to_owned()
                } else {
                    String::new()
                },
            ));
        bar = bar.children([self.status_output_meter_element(cx)]);
        bar = bar.child(disk_overload_slot(
            active_theme,
            &self.surfaces.transport.read(cx).state.disk_overload,
        ));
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
            let (diagnostic_label, diagnostic, alert) =
                format_audio_diagnostics(applied_audio, misses, callback_us, render_fault);
            bar = bar.child(
                div()
                    .id("editor-audio-diagnostics")
                    .debug_selector(|| "editor-audio-diagnostics".into())
                    .w(px(168.0))
                    .min_w(px(64.0))
                    .truncate()
                    .text_right()
                    .tooltip({
                        let description = diagnostic.clone();
                        move |_, cx| {
                            cx.new(|_| super::super::transport::MiniTooltip {
                                kind: crate::tooltips::Kind::Identification,
                                description: description.clone().into(),
                            })
                            .into()
                        }
                    })
                    .text_color(rgb(if alert {
                        active_theme.color(theme::PaletteRole::Primary)
                    } else {
                        active_theme.color(theme::PaletteRole::Muted)
                    }))
                    .child(theme::text(diagnostic_label)),
            );
        } else {
            bar = bar.child(
                div()
                    .id("editor-audio-diagnostics")
                    .debug_selector(|| "editor-audio-diagnostics".into())
                    .w(px(168.0))
                    .min_w(px(64.0))
                    .truncate()
                    .text_right()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                    .child(theme::text("offline")),
            );
        }
        bar.child(super::super::device_panel::bottom_bar(self, window, cx))
    }
}

/// Fixed-width disk-overload slot, so lighting it never shifts the bar. Its
/// label and tooltip are lowercase app text through `theme::text`.
fn disk_overload_slot(
    theme: impl theme::ThemeSource,
    state: &super::super::disk_overload::DiskOverload,
) -> gpui::Stateful<gpui::Div> {
    let slot = div()
        .id("editor-disk-overload")
        .debug_selector(|| "editor-disk-overload".into())
        .w(px(DISK_OVERLOAD_WIDTH))
        .h_full()
        .flex_none()
        .truncate()
        .text_center();
    if !state.shown() {
        return slot;
    }
    let description = super::super::disk_overload::description(state.count());
    slot.tooltip(move |_, cx| {
        cx.new(|_| super::super::transport::MiniTooltip {
            kind: crate::tooltips::Kind::Identification,
            description: description.clone().into(),
        })
        .into()
    })
    .text_color(rgb(theme::color_in(theme, theme::PaletteRole::Primary)))
    .child(
        div()
            .debug_selector(|| "editor-disk-overload-lit".into())
            .child(theme::text("disk")),
    )
}

fn status_slot(
    id: &'static str,
    width: f32,
    color: u32,
    label: String,
    full_status: String,
) -> gpui::Stateful<gpui::Div> {
    let mut slot = div()
        .id(id)
        .debug_selector(move || id.into())
        .w(px(width))
        .h_full()
        .min_w(px(32.0))
        .truncate()
        .text_right();
    if !label.is_empty() {
        slot = slot
            .tooltip(move |_, cx| {
                cx.new(|_| super::super::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: full_status.clone().into(),
                })
                .into()
            })
            .text_color(rgb(color))
            .child(theme::text(label));
    }
    slot
}

/// Pure formatting for the status-bar audio diagnostics slot. Distinguishes the
/// monotonic applied audio revision (`rev`) from resettable deadline misses
/// (`miss`) and render faults, returning `(label, tooltip, alert)`.
fn format_audio_diagnostics(
    applied_audio: u64,
    misses: u64,
    callback_us: u64,
    render_fault: bool,
) -> (String, String, bool) {
    let tooltip = format!(
        "rev {applied_audio} · cb {callback_us}µs · miss {misses}{}",
        if render_fault { " · render fault" } else { "" }
    );
    let label = if render_fault {
        format!("render fault · miss {misses}")
    } else if misses > 0 {
        format!("miss {misses} · rev {applied_audio}")
    } else {
        format!("rev {applied_audio} · {callback_us}µs")
    };
    (label, tooltip, render_fault || misses > 0)
}

#[cfg(test)]
mod tests {
    use super::super::super::gain_lane::format_gain_db;
    use super::format_audio_diagnostics;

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
    fn audio_diagnostics_label_distinguishes_rev_misses_and_render_fault() {
        assert_eq!(
            format_audio_diagnostics(560, 0, 142, false),
            (
                "rev 560 · 142µs".to_owned(),
                "rev 560 · cb 142µs · miss 0".to_owned(),
                false,
            )
        );
        assert_eq!(
            format_audio_diagnostics(560, 12, 6400, false),
            (
                "miss 12 · rev 560".to_owned(),
                "rev 560 · cb 6400µs · miss 12".to_owned(),
                true,
            )
        );
        assert_eq!(
            format_audio_diagnostics(560, 0, 0, true),
            (
                "render fault · miss 0".to_owned(),
                "rev 560 · cb 0µs · miss 0 · render fault".to_owned(),
                true,
            )
        );
        assert_eq!(
            format_audio_diagnostics(560, 3, 7200, true),
            (
                "render fault · miss 3".to_owned(),
                "rev 560 · cb 7200µs · miss 3 · render fault".to_owned(),
                true,
            )
        );
    }
}
