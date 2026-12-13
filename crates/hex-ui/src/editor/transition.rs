//! A revision-bound listening pass over both sides of one Arrangement join.
//! The regular section gestures remain available. No transport loop edits.
use super::{EditorMode, EditorView, viewport::Viewport};
use crate::theme;
use gpui::{Context, Div, prelude::*, px};
use hex_project::{Project, SectionId};
use hex_session::service::Request;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Pair(SectionId, SectionId);
impl Pair {
    fn range(self, p: &Project) -> Option<Viewport> {
        let pair = p
            .arrangement_sections()
            .windows(2)
            .find(|s| s[0].id() == self.0 && s[1].id() == self.1)?;
        let frame = |beat| p.tempo_map().beat_to_frame(beat).ok();
        let second = u64::from(p.sample_rate()).min(192_000);
        let start = frame(pair[0].end())?
            .saturating_sub(second)
            .max(frame(pair[0].start())?);
        let end = frame(pair[1].start())?
            .saturating_add(second)
            .min(frame(pair[1].end())?);
        let length = end.checked_sub(start)?;
        (length > 0 && length <= second * 4).then_some(Viewport { start, length })
    }
}
pub(super) struct Focus {
    pair: Pair,
    generation: u64,
    revision: u64,
    prior: Option<Viewport>,
    range: Viewport,
    output: u64,
    token: u64,
    cancel: Arc<AtomicBool>,
    reply: Option<mpsc::Receiver<Result<hex_engine::Audio, String>>>,
}
impl Drop for Focus {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}
impl Focus {
    fn owns(&self, v: &EditorView) -> bool {
        v.audio.as_ref().is_some_and(|a| {
            a.control.output_identity() == Some(self.output)
                && a.control.preview_snapshot().is_some_and(|s| {
                    s.generation == self.token
                        && matches!(
                            s.phase,
                            hex_audio::sample_preview::Phase::Preparing
                                | hex_audio::sample_preview::Phase::Playing
                        )
                })
        })
    }
}
impl EditorView {
    fn transition_allowed(&self) -> bool {
        self.mode == EditorMode::Arrangement
            && !self.any_recording_blocks_edits()
            && self
                .audio_status()
                .is_some_and(|status| !self.desired_playing(status.playing.load(Ordering::Acquire)))
    }
    pub(super) fn exit_transition(&mut self) -> bool {
        let Some(focus) = self.transition.take() else {
            return false;
        };
        if focus.owns(self)
            && let Some(audio) = self.audio.as_mut()
        {
            audio.control.preview_cancel();
        }
        if focus.generation == self.project_generation {
            if let Some(prior) = focus.prior {
                self.install_arranger_navigation(prior);
            } else {
                self.clear_retained_navigation();
                self.viewport = None;
            }
        }
        true
    }
    pub(super) fn start_transition(
        &mut self,
        left: SectionId,
        right: SectionId,
        cx: &mut Context<Self>,
    ) {
        self.exit_transition();
        if !self.transition_allowed() {
            self.error =
                Some("stop transport and recording before auditioning a transition".into());
            return;
        }
        let pair = Pair(left, right);
        if let Err(e) = self.prepare_transition(pair, self.viewport, cx) {
            self.error = Some(e.into());
        }
    }
    fn prepare_transition(
        &mut self,
        pair: Pair,
        prior: Option<Viewport>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let state = self.state.as_ref().ok_or("no project")?;
        let revision = state.revision;
        let range = pair
            .range(&state.project)
            .ok_or("scenes are no longer adjacent or too far apart")?;
        let end = range.end().ok_or("invalid transition")?;
        let rate = state.project.sample_rate();
        let output = self
            .audio
            .as_ref()
            .filter(|a| a.sample_rate == rate)
            .and_then(|a| a.control.output_identity())
            .ok_or("transition needs audio output at project rate")?;
        self.cancel_browser_sample_playback();
        let audio = self.audio.as_mut().ok_or("audio unavailable")?;
        let token = audio
            .control
            .preview_set_gain(self.surfaces.browser.read(cx).state.audition_gain)
            .and_then(|()| audio.control.preview_request())
            .map_err(|e| e.to_string())?;
        let cancel = Arc::new(AtomicBool::new(false));
        let (reply, rx) = mpsc::sync_channel(1);
        let generation = self.project_generation;
        if self
            .service
            .submit(Request::PreviewArrangementRange {
                project_generation: generation,
                revision,
                start: range.start,
                end,
                cancel: Arc::clone(&cancel),
                reply,
            })
            .is_err()
        {
            audio.control.preview_cancel();
            return Err("audition unavailable · retry when the editor is ready".into());
        }
        self.transition = Some(Focus {
            pair,
            generation,
            revision,
            prior,
            range,
            output,
            token,
            cancel,
            reply: Some(rx),
        });
        self.install_arranger_navigation(range);
        self.wake_poll();
        Ok(())
    }
    pub(super) fn poll_transition(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(focus) = &self.transition else {
            return false;
        };
        if !focus.owns(self)
            || focus.generation != self.project_generation
            || !self.transition_allowed()
            || self.state.is_none()
        {
            return self.exit_transition();
        }
        if self
            .state
            .as_ref()
            .is_some_and(|s| s.revision != focus.revision)
        {
            let (pair, prior) = (focus.pair, focus.prior);
            self.exit_transition();
            if let Err(e) = self.prepare_transition(pair, prior, cx) {
                self.error = Some(e.into());
            }
            return true;
        }
        let Some(reply) = &focus.reply else {
            return false;
        };
        let result = match reply.try_recv() {
            Ok(pcm) => pcm,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => {
                Err("transition preparation interrupted".into())
            }
        };
        let result = result.and_then(|pcm| {
            if pcm.frames().len() as u64 != focus.range.length {
                return Err("transition length changed".into());
            }
            self.audio
                .as_mut()
                .ok_or("audio unavailable")?
                .control
                .preview_publish_loop(focus.token, pcm)
                .map_err(|e| e.to_string())
        });
        if let Err(e) = result {
            self.exit_transition();
            self.error = Some(e.into());
        } else if let Some(focus) = self.transition.as_mut() {
            focus.reply = None;
        }
        true
    }
    pub(super) fn transition_control(&self, cx: &mut Context<Self>) -> Option<gpui::Stateful<Div>> {
        let active = self.transition.as_ref()?;
        let label = if active.reply.is_some() {
            "preparing transition · cancel"
        } else {
            "end transition · esc"
        };
        let key = (active.output, active.token);
        Some(
            hex_widgets::action(
                theme::text(label),
                theme::action_style(theme::ActiveTheme::get(cx)),
            )
            .id("end-transition")
            .debug_selector(|| "end-transition".into())
            .absolute()
            .top(px(56.))
            .right(px(18.))
            .px_2()
            .py_1()
            .on_click(cx.listener(move |v, _, _, cx| {
                if v.transition
                    .as_ref()
                    .is_some_and(|f| (f.output, f.token) == key)
                {
                    v.exit_transition();
                    cx.notify();
                }
            })),
        )
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    use crate::editor::worker_ui_fixture::{WorkerUiFixture, open_with_section_support};
    use gpui::{TestAppContext, VisualTestContext};
    use hex_project::{BeatTime, Command, ElementColor, SectionCommand, TrackCommand};

    fn await_loop(f: &mut WorkerUiFixture, cx: &mut VisualTestContext, revision: u64) {
        let deadline = crate::test_wait::hang_deadline();
        loop {
            f.backend.render(&mut [[0.; 2]; 64]).unwrap();
            if f.editor.update(cx, |v, cx| {
                if v.tick(cx) {
                    cx.notify();
                }
                assert!(v.error.is_none(), "{:?}", v.error);
                v.transition
                    .as_ref()
                    .is_some_and(|s| s.revision == revision && s.reply.is_none())
                    && v.audio
                        .as_ref()
                        .unwrap()
                        .control
                        .preview_snapshot()
                        .unwrap()
                        .phase
                        == hex_audio::sample_preview::Phase::Playing
            }) {
                return;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
    }
    #[gpui::test]
    fn changing_the_join_retargets_and_escape_restores_the_prior_view(cx: &mut TestAppContext) {
        cx.update(crate::editor::bind_editor_keys);
        let at = |q| BeatTime::from_quarters(q).unwrap();
        let scene = |q| {
            Command::from(SectionCommand::AddArrangementSection {
                name: format!("part {q}"),
                color: ElementColor::Blue,
                start: at(q),
                end: at(q + 4),
            })
        };
        let mut f = open_with_section_support(
            cx,
            vec![
                TrackCommand::AddTrack {
                    name: "track".into(),
                }
                .into(),
                scene(0),
                scene(4),
                TrackCommand::SetLoopRegion {
                    start: 0,
                    end: 2048,
                    enabled: true,
                }
                .into(),
            ],
            false,
            true,
        );
        let mut visual = VisualTestContext::from_window(f.handle, cx);
        let prior = Viewport {
            start: 200,
            length: 76800,
        };
        let (left, right, revision, saved_loop) =
            f.editor.update_in(&mut visual, |v, window, cx| {
                v.install_arranger_navigation(prior);
                let state = v.state.as_ref().unwrap();
                let sections = state.project.arrangement_sections();
                let data = (
                    sections[0].id(),
                    sections[1].id(),
                    state.revision,
                    state.project.loop_region(),
                );
                v.section_menu(data.0, window.mouse_position(), window, cx);
                let menu = v.interaction.context_menu.take().unwrap();
                let item = menu
                    .items
                    .iter()
                    .find(|i| i.label == "audition transition to next scene")
                    .unwrap();
                let crate::editor::context_menu::EditorContextAction::Section(action) =
                    &item.action
                else {
                    panic!("expected transition")
                };
                v.section_menu_action(action.clone(), window, cx);
                cx.notify();
                data
            });
        await_loop(&mut f, &mut visual, revision);
        visual.run_until_parked();
        assert!(visual.debug_bounds("end-transition").is_some());
        let first = f.editor.update(&mut visual, |v, _| {
            let first = v.viewport.unwrap();
            assert_ne!(first, prior);
            assert!(
                v.enqueue(Request::EditArrangementSection {
                    project_generation: v.project_generation,
                    revision,
                    command: SectionCommand::ResizeArrangementSectionBoundary {
                        left,
                        right,
                        boundary: at(5),
                        marker_only: true
                    }
                    .into()
                })
            );
            first
        });
        await_loop(&mut f, &mut visual, revision + 1);
        f.editor
            .read_with(&visual, |v, _| assert_ne!(v.viewport, Some(first)));
        visual.simulate_keystrokes("escape");
        f.editor.read_with(&visual, |v, _| {
            assert!(v.transition.is_none());
            assert_eq!(v.viewport, Some(prior));
            let p = &v.state.as_ref().unwrap().project;
            assert_eq!(p.loop_region(), saved_loop);
            assert_eq!(p.arrangement_section(left).unwrap().end(), at(5));
        });
        // A later browser audition must survive teardown of the old focus.
        f.editor.update(&mut visual, |v, cx| {
            v.start_transition(left, right, cx);
            assert!(v.transition.is_some());
            let replacement = v.audio.as_mut().unwrap().control.preview_request().unwrap();
            assert!(v.poll_transition(cx));
            assert!(v.transition.is_none());
            assert_eq!(
                v.audio
                    .as_ref()
                    .unwrap()
                    .control
                    .preview_snapshot()
                    .unwrap()
                    .generation,
                replacement
            );
        });
        f.finish(cx);
    }
}
