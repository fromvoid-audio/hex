//! Captures belong to this editor session and survive output restarts. A
//! project edit during a render invalidates the request, never a finished loop.
use super::*;
use hex_engine::playback::{MetronomeLoop, MetronomeSound};
use hex_session::service::MetronomeScene;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};

#[derive(Default)]
pub(in crate::editor) struct SceneMetronome {
    pending: Option<Pending>,
    captured: Option<Capture>,
}

struct Capture {
    name: String,
    audio: MetronomeLoop,
    output: Option<u64>,
}

struct Pending {
    generation: u64,
    revision: u64,
    name: String,
    cancel: Arc<AtomicBool>,
    reply: mpsc::Receiver<Result<MetronomeLoop, String>>,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

impl SceneMetronome {
    pub(in crate::editor) fn pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn cancel(&mut self) {
        self.pending = None;
    }

    pub(super) fn custom_label(&self) -> Option<gpui::SharedString> {
        self.captured
            .as_ref()
            .map(|capture| format!("custom · {}", capture.name).into())
    }
}

impl EditorView {
    pub(in crate::editor) fn scene_metronome_item(
        &self,
        source: MetronomeScene,
        revision: u64,
    ) -> MenuItem<EditorContextAction> {
        MenuItem {
            label: "set scene as metronome",
            checked: false,
            swatch: None,
            action: EditorContextAction::SetSceneMetronome {
                generation: self.project_generation,
                revision,
                source,
            },
        }
    }

    pub(super) fn set_scene_metronome(
        &mut self,
        generation: u64,
        revision: u64,
        source: MetronomeScene,
    ) {
        let Some(state) = self
            .state
            .as_ref()
            .filter(|s| s.revision == revision && generation == self.project_generation)
        else {
            return;
        };
        let name = match source {
            MetronomeScene::Arrangement(id) => {
                state.project.arrangement_section(id).map(|s| s.name())
            }
            MetronomeScene::Console(id) => state
                .project
                .scenes()
                .iter()
                .find(|s| s.id() == id)
                .map(|s| s.name()),
        };
        let Some(name) = name else { return };
        self.audio_pub.scene_metronome.cancel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (reply, rx) = mpsc::sync_channel(1);
        if self
            .service
            .submit(Request::RenderMetronomeScene {
                project_generation: generation,
                revision,
                source,
                cancel: Arc::clone(&cancel),
                reply,
            })
            .is_err()
        {
            self.error = Some("cannot prepare metronome · project is busy".into());
            return;
        }
        self.audio_pub.scene_metronome.pending = Some(Pending {
            generation,
            revision,
            name: name.to_owned(),
            cancel,
            reply: rx,
        });
        self.status = format!("preparing metronome · {name}");
        self.wake_poll();
    }

    pub(in crate::editor) fn poll_scene_metronome(&mut self) -> bool {
        let scene = &mut self.audio_pub.scene_metronome;
        let output = self
            .audio
            .as_ref()
            .and_then(|a| a.control.output_identity());
        if let Some(capture) = &mut scene.captured
            && capture.output != output
            && let Some(audio) = self.audio.as_mut()
            && output.is_some()
            && audio
                .control
                .set_metronome_loop(capture.audio.clone())
                .is_ok()
        {
            capture.output = output;
        }
        let Some(pending) = &scene.pending else {
            return false;
        };
        let result = if pending.generation != self.project_generation
            || self
                .state
                .as_ref()
                .is_none_or(|s| s.revision != pending.revision)
        {
            Err("project changed · choose the metronome scene again".into())
        } else {
            match pending.reply.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => return false,
                Err(mpsc::TryRecvError::Disconnected) => Err("metronome render interrupted".into()),
            }
        };
        let name = pending.name.clone();
        scene.pending = None;
        let result = result.and_then(|sample| {
            if let Some(audio) = self.audio.as_mut()
                && output.is_some()
            {
                audio
                    .control
                    .set_metronome_loop(sample.clone())
                    .map_err(|e| e.to_string())?;
            }
            Ok(sample)
        });
        match result {
            Ok(audio) => {
                self.status = format!("metronome · {name}");
                scene.captured = Some(Capture {
                    name,
                    audio,
                    output,
                });
                self.audio_pub.metronome_settings.sound = MetronomeSound::Custom;
                self.sync_metronome_settings();
            }
            Err(error) => {
                self.status = "metronome unchanged".into();
                self.error = Some(error.into());
            }
        }
        true
    }
}
