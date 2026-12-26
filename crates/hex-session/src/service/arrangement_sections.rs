//! Revision-bound structural intent and the existing canonical resident transition.
//! The short, bounded native handshake runs only on the control worker. It never
//! waits for UI delivery, and priority Stop remains on the native command path.
use super::diagnostics::SectionPhases;
use super::*;
use std::time::{Duration, Instant};

pub(super) fn is_command(command: &Command) -> bool {
    use hex_project::SectionCommand;
    matches!(
        command.as_section(),
        Some(
            SectionCommand::AddArrangementSection { .. }
                | SectionCommand::CopyConsoleSceneToArrangement { .. }
                | SectionCommand::PlaceLinkedScene { .. }
                | SectionCommand::UnlinkSectionScene(_)
                | SectionCommand::SetArrangementSectionRange { .. }
                | SectionCommand::MoveArrangementSectionMarker { .. }
                | SectionCommand::ResizeArrangementSectionMarker { .. }
                | SectionCommand::RenameArrangementSection { .. }
                | SectionCommand::SetArrangementSectionColor { .. }
                | SectionCommand::RemoveArrangementSection(_)
                | SectionCommand::ReorderSectionBefore { .. }
                | SectionCommand::ReorderSectionAfter { .. }
                | SectionCommand::ResizeArrangementSection { .. }
                | SectionCommand::ResizeArrangementSectionEdge { .. }
                | SectionCommand::ResizeArrangementSectionBoundary { .. }
                | SectionCommand::DeleteArrangementSection(_)
                | SectionCommand::DeleteArrangementTime { .. }
                | SectionCommand::DuplicateArrangementSection(_)
                | SectionCommand::DuplicateArrangementTime { .. }
                | SectionCommand::InsertArrangementTime { .. }
                | SectionCommand::DuplicateArrangementSectionAt { .. }
                | SectionCommand::AppendArrangementSectionCopy { .. }
                | SectionCommand::MoveArrangementSectionBeyondEnd { .. }
                | SectionCommand::ReplaceArrangementSection { .. }
                | SectionCommand::PasteArrangementSection { .. }
                | SectionCommand::SplitArrangementSection { .. }
                | SectionCommand::EditSceneTime(_)
                | SectionCommand::MergeArrangementSections(_)
        )
    )
}
pub(super) fn command(
    session: &mut Session,
    command: Command,
    previous: Option<&PreparedRevision>,
    context: hex_engine::AudioSourceContext,
    events: &mut WorkerEvents,
    resident: &mut Option<resident_audio::Snapshot>,
    admission: sampler_export::Admission<'_>,
) -> Result<(Created, Arc<PreparedRevision>), SessionError> {
    let structural = command.requires_section_publication();
    let no_op = match command.as_section() {
        Some(hex_project::SectionCommand::ReorderSectionBefore { section, before }) => session
            .project()
            .preview_section_reorder(*section, *before)?
            .is_noop(),
        Some(hex_project::SectionCommand::ReorderSectionAfter { section, after }) => session
            .project()
            .preview_section_reorder_after(*section, *after)?
            .is_noop(),
        _ => false,
    };
    let ordinary =
        session.uses_ordinary_worker_publication_for_command(&command) || resident.is_some();
    if no_op {
        if events.resident_publication_enabled()
            && ordinary
            && let Some(current) = resident.as_ref()
        {
            return session.section_noop_revision(command, current);
        }
        return session.command_prepared_revision(command, previous);
    }
    let linked_rename = matches!(command.as_section(), Some(hex_project::SectionCommand::RenameArrangementSection { section, .. }) if session
                .project()
                .arrangement_section(*section)
                .and_then(|s| s.linked_scene())
                .is_some());
    if !structural && !linked_rename {
        // Marker-only edits take no callback lease; fence stays zero.
        let mut phases = SectionPhases::default();
        if ordinary
            && let Some(sink) = events.resident_audio()
            && let Some(current) = resident.as_mut()
        {
            let result = session
                .section_marker_transition(
                    Some(command),
                    false,
                    resident_audio::ResidentSinkContext {
                        context,
                        sink,
                        admission,
                    },
                    current,
                    &mut phases,
                )
                .and_then(|result| {
                    result.ok_or(SessionError::Invalid("section edit produced no candidate"))
                });
            events.record_section_phases(phases);
            return result;
        }
        let result = resident_audio::execute_command_timed(
            session,
            command,
            previous,
            context,
            resident_audio::ResidentWorkerContext { events, admission },
            resident,
            Some(&mut phases),
        );
        events.record_section_phases(phases);
        return result;
    }
    if previous.is_some_and(|prepared| prepared.gain_recording_track().is_some()) {
        return Err(SessionError::Invalid(
            "finish or cancel gain recording before editing song sections",
        ));
    }
    if !ordinary {
        return Err(SessionError::Invalid(
            "song section edit requires resident audio",
        ));
    }
    if !events.resident_publication_enabled() {
        if events.native_audio_requested() {
            return Err(SessionError::Invalid(
                "song section edit requires the canonical native publication owner",
            ));
        }
        return session.command_prepared_revision(command, previous);
    }
    // Every section edit may run while playing: the callback's live handoff
    // restarts audio at the cursor when history cannot carry over (#3784).
    fenced_transition(
        session,
        Some(command),
        false,
        context,
        events,
        resident,
        admission,
    )?
    .ok_or(SessionError::Invalid("section edit produced no candidate"))
}
pub(super) fn history(
    session: &mut Session,
    redo: bool,
    context: hex_engine::AudioSourceContext,
    events: &mut WorkerEvents,
    resident: &mut Option<resident_audio::Snapshot>,
    admission: sampler_export::Admission<'_>,
) -> Result<Option<Arc<PreparedRevision>>, SessionError> {
    Ok(
        fenced_transition(session, None, redo, context, events, resident, admission)?
            .map(|(_, prepared)| prepared),
    )
}
/// Undo/Redo of a marker-only section step: republish without preparation.
pub(super) fn marker_history(
    session: &mut Session,
    redo: bool,
    context: hex_engine::AudioSourceContext,
    events: &mut WorkerEvents,
    resident: &mut Option<resident_audio::Snapshot>,
    admission: sampler_export::Admission<'_>,
) -> Result<Option<Arc<PreparedRevision>>, SessionError> {
    let sink = events
        .resident_audio()
        .ok_or(SessionError::Invalid("native worker unavailable"))?;
    let current = resident
        .as_mut()
        .ok_or(SessionError::Invalid("resident audio unavailable"))?;
    let mut phases = SectionPhases::default();
    let result = session.section_marker_transition(
        None,
        redo,
        resident_audio::ResidentSinkContext {
            context,
            sink,
            admission,
        },
        current,
        &mut phases,
    );
    events.record_section_phases(phases);
    Ok(result?.map(|(_, prepared)| prepared))
}
/// One callback-fenced resident transition for an edit or its history step.
/// The lease is cancelled unless a candidate commits; worker phases are
/// recorded for the request's diagnostic outcome, including failures.
fn fenced_transition(
    session: &mut Session,
    command: Option<Command>,
    redo: bool,
    context: hex_engine::AudioSourceContext,
    events: &mut WorkerEvents,
    resident: &mut Option<resident_audio::Snapshot>,
    admission: sampler_export::Admission<'_>,
) -> Result<Option<(Created, Arc<PreparedRevision>)>, SessionError> {
    let shutdown = Arc::clone(&session.shutdown);
    let wake = Arc::clone(&session.wake_signal);
    let source_context = hex_engine::AudioSourceContext {
        editor_revision: context.editor_revision.saturating_sub(1),
        ..context
    };
    // A lease the worker resolved before dispatch, including its parked time.
    let prefence = events.take_stopped_fence(source_context);
    let parked = prefence
        .as_ref()
        .map_or(Duration::ZERO, super::stopped_arrangement::Prefence::waited);
    let sink = events
        .resident_audio()
        .ok_or(SessionError::Invalid("native worker unavailable"))?;
    let mut phases = SectionPhases::default();
    let fence = Instant::now();
    // Admission may race the callback retiring a cancelled seek. Apply the
    // same recovery checks on direct dispatch as on the parked worker path.
    let position = if prefence.is_some() {
        super::stopped_arrangement::acquire_position(
            sink,
            source_context,
            &shutdown,
            &wake,
            None,
            true,
            prefence,
        )
    } else {
        super::stopped_arrangement::acquire_recoverable_position(
            sink,
            source_context,
            &shutdown,
            &wake,
        )
    };
    phases.fence = fence.elapsed();
    phases.parked = parked;
    // A refused or timed-out lease is already cancelled by `acquire_position`.
    let committed = position.and_then(|position| {
        match session.section_snapshot(
            command,
            redo,
            position,
            resident_audio::ResidentSinkContext {
                context,
                sink,
                admission,
            },
            resident.as_ref(),
            &mut phases,
        ) {
            Ok(Some((created, snapshot))) => {
                let prepared = Arc::clone(&snapshot.prepared);
                *resident = Some(snapshot);
                Ok(Some((created, prepared)))
            }
            Ok(None) => {
                sink.cancel_section_edit();
                Ok(None)
            }
            Err(error) => {
                sink.cancel_section_edit();
                Err(error)
            }
        }
    });
    events.record_section_phases(phases);
    committed
}

#[cfg(test)]
mod split_tests {
    use super::*;
    fn next(service: &Service) -> Event {
        // Blocks on the event channel; bounded only against hangs.
        match service.events.recv_timeout(crate::test_wait::HANG_BOUND) {
            Ok(event) => event,
            Err(error) => panic!("next: worker event absent: {error}"),
        }
    }
    #[test]
    fn stamped_marker_split_refuses_stale_requests_and_preserves_atomic_history() {
        let service = Service::new(48_000, 8, 0).unwrap();
        let initial = next(&service);
        service
            .submit(Request::EditArrangementSection {
                project_generation: 0,
                revision: initial.state.revision,
                command: Command::from(hex_project::SectionCommand::AddArrangementSection {
                    name: "Original Name".into(),
                    color: hex_project::ElementColor::Rose,
                    start: hex_project::BeatTime::ZERO,
                    end: hex_project::BeatTime::from_quarters(4).unwrap(),
                }),
            })
            .unwrap();
        let added = next(&service);
        assert!(added.error.is_none());
        let Some(Created::ArrangementSection(section)) = added.created else {
            panic!("section")
        };
        let before = added.state.project.snapshot();
        let command = Command::from(hex_project::SectionCommand::SplitArrangementSection {
            section,
            at: hex_project::BeatTime::from_quarters(2).unwrap(),
        });
        for (generation, revision) in [(1, added.state.revision), (0, initial.state.revision)] {
            service
                .submit(Request::EditArrangementSection {
                    project_generation: generation,
                    revision,
                    command: command.clone(),
                })
                .unwrap();
            let refused = next(&service);
            assert!(refused.error.is_some());
            assert_eq!(refused.state.project.snapshot(), before);
            assert_eq!(refused.state.revision, added.state.revision);
        }
        service
            .submit(Request::EditArrangementSection {
                project_generation: 0,
                revision: added.state.revision,
                command,
            })
            .unwrap();
        let split = next(&service);
        assert!(split.error.is_none(), "{:?}", split.error);
        let Some(Created::ArrangementSection(right)) = split.created else {
            panic!("split")
        };
        assert_ne!(right, section);
        let after = split.state.project.snapshot();
        service.submit(Request::Undo).unwrap();
        let undone = next(&service);
        assert!(undone.error.is_none());
        let mut snapshot = undone.state.project.snapshot();
        snapshot.next_id = before.next_id;
        assert_eq!(snapshot, before);
        service.submit(Request::Redo).unwrap();
        let redone = next(&service);
        assert!(redone.error.is_none());
        assert_eq!(redone.state.project.snapshot(), after);
    }
}

#[cfg(test)]
mod append_tests {
    use super::*;

    fn next(service: &Service) -> Event {
        service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .unwrap()
    }

    #[test]
    fn stamped_absolute_placements_use_structural_preparation_and_one_history_edge() {
        for moving in [false, true] {
            let service = Service::new(48_000, 8, 0).unwrap();
            let initial = next(&service);
            service
                .submit(Request::EditArrangementSection {
                    project_generation: 0,
                    revision: initial.state.revision,
                    command: Command::from(hex_project::SectionCommand::AddArrangementSection {
                        name: "source".into(),
                        color: hex_project::ElementColor::Blue,
                        start: hex_project::BeatTime::ZERO,
                        end: hex_project::BeatTime::from_quarters(4).unwrap(),
                    }),
                })
                .unwrap();
            let added = next(&service);
            let Some(Created::ArrangementSection(section)) = added.created else {
                panic!("source");
            };
            let before = added.state.project.snapshot();
            let start = hex_project::BeatTime::from_quarters(8).unwrap();
            let edit = if moving {
                Command::from(
                    hex_project::SectionCommand::MoveArrangementSectionBeyondEnd {
                        section,
                        start,
                        gap_name: "gap".into(),
                        gap_color: hex_project::ElementColor::Rose,
                    },
                )
            } else {
                Command::from(hex_project::SectionCommand::AppendArrangementSectionCopy {
                    section,
                    start,
                    gap_name: "gap".into(),
                    gap_color: hex_project::ElementColor::Rose,
                })
            };
            assert!(is_command(&edit));
            assert!(edit.requires_section_publication());
            service
                .submit(Request::EditArrangementSection {
                    project_generation: 0,
                    revision: added.state.revision,
                    command: edit,
                })
                .unwrap();
            let copied = next(&service);
            assert!(copied.error.is_none(), "{:?}", copied.error);
            assert_eq!(
                copied.state.project.arrangement_sections().len(),
                if moving { 2 } else { 3 }
            );
            if moving {
                assert_eq!(copied.created, Some(Created::None));
                assert_eq!(
                    copied
                        .state
                        .project
                        .arrangement_section(section)
                        .unwrap()
                        .start(),
                    start
                );
            }
            let after = copied.state.project.snapshot();
            service.submit(Request::Undo).unwrap();
            let mut restored = next(&service).state.project.snapshot();
            assert!(restored.next_id >= after.next_id);
            restored.next_id = before.next_id;
            assert_eq!(restored, before);
            service.submit(Request::Redo).unwrap();
            assert_eq!(next(&service).state.project.snapshot(), after);
        }
    }
}

#[cfg(test)]
mod replace_tests {
    use super::*;
    fn next(service: &Service) -> Event {
        service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .unwrap()
    }
    #[test]
    fn stamped_replacement_uses_one_structural_publication_and_history_edge() {
        for copy in [false, true] {
            let service = Service::new(48_000, 8, 0).unwrap();
            let mut event = next(&service);
            let mut ids = Vec::new();
            for (name, start, end) in [("source", 0, 4), ("target", 8, 10)] {
                service
                    .submit(Request::EditArrangementSection {
                        project_generation: 0,
                        revision: event.state.revision,
                        command: Command::from(
                            hex_project::SectionCommand::AddArrangementSection {
                                name: name.into(),
                                color: hex_project::ElementColor::Blue,
                                start: hex_project::BeatTime::from_quarters(start).unwrap(),
                                end: hex_project::BeatTime::from_quarters(end).unwrap(),
                            },
                        ),
                    })
                    .unwrap();
                event = next(&service);
                let Some(Created::ArrangementSection(id)) = event.created else {
                    panic!("marker")
                };
                ids.push(id);
            }
            let before = event.state.project.snapshot();
            let command = Command::from(hex_project::SectionCommand::ReplaceArrangementSection {
                source: ids[0],
                target: ids[1],
                copy,
            });
            assert!(is_command(&command));
            assert!(command.requires_section_publication());
            service
                .submit(Request::EditArrangementSection {
                    project_generation: 0,
                    revision: event.state.revision,
                    command,
                })
                .unwrap();
            let replaced = next(&service);
            assert!(replaced.error.is_none(), "{:?}", replaced.error);
            assert_eq!(
                replaced.state.project.arrangement_sections().len(),
                if copy { 2 } else { 1 }
            );
            assert!(replaced.state.project.arrangement_section(ids[1]).is_none());
            let after = replaced.state.project.snapshot();
            service.submit(Request::Undo).unwrap();
            let mut restored = next(&service).state.project.snapshot();
            assert!(restored.next_id >= after.next_id);
            restored.next_id = before.next_id;
            assert_eq!(restored, before);
            service.submit(Request::Redo).unwrap();
            assert_eq!(next(&service).state.project.snapshot(), after);
        }
    }
}

#[cfg(test)]
mod paste_tests {
    use super::*;
    fn next(service: &Service) -> Event {
        service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .unwrap()
    }
    #[test]
    fn stamped_section_paste_uses_structural_publication_and_one_history_edge() {
        let service = Service::new(48_000, 8, 0).unwrap();
        let initial = next(&service);
        service
            .submit(Request::EditArrangementSection {
                project_generation: 0,
                revision: initial.state.revision,
                command: Command::from(hex_project::SectionCommand::AddArrangementSection {
                    name: "verse".into(),
                    color: hex_project::ElementColor::Blue,
                    start: hex_project::BeatTime::ZERO,
                    end: hex_project::BeatTime::from_quarters(4).unwrap(),
                }),
            })
            .unwrap();
        let added = next(&service);
        let Some(Created::ArrangementSection(section)) = added.created else {
            panic!("verse");
        };
        let clipboard = Arc::new(
            added
                .state
                .project
                .capture_arrangement_section(section)
                .unwrap(),
        );
        // Cut (DeleteArrangementSection) then Paste at beat 4 in an empty lane.
        service
            .submit(Request::EditArrangementSection {
                project_generation: 0,
                revision: added.state.revision,
                command: Command::from(hex_project::SectionCommand::DeleteArrangementSection(
                    section,
                )),
            })
            .unwrap();
        let cut = next(&service);
        assert!(cut.error.is_none(), "{:?}", cut.error);
        assert!(cut.state.project.arrangement_sections().is_empty());
        let before = cut.state.project.snapshot();
        let command = Command::from(hex_project::SectionCommand::PasteArrangementSection {
            clipboard,
            at: hex_project::BeatTime::from_quarters(4).unwrap(),
            gap_name: "gap".into(),
            gap_color: hex_project::ElementColor::Rose,
        });
        assert!(is_command(&command));
        assert!(command.requires_section_publication());
        service
            .submit(Request::EditArrangementSection {
                project_generation: 0,
                revision: cut.state.revision,
                command,
            })
            .unwrap();
        let pasted = next(&service);
        assert!(pasted.error.is_none(), "{:?}", pasted.error);
        let Some(Created::ArrangementSection(pasted_id)) = pasted.created else {
            panic!("pasted section id");
        };
        assert_eq!(pasted.state.project.arrangement_sections().len(), 2);
        assert_eq!(
            pasted
                .state
                .project
                .arrangement_section(pasted_id)
                .unwrap()
                .start(),
            hex_project::BeatTime::from_quarters(4).unwrap()
        );
        let after = pasted.state.project.snapshot();
        service.submit(Request::Undo).unwrap();
        let mut restored = next(&service).state.project.snapshot();
        assert!(restored.next_id >= after.next_id);
        restored.next_id = before.next_id;
        assert_eq!(restored, before);
        service.submit(Request::Redo).unwrap();
        assert_eq!(next(&service).state.project.snapshot(), after);
    }

    #[test]
    fn new_session_auto_creates_first_section_and_supports_stamped_time_commands() {
        let service = Service::new(48_000, 16, 0).unwrap();
        let initial = next(&service);
        assert!(initial.state.project.arrangement_sections().is_empty());
        assert_eq!(
            initial.state.project.auto_first_section(),
            hex_project::AutoFirstSection::Armed
        );

        service
            .submit(Request::Edit(Command::from(
                hex_project::TrackCommand::AddTrack {
                    name: "lead".into(),
                },
            )))
            .unwrap();
        let added_track = next(&service);
        let track = added_track.state.project.tracks()[0].id();
        assert!(added_track.state.project.arrangement_sections().is_empty());

        service
            .submit(Request::Edit(Command::from(
                hex_project::MidiCommand::PlaceMidiClip {
                    track,
                    start: hex_project::BeatTime::ZERO,
                    length: hex_project::BeatTime::from_quarters(5).unwrap(),
                },
            )))
            .unwrap();
        let placed = next(&service);
        assert!(placed.error.is_none(), "{:?}", placed.error);
        let [first] = placed.state.project.arrangement_sections() else {
            panic!("auto section 1");
        };
        assert_eq!(first.name(), "scene 1");
        assert_eq!(first.start(), hex_project::BeatTime::ZERO);
        assert_eq!(
            first.end(),
            hex_project::BeatTime::from_quarters(8).unwrap()
        );

        // Duplicate time [0, 4) inserts a new section at [4, 8) and splits section 1.
        let dup_cmd = Command::from(hex_project::SectionCommand::DuplicateArrangementTime {
            start: hex_project::BeatTime::ZERO,
            end: hex_project::BeatTime::from_quarters(4).unwrap(),
            name: "section 2".into(),
            color: hex_project::ElementColor::Amber,
            gap_name: "gap".into(),
            gap_color: hex_project::ElementColor::Rose,
        });
        assert!(is_command(&dup_cmd));
        assert!(dup_cmd.requires_section_publication());
        service
            .submit(Request::EditArrangementSection {
                project_generation: 0,
                revision: placed.state.revision,
                command: dup_cmd,
            })
            .unwrap();
        let duplicated = next(&service);
        assert!(duplicated.error.is_none(), "{:?}", duplicated.error);
        assert_eq!(duplicated.state.project.arrangement_sections().len(), 3);
        assert_eq!(
            duplicated.state.project.auto_first_section(),
            hex_project::AutoFirstSection::Manual
        );

        // Delete time [4, 8) removes the duplicated chunk and closes the gap.
        let del_cmd = Command::from(hex_project::SectionCommand::DeleteArrangementTime {
            start: hex_project::BeatTime::from_quarters(4).unwrap(),
            end: hex_project::BeatTime::from_quarters(8).unwrap(),
        });
        assert!(is_command(&del_cmd));
        service
            .submit(Request::EditArrangementSection {
                project_generation: 0,
                revision: duplicated.state.revision,
                command: del_cmd,
            })
            .unwrap();
        let deleted = next(&service);
        assert!(deleted.error.is_none(), "{:?}", deleted.error);
        assert_eq!(deleted.state.project.arrangement_sections().len(), 2);

        // Insert silence [0, 4) shifts sections right and creates a new section at [0, 4).
        let ins_cmd = Command::from(hex_project::SectionCommand::InsertArrangementTime {
            start: hex_project::BeatTime::ZERO,
            length: hex_project::BeatTime::from_quarters(4).unwrap(),
            name: "intro".into(),
            color: hex_project::ElementColor::Green,
            gap_name: "gap".into(),
            gap_color: hex_project::ElementColor::Rose,
        });
        assert!(is_command(&ins_cmd));
        service
            .submit(Request::EditArrangementSection {
                project_generation: 0,
                revision: deleted.state.revision,
                command: ins_cmd,
            })
            .unwrap();
        let inserted = next(&service);
        assert!(inserted.error.is_none(), "{:?}", inserted.error);
        assert_eq!(
            inserted.state.project.arrangement_sections()[0].name(),
            "intro"
        );
    }
}
