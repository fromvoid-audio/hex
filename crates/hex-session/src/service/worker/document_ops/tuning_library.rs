//! Tuning library slot directory resolution, legacy fallback, and worker request handler.

use super::*;

#[cfg(test)]
pub(crate) fn tuning_library_directory_from(home: &Path) -> PathBuf {
    hex_preferences::app_support_dir_from(home).join("scales")
}

/// Legacy macOS tuning preset location used prior to portable app-support paths.
/// Retained as a read-only fallback so existing presets remain visible and
/// loadable without mutating or migrating files on disk.
#[cfg(target_os = "macos")]
fn legacy_macos_tuning_library_directory_from(home: &Path) -> PathBuf {
    home.join("Library/Application Support/PORTALSURFER/hex/scales")
}

fn legacy_tuning_library_directory() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let home = recovery::user_home_directory()?;
        let legacy = legacy_macos_tuning_library_directory_from(&home);
        match std::fs::symlink_metadata(&legacy) {
            Ok(metadata) if !metadata.file_type().is_symlink() && metadata.is_dir() => Some(legacy),
            _ => None,
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

pub(crate) fn tuning_library_directory() -> Result<PathBuf, String> {
    hex_preferences::app_support_dir()
        .map(|base| base.join("scales"))
        .map_err(|_| "home directory is unavailable for tuning presets".to_owned())
}

pub(crate) struct TuningLibraryContext {
    pub(crate) request_generation: u64,
    pub(crate) request_revision: u64,
    pub(crate) operation_id: u64,
    pub(crate) current_generation: u64,
    pub(crate) current_revision: u64,
}

pub(crate) fn run_tuning_library_operation(
    session: &mut Session,
    context: TuningLibraryContext,
    operation: TuningLibraryOperation,
    apply: impl FnMut(&mut Session, Command) -> Result<Arc<PreparedRevision>, SessionError>,
) -> (TuningLibraryResult, Option<Arc<PreparedRevision>>) {
    match tuning_library_directory() {
        Ok(directory) => {
            let legacy = legacy_tuning_library_directory();
            run_tuning_library_operation_with_fallback(
                session,
                context,
                operation,
                &directory,
                legacy.as_deref(),
                apply,
            )
        }
        Err(reason) => (
            TuningLibraryResult {
                operation_id: context.operation_id,
                slots: Vec::new(),
                selected_slot: None,
                loaded_name: None,
                error: Some(reason),
            },
            None,
        ),
    }
}

#[cfg(test)]
pub(crate) fn run_tuning_library_operation_in(
    session: &mut Session,
    context: TuningLibraryContext,
    operation: TuningLibraryOperation,
    previous: Option<&Arc<PreparedRevision>>,
    directory: &Path,
) -> (TuningLibraryResult, Option<Arc<PreparedRevision>>) {
    run_tuning_library_operation_in_using(
        session,
        context,
        operation,
        directory,
        |session, command| {
            session
                .command_prepared_revision(command, previous.map(Arc::as_ref))
                .map(|(_, prepared)| prepared)
        },
    )
}

/// Library I/O selects a validated tuning; the caller owns its existing reserved graph transaction.
#[cfg(test)]
pub(crate) fn run_tuning_library_operation_in_using(
    session: &mut Session,
    context: TuningLibraryContext,
    operation: TuningLibraryOperation,
    directory: &Path,
    apply: impl FnMut(&mut Session, Command) -> Result<Arc<PreparedRevision>, SessionError>,
) -> (TuningLibraryResult, Option<Arc<PreparedRevision>>) {
    run_tuning_library_operation_with_fallback(session, context, operation, directory, None, apply)
}

fn load_tuning_slot_with_fallback(
    directory: &Path,
    legacy_directory: Option<&Path>,
    slot: usize,
) -> Result<hex_tuning::preset::Preset, String> {
    match hex_storage::tuning_library::load(directory, slot) {
        Ok(preset) => Ok(preset),
        Err(error) => {
            let canonical_slot = directory.join(format!("slot-{slot}.freqs"));
            let canonical_missing = matches!(
                std::fs::symlink_metadata(&canonical_slot),
                Err(io_error) if io_error.kind() == std::io::ErrorKind::NotFound
            );
            if canonical_missing
                && let Some(legacy) = legacy_directory
                && let Ok(preset) = hex_storage::tuning_library::load(legacy, slot)
            {
                return Ok(preset);
            }
            Err(error)
        }
    }
}

fn list_tuning_slots_with_fallback(
    directory: &Path,
    legacy_directory: Option<&Path>,
) -> Vec<hex_storage::tuning_library::Slot> {
    let mut slots = hex_storage::tuning_library::list(directory);
    if let Some(legacy) = legacy_directory {
        let legacy_slots = hex_storage::tuning_library::list(legacy);
        for (slot, legacy_slot) in slots.iter_mut().zip(legacy_slots) {
            if slot.name.is_none()
                && slot.error.is_none()
                && (legacy_slot.name.is_some() || legacy_slot.error.is_some())
            {
                *slot = legacy_slot;
            }
        }
    }
    slots
}

fn run_tuning_library_operation_with_fallback(
    session: &mut Session,
    context: TuningLibraryContext,
    operation: TuningLibraryOperation,
    directory: &Path,
    legacy_directory: Option<&Path>,
    mut apply: impl FnMut(&mut Session, Command) -> Result<Arc<PreparedRevision>, SessionError>,
) -> (TuningLibraryResult, Option<Arc<PreparedRevision>>) {
    let mut result = TuningLibraryResult {
        operation_id: context.operation_id,
        slots: Vec::new(),
        selected_slot: None,
        loaded_name: None,
        error: None,
    };
    let mut prepared = None;
    let operation_result = match operation {
        TuningLibraryOperation::Save { .. } | TuningLibraryOperation::Export { .. }
            if context.request_generation != context.current_generation
                || context.request_revision != context.current_revision =>
        {
            Err("tuning save or export belongs to a changed project revision".into())
        }
        TuningLibraryOperation::List => Ok(()),
        TuningLibraryOperation::Save { slot, name } => {
            result.selected_slot = Some(slot);
            hex_storage::tuning_library::save(
                directory,
                slot,
                &name,
                session.project().tuning().scale(),
            )
        }
        TuningLibraryOperation::Load { slot } => {
            result.selected_slot = Some(slot);
            if context.request_generation != context.current_generation
                || context.request_revision != context.current_revision
            {
                Err("tuning load belongs to a changed project revision".into())
            } else {
                match load_tuning_slot_with_fallback(directory, legacy_directory, slot) {
                    Ok(preset) => {
                        result.loaded_name = Some(preset.name);
                        match ProjectTuning::new(
                            session.project().tuning().enabled(),
                            preset.scale,
                            session.project().tuning().audition(),
                        ) {
                            Ok(tuning) if tuning == session.project().tuning() => Ok(()),
                            Ok(tuning) => match apply(
                                session,
                                Command::from(hex_project::TrackCommand::SetTuning(tuning)),
                            ) {
                                Ok(artifact) => {
                                    prepared = Some(artifact);
                                    Ok(())
                                }
                                Err(error) => Err(hex_storage::text::lowercase_outside_verbatim(
                                    &error.to_string(),
                                )),
                            },
                            Err(error) => Err(error.to_string()),
                        }
                    }
                    Err(error) => Err(error),
                }
            }
        }
        TuningLibraryOperation::Rename { slot, name } => {
            result.selected_slot = Some(slot);
            hex_storage::tuning_library::rename(directory, slot, &name)
        }
        TuningLibraryOperation::Duplicate { slot } => {
            match hex_storage::tuning_library::duplicate(directory, slot) {
                Ok(new_slot) => {
                    result.selected_slot = Some(new_slot);
                    Ok(())
                }
                Err(error) => Err(error),
            }
        }
        TuningLibraryOperation::Import { path } => {
            if context.request_generation != context.current_generation
                || context.request_revision != context.current_revision
            {
                Err("tuning import belongs to a changed project revision".into())
            } else {
                match hex_storage::tuning_library::read_file(&path) {
                    Ok(preset) => {
                        result.loaded_name = Some(preset.name);
                        match ProjectTuning::new(
                            session.project().tuning().enabled(),
                            preset.scale,
                            session.project().tuning().audition(),
                        ) {
                            Ok(tuning) if tuning == session.project().tuning() => Ok(()),
                            Ok(tuning) => match apply(
                                session,
                                Command::from(hex_project::TrackCommand::SetTuning(tuning)),
                            ) {
                                Ok(artifact) => {
                                    prepared = Some(artifact);
                                    Ok(())
                                }
                                Err(error) => Err(hex_storage::text::lowercase_outside_verbatim(
                                    &error.to_string(),
                                )),
                            },
                            Err(error) => Err(error.to_string()),
                        }
                    }
                    Err(error) => Err(error),
                }
            }
        }
        TuningLibraryOperation::Export { path, name } => hex_storage::tuning_library::export_file(
            &path,
            &name,
            session.project().tuning().scale(),
        ),
    };
    result.error = operation_result.err();
    result.slots = list_tuning_slots_with_fallback(directory, legacy_directory);
    (result, prepared)
}

pub(super) fn handle(ctx: &mut WorkerDispatch<'_>, request: Request) {
    match request {
        Request::TuningLibrary {
            project_generation: expected_generation,
            revision: expected_revision,
            operation_id,
            operation,
        } => {
            // A same-request gesture barrier may have committed the
            // tuning drag just before the captured library operation.
            // Accept its original revision only across that serialized
            // barrier commit; earlier queued project edits remain stale.
            let effective_revision = super::super::reconcile_barrier_revision(
                expected_revision,
                ctx.meta.revision_before_request,
                ctx.worker.doc.revision,
            );
            let (result, prepared) = run_tuning_library_operation(
                &mut ctx.worker.doc.session,
                TuningLibraryContext {
                    request_generation: expected_generation,
                    request_revision: effective_revision,
                    operation_id,
                    current_generation: ctx.worker.doc.project_generation,
                    current_revision: ctx.worker.doc.revision,
                },
                operation,
                |session, command| {
                    resident_audio::execute_command(
                        session,
                        command,
                        ctx.worker
                            .media
                            .compiled
                            .as_ref()
                            .map(|(_, artifact)| artifact.as_ref()),
                        hex_engine::AudioSourceContext {
                            project_generation: ctx.worker.doc.project_generation,
                            editor_revision: ctx.worker.doc.revision.saturating_add(1),
                        },
                        &mut ctx.worker.io.events,
                        &mut ctx.worker.media.resident_snapshot,
                        ctx.worker.io.export_lane.admission_with_resident_owners(
                            ctx.worker.media.compiled.as_ref().map(|(_, prepared)| {
                                hex_engine::native_device_resources::ControlSamplerSelection {
                                    sources: ctx.worker.media.current_sources.as_ref(),
                                    prepared: Some(prepared),
                                }
                            }),
                            ctx.worker.media.resident_seek.as_ref(),
                            ctx.worker.media.resident_preview.as_ref(),
                        ),
                    )
                    .map(|(_, prepared)| prepared)
                },
            );
            ctx.outcome.payload = OutcomePayload::Document(DocumentOutcome::TuningLibrary(result));
            if let Some(prepared) = prepared {
                ctx.worker.doc.unsaved = true;
                ctx.outcome.canonical.replacement_revision = Some(prepared);
            }
        }

        _ => {
            ctx.outcome.error = Some("unexpected worker dispatch route".into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tuning_library_directory_uses_portable_app_support_dir_without_portalsurfer() {
        let home = Path::new("/tmp/hex-home");
        let path = tuning_library_directory_from(home);
        assert_eq!(
            path,
            hex_preferences::app_support_dir_from(home).join("scales")
        );
        assert!(
            !path.to_string_lossy().contains("PORTALSURFER"),
            "canonical tuning directory must not embed personal PORTALSURFER segment: {path:?}"
        );
        if cfg!(windows) && std::env::var_os("USERPROFILE").is_some_and(|v| !v.is_empty()) {
            let resolved = tuning_library_directory()
                .expect("windows user profile resolves tuning library directory");
            assert!(resolved.ends_with("scales"));
        } else if let Ok(resolved) = tuning_library_directory() {
            assert!(resolved.ends_with("scales"));
        }
    }

    #[test]
    fn tuning_library_reads_legacy_fallback_without_writing_to_legacy_directory() {
        let root = crate::test_temp::TempDir::new("hex-tuning-fallback");
        let canonical = root.join("canonical");
        let legacy = root.join("legacy");
        std::fs::create_dir_all(&legacy).unwrap();

        let legacy_scale = hex_tuning::Scale::equal(12);
        hex_storage::tuning_library::save(&legacy, 1, "legacy-preset", legacy_scale).unwrap();

        let mut session = Session::new(48_000, 8, 1024).unwrap();
        let ctx = TuningLibraryContext {
            request_generation: 1,
            request_revision: 0,
            operation_id: 1,
            current_generation: 1,
            current_revision: 0,
        };
        let (listed, _) = run_tuning_library_operation_with_fallback(
            &mut session,
            ctx,
            TuningLibraryOperation::List,
            &canonical,
            Some(&legacy),
            |session, cmd| session.command_prepared_revision(cmd, None).map(|(_, p)| p),
        );
        assert!(listed.error.is_none());
        assert_eq!(listed.slots[0].name.as_deref(), Some("legacy-preset"));

        let (loaded, _) = run_tuning_library_operation_with_fallback(
            &mut session,
            TuningLibraryContext {
                request_generation: 1,
                request_revision: 0,
                operation_id: 2,
                current_generation: 1,
                current_revision: 0,
            },
            TuningLibraryOperation::Load { slot: 1 },
            &canonical,
            Some(&legacy),
            |session, cmd| session.command_prepared_revision(cmd, None).map(|(_, p)| p),
        );
        assert!(loaded.error.is_none());
        assert_eq!(loaded.loaded_name.as_deref(), Some("legacy-preset"));

        let (saved, _) = run_tuning_library_operation_with_fallback(
            &mut session,
            TuningLibraryContext {
                request_generation: 1,
                request_revision: 0,
                operation_id: 3,
                current_generation: 1,
                current_revision: 0,
            },
            TuningLibraryOperation::Save {
                slot: 2,
                name: "canonical-preset".to_owned(),
            },
            &canonical,
            Some(&legacy),
            |session, cmd| session.command_prepared_revision(cmd, None).map(|(_, p)| p),
        );
        assert!(saved.error.is_none());
        assert!(canonical.join("slot-2.freqs").is_file());
        assert!(!legacy.join("slot-2.freqs").exists());
        assert_eq!(saved.slots[0].name.as_deref(), Some("legacy-preset"));
        assert_eq!(saved.slots[1].name.as_deref(), Some("canonical-preset"));
    }
}
