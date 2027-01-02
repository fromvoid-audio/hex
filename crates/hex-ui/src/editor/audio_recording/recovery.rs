//! Copy explicitly incomplete takes out of a failed recording without
//! inserting partial lanes into the project or replacing existing audio.
use super::super::EditorView;
use gpui::Context;
use hex_audio::sample_recording::recovery::{self, InterruptedTake};
use std::collections::VecDeque;
use std::path::PathBuf;

#[derive(Default)]
pub(super) struct Recovery {
    scope: Option<(u64, Option<PathBuf>)>,
    epoch: u64,
    busy: bool,
    queue: VecDeque<InterruptedTake>,
}

impl EditorView {
    pub(in crate::editor) fn check_interrupted_takes(&mut self, cx: &mut Context<Self>) {
        let audio = &mut self.recording.audio;
        if audio.capture_active_on_audio() || self.state.is_none() {
            if audio.recovery.scope.take().is_some() {
                audio.recovery.epoch = audio.recovery.epoch.wrapping_add(1);
                audio.recovery.queue.clear();
                audio.recovery.busy = false;
            }
            return;
        }
        let document = self
            .state
            .as_ref()
            .and_then(|state| state.document_path.as_ref());
        if audio
            .recovery
            .scope
            .as_ref()
            .is_some_and(|(generation, path)| {
                self.project_generation == *generation && path.as_ref() == document
            })
        {
            return;
        }
        let document = document.cloned();
        let recovery = &mut audio.recovery;
        recovery.scope = Some((self.project_generation, document.clone()));
        recovery.epoch = recovery.epoch.wrapping_add(1);
        recovery.queue.clear();
        recovery.busy = false;
        let epoch = recovery.epoch;
        let found = cx.background_executor().spawn(async move {
            let Ok(root) = hex_session::service::sample_take_root(document.as_deref()) else {
                return Vec::new();
            };
            recovery::discover(&root)
        });
        cx.spawn(async move |this, cx| {
            let queue = found.await;
            let _ = this.update(cx, |view, cx| {
                let recovery = &mut view.recording.audio.recovery;
                if epoch == recovery.epoch && !queue.is_empty() {
                    recovery.queue = queue.into();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(in crate::editor) fn interrupted_take_status(&self) -> Option<(String, String)> {
        let recovery = &self.recording.audio.recovery;
        let take = recovery.queue.front()?;
        let source = if take.external {
            "interface"
        } else {
            "recorded output"
        };
        let track = take
            .track
            .map_or_else(|| source.to_string(), |id| format!("track {id}"));
        let scene = take
            .scene
            .map(|id| format!(" · scene {id}"))
            .unwrap_or_default();
        let start = take
            .anchor
            .map(|frame| format!(" · start {frame}"))
            .unwrap_or_default();
        let action = if recovery.busy { "saving" } else { "save" };
        let seconds = take.frames as f64 / f64::from(take.rate);
        let label = format!("{action} incomplete · {track}{scene} · {seconds:.2} s");
        let detail = format!(
            "Save a verified copy · {source}{start} · {} frames at {} Hz · {} remaining · {}",
            take.frames,
            take.rate,
            recovery.queue.len(),
            take.path.display()
        );
        Some((label, detail))
    }

    pub(in crate::editor) fn save_interrupted_take(&mut self, cx: &mut Context<Self>) {
        if self.persistence.automation_close_preflight.frozen() || self.update_preparing() {
            return;
        }
        let recovery = &mut self.recording.audio.recovery;
        let Some(take) = recovery.queue.front().cloned().filter(|_| !recovery.busy) else {
            return;
        };
        let Some(parent) = take.path.parent() else {
            return;
        };
        let name = format!(
            "incomplete-{}.wav",
            take.path.file_stem().unwrap_or_default().to_string_lossy()
        );
        let prompt = cx.prompt_for_new_path(parent, Some(&name));
        let epoch = recovery.epoch;
        recovery.busy = true;
        cx.spawn(async move |this, cx| {
            let result = prompt.await;
            let _ = this.update(cx, |view, cx| {
                let recovery = &mut view.recording.audio.recovery;
                if epoch != recovery.epoch {
                    return;
                }
                let destination = match result {
                    Ok(Ok(Some(path))) if !view.persistence.automation_close_preflight.frozen() => {
                        path
                    }
                    other => {
                        if let Ok(Err(error)) = other {
                            view.error = Some(error.to_string().into());
                        }
                        recovery.queue.rotate_left(1);
                        recovery.busy = false;
                        cx.notify();
                        return;
                    }
                };
                let task = cx
                    .background_executor()
                    .spawn(async move { take.save_copy(&destination).map(|()| destination) });
                cx.spawn(async move |this, cx| {
                    let result = task.await;
                    let _ = this.update(cx, |view, cx| {
                        let recovery = &mut view.recording.audio.recovery;
                        if recovery.epoch != epoch {
                            return;
                        }
                        recovery.busy = false;
                        match result {
                            Ok(path) => {
                                recovery.queue.pop_front();
                                view.status =
                                    format!("saved incomplete take · {}", path.display()).into();
                            }
                            Err(error) => {
                                view.error = Some(
                                    format!("could not save incomplete take · {error}").into(),
                                );
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            });
        })
        .detach();
    }
}
