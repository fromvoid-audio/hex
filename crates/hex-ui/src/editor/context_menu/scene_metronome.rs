//! Captures travel with the project and survive output restarts. A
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
    saved: hex_project::SceneMetronome,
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

    pub(in crate::editor) fn installed_on(&self, output: u64) -> bool {
        self.captured
            .as_ref()
            .is_some_and(|capture| capture.output == Some(output))
    }

    pub(super) fn cancel(&mut self) {
        self.pending = None;
    }

    pub(super) fn custom_label(&self) -> Option<gpui::SharedString> {
        self.captured
            .as_ref()
            .map(|capture| format!("custom · {}", capture.saved.name()).into())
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

    pub(in crate::editor) fn restore_scene_metronome(&mut self) {
        self.audio_pub.scene_metronome = SceneMetronome::default();
        let settings = self
            .state
            .as_ref()
            .map(|state| state.project.metronome_settings())
            .unwrap_or_default();
        self.interaction.metronome_pattern = Default::default();
        if let MetronomeSound::Pattern(pattern) = settings.sound {
            self.interaction.metronome_pattern.last_applied = pattern;
        }
        self.audio_pub.metronome_settings = settings;
        if let Some(saved) = self
            .state
            .as_ref()
            .and_then(|state| state.project.scene_metronome())
        {
            match MetronomeLoop::from_print(Arc::clone(saved.print())) {
                Ok(audio) => {
                    self.audio_pub.scene_metronome.captured = Some(Capture {
                        saved: saved.clone(),
                        audio,
                        output: None,
                    });
                }
                Err(error) => {
                    if saved.selected() {
                        self.audio_pub.metronome_settings.sound = MetronomeSound::Wood;
                    }
                    self.error = Some(error.to_string().into());
                }
            }
        }
        self.install_scene_metronome();
    }

    pub(super) fn choose_metronome_sound(&mut self, sound: MetronomeSound) {
        if self.audio_pub.scene_metronome.pending() {
            self.audio_pub.scene_metronome.cancel();
            self.status = "metronome capture cancelled".into();
        }
        let selected = sound == MetronomeSound::Custom;
        if selected && self.audio_pub.scene_metronome.captured.is_none() {
            return;
        }
        let mut settings = self.audio_pub.metronome_settings;
        settings.sound = sound;
        if !self.save_metronome_settings(settings) {
            return;
        }
        if let Some(capture) = &mut self.audio_pub.scene_metronome.captured {
            capture.saved = capture.saved.with_selected(selected);
        }
        self.audio_pub.metronome_settings = settings;
        self.sync_metronome_settings();
    }

    pub(super) fn save_metronome_settings(
        &mut self,
        settings: hex_project::MetronomeSettings,
    ) -> bool {
        self.enqueue(Request::SetMetronomeSettings {
            project_generation: self.project_generation,
            settings,
        })
    }

    // Retry a busy output on later ticks. Never publish Custom for a previous
    // document's loop while this one is waiting for its audio handoff.
    fn install_scene_metronome(&mut self) {
        if let Some(capture) = &mut self.audio_pub.scene_metronome.captured
            && let Some(audio) = self.audio.as_mut()
            && let Some(output) = audio.control.output_identity()
            && capture.output != Some(output)
            && audio
                .control
                .set_metronome_loop(capture.audio.clone())
                .is_ok()
        {
            capture.output = Some(output);
        }
        self.sync_metronome_settings();
    }

    pub(in crate::editor) fn poll_scene_metronome(&mut self) -> bool {
        if let Some(output) = self
            .audio
            .as_ref()
            .and_then(|a| a.control.output_identity())
            && self.audio_pub.scene_metronome.captured.is_some()
            && !self.audio_pub.scene_metronome.installed_on(output)
        {
            self.install_scene_metronome();
        }
        let scene = &mut self.audio_pub.scene_metronome;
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
        let result = result.and_then(|audio| {
            let saved = hex_project::SceneMetronome::new(&name, Arc::clone(audio.print()), true)
                .map_err(|error| error.to_string())?;
            Ok(Capture {
                saved,
                audio,
                output: None,
            })
        });
        match result {
            Ok(capture) => {
                if !self.enqueue(Request::SetSceneMetronome {
                    project_generation: self.project_generation,
                    scene: capture.saved.clone(),
                }) {
                    self.status = "metronome unchanged".into();
                    return true;
                }
                self.status = format!("metronome · {name}");
                self.audio_pub.scene_metronome.captured = Some(capture);
                self.audio_pub.metronome_settings.sound = MetronomeSound::Custom;
                self.install_scene_metronome();
            }
            Err(error) => {
                self.status = "metronome unchanged".into();
                self.error = Some(error.into());
            }
        }
        true
    }
}
