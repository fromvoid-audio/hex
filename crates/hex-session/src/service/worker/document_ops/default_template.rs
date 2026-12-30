//! Default project template storage, reset, and worker request handling.
//!
//! The default template is stored as an ordinary `.hex` project folder under
//! `<app_support_dir>/templates/default/default.hex` so tracks, devices, VST3
//! plugin state, return/main chains, clips, collected samples, and schema
//! migrations reuse Hex's canonical project storage without a parallel format.

use super::*;
use std::fs;
use std::io;

const TEMPLATES_DIR: &str = "templates";
const DEFAULT_TEMPLATE_DIR: &str = "default";
const DEFAULT_TEMPLATE_FILE: &str = "default.hex";

/// Canonical default-template path inside an explicit app-support root.
pub(crate) fn path_in_app_support(app_support: &Path) -> PathBuf {
    app_support
        .join(TEMPLATES_DIR)
        .join(DEFAULT_TEMPLATE_DIR)
        .join(DEFAULT_TEMPLATE_FILE)
}

/// Canonical default-template path for the current user's application-support directory.
pub fn default_template_path() -> Result<PathBuf, String> {
    hex_preferences::app_support_dir().map(|base| path_in_app_support(&base))
}

/// Whether `path` currently points to a regular, non-symlink default template file
/// inside a real, non-symlink directory.
pub(crate) fn exists(path: &Path) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    let parent_ok = fs::symlink_metadata(parent)
        .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.is_dir());
    let file_ok = fs::symlink_metadata(path)
        .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.is_file());
    parent_ok && file_ok
}

fn ensure_real_directory(directory: &Path, label: &str) -> Result<(), String> {
    match fs::symlink_metadata(directory) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            return Err(format!("{label} must be a real directory"));
        }
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(hex_storage::text::lowercase_outside_verbatim(
                &error.to_string(),
            ));
        }
    }
    fs::create_dir_all(directory)
        .map_err(|error| hex_storage::text::lowercase_outside_verbatim(&error.to_string()))
}

/// Publish `project` atomically as the default template without binding the
/// caller's active document handle or clearing its dirty state.
pub(crate) fn save(
    template_path: &Path,
    project: Arc<Project>,
    recovery_path: Option<&Path>,
    cancellation: &RequestCancellation,
) -> Result<(), String> {
    let template_folder = template_path
        .parent()
        .ok_or_else(|| "default template directory is unavailable".to_owned())?;
    let templates_dir = template_folder
        .parent()
        .ok_or_else(|| "default template parent directory is unavailable".to_owned())?;
    let file_name = template_path
        .file_name()
        .ok_or_else(|| "default template filename is unavailable".to_owned())?;

    ensure_real_directory(templates_dir, "templates directory")?;

    let folder_exists = match fs::symlink_metadata(template_folder) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            return Err("default template folder must be a real directory".into());
        }
        Ok(_) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => {
            return Err(hex_storage::text::lowercase_outside_verbatim(
                &error.to_string(),
            ));
        }
    };

    let (_, commit) = if !folder_exists {
        // First save: let `project_save::publish_as` create a staged project
        // folder (`templates/default/` with `.hex-project` + `samples/`) and
        // publish `templates/default/default.hex` atomically.
        project_save::publish_as(
            templates_dir.join(file_name),
            false,
            project,
            None,
            recovery_path,
            cancellation,
        )?
    } else {
        let file_exists = match fs::symlink_metadata(template_path) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => {
                return Err("default template path must be a regular file".into());
            }
            Ok(_) => true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => {
                return Err(hex_storage::text::lowercase_outside_verbatim(
                    &error.to_string(),
                ));
            }
        };
        project_save::publish_as(
            template_path.to_path_buf(),
            file_exists,
            project,
            None,
            recovery_path,
            cancellation,
        )?
    };
    if let Some(error) = commit.error {
        return Err(error);
    }
    Ok(())
}

/// Remove the saved default template file (and its recovery sidecar, if any)
/// so future new projects start from Hex's built-in blank project.
/// Returns `Ok(true)` if a template was removed, `Ok(false)` if none existed.
pub(crate) fn reset(template_path: &Path) -> Result<bool, String> {
    let Some(parent) = template_path.parent() else {
        return Err("default template directory is unavailable".into());
    };
    match fs::symlink_metadata(parent) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            return Err("default template folder must be a real directory".into());
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(hex_storage::text::lowercase_outside_verbatim(
                &error.to_string(),
            ));
        }
        Ok(_) => {}
    }
    match fs::symlink_metadata(template_path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => {
            return Err("default template path must be a regular file".into());
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(hex_storage::text::lowercase_outside_verbatim(
                &error.to_string(),
            ));
        }
        Ok(_) => {}
    }
    fs::remove_file(template_path)
        .map_err(|error| hex_storage::text::lowercase_outside_verbatim(&error.to_string()))?;
    if let Ok(recovery) = hex_storage::recovery_path(template_path)
        && let Ok(meta) = fs::symlink_metadata(&recovery)
        && !meta.file_type().is_symlink()
        && meta.is_file()
    {
        let _ = fs::remove_file(&recovery);
    }
    Ok(true)
}

pub(super) fn handle(ctx: &mut WorkerDispatch<'_>, request: Request) -> ControlFlow<()> {
    match request {
        Request::SaveDefaultTemplate => {
            let Some(template_path) = ctx.worker.doc.default_template.clone() else {
                ctx.outcome.payload =
                    OutcomePayload::Document(DocumentOutcome::DefaultTemplate { exists: false });
                ctx.outcome.error = Some("default template location is unavailable".into());
                return ControlFlow::Continue(());
            };
            let save_cancellation = RequestCancellation::new(
                Arc::clone(&ctx.worker.doc.session.shutdown),
                Arc::clone(&ctx.worker.doc.document_intent),
                ctx.worker.doc.document_intent.load(Ordering::Acquire),
            );
            let save_context = hex_engine::AudioSourceContext {
                project_generation: ctx.worker.doc.project_generation,
                editor_revision: ctx.worker.doc.revision,
            };
            let result = plugin_state_save::project_for_save_with_capture(
                &ctx.worker.doc.session,
                ctx.worker.doc.media_base.as_deref(),
                save_context,
                &save_cancellation,
                ctx.worker.io.events.sampler_edit_audio(),
            )
            .and_then(|project| {
                save(
                    &template_path,
                    project,
                    ctx.worker.doc.recovery.as_deref(),
                    &save_cancellation,
                )
            });
            // Saving a template does not save the active open document, so
            // preserve any unsaved VST3 editor state on the current session.
            if let Some(audio) = ctx.worker.io.events.sampler_edit_audio() {
                audio.finish_plugin_state_save(save_context, false);
            }
            ctx.outcome.payload = OutcomePayload::Document(DocumentOutcome::DefaultTemplate {
                exists: exists(&template_path),
            });
            match result {
                Ok(()) => {
                    ctx.outcome.status = Some("default template saved".into());
                }
                Err(reason) => {
                    ctx.outcome.error = Some(reason);
                }
            }
            ControlFlow::Continue(())
        }
        Request::ResetDefaultTemplate => {
            let Some(template_path) = ctx.worker.doc.default_template.clone() else {
                ctx.outcome.payload =
                    OutcomePayload::Document(DocumentOutcome::DefaultTemplate { exists: false });
                ctx.outcome.error = Some("default template location is unavailable".into());
                return ControlFlow::Continue(());
            };
            let result = reset(&template_path);
            ctx.outcome.payload = OutcomePayload::Document(DocumentOutcome::DefaultTemplate {
                exists: exists(&template_path),
            });
            match result {
                Ok(true) => {
                    ctx.outcome.status = Some("default template reset to blank project".into());
                }
                Ok(false) => {
                    ctx.outcome.status = Some("no default template to reset".into());
                }
                Err(reason) => {
                    ctx.outcome.error = Some(reason);
                }
            }
            ControlFlow::Continue(())
        }
        _ => {
            ctx.outcome.error = Some("unexpected worker dispatch route".into());
            ControlFlow::Continue(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_devices::utility::{UTILITY_DEFINITION, parameter as utility_param};
    use hex_lattice_contract::{NativeDeviceMetadata, ParameterValue};
    use hex_project::{Command, Created, DeviceCommand, Tempo, TrackCommand};

    fn next_event(service: &Service) -> Event {
        service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .expect("worker event")
    }

    fn run_request(service: &Service, request: Request) -> Event {
        service.submit(request).expect("submit");
        loop {
            let event = next_event(service);
            if event.request_complete {
                return event;
            }
        }
    }

    fn scene_names(project: &Project) -> Vec<&str> {
        project.scenes().iter().map(|scene| scene.name()).collect()
    }

    #[test]
    fn template_scene_count_overrides_the_blank_project_scenes() {
        for count in [0, 1, 10] {
            let root = crate::test_temp::TempDir::new("template-scene-count");
            let template = path_in_app_support(root.path());
            let service =
                Service::with_default_template(48_000, 16, 1024, template.clone()).unwrap();
            assert!(next_event(&service).state.project.scenes().is_empty());
            let expected: Vec<_> = (1..=count).map(|n| format!("row {n}")).collect();
            for name in &expected {
                let added = run_request(
                    &service,
                    Request::Edit(Command::from(hex_project::ClipCommand::AddScene {
                        name: name.clone(),
                    })),
                );
                assert!(added.error.is_none(), "{:?}", added.error);
            }
            let saved = run_request(&service, Request::SaveDefaultTemplate);
            assert!(saved.error.is_none(), "{:?}", saved.error);

            let created = run_request(
                &service,
                Request::NewWithAudioMode {
                    mode: DocumentAudioMode::Resident,
                    reservation: None,
                },
            );
            assert!(created.error.is_none(), "{:?}", created.error);
            assert_eq!(scene_names(&created.state.project), expected);

            let restarted = Service::with_default_template(48_000, 16, 1024, template).unwrap();
            let boot = next_event(&restarted);
            assert!(boot.error.is_none(), "{:?}", boot.error);
            assert_eq!(scene_names(&boot.state.project), expected);
        }
    }

    #[test]
    fn document_saves_omit_removed_tracks_media_but_undo_restores_it() {
        let root = crate::test_temp::TempDir::new("unused-template-media");
        let template = path_in_app_support(root.path());
        let service = Service::with_default_template(48_000, 16, 1024, template.clone()).unwrap();
        next_event(&service);
        let run = |request| {
            let event = run_request(&service, request);
            assert!(event.error.is_none(), "{:?}", event.error);
            event
        };
        let source = root.path().join("removed.wav");
        let wav = crate::service::service_tests::wav_mono(&[8192; 64]);
        fs::write(&source, &wav).unwrap();
        let imported = run(Request::Import(source.clone()));
        let track = imported.state.project.tracks()[0].id();
        let song = root.path().join("song.hex");
        run(Request::SaveNew(song.clone()));
        assert_eq!(hex_storage::load(&song).unwrap().assets().count(), 1);
        let removed = run(Request::Edit(Command::from(TrackCommand::RemoveTrack(
            track,
        ))));
        let saved = run(Request::SaveDefaultTemplate);
        assert_eq!(saved.state.project, removed.state.project);
        assert!(saved.state.can_undo);
        assert_eq!(hex_storage::load(&template).unwrap().assets().count(), 0);
        run(Request::SaveCurrent);
        assert_eq!(hex_storage::load(&song).unwrap().assets().count(), 0);
        let copy = run(Request::SaveProjectAs {
            include_bpm: false,
            path: root.path().join("copy.hex"),
            extension_added: false,
        });
        let path = copy.state.document_path.as_ref().unwrap();
        assert_eq!(hex_storage::load(path).unwrap().assets().count(), 0);
        run(Request::Undo);
        run(Request::SaveCurrent);
        let restored = hex_storage::load(path).unwrap();
        assert_eq!(restored.track(track).unwrap().clips().len(), 1);
        assert_eq!(restored.assets().count(), 1);
        assert_eq!(fs::read(source).unwrap(), wav);
    }

    #[test]
    fn save_new_startup_overwrite_and_reset_default_template_roundtrip() {
        let root = crate::test_temp::TempDir::new("hex-default-template");
        let template_path = path_in_app_support(root.path());

        let mut service =
            Service::with_default_template(48_000, 16, 1024, template_path.clone()).unwrap();
        let initial = next_event(&service);
        assert_eq!(initial.default_template_exists, Some(false));
        assert!(initial.state.project.tracks().is_empty());

        // Author tracks, return track, tempo, and configured devices on track, return, and main.
        let _ = run_request(
            &service,
            Request::Edit(Command::from(TrackCommand::SetProjectTempo {
                tempo: Tempo::new(128_000_000).unwrap(),
            })),
        );
        let drums_ev = run_request(
            &service,
            Request::Edit(Command::from(TrackCommand::AddTrack {
                name: "drums".into(),
            })),
        );
        let Some(Created::Track(drums)) = drums_ev.created else {
            panic!("drums track");
        };
        let _ = run_request(
            &service,
            Request::Edit(Command::from(TrackCommand::AddTrack {
                name: "synth".into(),
            })),
        );
        let ret_ev = run_request(
            &service,
            Request::Edit(Command::from(TrackCommand::AddReturnTrack {
                name: "reverb bus".into(),
            })),
        );
        let Some(Created::ReturnTrack(reverb_bus)) = ret_ev.created else {
            panic!("return track");
        };

        let utility_state = UTILITY_DEFINITION
            .patch_parameter(
                &UTILITY_DEFINITION.default_state().unwrap(),
                utility_param::GAIN,
                ParameterValue::Float(0.5),
            )
            .unwrap();
        for cmd in [
            DeviceCommand::InsertDevice {
                track: drums,
                before: None,
                state: utility_state.clone(),
            },
            DeviceCommand::InsertReturnDevice {
                return_track: reverb_bus,
                before: None,
                state: utility_state.clone(),
            },
            DeviceCommand::InsertMainDevice {
                before: None,
                state: utility_state.clone(),
            },
        ] {
            let ev = run_request(&service, Request::Edit(Command::from(cmd)));
            assert!(ev.error.is_none(), "{:?}", ev.error);
        }

        // Save current project as default template without rebinding or clearing active dirty state.
        let saved = run_request(&service, Request::SaveDefaultTemplate);
        assert!(saved.error.is_none(), "{:?}", saved.error);
        assert_eq!(saved.status.as_deref(), Some("default template saved"));
        assert_eq!(saved.default_template_exists, Some(true));
        assert!(saved.state.document_path.is_none());
        assert!(saved.state.unsaved);
        assert!(exists(&template_path));

        let assert_template_contents = |state: &ViewState| {
            assert!(state.document_path.is_none());
            assert!(state.project.scenes().is_empty());
            assert!(!state.unsaved);
            assert!(!state.can_undo);
            assert!(!state.can_redo);
            assert_eq!(
                state.project.tempo_map().points()[0].tempo().micro_bpm(),
                128_000_000
            );
            let track_names: Vec<_> = state
                .project
                .tracks()
                .iter()
                .map(|track| track.name())
                .collect();
            assert_eq!(track_names, ["drums", "synth"]);
            assert_eq!(state.project.tracks()[0].devices().len(), 1);
            assert_eq!(
                state.project.tracks()[0].devices()[0].state(),
                &utility_state
            );
            assert_eq!(state.project.return_tracks().len(), 1);
            assert_eq!(state.project.return_tracks()[0].name(), "reverb bus");
            assert_eq!(state.project.return_tracks()[0].devices().len(), 1);
            assert_eq!(state.project.main_devices().len(), 1);
        };

        // New Project opens the default template cleanly.
        let new_ev = run_request(
            &service,
            Request::NewWithAudioMode {
                mode: DocumentAudioMode::Resident,
                reservation: None,
            },
        );
        assert!(new_ev.error.is_none(), "{:?}", new_ev.error);
        assert!(new_ev.project_replaced);
        assert_eq!(
            new_ev.status.as_deref(),
            Some("new project from default template")
        );
        assert_template_contents(&new_ev.state);
        service
            .shutdown(std::time::Duration::from_secs(2))
            .expect("shutdown first service");

        // Fresh startup also boots directly into the default template.
        let mut restarted =
            Service::with_default_template(48_000, 16, 1024, template_path.clone()).unwrap();
        let boot = next_event(&restarted);
        assert!(boot.error.is_none(), "{:?}", boot.error);
        assert_eq!(boot.default_template_exists, Some(true));
        assert_template_contents(&boot.state);

        // Overwrite existing template with a third track and confirm New Project sees it.
        let _ = run_request(
            &restarted,
            Request::Edit(Command::from(TrackCommand::AddTrack {
                name: "bass".into(),
            })),
        );
        let overwritten = run_request(&restarted, Request::SaveDefaultTemplate);
        assert!(overwritten.error.is_none(), "{:?}", overwritten.error);
        assert_eq!(overwritten.default_template_exists, Some(true));

        let reopened = run_request(
            &restarted,
            Request::NewWithAudioMode {
                mode: DocumentAudioMode::Resident,
                reservation: None,
            },
        );
        assert!(reopened.error.is_none(), "{:?}", reopened.error);
        assert_eq!(reopened.state.project.tracks().len(), 3);
        assert_eq!(reopened.state.project.tracks()[2].name(), "bass");

        // Reset removes the template and restores blank New Project behavior.
        let reset_ev = run_request(&restarted, Request::ResetDefaultTemplate);
        assert!(reset_ev.error.is_none(), "{:?}", reset_ev.error);
        assert_eq!(reset_ev.default_template_exists, Some(false));
        assert_eq!(
            reset_ev.status.as_deref(),
            Some("default template reset to blank project")
        );
        assert!(!exists(&template_path));

        let blank = run_request(
            &restarted,
            Request::NewWithAudioMode {
                mode: DocumentAudioMode::Resident,
                reservation: None,
            },
        );
        assert!(blank.error.is_none(), "{:?}", blank.error);
        assert!(!blank.state.unsaved);
        assert!(!blank.state.can_undo);
        assert_eq!(
            scene_names(&blank.state.project),
            ["scene 1", "scene 2", "scene 3", "scene 4", "scene 5"]
        );
        assert!(blank.state.project.tracks().is_empty());
        assert!(blank.state.project.return_tracks().is_empty());
        assert!(blank.state.project.main_devices().is_empty());
        restarted
            .shutdown(std::time::Duration::from_secs(2))
            .expect("shutdown restarted service");
    }

    #[test]
    fn malformed_default_template_is_preserved_and_falls_back_to_blank_project() {
        let root = crate::test_temp::TempDir::new("hex-malformed-template");
        let template_path = path_in_app_support(root.path());
        fs::create_dir_all(template_path.parent().unwrap()).unwrap();
        let corrupt = b"{not valid hex project json";
        fs::write(&template_path, corrupt).unwrap();

        let mut service =
            Service::with_default_template(48_000, 16, 1024, template_path.clone()).unwrap();
        let boot = next_event(&service);
        assert!(boot.state.project.tracks().is_empty());
        assert!(
            boot.error
                .as_deref()
                .is_some_and(|err| err.contains("could not load default template")),
            "expected template error on boot, got {:?}",
            boot.error
        );
        assert_eq!(fs::read(&template_path).unwrap(), corrupt);

        let new_ev = run_request(
            &service,
            Request::NewWithAudioMode {
                mode: DocumentAudioMode::Resident,
                reservation: None,
            },
        );
        assert!(new_ev.project_replaced);
        assert!(new_ev.state.project.tracks().is_empty());
        assert!(
            new_ev
                .error
                .as_deref()
                .is_some_and(|err| err.contains("could not load default template")),
            "expected template error on new project, got {:?}",
            new_ev.error
        );
        assert_eq!(fs::read(&template_path).unwrap(), corrupt);

        service
            .shutdown(std::time::Duration::from_secs(2))
            .expect("shutdown service");
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_default_template_is_refused_without_touching_target() {
        use std::os::unix::fs::symlink;

        let root = crate::test_temp::TempDir::new("hex-symlink-template");
        let target = root.path().join("outside.hex");
        fs::write(&target, b"keep-me").unwrap();
        let template_path = path_in_app_support(root.path());
        fs::create_dir_all(template_path.parent().unwrap()).unwrap();
        symlink(&target, &template_path).unwrap();

        assert!(!exists(&template_path));
        assert!(reset(&template_path).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"keep-me");
    }
}
