//! Transient, revision-bound preview. Apply always revalidates the scan.
use super::*;
use gpui::{FocusHandle, Window};
use hex_project::{ClipId, ClipSilencePlan};
use hex_session::{
    remove_silence::{SilenceAction, summarize_plans},
    service::Request,
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};

pub(in crate::editor) struct Target {
    pub generation: u64,
    pub revision: u64,
    pub clips: Vec<ClipId>,
    pub time_range: Option<(u64, u64)>,
}

struct Scan {
    cancel: Arc<AtomicBool>,
    receive: mpsc::Receiver<Result<Vec<ClipSilencePlan>, String>>,
}
impl Drop for Scan {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

pub(in crate::editor) struct Preview {
    target: Target,
    config: SilenceScanConfig,
    fade_ms: u16,
    focus: FocusHandle,
    scan: Option<Scan>,
    plans: Option<Arc<Vec<ClipSilencePlan>>>,
    summary: Option<hex_session::remove_silence::RemoveSilenceOutcome>,
    error: Option<String>,
    index: usize,
}

#[derive(Clone, Copy)]
enum Change {
    Lead,
    Trail,
    Fade,
    Clip,
}

impl Preview {
    fn request(&self, action: SilenceAction) -> Request {
        Request::RemoveClipSilence {
            project_generation: self.target.generation,
            revision: self.target.revision,
            clips: self.target.clips.clone(),
            time_range: self.target.time_range,
            config: self.config,
            action,
        }
    }

    fn current(&self, view: &EditorView) -> bool {
        self.target.generation == view.project_generation
            && view
                .state
                .as_ref()
                .is_some_and(|s| s.revision == self.target.revision)
    }
}

impl EditorView {
    pub(in crate::editor) fn open_silence_preview(
        &mut self,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus = cx.focus_handle();
        focus.focus(window);
        self.settings.silence_removal.preview = Some(Preview {
            target,
            focus,
            config: self.settings.silence_removal.active_scan_config(),
            fade_ms: 5,
            scan: None,
            plans: None,
            summary: None,
            error: None,
            index: 0,
        });
        self.scan_silence(cx);
    }

    fn scan_silence(&mut self, cx: &mut Context<Self>) {
        let Some(p) = self.settings.silence_removal.preview.as_mut() else {
            return;
        };
        p.plans = None;
        p.summary = None;
        p.scan = None;
        p.error = None;
        let (reply, receive) = mpsc::sync_channel(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let request = p.request(SilenceAction::Preview {
            reply,
            cancel: Arc::clone(&cancel),
        });
        if self.service.submit(request).is_ok() {
            p.scan = Some(Scan { cancel, receive });
            self.wake_poll();
        } else {
            p.error = Some("scan unavailable · retry when the editor is ready".into());
        }
        cx.notify();
    }

    pub(in crate::editor) fn poll_silence_preview(&mut self) -> bool {
        let Some(p) = self.settings.silence_removal.preview.as_mut() else {
            return false;
        };
        let Some(scan) = &p.scan else { return false };
        match scan.receive.try_recv() {
            Ok(Ok(plans)) => {
                p.summary = self
                    .state
                    .as_ref()
                    .map(|state| summarize_plans(&state.project, &plans));
                p.plans = Some(Arc::new(plans));
            }
            Ok(Err(reason)) => p.error = Some(reason),
            Err(mpsc::TryRecvError::Disconnected) => {
                p.error = Some("scan interrupted · retry".into())
            }
            Err(mpsc::TryRecvError::Empty) => return false,
        }
        p.scan = None;
        true
    }

    fn change_silence(&mut self, change: Change, direction: i64, cx: &mut Context<Self>) {
        let Some(p) = self.settings.silence_removal.preview.as_mut() else {
            return;
        };
        let adjust = |value: u64, max: u64| value.saturating_add_signed(direction * 5).min(max);
        match change {
            Change::Lead => {
                p.config.lead_pad_ms = adjust(p.config.lead_pad_ms, MAX_SILENCE_LEAD_PAD_MS)
            }
            Change::Trail => {
                p.config.trail_pad_ms = adjust(p.config.trail_pad_ms, MAX_SILENCE_TRAIL_PAD_MS)
            }
            Change::Fade => p.fade_ms = p.fade_ms.saturating_add_signed(direction as i16).min(100),
            Change::Clip => {
                p.index = p
                    .index
                    .saturating_add_signed(direction as isize)
                    .min(p.target.clips.len().saturating_sub(1))
            }
        }
        if matches!(change, Change::Lead | Change::Trail) {
            self.scan_silence(cx);
        } else {
            cx.notify();
        }
    }

    fn close_silence(&mut self, apply: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut p) = self.settings.silence_removal.preview.take() else {
            return;
        };
        if apply {
            if !p.current(self) || self.edit_pending() || self.any_recording_blocks_edits() {
                self.error = Some("remove silence cancelled · project changed or busy".into());
            } else if let Some(expected) = p.plans.take() {
                self.enqueue(p.request(SilenceAction::Apply {
                    expected: Arc::unwrap_or_clone(expected),
                    fade_ms: (p.fade_ms != 0).then_some(p.fade_ms),
                }));
            } else {
                self.settings.silence_removal.preview = Some(p);
                return;
            }
        }
        self.focus.focus(window);
        cx.notify();
    }
    pub(in crate::editor) fn silence_preview_overlay(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<Div>> {
        let p = self.settings.silence_removal.preview.as_ref()?;
        let active = theme::ActiveTheme::get(cx);
        let current = p.current(self);
        let plans = p.plans.as_ref().filter(|_| current);
        let summary = p.summary.filter(|_| current);
        let can_apply = summary.is_some_and(|s| s.changed());
        let status = if !current {
            "project changed · close and preview again".into()
        } else if let Some(reason) = &p.error {
            reason.clone()
        } else if let Some(s) = summary {
            format!(
                "{} removed · {} shortened · {} split",
                s.removed_clips, s.trimmed_clips, s.split_clips
            )
        } else {
            "scanning…".to_owned()
        };
        let button = |id: &'static str, label: &'static str| {
            hex_widgets::action(theme::text(label), theme::action_style(active))
                .id(id)
                .debug_selector(move || id.into())
                .h(px(24.))
                .px_2()
                .border_1()
                .border_color(rgb(active.color(PaletteRole::Border)))
        };
        let mut card = div()
            .id("silence-preview-card")
            .w(px(440.))
            .max_w_full()
            .p(px(14.))
            .flex()
            .flex_col()
            .gap_2()
            .bg(rgb(active.color(PaletteRole::Raised)))
            .border_1()
            .border_color(rgb(active.color(PaletteRole::Border)))
            .text_xs()
            .child(
                div()
                    .text_sm()
                    .child(theme::text("preview silence removal")),
            )
            .child(theme::text(format!(
                "{} dbfs · {} ms minimum · {} clips",
                p.config.threshold_dbfs,
                p.config.min_silence_ms,
                p.target.clips.len()
            )));
        for (change, label, value, minus, plus) in [
            (
                Change::Lead,
                "lead pad",
                format!("{} ms", p.config.lead_pad_ms),
                "lead-minus",
                "lead-plus",
            ),
            (
                Change::Trail,
                "trail pad",
                format!("{} ms", p.config.trail_pad_ms),
                "trail-minus",
                "trail-plus",
            ),
            (
                Change::Fade,
                "cut fades",
                format!("{} ms", p.fade_ms),
                "fade-minus",
                "fade-plus",
            ),
            (
                Change::Clip,
                "clip",
                format!("{} / {}", p.index + 1, p.target.clips.len()),
                "clip-prev",
                "clip-next",
            ),
        ] {
            card =
                card.child(
                    div()
                        .flex()
                        .gap_2()
                        .items_center()
                        .child(div().flex_1().child(theme::text(label)))
                        .child(button(minus, "−").on_click(
                            cx.listener(move |v, _, _, cx| v.change_silence(change, -1, cx)),
                        ))
                        .child(div().w(px(104.)).text_center().child(theme::text(value)))
                        .child(button(plus, "+").on_click(
                            cx.listener(move |v, _, _, cx| v.change_silence(change, 1, cx)),
                        )),
                );
        }
        let mut bar = div()
            .relative()
            .h(px(30.))
            .w_full()
            .overflow_hidden()
            .bg(rgb(active.color(PaletteRole::Background)));
        let mut detail = String::new();
        if let Some(plans) = plans
            && let Some(plan) = plans.get(p.index)
            && let Some(state) = self.state.as_ref()
            && let Some(clip) = state.project.clip(plan.clip)
        {
            let duration = clip.duration().max(1);
            let start = clip.start();
            let kept: u64 = plan.keep.iter().map(|(a, b)| b - a).sum();
            detail = format!(
                "{} regions · {:.3} s kept of {:.3} s",
                plan.keep.len(),
                kept as f64 / f64::from(state.project.sample_rate()),
                duration as f64 / f64::from(state.project.sample_rate())
            );
            let rows = Arc::clone(plans);
            let index = p.index;
            let role = rgb(active.color(PaletteRole::Primary));
            let edge = rgb(active.color(PaletteRole::PrimaryDark));
            let fade = (u64::from(p.fade_ms) * u64::from(state.project.sample_rate()) + 500) / 1000;
            bar = bar.child(
                gpui::canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        let scale = f32::from(bounds.size.width) / duration as f32;
                        let Some(plan) = rows.get(index) else { return };
                        for &(a, b) in &plan.keep {
                            let x = bounds.left() + px((a - start) as f32 * scale);
                            let width = px(((b - a) as f32 * scale).max(1.));
                            let paint = |window: &mut Window, left, width, color| {
                                window.paint_quad(gpui::fill(
                                    gpui::Bounds::new(
                                        gpui::point(left, bounds.top()),
                                        gpui::size(width, bounds.size.height),
                                    ),
                                    color,
                                ))
                            };
                            paint(window, x, width, role);
                            let incoming = a > start;
                            let outgoing = b < start + duration;
                            let limit = if incoming && outgoing {
                                (b - a) / 2
                            } else {
                                b - a
                            };
                            let ramp = px(fade.min(limit) as f32 * scale);
                            if incoming {
                                paint(window, x, ramp, edge)
                            }
                            if outgoing {
                                paint(window, x + width - ramp, ramp, edge)
                            }
                        }
                    },
                )
                .absolute()
                .inset_0(),
            );
        }
        let mut actions = div().flex().items_center().justify_end().gap_2().child(
            button("silence-cancel", "cancel")
                .on_click(cx.listener(|v, _, w, cx| v.close_silence(false, w, cx))),
        );
        if can_apply {
            actions = actions.child(
                button("silence-apply", "apply")
                    .on_click(cx.listener(|v, _, w, cx| v.close_silence(true, w, cx))),
            );
        } else if current && p.error.is_some() {
            actions = actions.child(
                button("silence-retry", "retry")
                    .on_click(cx.listener(|v, _, _, cx| v.scan_silence(cx))),
            );
        }
        card = card
            .child(bar)
            .child(theme::text(detail))
            .child(theme::text(status))
            .child(actions);
        if !p.focus.is_focused(window) {
            p.focus.focus(window);
        }
        Some(
            div()
                .modal_mouse()
                .id("silence-preview")
                .debug_selector(|| "silence-preview".into())
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .p_4()
                .bg(theme::modal_backdrop(active))
                .track_focus(&p.focus)
                .key_context("hex_silence_preview")
                .on_key_down(cx.listener(move |v, event: &gpui::KeyDownEvent, w, cx| {
                    cx.stop_propagation();
                    if !event.keystroke.modifiers.modified() {
                        match event.keystroke.key.as_str() {
                            "escape" => v.close_silence(false, w, cx),
                            "enter" if can_apply => v.close_silence(true, w, cx),
                            _ => {}
                        }
                    }
                }))
                .child(card),
        )
    }
}
