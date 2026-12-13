//! A stopped transport reference and a second pass of the same two seconds.
//! Snapshot audio is independent of subsequent project edits. Only the exact
//! output and preview generation we reserved may play or be cancelled here.
use super::{EditorMode, EditorView};
use crate::theme;
use gpui::{Context, Div, div, prelude::*, px};
use hex_engine::Audio;
use hex_project::DeviceId;
use hex_session::{
    matched_audition::{self, MatchedPasses},
    service::Request,
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};

type Reply<T> = mpsc::Receiver<Result<T, String>>;
enum Stage {
    Render(Reply<Audio>),
    Ready,
    Measure(Reply<MatchedPasses>),
    Playing { gain: [f64; 2], current: bool },
}
pub(super) struct Comparison {
    generation: u64,
    revision: u64,
    device: DeviceId,
    start: u64,
    rate: u32,
    output: u64,
    token: Option<u64>,
    cancel: Arc<AtomicBool>,
    reference: Option<Audio>,
    stage: Stage,
}
impl Drop for Comparison {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}
impl Comparison {
    pub(super) fn busy(&self) -> bool {
        !matches!(self.stage, Stage::Ready)
    }
    fn owns(&self, v: &EditorView) -> bool {
        v.audio.as_ref().is_some_and(|a| {
            a.sample_rate == self.rate
                && a.control.output_identity() == Some(self.output)
                && self.token.is_none_or(|t| {
                    a.control.preview_snapshot().is_some_and(|s| {
                        s.generation == t
                            && matches!(
                                s.phase,
                                hex_audio::sample_preview::Phase::Preparing
                                    | hex_audio::sample_preview::Phase::Playing
                            )
                    })
                })
        })
    }
    fn stop(&mut self, v: &mut EditorView) {
        if self.token.is_some()
            && self.owns(v)
            && let Some(a) = v.audio.as_mut()
        {
            a.control.preview_cancel();
        }
        self.token = None;
    }
    fn request(&mut self, v: &mut EditorView) -> Result<(), String> {
        let state = v.state.as_ref().ok_or("no project")?;
        if v.edit_pending() || v.device_gesture_pending() || v.audio_publication_pending() {
            return Err("wait for the edit to finish, then compare".into());
        }
        self.revision = state.revision;
        let end = self
            .start
            .checked_add(2 * u64::from(self.rate))
            .ok_or("invalid comparison range")?;
        let (reply, rx) = mpsc::sync_channel(1);
        v.service
            .submit(Request::PreviewArrangementRange {
                project_generation: self.generation,
                revision: self.revision,
                start: self.start,
                end,
                cancel: self.cancel.clone(),
                reply,
            })
            .map_err(|_| "comparison unavailable · try again")?;
        self.stage = Stage::Render(rx);
        v.wake_poll();
        Ok(())
    }
    fn update(&mut self, v: &mut EditorView, cx: &mut Context<EditorView>) -> Result<bool, String> {
        let revision = v.state.as_ref().ok_or("no project")?.revision;
        if revision != self.revision && !matches!(self.stage, Stage::Ready) {
            self.stop(v);
            if self.reference.is_none() {
                return Err("project changed during capture · try again".into());
            }
            self.stage = Stage::Ready;
            return Ok(true);
        }
        match &mut self.stage {
            Stage::Ready => return Ok(false),
            Stage::Render(rx) => {
                let Some(audio) = receive(rx)? else {
                    return Ok(false);
                };
                if let Some(reference) = self.reference.clone() {
                    let (tx, rx) = mpsc::sync_channel(1);
                    cx.background_executor()
                        .spawn(async move {
                            let _ = tx.send(matched_audition::compare(&reference, &audio));
                        })
                        .detach();
                    self.stage = Stage::Measure(rx);
                } else {
                    self.reference = Some(audio);
                    self.stage = Stage::Ready;
                }
            }
            Stage::Measure(rx) => {
                let Some(pair) = receive(rx)? else {
                    return Ok(false);
                };
                let token = self.token.ok_or("comparison expired")?;
                v.audio
                    .as_mut()
                    .ok_or("output unavailable")?
                    .control
                    .preview_publish_loop(token, pair.audio)
                    .map_err(|e| e.to_string())?;
                self.stage = Stage::Playing {
                    gain: pair.gain_db,
                    current: false,
                };
            }
            Stage::Playing { current, .. } => {
                let Some(s) = v.audio.as_ref().and_then(|a| a.control.preview_snapshot()) else {
                    return Ok(false);
                };
                let second = s.frames > 0 && s.frame >= s.frames / 2;
                return Ok(std::mem::replace(current, second) != second);
            }
        }
        Ok(true)
    }
}
fn receive<T>(rx: &Reply<T>) -> Result<Option<T>, String> {
    match rx.try_recv() {
        Ok(r) => r.map(Some),
        Err(mpsc::TryRecvError::Empty) => Ok(None),
        Err(mpsc::TryRecvError::Disconnected) => Err("comparison interrupted".into()),
    }
}

impl EditorView {
    fn comparison_allowed(&self) -> bool {
        self.mode == EditorMode::Arrangement
            && !self.any_recording_blocks_edits()
            && self
                .audio_status()
                .is_some_and(|s| !s.playing.load(Ordering::Acquire) && !self.desired_playing(false))
    }
    pub(super) fn exit_comparison(&mut self) -> bool {
        let Some(mut c) = self.matched.take() else {
            return false;
        };
        c.stop(self);
        true
    }
    pub(super) fn capture_reference(&mut self, device: DeviceId) -> Result<(), String> {
        if !self.comparison_allowed() {
            return Err("stop arrangement playback before capturing a reference".into());
        }
        self.exit_transition();
        self.exit_comparison();
        let state = self.state.as_ref().ok_or("no project")?;
        let rate = state.project.sample_rate();
        let output = self
            .audio
            .as_ref()
            .filter(|a| a.sample_rate == rate)
            .and_then(|a| a.control.output_identity())
            .ok_or("comparison needs output at project rate")?;
        let mut c = Comparison {
            generation: self.project_generation,
            revision: state.revision,
            device,
            start: self.playback_start_frame(),
            rate,
            output,
            token: None,
            cancel: Arc::new(AtomicBool::new(false)),
            reference: None,
            stage: Stage::Ready,
        };
        c.request(self)?;
        self.matched = Some(c);
        Ok(())
    }
    fn compare_current(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let Some(mut c) = self.matched.take() else {
            return Ok(());
        };
        if !matches!(c.stage, Stage::Ready)
            || !self.comparison_allowed()
            || !c.owns(self)
            || c.generation != self.project_generation
        {
            c.stop(self);
            return Err("comparison changed · capture again".into());
        }
        if let Err(e) = c.request(self) {
            self.matched = Some(c);
            return Err(e);
        }
        self.cancel_browser_sample_playback();
        let control = &mut self.audio.as_mut().ok_or("audio unavailable")?.control;
        c.token = Some(
            control
                .preview_set_gain(self.surfaces.browser.read(cx).state.audition_gain)
                .and_then(|()| control.preview_request())
                .map_err(|e| e.to_string())?,
        );
        self.matched = Some(c);
        Ok(())
    }
    pub(super) fn poll_comparison(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(mut c) = self.matched.take() else {
            return false;
        };
        if !self.comparison_allowed()
            || self.transition.is_some()
            || !c.owns(self)
            || self.project_generation != c.generation
            || !self.state.as_ref().is_some_and(|s| {
                s.project.sample_rate() == c.rate && s.project.device(c.device).is_some()
            })
        {
            c.stop(self);
            return true;
        }
        match c.update(self, cx) {
            Ok(changed) => {
                self.matched = Some(c);
                changed
            }
            Err(e) => {
                c.stop(self);
                self.error = Some(e.into());
                true
            }
        }
    }
    pub(super) fn comparison_control(&self, cx: &mut Context<Self>) -> Option<Div> {
        let c = self.matched.as_ref()?;
        let style = theme::action_style(theme::ActiveTheme::get(cx));
        let label = match &c.stage {
            Stage::Render(_) if c.reference.is_none() => "capturing reference".to_owned(),
            Stage::Ready => "reference ready".into(),
            Stage::Render(_) | Stage::Measure(_) => "matching loudness".into(),
            Stage::Playing { gain, current } => {
                let (name, db) = if *current {
                    ("current", gain[1])
                } else {
                    ("reference", gain[0])
                };
                format!("{name} · {db:+.1} db")
            }
        };
        let key = Arc::downgrade(&c.cancel);
        let close = key.clone();
        let active = theme::ActiveTheme::get(cx);
        Some(
            div()
                .absolute()
                .top(px(56.))
                .right(px(18.))
                .flex()
                .gap_2()
                .items_center()
                .px_2()
                .py_1()
                .bg(gpui::rgb(active.color(theme::PaletteRole::Raised)))
                .text_size(px(11.))
                .occlude()
                .child(theme::text(label))
                .when(matches!(c.stage, Stage::Ready), |row| {
                    row.child(
                        hex_widgets::action(theme::text("compare current"), style)
                            .id("compare-current")
                            .debug_selector(|| "compare-current".into())
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if v.matched.as_ref().is_some_and(|active| {
                                    key.ptr_eq(&Arc::downgrade(&active.cancel))
                                        && matches!(active.stage, Stage::Ready)
                                }) && let Err(e) = v.compare_current(cx)
                                {
                                    v.error = Some(e.into());
                                }
                                cx.notify();
                            })),
                    )
                })
                .child(
                    hex_widgets::action(theme::text("end · esc"), theme::action_style(active))
                        .id("end-comparison")
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if v.matched
                                .as_ref()
                                .is_some_and(|active| close.ptr_eq(&Arc::downgrade(&active.cancel)))
                            {
                                v.exit_comparison();
                                cx.notify();
                            }
                        })),
                ),
        )
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    use crate::editor::{
        external_audio_drop_ui_test::BatchFiles,
        worker_ui_fixture::{WorkerUiFixture, open_with_section_support},
    };
    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use hex_lattice_contract::{DeviceTypeId, ParameterId, ParameterValue};
    use hex_project::DeviceCommand;

    fn until(
        f: &mut WorkerUiFixture,
        cx: &mut VisualTestContext,
        done: impl Fn(&EditorView) -> bool,
    ) {
        let limit = crate::test_wait::hang_deadline();
        loop {
            f.backend.render(&mut [[0.; 2]; 256]).unwrap();
            cx.run_until_parked();
            if f.editor.update(cx, |v, cx| {
                if v.tick(cx) {
                    cx.notify();
                }
                assert!(v.error.is_none(), "{:?}", v.error);
                done(v)
            }) {
                cx.run_until_parked();
                return;
            }
            assert!(std::time::Instant::now() < limit);
            std::thread::yield_now();
        }
    }

    #[gpui::test]
    fn matched_bypass_preserves_history_and_releases_audio(cx: &mut TestAppContext) {
        cx.update(crate::editor::bind_editor_keys);
        let files = BatchFiles::new();
        let path = files.wav("reference.wav", 48000, 96000);
        let state =
            hex_engine::default_native_device_state(DeviceTypeId::from_static("hex.utility"))
                .unwrap();
        let state = hex_engine::patch_native_device_parameter(
            &state,
            ParameterId::from_static(1),
            ParameterValue::Float(0.25),
        )
        .unwrap();
        let mut f = open_with_section_support(
            cx,
            vec![
                DeviceCommand::InsertMainDevice {
                    before: None,
                    state,
                }
                .into(),
            ],
            false,
            true,
        );
        let mut visual = VisualTestContext::from_window(f.handle, cx);
        f.editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Import(path)))
        });
        until(&mut f, &mut visual, |v| {
            !v.edit_pending()
                && !v.audio_publication_pending()
                && !v.state.as_ref().unwrap().project.tracks().is_empty()
        });
        let (device, original) = f.editor.update_in(&mut visual, |v, w, _| {
            v.focus.focus(w);
            let original = v.state.as_ref().unwrap().project.clone();
            let device = original.main_devices()[0].id();
            v.capture_reference(device).unwrap();
            (device, original)
        });
        until(&mut f, &mut visual, |v| {
            v.matched
                .as_ref()
                .is_some_and(|c| matches!(c.stage, Stage::Ready))
        });
        f.editor.update(&mut visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().project, original);
            assert!(
                v.enqueue(Request::Edit(
                    DeviceCommand::SetDeviceBypass {
                        device,
                        bypassed: true
                    }
                    .into()
                ))
            );
        });
        until(&mut f, &mut visual, |v| {
            !v.edit_pending()
                && !v.audio_publication_pending()
                && v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .device(device)
                    .unwrap()
                    .bypassed()
        });
        let button = visual.debug_bounds("compare-current").unwrap();
        visual.simulate_click(button.center(), Modifiers::default());
        until(&mut f, &mut visual, |v| {
            v.matched
                .as_ref()
                .is_some_and(|c| matches!(c.stage, Stage::Playing { .. }))
        });
        f.editor.read_with(&visual, |v, _| {
            let Stage::Playing { gain, .. } = v.matched.as_ref().unwrap().stage else {
                panic!("comparison")
            };
            assert!((gain[1] - gain[0] + 12.0412).abs() < 0.1, "{gain:?}");
        });
        // The same samples reach the headless output in each half, after
        // the startup ramp, and the label follows the audio cursor.
        let mut block = [[0.; 2]; 256];
        for _ in 0..8 {
            f.backend.render(&mut block).unwrap();
        }
        let reference = block[128][0];
        assert!(reference.abs() > 0.0001);
        for _ in 0..375 {
            f.backend.render(&mut block).unwrap();
        }
        assert!((block[128][0] - reference).abs() < 0.0001);
        f.editor.update(&mut visual, |v, cx| {
            v.tick(cx);
            assert!(matches!(
                v.matched.as_ref().unwrap().stage,
                Stage::Playing { current: true, .. }
            ));
        });
        visual.simulate_keystrokes("escape");
        f.editor.update(&mut visual, |v, _| {
            assert!(v.matched.is_none());
            assert!(v.enqueue(Request::Undo));
        });
        until(&mut f, &mut visual, |v| {
            !v.edit_pending() && v.state.as_ref().unwrap().project == original
        });
        drop(visual);
        f.finish(cx);
    }
}
