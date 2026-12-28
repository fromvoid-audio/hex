//! Background export worker thread and export destination/extent guards.
use crate::service::*;

/// A missing source still owns its path. Compare the directory when the
/// leaf is absent so a linked parent cannot bypass the original-media guard.
pub(crate) fn matches_reserved_paths<P: AsRef<Path>>(
    destination: &Path,
    sources: impl IntoIterator<Item = P>,
) -> bool {
    if destination.exists() {
        return hex_storage::matches_any_existing_file(destination, sources);
    }
    fn parent(path: &Path) -> &Path {
        path.parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
    }
    let Some(name) = destination.file_name() else {
        return false;
    };
    sources.into_iter().any(|source| {
        let source = source.as_ref();
        let Some(leaf) = source.file_name() else {
            return false;
        };
        // No file exists to query for case sensitivity. Reserve ASCII case
        // variants conservatively on typically case-insensitive platforms.
        let same_name = leaf == name
            || (cfg!(any(target_os = "macos", windows))
                && leaf
                    .as_encoded_bytes()
                    .eq_ignore_ascii_case(name.as_encoded_bytes()));
        same_name
            && (parent(source) == parent(destination)
                || hex_storage::same_existing_file(parent(source), parent(destination)))
    })
}

pub(crate) fn export_destination_is_original_media(
    project: &Project,
    destination: &Path,
    base: Option<&Path>,
) -> bool {
    use std::borrow::Cow;
    let sources = project.assets().map(|asset| {
        let source = asset.path();
        if source.is_absolute() {
            Cow::Borrowed(source)
        } else {
            Cow::Owned(base.unwrap_or(Path::new(".")).join(source))
        }
    });
    matches_reserved_paths(destination, sources)
}

pub(crate) fn latest_timeline_content_end(project: &Project) -> u64 {
    let audio_end = project
        .tracks()
        .iter()
        .flat_map(|track| track.clips())
        .filter_map(|clip| clip.start().checked_add(clip.duration()))
        .max()
        .unwrap_or(0);
    let frozen_end = project
        .tracks()
        .iter()
        .filter_map(|track| track.frozen())
        .filter_map(|frozen| frozen.start.checked_add(frozen.duration))
        .max()
        .unwrap_or(0);
    let midi_beats = project
        .tracks()
        .iter()
        .flat_map(|track| track.midi_clips())
        .filter_map(|clip| clip.start().raw().checked_add(clip.length().raw()))
        .map(hex_project::BeatTime::from_raw);
    let tempo = project.tempo_map();
    // Projection is monotonic. Keep the last representable endpoint if an
    // out-of-range beat cannot be converted.
    let midi_end = midi_beats
        .clone()
        .max()
        .and_then(|last| {
            tempo.beat_to_frame(last).ok().or_else(|| {
                midi_beats
                    .filter_map(|beat| tempo.beat_to_frame(beat).ok())
                    .max()
            })
        })
        .unwrap_or(0);
    let section_end = project
        .arrangement_sections()
        .iter()
        .rev()
        .find_map(|section| tempo.beat_to_frame(section.end()).ok())
        .unwrap_or(0);
    let locator_end = project
        .arrangement_locators()
        .last()
        .map_or(0, |locator| locator.frame());
    audio_end
        .max(frozen_end)
        .max(midi_end)
        .max(section_end)
        .max(locator_end)
}

/// Dependencies passed to [`run_export_worker_with_recovery`].
pub(crate) struct ExportWorkerConfig {
    pub(crate) work: Receiver<ExportWork>,
    pub(crate) events: SyncSender<ExportEvent>,
    pub(crate) exporter: Exporter,
    pub(crate) finished: SyncSender<u64>,
    pub(crate) shutdown: Arc<AtomicBool>,
    pub(crate) wake_hook: client::WakeHook,
    pub(crate) drain_signal: Arc<WakeSignal>,
    pub(crate) recovery: Option<Arc<crate::ExportRecoveryJournal>>,
    #[cfg(test)]
    pub(crate) test_hook: ExportTestHook,
}

#[cfg(test)]
pub(crate) fn run_export_worker(
    work: Receiver<ExportWork>,
    events: SyncSender<ExportEvent>,
    exporter: Exporter,
    finished: SyncSender<u64>,
    shutdown: Arc<AtomicBool>,
    wake_hook: client::WakeHook,
    #[cfg(test)] test_hook: ExportTestHook,
) {
    run_export_worker_with_recovery(ExportWorkerConfig {
        work,
        events,
        exporter,
        finished,
        shutdown,
        wake_hook,
        drain_signal: Arc::new(WakeSignal::default()),
        recovery: None,
        #[cfg(test)]
        test_hook,
    });
}

pub(crate) fn run_export_worker_with_recovery(config: ExportWorkerConfig) {
    let ExportWorkerConfig {
        work,
        events,
        exporter,
        finished,
        shutdown,
        wake_hook,
        drain_signal,
        recovery,
        #[cfg(test)]
        test_hook,
    } = config;
    while let Ok(work) = work.recv() {
        #[cfg(test)]
        if let Some(hook) = test_hook.lock().unwrap().take() {
            hook();
        }
        let (id, mut event) = {
            let ExportWork::Render(mut job) = work;
            let reserved_log = recovery
                .as_ref()
                .and_then(|journal| journal.path())
                .is_some_and(|path| matches_reserved_paths(&job.path, [path]));
            let result = if reserved_log {
                Err("export destination is recovery data; choose another path".into())
            } else if let Some(streamed) = job.streamed.take() {
                if job.sources.is_some() {
                    Err("export cannot combine streamed pages with private constructor source scopes".into())
                } else {
                    let controlled = job
                        .controlled
                        .take()
                        .unwrap_or_else(ControlledExport::whole_main);
                    (streamed.render)(&StreamedExportRequest {
                        foreign: std::cell::RefCell::new(
                            job.foreign
                                .as_deref_mut()
                                .map(|source| source as &mut dyn hex_export::ForeignBounceRenderer),
                        ),
                        source: &streamed.source,
                        prepared: &job.prepared,
                        resources: job.resources.as_ref(),
                        path: &job.path,
                        start: controlled.start,
                        frames: job.frames,
                        signal: &controlled.signal,
                        format: controlled.format,
                        control: &controlled.control,
                        publication: &controlled.publication,
                        options: controlled.options,
                    })
                }
            } else if let Some(foreign) = job.foreign.as_deref_mut() {
                let controlled = job
                    .controlled
                    .take()
                    .unwrap_or_else(ControlledExport::whole_main);
                let source_rate = job.prepared.arrangement().sample_rate();
                if let Err(err) = controlled.options.validate() {
                    Err(ExportFailure::from(err))
                } else if !controlled.options.is_identity(source_rate) {
                    Err(ExportFailure::from(hex_export::ExportError::Invalid(
                        "target sample-rate conversion and normalization are not yet supported for hosted vst3 export",
                    )))
                } else {
                    hex_export::render_prepared_with_foreign(
                        hex_export::ExportJobSpec {
                            path: &job.path,
                            revision: Arc::clone(&job.prepared),
                            resources: job.resources.as_ref(),
                            start: controlled.start,
                            frames: job.frames,
                            signal: controlled.signal,
                            format: controlled.format,
                            control: &controlled.control,
                            publication: &controlled.publication,
                        },
                        None,
                        foreign,
                    )
                    .map_err(ExportFailure::from)
                }
            } else if job.sources.is_some() && job.resources.is_some() {
                Err("export cannot combine private and ordinary source scopes".into())
            } else if let Some(resources) = job.resources.take() {
                if let Some(controlled) = job.controlled.take() {
                    hex_export::render_prepared_with_options(
                        hex_export::ExportJobSpec {
                            path: &job.path,
                            revision: job.prepared,
                            resources: Some(&resources),
                            start: controlled.start,
                            frames: job.frames,
                            signal: controlled.signal,
                            format: controlled.format,
                            control: &controlled.control,
                            publication: &controlled.publication,
                        },
                        controlled.options,
                        None,
                    )
                    .map_err(ExportFailure::from)
                } else {
                    hex_export::render_prepared_new_with_device_resources(
                        &job.path,
                        job.prepared,
                        &resources,
                        0,
                        job.frames,
                    )
                    .map_err(ExportFailure::from)
                }
            } else if let Some(sources) = job.sources.take() {
                let controlled = job
                    .controlled
                    .take()
                    .unwrap_or_else(ControlledExport::whole_main);
                let source_rate = job.prepared.arrangement().sample_rate();
                if let Err(err) = controlled.options.validate() {
                    Err(ExportFailure::from(err))
                } else if !controlled.options.is_identity(source_rate) {
                    Err(ExportFailure::from(hex_export::ExportError::Invalid(
                        "target sample-rate conversion and normalization are not yet supported for private sampler export",
                    )))
                } else {
                    hex_export::render_control_sampler_with_policy(
                        hex_export::ExportJobSpec {
                            path: &job.path,
                            revision: job.prepared,
                            resources: None,
                            start: controlled.start,
                            frames: job.frames,
                            signal: controlled.signal,
                            format: controlled.format,
                            control: &controlled.control,
                            publication: &controlled.publication,
                        },
                        sources,
                    )
                    .map_err(ExportFailure::from)
                }
            } else {
                // Every service request carries controlled parts; a bare job
                // renders as the automatic whole-project Main export.
                let controlled = job.controlled.unwrap_or_else(ControlledExport::whole_main);
                let source_rate = job.prepared.arrangement().sample_rate();
                if let Err(err) = controlled.options.validate() {
                    Err(ExportFailure::from(err))
                } else if !controlled.options.is_identity(source_rate) {
                    hex_export::render_prepared_with_options(
                        hex_export::ExportJobSpec {
                            path: &job.path,
                            revision: job.prepared,
                            resources: None,
                            start: controlled.start,
                            frames: job.frames,
                            signal: controlled.signal,
                            format: controlled.format,
                            control: &controlled.control,
                            publication: &controlled.publication,
                        },
                        controlled.options,
                        None,
                    )
                    .map_err(ExportFailure::from)
                } else {
                    exporter(
                        &job.path,
                        &job.prepared,
                        controlled.start,
                        job.frames,
                        controlled.signal,
                        controlled.format,
                        &controlled.control,
                        &controlled.publication,
                    )
                }
            };
            // All renderers converge here after publishing the chosen destination.
            // A copy failure must retain the successful report and recovery paths.
            let result = result.and_then(|report| {
                if let Some(copy) = job.project_copy
                    && let Err(error) = copy.store(&report.path)
                {
                    return Err(ExportFailure::notification_after_publication(
                        report,
                        &format!("project export copy or preview update failed · {error}"),
                    ));
                }
                Ok(report)
            });
            (
                job.job_id,
                ExportEvent {
                    revision: job.revision,
                    path: job.path,
                    result,
                },
            )
        }; // All renderer/runtime/job source handles have dropped before terminal.
        let terminal_delivered = finished.try_send(id).is_ok();
        if !terminal_delivered {
            let notification =
                "export finished but control custody notification failed; export worker stopped";
            event.result = Err(match event.result {
                Ok(report) => ExportFailure::notification_after_publication(report, notification),
                Err(mut error) => {
                    error.append_context(notification);
                    error
                }
            });
        }
        loop {
            let seq = drain_signal.snapshot();
            match events.try_send(event) {
                Ok(()) => {
                    wake_hook.wake();
                    break;
                }
                Err(TrySendError::Disconnected(undelivered)) => {
                    if let Some(journal) = &recovery {
                        journal.record_event(&undelivered);
                    }
                    return;
                }
                Err(TrySendError::Full(returned)) => {
                    if shutdown.load(Ordering::Acquire) {
                        if let Some(journal) = &recovery {
                            journal.record_event(&returned);
                        }
                        return;
                    }
                    event = returned;
                }
            }
            drain_signal.wait_since(seq, std::time::Duration::from_millis(5));
        }
        if !terminal_delivered {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latest_timeline_content_end_is_zero_for_empty_project() {
        let project = Project::new(48_000).expect("project");
        assert_eq!(latest_timeline_content_end(&project), 0);
    }

    #[test]
    fn latest_timeline_content_end_tracks_midi_and_section_beats_across_tempo_changes() {
        use hex_project::{BeatTime, Command, Created, Editor, Tempo, TempoPoint};
        let beat = |n| BeatTime::from_quarters(n).unwrap();
        let mut editor = Editor::new(Project::new(48000).unwrap(), 4).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "midi".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        editor
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: beat(2),
                length: beat(5),
            }))
            .unwrap();
        let mut snapshot = editor.project().snapshot();
        snapshot
            .tempo_points
            .push(TempoPoint::new(beat(3), Tempo::new(90_000_000).unwrap()));
        let mut editor = Editor::new(Project::from_snapshot(snapshot).unwrap(), 4).unwrap();
        for (start, end, latest) in [(0, 2, 7), (8, 12, 12)] {
            editor
                .execute(Command::from(
                    hex_project::SectionCommand::AddArrangementSection {
                        name: "section".into(),
                        color: hex_project::ElementColor::Blue,
                        start: beat(start),
                        end: beat(end),
                    },
                ))
                .unwrap();
            let project = editor.project();
            assert_eq!(
                latest_timeline_content_end(project),
                project.tempo_map().beat_to_frame(beat(latest)).unwrap()
            );
        }
    }

    #[test]
    fn latest_timeline_content_end_includes_frozen_track_tail() {
        let mut editor = hex_project::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let hex_project::Created::Track(track) = editor
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::AddTrack {
                    name: "frozen".into(),
                },
            ))
            .unwrap()
        else {
            panic!("track fixture");
        };
        editor
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::FreezeTrack {
                    track,
                    path: PathBuf::from("frozen.wav"),
                    start: 1_000,
                    duration: 4_500,
                    frames: 4_500,
                },
            ))
            .unwrap();
        assert_eq!(latest_timeline_content_end(editor.project()), 5_500);
    }
}
