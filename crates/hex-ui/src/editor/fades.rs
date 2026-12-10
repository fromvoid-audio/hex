//! Selected-clip fade edit helpers and bounded control-side admission.
use super::EditorView;
use hex_project::{ClipEdit, ClipFade, ClipFadeEdit, Command};
use hex_session::service::Request;

pub(super) use super::fade_calculation::fade_step_frames;
use super::fade_calculation::{adjusted_fades, fade_edit_admitted, fade_edit_block_reason};

impl EditorView {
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
        let Ok(local) = clip.visible_corner_fade(state.project.tempo_map()) else {
            return;
        };
        let step = fade_step_frames(state.project.sample_rate());
        let (current, opposite) = if fade_in {
            (local.fade_in(), local.fade_out())
        } else {
            (local.fade_out(), local.fade_in())
        };
        let Some((next, opposite)) = adjusted_fades(current, opposite, duration, step, increase)
        else {
            return;
        };
        let targets = self.multi_fade_targets(clip_id);
        let (next_fade_in, next_fade_out) = if fade_in {
            (next, opposite)
        } else {
            (opposite, next)
        };
        if !targets.is_empty() {
            let edit = if fade_in {
                ClipFadeEdit::FadeIn {
                    frames: next_fade_in.min(duration),
                }
            } else {
                ClipFadeEdit::FadeOut {
                    frames: next_fade_out.min(duration),
                }
            };
            if self.multi_fade_changes_any(&targets, edit) {
                self.enqueue(Request::Edit(Command::from(
                    hex_project::ClipCommand::EditClips {
                        clips: targets,
                        edit: ClipEdit::Fade(edit),
                    },
                )));
            }
            return;
        }
        let (fade_in, fade_out) = (next_fade_in, next_fade_out);
        if fade.offset() == 0
            && fade.span() == duration
            && fade.fade_in() == fade_in
            && fade.fade_out() == fade_out
        {
            return;
        }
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
        let targets = self.multi_fade_targets(clip_id);
        if !targets.is_empty() {
            if self.multi_fade_changes_any(&targets, ClipFadeEdit::ResetBoth) {
                self.enqueue(Request::Edit(Command::from(
                    hex_project::ClipCommand::EditClips {
                        clips: targets,
                        edit: ClipEdit::Fade(ClipFadeEdit::ResetBoth),
                    },
                )));
            }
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
