//! Host parameter input stays at the actual sink; canonical opaque commit stays
//! at the ordinary Editor transaction. No transient project or DSP clone is
//! needed to preview a point on the original hosted instance.
use super::*;
use crate::device_gesture::{GestureTarget, PluginGesturePreparation};
use hex_lattice_contract::{DeviceAutomationTarget, DeviceTypeId};
use resident_audio::PluginParameterCommit;

const STOPPED_RESTORE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(3);
const STOPPED_RESTORE_POLL: std::time::Duration = std::time::Duration::from_millis(5);

fn wait_for_stopped_playback_restore(
    sink: &mut dyn WorkerAudioSink,
    context: hex_engine::AudioSourceContext,
    shutdown: &AtomicBool,
    wake: &WakeSignal,
    deadline: std::time::Duration,
    poll_interval: std::time::Duration,
) -> Result<(), SessionError> {
    let deadline = std::time::Instant::now() + deadline;
    loop {
        let seq = wake.snapshot();
        if shutdown.load(Ordering::Acquire) {
            return Err(SessionError::Invalid(
                "stopped vst3 restoration unavailable",
            ));
        }
        match sink
            .prepare_stopped_playback_restore(context)
            .map_err(SessionError::NativeAudio)?
        {
            Some(true) => return Ok(()),
            Some(false) => {
                let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now())
                else {
                    return Err(SessionError::Invalid(
                        "stopped vst3 restoration unavailable",
                    ));
                };
                if remaining.is_zero() {
                    return Err(SessionError::Invalid(
                        "stopped vst3 restoration unavailable",
                    ));
                }
                sink.poll();
                wake.wait_since(seq, remaining.min(poll_interval));
            }
            None => {
                return Err(SessionError::Invalid(
                    "stopped vst3 restoration unavailable",
                ));
            }
        }
    }
}

pub(super) fn operation(
    session: &mut Session,
    operation: PluginGesturePreparation,
    context: hex_engine::AudioSourceContext,
    target: PreviewTarget<'_, '_>,
) -> crate::device_gesture::PreparedGesture {
    operation_using(session, operation, context, target, None)
}

pub(in crate::service) fn operation_using(
    session: &mut Session,
    operation: PluginGesturePreparation,
    context: hex_engine::AudioSourceContext,
    target: PreviewTarget<'_, '_>,
    mut recording: Option<&mut super::super::plugin_recording::Preparation<'_>>,
) -> crate::device_gesture::PreparedGesture {
    let PreviewTarget {
        current,
        preview,
        sink,
        admission,
    } = target;
    let records = recording
        .as_ref()
        .is_some_and(|recording| recording.handles(operation));
    let snapshot = match operation {
        PluginGesturePreparation::Begin {
            origin,
            snapshot,
            recording,
        } => {
            if recording && !records {
                return Err(SessionError::Invalid(
                    "vst3 recording requires the durable gesture connection",
                ));
            }
            if origin.context != context {
                return Err(SessionError::Invalid("plugin parameter context changed"));
            }
            snapshot
        }
        PluginGesturePreparation::Preview(snapshot)
        | PluginGesturePreparation::Commit(snapshot)
        | PluginGesturePreparation::Restore { snapshot, .. } => snapshot,
    };
    let GestureTarget::PluginParameter { device, parameter } = snapshot.target else {
        return Err(SessionError::Invalid("plugin parameter target changed"));
    };
    let terminal = matches!(operation, PluginGesturePreparation::Commit(_));
    let result = (|| {
        if current.is_none() {
            // Missing canonical preparation does not prove loss of the native
            // instance. Preserve admitted preview custody until its host reports
            // an actual loss or completes restoration/publication.
            return Err(SessionError::Invalid(
                "canonical plugin playback is unavailable",
            ));
        }
        if preview.is_some() {
            return Err(SessionError::Invalid(
                "canonical plugin playback is unavailable",
            ));
        }
        if let PluginGesturePreparation::Begin { origin, .. } = operation
            && sink
                .plugin_parameter_requires_stopped_restore(context, origin)
                .map_err(SessionError::NativeAudio)?
        {
            let restored: Result<(), SessionError> = (|| {
                wait_for_stopped_playback_restore(
                    sink,
                    context,
                    &session.shutdown,
                    &session.wake_signal,
                    STOPPED_RESTORE_DEADLINE,
                    STOPPED_RESTORE_POLL,
                )?;
                let restored = session.restore_resident_snapshot(
                    context,
                    sink,
                    admission,
                    current.as_ref(),
                )?;
                *current = Some(restored);
                Ok(())
            })();
            if restored.is_err() {
                sink.cancel_stopped_playback_restore();
            }
            restored?;
        }
        if records
            && let Some(recording) = recording.as_mut()
            && let Some(result) =
                recording.before(session, operation, context, sink, current, admission)
        {
            return result;
        }
        let source = session
            .project()
            .device(device)
            .filter(|device| device.state().type_id() == DeviceTypeId::from_static("hex.vst3"))
            .ok_or_else(|| {
                SessionError::PluginSourceLost("plugin parameter device changed".into())
            })?;
        let state = source.state();
        let target = DeviceAutomationTarget::Vst3 { parameter };
        let reading_class = source
            .automation_target(target)
            .filter(|lane| lane.is_reading())
            .and_then(|lane| lane.vst3_class)
            .filter(|class| {
                super::super::device_automation_control::accepts_lane_target(
                    session,
                    device,
                    target,
                    Some(*class),
                )
            });
        let isolated_class = source.automation().iter().find_map(|lane| {
            lane.vst3_class.filter(|class| {
                super::super::device_automation_control::accepts_lane_target(
                    session,
                    device,
                    lane.target,
                    Some(*class),
                )
            })
        });
        if matches!(operation, PluginGesturePreparation::Begin { .. })
            && isolated_class.is_none()
            && source
                .reading_automation()
                .any(|lane| matches!(lane.target, DeviceAutomationTarget::Vst3 { .. }))
        {
            return Err(SessionError::Invalid(
                "manual vst3 automation takeover is unavailable for this device",
            ));
        }
        let result = sink.prepare_plugin_parameter_gesture(PluginParameterGestureInput {
            context,
            operation,
            canonical_state: state,
            reading_class,
            isolated_class,
            confirm_delivery: records,
            record_touch: records,
            instrument: session
                .project()
                .native_sources()
                .iter()
                .any(|source| source.instrument().id() == device),
        });
        if records && let Some(recording) = recording.as_mut() {
            return recording.after(
                session,
                operation,
                context,
                result,
                super::super::plugin_recording::RecordingAfterTarget {
                    sink,
                    current,
                    admission,
                },
            );
        }
        let result = result.map_err(|error| match error {
            PluginParameterGestureError::Refused(reason) => SessionError::NativeAudio(reason),
            PluginParameterGestureError::SourceLost(reason) => {
                SessionError::PluginSourceLost(reason)
            }
        })?;
        let commit = match (operation, result) {
            (
                PluginGesturePreparation::Commit(_),
                PluginParameterGestureResult::Captured(mut capture),
            ) => {
                if isolated_class.is_some() {
                    return Err(SessionError::Invalid(
                        "authored vst3 processor requires an isolated manual base",
                    ));
                }
                let bind = |captured: NativeDeviceState| bind_capture(state, captured);
                capture.before = bind(capture.before.clone())?;
                capture.after = bind(capture.after.clone())?;
                PluginParameterCommit::Captured { device, capture }
            }
            (
                PluginGesturePreparation::Commit(_),
                PluginParameterGestureResult::OverrideCaptured(capture),
            ) => PluginParameterCommit::Override(Box::new(override_command(
                session, context, device, parameter, &capture,
            )?)),
            (PluginGesturePreparation::Commit(_), PluginParameterGestureResult::Applied) => {
                return Err(SessionError::Invalid(
                    "plugin commit requires an actual capture",
                ));
            }
            (_, PluginParameterGestureResult::Applied) => return Ok(None),
            (_, _) => {
                return Err(SessionError::Invalid(
                    "plugin preview cannot replace canonical state",
                ));
            }
        };
        let next = context
            .editor_revision
            .checked_add(1)
            .ok_or(SessionError::Invalid("preview revision exhausted"))?;
        let snapshot = session.plugin_parameter_resident_snapshot(
            commit,
            hex_engine::AudioSourceContext {
                editor_revision: next,
                ..context
            },
            sink,
            with_preview(admission, preview.as_ref()),
            current.as_ref(),
        )?;
        let prepared = Arc::clone(&snapshot.prepared);
        *current = Some(snapshot);
        *preview = None;
        Ok(Some((Arc::new(session.project().clone()), prepared)))
    })();
    if matches!(operation, PluginGesturePreparation::Begin { .. })
        && result.is_ok()
        && let Some(recording) = recording.as_mut()
    {
        // The actor admitted a new gesture; an older resource-free retirement
        // marker must not classify a newly reused client key as recorded input.
        recording.state.actor_began();
    }
    if terminal && !records {
        sink.finish_plugin_parameter_commit(
            context,
            snapshot.key,
            snapshot.sequence,
            result.is_ok(),
        );
    }
    result
}

pub(in crate::service) fn bind_capture(
    state: &NativeDeviceState,
    captured: NativeDeviceState,
) -> Result<NativeDeviceState, SessionError> {
    super::super::plugin_state_save::validate_capture(state, &captured)
        .map_err(SessionError::Invalid)?;
    captured
        .with_host_metadata_from(state)
        .map_err(|_| SessionError::Invalid("plugin capture changed provider"))
}

/// Saved placement/identity chooses isolation, never live SDK eligibility.
fn instrument_class(session: &Session, device: hex_project::DeviceId) -> Option<[u8; 16]> {
    session
        .project()
        .native_sources()
        .iter()
        .find(|source| source.instrument().id() == device)
        .and_then(|source| super::super::vst3_automation_class(source.instrument().state()))
}

fn override_command(
    session: &Session,
    context: hex_engine::AudioSourceContext,
    device: hex_project::DeviceId,
    parameter: u32,
    capture: &PluginParameterOverride,
) -> Result<Command, SessionError> {
    let target = DeviceAutomationTarget::Vst3 { parameter };
    let class = Some(capture.class);
    if capture.source != context
        || capture.parameter != parameter
        || !super::super::device_automation_control::accepts_lane_target(
            session, device, target, class,
        )
    {
        return Err(SessionError::Invalid("plugin override target changed"));
    }
    let source = session
        .project()
        .device(device)
        .ok_or(SessionError::Invalid("plugin override target changed"))?;
    if !source
        .automation()
        .iter()
        .any(|lane| lane.is_reading() && lane.vst3_class == class)
        && instrument_class(session, device) != class
    {
        return Err(SessionError::Invalid(
            "plugin override requires an instrument or authored processor",
        ));
    }
    Ok(Command::from(
        hex_project::DeviceCommand::ManualDeviceEdit {
            device,
            state: bind_capture(source.state(), capture.base.clone())?,
            targets: vec![target],
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device_gesture::{
        GestureKey, GestureSnapshot, ParameterValue, PluginParameterValue,
    };

    fn plugin_state(class: [u8; 16], hash: [u8; 32], payload: &[u8]) -> NativeDeviceState {
        hex_plugin_state::encode(hex_plugin_state::State {
            identity: hex_plugin_state::Identity {
                class: hex_plugin_state::ClassId::new(class).unwrap(),
                binary: hex_plugin_state::BinaryIdentity {
                    executable_sha256: hash,
                    info_sha256: [3; 32],
                },
            },
            component: Some(payload),
            controller: Some(b"editor"),
        })
        .unwrap()
    }

    #[test]
    fn isolated_override_commits_only_the_exact_lane_and_keeps_the_canonical_undo() {
        for reading in [false, true] {
            for instrument in [false, true] {
                verify_isolated_override(reading, instrument, true);
            }
        }
        verify_isolated_override(false, true, false);
        verify_isolated_override(false, false, false);
    }

    fn verify_isolated_override(reading: bool, instrument: bool, lanes: bool) {
        use hex_project::{
            AutomationInterpolation, AutomationPoint, AutomationReadSelection as Read,
            AutomationValue, BeatTime,
        };
        let class = [1; 16];
        let original = plugin_state(class, [2; 32], b"old base")
            .with_input_gain_millidb(-3000)
            .unwrap();
        let mut session = Session::new(48_000, 8, 0).unwrap();
        let insertion = if instrument {
            let hex_project::Created::Track(track) = session
                .editor
                .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                    name: "synth".into(),
                }))
                .unwrap()
            else {
                panic!("track")
            };
            Command::from(hex_project::DeviceCommand::InsertInstrument {
                track,
                state: original.clone(),
            })
        } else {
            Command::from(hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: original.clone(),
            })
        };
        let hex_project::Created::Device(device) = session.editor.execute(insertion).unwrap()
        else {
            panic!("device")
        };
        let target = DeviceAutomationTarget::Vst3 { parameter: 0 };
        let other = DeviceAutomationTarget::Vst3 { parameter: 7 };
        for (lane_target, value) in [(target, 0.75), (other, 0.5)] {
            if !lanes || lane_target == target && !reading {
                continue;
            }
            session
                .editor
                .execute(Command::from(
                    hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                        device,
                        target: lane_target,
                        points: vec![AutomationPoint {
                            beat: BeatTime::ZERO,
                            value: AutomationValue::new(value).unwrap(),
                            outgoing: AutomationInterpolation::Step,
                        }],
                    },
                ))
                .unwrap();
        }
        let before = session.project().clone();
        let context = hex_engine::AudioSourceContext {
            project_generation: 1,
            editor_revision: 3,
        };
        let capture = |source, class, parameter, hash| PluginParameterOverride {
            source,
            class,
            parameter,
            base: plugin_state([1; 16], hash, b"isolated manual base"),
        };
        assert!(
            override_command(
                &session,
                context,
                device,
                0,
                &capture(context, [4; 16], 0, [2; 32])
            )
            .is_err()
        );
        assert!(
            override_command(
                &session,
                context,
                device,
                0,
                &capture(context, class, 7, [2; 32])
            )
            .is_err()
        );
        assert!(
            override_command(
                &session,
                context,
                device,
                0,
                &capture(context, class, 0, [4; 32])
            )
            .is_err()
        );
        let stale = hex_engine::AudioSourceContext {
            editor_revision: 2,
            ..context
        };
        assert!(
            override_command(
                &session,
                context,
                device,
                0,
                &capture(stale, class, 0, [2; 32])
            )
            .is_err()
        );
        assert_eq!(session.project(), &before);

        let command = override_command(
            &session,
            context,
            device,
            0,
            &capture(context, class, 0, [2; 32]),
        );
        if !lanes && !instrument {
            assert!(
                command.is_err(),
                "unlaned effects keep their original capture workflow"
            );
            return;
        }
        let command = command.unwrap();
        let expected_base = plugin_state(class, [2; 32], b"isolated manual base")
            .with_input_gain_millidb(-3000)
            .unwrap();
        let inspect = |source: &Project, candidate: &Project| {
            assert_eq!(source, &before);
            let previous = source.device(device).unwrap();
            let candidate = candidate.device(device).unwrap();
            assert_eq!(candidate.state(), &expected_base);
            if reading {
                let mut lane = previous.automation_target(target).unwrap().clone();
                lane.read_selection = Read::Base;
                assert_eq!(candidate.automation_target(target), Some(&lane));
            } else {
                assert!(candidate.automation_target(target).is_none());
            }
            assert_eq!(
                candidate.automation_target(other),
                previous.automation_target(other)
            );
        };
        assert!(
            session
                .editor
                .execute_prepared_transition(command.clone(), |source, candidate| {
                    inspect(source, candidate);
                    Err::<(), _>(hex_project::Invalid("refused publication"))
                })
                .is_err()
        );
        assert_eq!(session.project(), &before);
        session
            .editor
            .execute_prepared_transition(command, |source, candidate| {
                inspect(source, candidate);
                Ok::<_, hex_project::Invalid>(())
            })
            .unwrap();
        let overridden = session.project().clone();
        assert!(session.editor.undo());
        assert_eq!(session.project(), &before);
        assert!(session.editor.redo());
        assert_eq!(session.project(), &overridden);

        let cleanup = crate::test_temp::TempDir::new("hex-vst3-override");
        let path = cleanup.join("override.hex");
        hex_storage::save_new(&path, &overridden).unwrap();
        assert_eq!(hex_storage::load(&path).unwrap(), overridden);
    }

    #[derive(Default)]
    struct MissingOutput {
        finished: Vec<(hex_engine::AudioSourceContext, GestureKey, u64, bool)>,
    }
    impl WorkerAudioSink for MissingOutput {
        fn initialize(&mut self, _: &AtomicBool) -> Result<u32, String> {
            Err("no device in this control test".into())
        }
        fn canonical_changed(&mut self, _: Arc<CanonicalAudioSourceSnapshot>) {
            panic!("refused commit cannot publish canonical state");
        }
        fn poll(&mut self) {}
        fn close(&mut self) {}
        fn prepare_plugin_parameter_gesture(
            &mut self,
            _: PluginParameterGestureInput<'_>,
        ) -> Result<PluginParameterGestureResult, PluginParameterGestureError> {
            panic!("missing canonical playback cannot admit sdk work");
        }
        fn finish_plugin_parameter_commit(
            &mut self,
            context: hex_engine::AudioSourceContext,
            key: GestureKey,
            sequence: u64,
            accepted: bool,
        ) {
            self.finished.push((context, key, sequence, accepted));
        }
    }

    #[test]
    fn missing_canonical_owner_refuses_and_delivers_exact_commit_terminal() {
        let mut session = Session::new(48_000, 8, 0).unwrap();
        let hex_project::Created::Track(track) = session
            .editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "control fixture".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let hex_project::Created::Device(device) = session
            .editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: NativeDeviceState::new(DeviceTypeId::from_static("hex.vst3"), 1, vec![1])
                    .unwrap(),
            }))
            .unwrap()
        else {
            panic!("device")
        };
        let before = session.project().clone();
        let context = hex_engine::AudioSourceContext {
            project_generation: 9,
            editor_revision: 3,
        };
        let key = GestureKey {
            generation: 9,
            token: 4,
        };
        let draft = GestureSnapshot {
            key,
            target: GestureTarget::PluginParameter {
                device,
                parameter: 0,
            },
            sequence: 7,
            value: ParameterValue::Float(0.0),
            secondary_value: None,
            parameters: None,
            creation: None,
            manual_edit: false,
            touched_parameters: Default::default(),
            track_gains: None,
            plugin_value: Some(PluginParameterValue::new(0.75).unwrap()),
        };
        let mut sink = MissingOutput::default();
        let recording = operation(
            &mut session,
            PluginGesturePreparation::Begin {
                origin: crate::device_gesture::PluginParameterOrigin {
                    context,
                    device,
                    parameter: 0,
                    page_first: 0,
                    metadata_revision: 1,
                    initial: draft.plugin_value.unwrap(),
                },
                snapshot: GestureSnapshot {
                    sequence: 0,
                    ..draft
                },
                recording: true,
            },
            context,
            PreviewTarget {
                current: &mut None,
                preview: &mut None,
                sink: &mut sink,
                admission: sampler_export::Admission::default(),
            },
        );
        assert!(matches!(
            recording,
            Err(SessionError::Invalid(
                "vst3 recording requires the durable gesture connection"
            ))
        ));
        assert!(sink.finished.is_empty());
        assert_eq!(session.project(), &before);
        assert_eq!(
            sink.received_foreign_program_on_control(
                hex_lattice_contract::ForeignProcessorBinding {
                    root: 1,
                    instance: device.value(),
                    graph: 1,
                    epoch: 1,
                },
            ),
            hex_engine::ForeignProgramFrontier::Unknown
        );
        let result = operation(
            &mut session,
            PluginGesturePreparation::Commit(draft),
            context,
            PreviewTarget {
                current: &mut None,
                preview: &mut None,
                sink: &mut sink,
                admission: sampler_export::Admission::default(),
            },
        );
        assert!(matches!(result, Err(SessionError::Invalid(_))));
        assert_eq!(session.project(), &before);
        assert_eq!(sink.finished, [(context, key, 7, false)]);
    }

    struct NotifiedRestoreSink {
        ready: Arc<AtomicBool>,
        polled: Option<std::sync::mpsc::SyncSender<()>>,
    }
    impl WorkerAudioSink for NotifiedRestoreSink {
        fn initialize(&mut self, _: &AtomicBool) -> Result<u32, String> {
            Ok(48_000)
        }
        fn canonical_changed(&mut self, _: Arc<CanonicalAudioSourceSnapshot>) {}
        fn poll(&mut self) {
            if let Some(polled) = self.polled.take() {
                let _ = polled.send(());
            }
        }
        fn close(&mut self) {}
        fn prepare_stopped_playback_restore(
            &mut self,
            _: hex_engine::AudioSourceContext,
        ) -> Result<Option<bool>, String> {
            Ok(Some(self.ready.load(Ordering::Acquire)))
        }
    }

    #[test]
    fn stopped_playback_restore_wakes_immediately_on_shutdown_and_completion() {
        let context = hex_engine::AudioSourceContext {
            project_generation: 3,
            editor_revision: 5,
        };
        let deadline = std::time::Duration::from_secs(3);
        let poll_interval = std::time::Duration::from_secs(2);

        // Shutdown + wake.notify() aborts immediately instead of waiting out the 2s poll cap.
        let shutdown = Arc::new(AtomicBool::new(false));
        let wake = Arc::new(WakeSignal::default());
        let (polled_tx, polled_rx) = std::sync::mpsc::sync_channel(1);
        let mut sink = NotifiedRestoreSink {
            ready: Arc::new(AtomicBool::new(false)),
            polled: Some(polled_tx),
        };
        let notifier = {
            let shutdown = Arc::clone(&shutdown);
            let wake = Arc::clone(&wake);
            std::thread::spawn(move || {
                polled_rx.recv().unwrap();
                shutdown.store(true, Ordering::Release);
                wake.notify();
            })
        };
        let started = std::time::Instant::now();
        let error = wait_for_stopped_playback_restore(
            &mut sink,
            context,
            &shutdown,
            &wake,
            deadline,
            poll_interval,
        )
        .expect_err("shutdown must abort stopped restore");
        let elapsed = started.elapsed();
        notifier.join().unwrap();
        assert!(matches!(
            error,
            SessionError::Invalid("stopped vst3 restoration unavailable")
        ));
        assert!(
            elapsed < std::time::Duration::from_millis(100),
            "expected immediate wake on shutdown, took {elapsed:?}"
        );

        // Restore completion + wake.notify() finishes immediately instead of waiting out the 2s poll cap.
        let ready = Arc::new(AtomicBool::new(false));
        let wake = Arc::new(WakeSignal::default());
        let (polled_tx, polled_rx) = std::sync::mpsc::sync_channel(1);
        let mut sink = NotifiedRestoreSink {
            ready: Arc::clone(&ready),
            polled: Some(polled_tx),
        };
        let notifier = {
            let ready = Arc::clone(&ready);
            let wake = Arc::clone(&wake);
            std::thread::spawn(move || {
                polled_rx.recv().unwrap();
                ready.store(true, Ordering::Release);
                wake.notify();
            })
        };
        let started = std::time::Instant::now();
        wait_for_stopped_playback_restore(
            &mut sink,
            context,
            &AtomicBool::new(false),
            &wake,
            deadline,
            poll_interval,
        )
        .expect("ready restore must succeed");
        let elapsed = started.elapsed();
        notifier.join().unwrap();
        assert!(
            elapsed < std::time::Duration::from_millis(100),
            "expected immediate wake on completion, took {elapsed:?}"
        );
    }
}
