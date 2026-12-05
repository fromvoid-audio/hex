//! Selected-clip fade controls and bounded control-side admission.
use super::{
    EditorView, ViewState,
    waveform::{ClipTooltip, button},
};
use crate::theme;
use gpui::{Context, Div, div, prelude::*, px, rgb};
use hex_project::{ClipFade, Command};
use hex_session::service::Request;

pub(super) use super::fade_calculation::fade_step_frames;
use super::fade_calculation::{
    adjusted_fades, compact_fade_time, fade_edit_admitted, fade_edit_block_reason,
    fade_is_inherited, fade_ms,
};

impl EditorView {
    pub(super) fn selected_fade_controls(
        &self,
        state: &ViewState,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let (_, clip_id, _, duration, ..) = self.detail_audio_clip_data()?;
        let clip = state.project.clip(clip_id)?;
        let fade = clip.retained_fade();
        let retained = clip.audio_edit().is_some();
        let inherited = retained || fade_is_inherited(fade, duration);
        let admitted = fade_edit_admitted(
            self.persistence.opening_project,
            self.persistence.close_prompt_open,
            self.worker_requests_pending,
            self.pending_requests.len(),
        );
        let editable = admitted && self.displayed_clip_active(clip_id, clip.active());
        let fade_in_ms = fade_ms(fade.fade_in(), state.project.sample_rate());
        let fade_out_ms = fade_ms(fade.fade_out(), state.project.sample_rate());
        let mut controls =
            div()
                .flex()
                .items_center()
                .gap_1()
                .opacity(if editable { 1.0 } else { 0.45 });
        controls = controls
            .child(
                button(
                    active_theme,
                    "−",
                    "shorten fade in by 5 ms",
                    ("fade-in-down", clip_id.value()),
                )
                .on_click(cx.listener(|view, _, _, cx| {
                    view.adjust_selected_fade(true, false);
                    cx.notify();
                })),
            )
            .child(
                button(
                    active_theme,
                    "+",
                    "lengthen fade in by 5 ms",
                    ("fade-in-up", clip_id.value()),
                )
                .debug_selector(|| "fade-in-up".into())
                .on_click(cx.listener(|view, _, _, cx| {
                    view.adjust_selected_fade(true, true);
                    cx.notify();
                })),
            )
            .child(
                div()
                    .id(("fade-in-readout", clip_id.value()))
                    .w(px(56.0))
                    .min_w_0()
                    .flex_shrink_0()
                    .truncate()
                    .text_color(rgb(theme::color_in(active_theme, theme::PaletteRole::Text)))
                    .tooltip(move |_, cx| {
                        cx.new(|_| ClipTooltip {
                            kind: crate::tooltips::Kind::Identification,
                            name: format!(
                                "{}fade in · {fade_in_ms} ms · {} reference frames",
                                if retained { "retained " } else { "" },
                                fade.fade_in()
                            ),
                        })
                        .into()
                    })
                    .child(theme::text(format!("↗ {}", compact_fade_time(fade_in_ms)))),
            )
            .child(
                button(
                    active_theme,
                    "−",
                    "shorten fade out by 5 ms",
                    ("fade-out-down", clip_id.value()),
                )
                .on_click(cx.listener(|view, _, _, cx| {
                    view.adjust_selected_fade(false, false);
                    cx.notify();
                })),
            )
            .child(
                button(
                    active_theme,
                    "+",
                    "lengthen fade out by 5 ms",
                    ("fade-out-up", clip_id.value()),
                )
                .on_click(cx.listener(|view, _, _, cx| {
                    view.adjust_selected_fade(false, true);
                    cx.notify();
                })),
            )
            .child(
                div()
                    .id(("fade-out-readout", clip_id.value()))
                    .w(px(56.0))
                    .min_w_0()
                    .flex_shrink_0()
                    .truncate()
                    .text_color(rgb(theme::color_in(active_theme, theme::PaletteRole::Text)))
                    .tooltip(move |_, cx| {
                        cx.new(|_| ClipTooltip {
                            kind: crate::tooltips::Kind::Identification,
                            name: format!(
                                "{}fade out · {fade_out_ms} ms · {} reference frames",
                                if retained { "retained " } else { "" },
                                fade.fade_out()
                            ),
                        })
                        .into()
                    })
                    .child(theme::text(format!("↘ {}", compact_fade_time(fade_out_ms)))),
            )
            .child(
                button(
                    active_theme,
                    "×",
                    "reset clip fades",
                    ("fade-reset", clip_id.value()),
                )
                .debug_selector(|| "fade-reset".into())
                .on_click(cx.listener(|view, _, _, cx| {
                    view.reset_selected_fades();
                    cx.notify();
                })),
            );
        if inherited {
            controls = controls.child(
                div()
                    .id(("fade-inherited", clip_id.value()))
                    .text_color(rgb(theme::color_in(active_theme, theme::PaletteRole::Muted)))
                    .debug_selector(||"retained-fade-disclosure".into())
                    .tooltip(|_, cx| {
                        cx.new(|_| ClipTooltip { kind: crate::tooltips::Kind::control("retained fades"),
                            name: "retained fades show authored reference-frame durations; the curve follows its frozen musical projection; editing reanchors and clamps both fades to this clip".into(),
                        })
                        .into()
                    })
                    .child(theme::text(if retained{"retained"}else{"split"})),
            );
        }
        Some(controls)
    }

    pub(super) fn adjust_selected_fade(&mut self, fade_in: bool, increase: bool) {
        if !fade_edit_admitted(
            self.persistence.opening_project,
            self.persistence.close_prompt_open,
            self.worker_requests_pending,
            self.pending_requests.len(),
        ) {
            self.report_fade_edit_blocked();
            return;
        }
        let Some((_, clip_id, _, duration, ..)) = self.detail_audio_clip_data() else {
            return;
        };
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let Some(clip) = state.project.clip(clip_id) else {
            return;
        };
        if !self.displayed_clip_active(clip_id, clip.active()) {
            self.error = Some("fade edits are disabled for muted clips".into());
            return;
        }
        let fade = clip.retained_fade();
        let step = fade_step_frames(state.project.sample_rate());
        let (current, opposite) = if fade_in {
            (fade.fade_in(), fade.fade_out())
        } else {
            (fade.fade_out(), fade.fade_in())
        };
        let Some((next, opposite)) = adjusted_fades(current, opposite, duration, step, increase)
        else {
            return;
        };
        let (fade_in, fade_out) = if fade_in {
            (next, opposite)
        } else {
            (opposite, next)
        };
        if fade.offset() == 0
            && fade.span() == duration
            && fade.fade_in() == fade_in
            && fade.fade_out() == fade_out
        {
            return;
        }
        let Ok(local) = fade.reanchor_to_corners(duration) else {
            return;
        };
        let Ok(next) = ClipFade::new(duration, 0, fade_in.min(duration), fade_out.min(duration))
            .and_then(|next| {
                next.with_shape(0, 0, local.in_curve(), local.out_curve())?
                    .with_curve_positions(local.in_position(), local.out_position())?
                    .with_endpoint_floors(local.in_floor(), local.out_floor())
                    .map(|next| {
                        next.with_curve_laws(local.curve_laws())
                            .with_new_ramp_defaults(local)
                    })
            })
        else {
            return;
        };
        if next != fade {
            self.enqueue(Request::Edit(Command::from(
                hex_project::ClipCommand::SetClipFadeEnvelope {
                    clip: clip_id,
                    fade: next,
                },
            )));
        }
    }

    pub(super) fn reset_selected_fades(&mut self) {
        if !fade_edit_admitted(
            self.persistence.opening_project,
            self.persistence.close_prompt_open,
            self.worker_requests_pending,
            self.pending_requests.len(),
        ) {
            self.report_fade_edit_blocked();
            return;
        }
        let Some((_, clip_id, _, duration, ..)) = self.detail_audio_clip_data() else {
            return;
        };
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let Some(clip) = state.project.clip(clip_id) else {
            return;
        };
        if !self.displayed_clip_active(clip_id, clip.active()) {
            self.error = Some("fade edits are disabled for muted clips".into());
            return;
        }
        let fade = clip.retained_fade();
        if fade.span() == duration
            && fade.offset() == 0
            && fade.fade_in() == 0
            && fade.fade_out() == 0
            && !fade.has_shape()
        {
            return;
        }
        if let Ok(fade) = ClipFade::neutral(duration) {
            self.enqueue(Request::Edit(Command::from(
                hex_project::ClipCommand::SetClipFadeEnvelope {
                    clip: clip_id,
                    fade,
                },
            )));
        }
    }

    fn report_fade_edit_blocked(&mut self) {
        if let Some(reason) = fade_edit_block_reason(
            self.persistence.opening_project,
            self.persistence.close_prompt_open,
            self.worker_requests_pending,
            self.pending_requests.len(),
        ) {
            self.status = reason.into();
        }
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod musical_tests;
