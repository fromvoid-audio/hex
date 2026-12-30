//! Actual Session/desktop/native Root workflow; no device or app execution.
mod automation;
mod browser_placement;
mod capture_source_guard;
mod editor_recording;
mod first_effect_take;
mod installed_edits;
mod instruments;
mod latency_restart;
mod live_stream;
mod nested_insertion;
mod offline_bounce;
mod paused_monitor;
mod performance_profile;
mod relative_catalog_history;
mod resident_replacement_history;
mod state;
mod tempo;
mod track_effect_move;
mod track_effect_reorder;
mod ui;
mod unlaned_effect_commit;
mod unsealed_admission;
mod verified_insert;
mod verified_main_history;
mod whole_return_removal;
use crate::audio_policy::AudioPolicy;
use crate::native_audio::tests::resident_preview::ResidentHarness;
use crate::native_audio::tests::*;
use crate::{resident_lifecycle, resident_preview, resident_sections, verified_gain};
use hex_audio::plugin_effects::{EffectPresentation, Hosting};
use hex_engine::AudioSourceContext;
use hex_project::{Command, Created};
use hex_session::{
    DocumentAudioMode,
    service::{
        CanonicalAudioSourceSnapshot, PluginEffectControl, PluginEffectDestination,
        PluginEffectInsertion, PluginEffectSelection, Service, WorkerAudioSink,
    },
};
use hex_ui::{EditorAudioEvent, EditorPublicationState};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering::Acquire},
    mpsc,
};

fn host() -> Hosting {
    if let Some(app) = std::env::var_os("HEX_TEST_VST3_LAUNCH_INSTANCE_APP") {
        return Hosting::inspect_source_launch_fixture_on_control(&PathBuf::from(app)).unwrap();
    }
    Hosting::inspect_fixture_on_control(&PathBuf::from(
        std::env::var_os("HEX_VST3_INSTANCE_RECEIPT").unwrap(),
    ))
    .unwrap()
}
fn vst3_class(selection: &hex_session::service::PluginSourceSelection) -> [u8; 16] {
    let hex_session::service::PluginSourceSelection::Vst3(vst) = selection else {
        panic!("vst3 fixture")
    };
    vst.cid
}
fn invalidate_vst3_digest(selection: &mut hex_session::service::PluginSourceSelection) {
    let hex_session::service::PluginSourceSelection::Vst3(vst) = selection else {
        panic!("vst3 fixture")
    };
    vst.executable_sha256 = "0".repeat(64);
}
fn selection() -> PluginEffectSelection {
    signed_effect_selection("processing")
}
fn signed_effect_selection(name: &str) -> PluginEffectSelection {
    let receipt = PathBuf::from(std::env::var_os("HEX_VST3_MACOS_RECEIPT").unwrap());
    let module = receipt
        .parent()
        .unwrap()
        .join("hex-vst3-host.app/Contents/Resources/fixtures")
        .join(format!("{name}.vst3"));
    let cid = [
        0x48, 0x45, 0x58, 0x50, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12,
    ];
    let executable = "Contents/MacOS/fixture".to_string();
    let (code, info) = Hosting::inspect_fixture_binary(&module, &executable, cid).unwrap();
    let hex = |bytes: [u8; 32]| bytes.iter().map(|b| format!("{b:02x}")).collect();
    PluginEffectSelection {
        module,
        executable,
        cid,
        executable_sha256: hex(code),
        info_sha256: hex(info),
    }
}
fn installed_selection(
    catalog: &std::path::Path,
    bundle: &str,
    role: hex_plugin_catalog::PluginRole,
) -> PluginEffectSelection {
    let catalog = hex_plugin_catalog::Catalog::load(catalog).unwrap();
    let selected = catalog
        .rows("")
        .into_iter()
        .find_map(|row| {
            (row.module.file_name()?.to_str()? == bundle)
                .then_some(row.selection?)
                .filter(|selection| selection.role == role)
        })
        .unwrap();
    PluginEffectSelection {
        module: selected.module.clone(),
        executable: selected.executable_relative_path.clone(),
        cid: selected.cid,
        executable_sha256: selected.executable_sha256.clone(),
        info_sha256: selected.info_sha256.clone(),
    }
}

fn request(
    state: &hex_session::service::ViewState,
    destination: PluginEffectDestination,
) -> PluginEffectInsertion {
    PluginEffectInsertion {
        context: AudioSourceContext {
            project_generation: state
                .canonical_audio_source
                .as_ref()
                .unwrap()
                .context()
                .project_generation,
            editor_revision: state.revision,
        },
        selection: selection().into(),
        destination,
        before: None,
        track_device_name: None,
        control: Arc::new(PluginEffectControl::default()),
    }
}
pub(super) fn wait(mut ready: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !ready() {
        assert!(
            Instant::now() < end,
            "actual native coordinator progress timed out"
        );
        std::thread::yield_now();
    }
}
fn terminal(h: &mut ResidentHarness) -> Event {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        h.pump();
        h.render();
        if let Ok(event) = h.service.try_event()
            && !event.plugin_effect_complete.is_empty()
        {
            return event;
        }
        assert!(
            Instant::now() < end,
            "matching native insertion terminal timed out"
        );
        std::thread::yield_now();
    }
}

fn restored_terminal(h: &mut ResidentHarness) -> Event {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        h.pump();
        h.render();
        if let Ok(event) = h.service.try_event()
            && event.stopped_playback_restore_complete
        {
            return event;
        }
        assert!(Instant::now() < end, "stopped restore terminal timed out");
        std::thread::yield_now();
    }
}

/// These effect-only edits reuse an already installed immutable file domain.
/// Keep the simulated device held until the existing precommit worker queues
/// its graph; CPU scheduling must not choose the musical cut in a PCM oracle.
fn same_source_edit(h: &mut ResidentHarness, request: Request) -> Event {
    h.service.submit(request).unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        h.pump();
        if let Ok(event) = h.service.try_event() {
            assert!(event.error.is_none(), "{:?}", event.error);
            assert!(event.playback.is_none());
            return event;
        }
        assert!(
            Instant::now() < end,
            "same-source effect edit did not queue without advancing the device"
        );
        std::thread::yield_now();
    }
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn prepared_vst3_effect_drop_creates_one_track_and_undo_restores_the_project() {
    let _native = native_fixture();
    let files = Files::new();
    let directory = files.0.canonicalize().unwrap();
    hex_ui::write_plugin_effect_test_catalog(&directory, &selection(), "Fx", 0).unwrap();
    let mut h = ResidentHarness::with_plugins_and_catalog(
        host(),
        Some(EffectPresentation {
            input_frames: 0,
            output_frames: 512,
        }),
        directory.join("plugin-catalog.json"),
    );
    assert!(h.next().error.is_none());
    let (applied, _) = h.applied(0);
    let original = h
        .run(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "anchor".into(),
            },
        )))
        .state;
    let (applied, _) = h.applied(applied);
    let anchor = &original.project.tracks()[0];
    let identity = original.project.next_identity();
    let destination = PluginEffectDestination::NewTrack {
        before_track: Some(anchor.id()),
        slot: hex_project::TrackDeviceSlot::Effect,
        gain: 0.25,
        track_identity: identity,
    };
    let mut invalid = request(&original, destination);
    invalidate_vst3_digest(&mut invalid.selection);
    h.service
        .submit(Request::InsertPluginEffect(invalid))
        .unwrap();
    let refused = terminal(&mut h);
    assert!(refused.error.is_some());
    assert!(!refused.plugin_effect_complete[0].accepted);
    assert_eq!(refused.state.revision, original.revision);
    assert_eq!(refused.state.project, original.project);

    h.service
        .submit(Request::InsertPluginEffect(request(&original, destination)))
        .unwrap();
    let accepted = terminal(&mut h);
    assert!(accepted.error.is_none(), "{:?}", accepted.error);
    assert!(accepted.plugin_effect_complete[0].accepted);
    let (applied, _) = h.applied(applied);
    let [new, previous] = accepted.state.project.tracks() else {
        panic!("one added track");
    };
    assert_eq!(previous, anchor);
    assert_eq!(new.id().value(), identity);
    assert_eq!(new.gain(), 0.25);
    assert!(new.instrument().is_none());
    assert_eq!(new.devices().len(), 1);
    assert_eq!(new.devices()[0].id().value(), identity + 1);

    let original_binding = h.plugin_progress.lock().unwrap().newest_source.unwrap().1;
    let undone = h.run(Request::Undo);
    assert_eq!(undone.state.project.tracks(), original.project.tracks());
    let (applied, _) = h.applied(applied);
    let deadline = Instant::now() + Duration::from_secs(2);
    while h.plugin_records.load(Acquire) != 0 {
        h.render();
        h.pump();
        assert!(
            Instant::now() < deadline,
            "deleted worker stayed warm for history"
        );
        std::thread::yield_now();
    }

    let catalog = directory.join("plugin-catalog.json");
    let displaced_catalog = directory.join("temporarily-unavailable-catalog.json");
    fs::rename(&catalog, &displaced_catalog).unwrap();
    h.service.submit(Request::Redo).unwrap();
    let unavailable = h.next();
    assert!(unavailable.error.is_some());
    assert_eq!(unavailable.state.project, undone.state.project);
    assert!(unavailable.state.can_redo);
    fs::rename(&displaced_catalog, &catalog).unwrap();

    h.service.submit(Request::Redo).unwrap();
    let redone = state::edits::ordinary_terminal(&mut h);
    assert!(redone.error.is_none(), "{:?}", redone.error);
    assert_eq!(redone.state.project, accepted.state.project);
    let (applied, _) = h.applied(applied);
    let (reintroduced, fresh, installed) = h.plugin_progress.lock().unwrap().newest_source.unwrap();
    assert_eq!(reintroduced, identity + 1);
    assert!(installed);
    assert_ne!(fresh, original_binding);

    assert_stopped_hosted_removal_history(&mut h, &accepted.state, new.devices()[0].id(), applied);
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn stopped_return_vst3_undo_redo_wait_for_the_callback_receipt() {
    assert_stopped_bus_vst3_history(HistoryEffectBus::Return);
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn stopped_main_vst3_undo_redo_wait_for_the_callback_receipt() {
    assert_stopped_bus_vst3_history(HistoryEffectBus::Main);
}

enum HistoryEffectBus {
    Main,
    Return,
}

fn assert_stopped_bus_vst3_history(owner: HistoryEffectBus) {
    let _native = native_fixture();
    let files = Files::new();
    let directory = files.0.canonicalize().unwrap();
    hex_ui::write_plugin_effect_test_catalog(&directory, &selection(), "Fx", 0).unwrap();
    let mut h = ResidentHarness::with_plugins_and_catalog(
        host(),
        Some(EffectPresentation {
            input_frames: 0,
            output_frames: 512,
        }),
        directory.join("plugin-catalog.json"),
    );
    assert!(h.next().error.is_none());
    let (applied, _) = h.applied(0);
    let imported = h.run(Request::Import(files.wav(48_000, 8192)));
    let (applied, _) = h.applied(applied);
    let (document, destination, applied) = match owner {
        HistoryEffectBus::Main => (imported.state, PluginEffectDestination::Main, applied),
        HistoryEffectBus::Return => {
            let track = imported.state.project.tracks()[0].id();
            let added = h.run(Request::Edit(Command::from(
                hex_project::TrackCommand::AddReturnTrack {
                    name: "hosted return".into(),
                },
            )));
            let Some(Created::ReturnTrack(return_track)) = added.created else {
                panic!("return");
            };
            let (applied, _) = h.applied(applied);
            let sent = h.run(Request::Edit(Command::from(
                hex_project::TrackCommand::SetReturnSend {
                    track,
                    return_track,
                    gain: 0.5,
                },
            )));
            let (applied, _) = h.applied(applied);
            (
                sent.state,
                PluginEffectDestination::Return(return_track),
                applied,
            )
        }
    };
    h.service
        .submit(Request::InsertPluginEffect(request(&document, destination)))
        .unwrap();
    let accepted = terminal(&mut h);
    assert!(accepted.error.is_none(), "{:?}", accepted.error);
    assert!(accepted.plugin_effect_complete[0].accepted);
    let Some(Created::Device(device)) = accepted.created else {
        panic!("hosted effect");
    };
    let (applied, _) = h.applied(applied);
    assert_stopped_hosted_removal_history(&mut h, &accepted.state, device, applied);
}

fn assert_stopped_hosted_removal_history(
    h: &mut ResidentHarness,
    inserted: &hex_session::service::ViewState,
    device: hex_project::DeviceId,
    applied: u64,
) {
    let fresh = h.plugin_progress.lock().unwrap().newest_source.unwrap().1;
    h.service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::RemoveDevice(device),
        )))
        .unwrap();
    let deleted = state::edits::ordinary_terminal(h);
    assert!(deleted.error.is_none(), "{:?}", deleted.error);
    assert!(deleted.state.project.device(device).is_none());
    let (applied, _) = h.applied(applied);
    wait(|| {
        h.render();
        h.pump();
        h.plugin_records.load(Acquire) == 0
    });
    h.enable_confirmed_device_inserts();
    let source = |h: &ResidentHarness| {
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .recording_source()
            .unwrap()
    };
    let predecessor = source(h);
    assert_eq!(predecessor.context.editor_revision, deleted.state.revision);
    let pending_history = |h: &mut ResidentHarness, before: &hex_session::service::ViewState| {
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            h.pump();
            if let Ok(event) = h.service.try_event() {
                assert!(event.error.is_none(), "{:?}", event.error);
                assert!(
                    !event.request_complete,
                    "history completed before its callback"
                );
                assert_eq!(event.state.project, before.project);
                assert_eq!(event.state.revision, before.revision);
                assert_eq!(event.state.can_undo, before.can_undo);
                assert_eq!(event.state.can_redo, before.can_redo);
                break;
            }
            assert!(
                Instant::now() < deadline,
                "hosted history did not go pending"
            );
            std::thread::yield_now();
        }
    };
    let (prepared, resume, _) = h.probe_next_native_publication();
    h.service.submit(Request::Undo).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while prepared.try_recv().is_err() {
        h.pump();
        if let Ok(event) = h.service.try_event() {
            assert!(event.error.is_none(), "{:?}", event.error);
            assert!(
                !event.request_complete,
                "Undo ended before private preparation"
            );
        }
        h.render_plugin_block();
        assert!(Instant::now() < deadline, "hosted Undo did not prepare");
        std::thread::yield_now();
    }
    let fresh_undo = h.plugin_progress.lock().unwrap().newest_source.unwrap().1;
    assert_ne!(fresh_undo, fresh);
    assert_eq!(source(h), predecessor);
    resume.send(()).unwrap();
    pending_history(h, &deleted.state);
    assert_eq!(source(h), predecessor);
    let restored = state::edits::ordinary_terminal(h);
    assert!(restored.error.is_none(), "{:?}", restored.error);
    assert_eq!(restored.state.project, inserted.project);
    let receipt = restored.device_insert_complete.unwrap();
    assert_eq!(
        receipt.outcome,
        hex_session::service::DeviceInsertOutcome::Installed
    );
    assert_eq!(receipt.submission.audio_revision, source(h).audio_revision);
    assert_eq!(receipt.submission.context, source(h).context);
    assert_eq!(
        receipt.submission.output_identity,
        predecessor.output_identity
    );
    let (applied, _) = h.applied(applied);
    let (_, restored_binding, installed) = h.plugin_progress.lock().unwrap().newest_source.unwrap();
    assert!(installed);
    assert_ne!(restored_binding, fresh);
    assert_eq!(restored_binding, fresh_undo);
    let restored_source = source(h);
    let (submitted, resume) = h.probe_next_submitted_device_insert();
    h.service.submit(Request::Redo).unwrap();
    let queued = submitted.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(source(h), restored_source);
    resume.send(()).unwrap();
    pending_history(h, &restored.state);
    assert_eq!(source(h), restored_source);
    let deleted_again = state::edits::ordinary_terminal(h);
    assert!(deleted_again.error.is_none(), "{:?}", deleted_again.error);
    assert_eq!(deleted_again.state.project, deleted.state.project);
    let receipt = deleted_again.device_insert_complete.unwrap();
    assert_eq!(
        receipt.outcome,
        hex_session::service::DeviceInsertOutcome::Installed
    );
    assert_eq!(receipt.submission, queued);
    assert_eq!(receipt.submission.audio_revision, source(h).audio_revision);
    assert_eq!(receipt.submission.context, source(h).context);
    assert_eq!(
        receipt.submission.output_identity,
        restored_source.output_identity
    );
    h.applied(applied);
    wait(|| {
        h.render();
        h.pump();
        h.plugin_records.load(Acquire) == 0
    });
    assert_eq!(hex_audio::audio_lifecycle_failure(), None);
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn native_effect_coordinator_waits_for_actual_endpoint_then_commits_track_return_main() {
    const CHILD: &str = "HEX_TEST_NATIVE_LIFECYCLE_STACK_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let name = std::thread::current().name().unwrap().to_owned();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--ignored"])
            .env(CHILD, "1")
            .env("RUST_MIN_STACK", "2097152")
            .output()
            .unwrap();
        assert!(
            result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    }
    let _native = native_fixture();
    for location in 0..3 {
        let files = Files::new();
        let mut log = hex_diagnostics::SessionLog::start(files.0.join("logs")).unwrap();
        // A headless sink has no physical-device contribution. This original
        // zero-latency fixture has a known2Q copied bridge and no downstream
        // processor; file input acquisition contributes0. No hardware claim.
        let mut h = ResidentHarness::with_plugins_at_rate_and_diagnostics(
            host(),
            Some(EffectPresentation {
                input_frames: 0,
                output_frames: 512,
            }),
            48_000,
            Some(log.handle()),
        );
        assert!(h.next().error.is_none());
        let (mut applied, _) = h.applied(0);
        let mut state = h.run(Request::Import(files.wav(48_000, 2048))).state;
        (applied, _) = h.applied(applied);
        let track = state.project.tracks()[0].id();
        let destination = if location == 1 {
            let added = h.run(Request::Edit(Command::from(
                hex_project::TrackCommand::AddReturnTrack {
                    name: "effect".into(),
                },
            )));
            (applied, _) = h.applied(applied);
            let Some(Created::ReturnTrack(bus)) = added.created else {
                panic!("return")
            };
            state = h
                .run(Request::Edit(Command::from(
                    hex_project::TrackCommand::SetReturnSend {
                        track,
                        return_track: bus,
                        gain: 0.5,
                    },
                )))
                .state;
            (applied, _) = h.applied(applied);
            PluginEffectDestination::Return(bus)
        } else if location == 0 {
            PluginEffectDestination::Track(track)
        } else {
            PluginEffectDestination::Main
        };
        let input = request(&state, destination);
        h.service
            .submit(Request::InsertPluginEffect(input.clone()))
            .unwrap();
        let pending = h.next();
        assert!(pending.error.is_none(), "{:?}", pending.error);
        assert!(pending.request_complete && pending.plugin_effect_complete.is_empty());
        assert_eq!(pending.state.project, state.project);
        // Hold the real callback. Observe an actual queued endpoint, then prove
        // it did not become canonical while its installation is still withheld.
        wait(|| h.plugin_queued.load(Acquire));
        assert!(matches!(
            h.service.try_event(),
            Err(mpsc::TryRecvError::Empty)
        ));
        let accepted = terminal(&mut h);
        assert!(accepted.error.is_none(), "{:?}", accepted.error);
        assert!(!accepted.request_complete);
        assert_eq!(accepted.plugin_effect_complete.len(), 1);
        assert!(accepted.plugin_effect_complete[0].accepted);
        assert!(Arc::ptr_eq(
            &accepted.plugin_effect_complete[0].control,
            &input.control
        ));
        assert_eq!(accepted.state.revision, state.revision + 1);
        assert!(
            matches!(accepted.created, Some(Created::Device(id)) if id.value() == state.project.next_identity())
        );
        assert_eq!(
            accepted.state.project.track(track).unwrap().clips(),
            state.project.track(track).unwrap().clips(),
            "effect insertion changed authored clips"
        );
        assert_eq!(
            accepted.state.project.assets().collect::<Vec<_>>(),
            state.project.assets().collect::<Vec<_>>(),
            "effect insertion changed original media references"
        );
        h.applied(applied);
        h.audio
            .as_mut()
            .unwrap()
            .control
            .command(PlaybackCommand::Play)
            .unwrap();
        let completed_before_play = h.plugin_completed.load(Acquire);
        let mut output = Vec::new();
        for block in 0..10 {
            output.extend(h.render_plugin_block());
            wait(|| h.plugin_completed.load(Acquire) > block);
        }
        assert!(output[..512].iter().all(|frame| *frame == [0.0; 2]));
        assert_eq!(
            completed_before_play, 0,
            "fresh stopped effect dispatched unexpected DSP"
        );
        // The independent original SDK fixture deliberately ramps its gain by
        // native block:0.5 + block/8. This distinguishes replayed/dropped blocks
        // from a renderer that merely happens to output the first correct gain.
        let expected_at = |index: usize| {
            let scale = 0.5 + ((index - 512) / 256) as f32 * 0.125;
            if location == 1 {
                [0.25 + 0.125 * scale; 2]
            } else {
                [0.25 * scale; 2]
            }
        };
        let mismatch = output
            .iter()
            .enumerate()
            .skip(512)
            .find(|(index, frame)| **frame != expected_at(*index));
        assert!(
            mismatch.is_none(),
            "native PCM differs at location{location}: first={mismatch:?}, completed={}, fault={:?}",
            h.plugin_completed.load(Acquire),
            h.audio
                .as_ref()
                .unwrap()
                .status()
                .unwrap()
                .render_fault_snapshot()
        );
        let binding = h.plugin_progress.lock().unwrap().binding.unwrap();
        drop(h);
        log.shutdown().unwrap();
        let diagnostics = fs::read_to_string(log.path()).unwrap();
        let stages: Vec<_> = diagnostics
            .lines()
            .filter_map(|line| {
                let (_, message) = line.split_once(" message=\"")?;
                let message = message.strip_suffix('"')?;
                message.starts_with("vst3_insert v=1 ").then_some(message)
            })
            .collect();
        for stage in &stages {
            assert!(stage.contains(&format!("binding={binding:?}")), "{stage}");
        }
        let names: Vec<_> = stages
            .iter()
            .map(|line| {
                line.split_once("stage=")
                    .unwrap()
                    .1
                    .split_whitespace()
                    .next()
                    .unwrap()
            })
            .collect();
        assert_eq!(
            names,
            [
                "native_prepare_returned",
                "native_facts",
                "endpoint_ready",
                "graph_terminal"
            ]
        );
        for field in [
            "elapsed_ns=",
            "selection_inspection_ns=",
            "revalidation_ns=",
            "waitable_probe_ns=Some(",
            "instance_to_facts_ns=Some(",
        ] {
            let elapsed = stages[0]
                .split_whitespace()
                .find_map(|word| word.strip_prefix(field))
                .unwrap()
                .trim_end_matches(')')
                .parse::<u128>()
                .unwrap();
            assert!(elapsed > 0, "missing duration for {field}");
        }
        assert!(stages[1].contains("tuning_channels=0x0000 brightness_channels=0x0000 unreadable_expression_channels=0x0000"));
        assert!(stages[3].contains("committed=true"));
    }
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn retained_native_document_retires_the_outgoing_effect_after_exact_installation() {
    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_plugins(
        host(),
        Some(EffectPresentation {
            input_frames: 0,
            output_frames: 512,
        }),
    );
    assert!(h.next().error.is_none());
    let (initial, _) = h.applied(0);
    let imported = h.run(Request::Import(files.wav(48_000, 2048)));
    let (imported_revision, _) = h.applied(initial);
    h.service
        .submit(Request::InsertPluginEffect(request(
            &imported.state,
            PluginEffectDestination::Main,
        )))
        .unwrap();
    assert!(h.next().error.is_none());
    let inserted = terminal(&mut h);
    assert!(inserted.plugin_effect_complete[0].accepted);
    let (applied, metadata) = h.applied(imported_revision);
    let old = h
        .audio
        .as_ref()
        .unwrap()
        .status()
        .unwrap()
        .recording_source()
        .unwrap();
    assert_eq!(old.audio_revision, applied);
    assert_eq!(old.context, metadata.context);
    wait(|| h.plugin_progress.lock().unwrap().accepted);
    let original = h.plugin_progress.lock().unwrap().binding.unwrap();
    let new_project = || Request::NewWithAudioMode {
        mode: DocumentAudioMode::Resident,
        reservation: None,
    };

    h.refuse.store(true, std::sync::atomic::Ordering::Release);
    h.service.submit(new_project()).unwrap();
    let refused = h.next();
    assert!(!refused.project_replaced && refused.error.is_some());
    assert_eq!(refused.state.project, inserted.state.project);
    assert_eq!(
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .recording_source(),
        Some(old)
    );
    assert!(!h.plugin_progress.lock().unwrap().retiring);
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    for block in 0..3 {
        let pcm = h.render_plugin_block();
        wait(|| h.plugin_completed.load(Acquire) > block);
        assert_eq!(pcm, [[if block == 2 { 0.125 } else { 0.0 }; 2]; 256]);
    }
    h.audio.as_ref().unwrap().control.stop();
    h.render_plugin_block();

    h.refuse.store(false, std::sync::atomic::Ordering::Release);
    let new = h.run(new_project());
    let before_installation = *h.plugin_progress.lock().unwrap();
    assert_eq!(before_installation.binding, Some(original));
    assert!(!before_installation.retiring);
    let applied = super::resident_lifecycle::finish_replacement(&mut h, &new, old.output_identity);
    let audio = h.audio.as_ref().unwrap();
    assert_eq!(audio.control.output_identity(), Some(old.output_identity));
    assert!(applied > old.audio_revision);
    assert!(new.state.project.main_devices().is_empty());
    wait(|| {
        h.pump();
        h.render_plugin_block();
        h.plugin_records.load(Acquire) == 0 && h.plugin_progress.lock().unwrap().binding.is_none()
    });
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    assert_eq!(h.render_plugin_block(), [[0.0; 2]; 256]);
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn native_effect_coordinator_restores_committed_effect_after_stop() {
    let _native = native_fixture();
    for location in 0..3 {
        let mut h = ResidentHarness::with_plugins(
            host(),
            Some(EffectPresentation {
                input_frames: 0,
                output_frames: 512,
            }),
        );
        assert!(h.next().error.is_none());
        let (mut applied, _) = h.applied(0);
        let files = Files::new();
        let mut state = h.run(Request::Import(files.wav(48_000, 2048))).state;
        (applied, _) = h.applied(applied);
        let track = state.project.tracks()[0].id();
        let destination = match location {
            0 => PluginEffectDestination::Track(track),
            1 => {
                let added = h.run(Request::Edit(Command::from(
                    hex_project::TrackCommand::AddReturnTrack {
                        name: "effect".into(),
                    },
                )));
                (applied, _) = h.applied(applied);
                let Some(Created::ReturnTrack(bus)) = added.created else {
                    panic!("return")
                };
                state = h
                    .run(Request::Edit(Command::from(
                        hex_project::TrackCommand::SetReturnSend {
                            track,
                            return_track: bus,
                            gain: 0.5,
                        },
                    )))
                    .state;
                (applied, _) = h.applied(applied);
                PluginEffectDestination::Return(bus)
            }
            _ => PluginEffectDestination::Main,
        };
        h.service
            .submit(Request::InsertPluginEffect(request(&state, destination)))
            .unwrap();
        assert!(h.next().error.is_none());
        let accepted = terminal(&mut h);
        assert!(accepted.error.is_none(), "{:?}", accepted.error);
        assert!(accepted.plugin_effect_complete[0].accepted);
        (applied, _) = h.applied(applied);
        h.audio
            .as_mut()
            .unwrap()
            .control
            .command(PlaybackCommand::Play)
            .unwrap();
        h.render_plugin_block();
        wait(|| h.plugin_completed.load(Acquire) == 1);
        h.audio.as_ref().unwrap().control.stop();
        h.render_plugin_block();
        h.service.submit(Request::RestoreStoppedPlayback).unwrap();
        let pending = h.next();
        assert!(pending.error.is_none(), "{:?}", pending.error);
        assert!(!pending.stopped_playback_restore_complete);
        assert_eq!(pending.state.project, accepted.state.project);
        assert!(matches!(
            h.service.try_event(),
            Err(mpsc::TryRecvError::Empty)
        ));
        assert!(
            h.audio
                .as_mut()
                .unwrap()
                .control
                .command(PlaybackCommand::Play)
                .is_err(),
            "held restore fence admitted Play before returns and native ACK"
        );
        let end = Instant::now() + Duration::from_secs(10);
        let restored = loop {
            h.pump();
            h.render();
            if let Ok(event) = h.service.try_event()
                && event.stopped_playback_restore_complete
            {
                break event;
            }
            assert!(Instant::now() < end, "stopped restore terminal timed out");
            std::thread::yield_now();
        };
        assert!(restored.error.is_none(), "{:?}", restored.error);
        assert!(restored.stopped_playback_restore_complete);
        assert_eq!(restored.state.project, accepted.state.project);
        assert_eq!(restored.state.revision, accepted.state.revision);
        assert_eq!(restored.state.can_undo, accepted.state.can_undo);
        let (_, metadata) = h.applied(applied);
        assert!(metadata.stopped_restore);
        // A new endpoint epoch has a fresh transport completion prefix; the
        // native child's independent DSP gain-ramp counter remains at1.
        wait(|| h.plugin_completed.load(Acquire) == 0);
        wait(|| {
            h.audio
                .as_mut()
                .unwrap()
                .control
                .command(PlaybackCommand::Play)
                .is_ok()
        });
        for block in 0..3 {
            let output = h.render_plugin_block();
            wait(|| h.plugin_completed.load(Acquire) > block);
            if block < 2 {
                // Return-path compensation delays the dry path too, as in the
                // original insertion PCM oracle above.
                assert!(output.iter().all(|frame| *frame == [0.0; 2]));
            } else {
                // The original child keeps its gain-ramp history across Stop.
                let expected = if location == 1 {
                    0.25 + 0.125 * 0.625
                } else {
                    0.25 * 0.625
                };
                assert!(
                    output.iter().all(|frame| *frame == [expected; 2]),
                    "location{location}, first={:?}, expected={expected}",
                    output[0]
                );
            }
        }
    }
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn native_effect_pending_restore_document_change_does_not_strand_next_output() {
    let _native = native_fixture();
    let mut h = ResidentHarness::with_plugins(
        host(),
        Some(EffectPresentation {
            input_frames: 0,
            output_frames: 512,
        }),
    );
    let initial = h.next();
    assert!(initial.error.is_none());
    let (applied, _) = h.applied(0);
    let old_output = h.audio.as_ref().unwrap().control.output_identity().unwrap();
    h.service
        .submit(Request::InsertPluginEffect(request(
            &initial.state,
            PluginEffectDestination::Main,
        )))
        .unwrap();
    assert!(h.next().error.is_none());
    let accepted = terminal(&mut h);
    assert!(accepted.error.is_none(), "{:?}", accepted.error);
    h.applied(applied);
    h.audio.as_ref().unwrap().control.stop();
    h.render();
    h.service.submit(Request::RestoreStoppedPlayback).unwrap();
    let pending = h.next();
    assert!(pending.error.is_none());
    assert!(!pending.stopped_playback_restore_complete);
    // Hold the old callback's fence ACK, then replace the document on the
    // canonical worker. Closing output custody must not strand the request.
    let new = h.run(Request::NewWithAudioMode {
        mode: DocumentAudioMode::Resident,
        reservation: None,
    });
    assert!(new.project_replaced && new.stopped_playback_restore_complete);
    assert!(!new.state.can_undo);
    h.release_relinquished_output();
    h.wait_fresh_output(old_output);
    h.applied(0);
    h.service
        .submit(Request::InsertPluginEffect(request(
            &new.state,
            PluginEffectDestination::Main,
        )))
        .unwrap();
    assert!(h.next().error.is_none());
    let next = terminal(&mut h);
    assert!(next.error.is_none(), "{:?}", next.error);
    assert!(next.plugin_effect_complete[0].accepted);
    assert_eq!(next.state.revision, new.state.revision + 1);
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn native_effect_history_restores_playing_and_stopped_main_effects() {
    let _native = native_fixture();
    for stop in [false, true] {
        native_effect_history_case(stop, false);
    }
    native_effect_history_case(true, true);
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn native_effect_history_after_observed_tail_terminal() {
    let _native = native_fixture();
    native_effect_history_case(false, true);
}

fn install_history(h: &mut ResidentHarness, request: Request, immediate: bool) -> Event {
    if !immediate {
        return same_source_edit(h, request);
    }
    h.service.submit(request).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        h.pump();
        if let Ok(event) = h.service.try_event() {
            assert!(event.error.is_none(), "{:?}", event.error);
            if let Some(offer) = &event.device_insert_confirmation {
                assert!(offer.proceed());
            }
            if event.request_complete {
                let receipt = event
                    .device_insert_complete
                    .as_ref()
                    .expect("confirmed history");
                assert_eq!(
                    receipt.outcome,
                    hex_session::service::DeviceInsertOutcome::Installed
                );
                let status = h.audio.as_ref().unwrap().status().unwrap();
                let active = status.recording_source().unwrap();
                assert_eq!(active.audio_revision, receipt.submission.audio_revision);
                assert_eq!(active.context, receipt.submission.context);
                assert_eq!(active.output_identity, receipt.submission.output_identity);
                assert_eq!(active.context.editor_revision, event.state.revision);
                return event;
            }
        }
        assert!(Instant::now() < deadline, "history install timed out");
        h.render_worker_step();
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn native_effect_history_case(stop_while_undone: bool, drain_tail: bool) {
    let files = Files::new();
    let immediate = !stop_while_undone && !drain_tail;
    let frames = if immediate { 131_072 } else { 4096 };
    let presentation = Some(EffectPresentation {
        input_frames: 0,
        output_frames: 512,
    });
    let mut h = if immediate {
        let directory = files.0.canonicalize().unwrap();
        hex_ui::write_plugin_effect_test_catalog(&directory, &selection(), "Fx", 0).unwrap();
        ResidentHarness::with_plugins_at_rate_and_catalog(
            host(),
            presentation,
            48_000,
            directory.join("plugin-catalog.json"),
            u64::from(frames),
        )
    } else {
        ResidentHarness::with_plugins(host(), presentation)
    };
    assert!(h.next().error.is_none());
    let (mut applied, _) = h.applied(0);
    let original = h.run(Request::Import(files.wav(48_000, frames))).state;
    (applied, _) = h.applied(applied);
    let track = original.project.tracks()[0].id();
    h.service
        .submit(Request::InsertPluginEffect(request(
            &original,
            PluginEffectDestination::Main,
        )))
        .unwrap();
    assert!(h.next().error.is_none());
    let inserted = terminal(&mut h);
    assert!(inserted.error.is_none(), "{:?}", inserted.error);
    (applied, _) = h.applied(applied);
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    h.render_plugin_block();
    wait(|| h.plugin_completed.load(Acquire) == 1);
    let original_binding = h.plugin_progress.lock().unwrap().binding.unwrap();
    if immediate {
        h.enable_confirmed_device_inserts();
    }
    let undone = install_history(&mut h, Request::Undo, immediate);
    (applied, _) = h.applied(applied);
    assert!(undone.state.project.main_devices().is_empty());
    assert_eq!(
        undone.state.project.track(track).unwrap().clips(),
        original.project.track(track).unwrap().clips()
    );
    assert_eq!(
        undone.state.project.assets().collect::<Vec<_>>(),
        original.project.assets().collect::<Vec<_>>()
    );
    assert!(undone.state.can_redo);
    if drain_tail {
        let end = Instant::now() + Duration::from_secs(10);
        let mut blocks = 0;
        while h
            .audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .native_effect_source()
            .is_some()
        {
            // The outgoing suffix may only drain buffered PCM. Wait for
            // submitted work without demanding a new process call per block.
            instruments::render_completed_block(&h);
            blocks += 1;
            assert!(
                Instant::now() < end,
                "actual native tail terminal timed out"
            );
        }
        assert!(
            blocks > 0,
            "control did not exercise the real outgoing tail"
        );
    }
    let processed_before_stop = h.plugin_completed.load(Acquire);
    if stop_while_undone {
        h.audio.as_ref().unwrap().control.stop();
        h.render_plugin_block();
        let mut restored = h.run(Request::RestoreStoppedPlayback);
        if !restored.stopped_playback_restore_complete {
            restored = restored_terminal(&mut h);
        }
        assert!(restored.error.is_none(), "{:?}", restored.error);
        assert!(restored.stopped_playback_restore_complete);
        (applied, _) = h.applied(applied);
    }
    let redone = install_history(&mut h, Request::Redo, immediate);
    assert!(
        redone.error.is_none(),
        "stop_while_undone={stop_while_undone}: {:?}",
        redone.error
    );
    assert_eq!(
        redone.state.project.snapshot(),
        inserted.state.project.snapshot()
    );
    assert_eq!(redone.state.revision, inserted.state.revision + 2);
    assert!(!redone.state.can_redo);
    if immediate {
        // A draining tail still owns the original endpoint. Confirmed history
        // installs a fresh worker and retires the predecessor after the cut.
        let deadline = Instant::now() + Duration::from_secs(1);
        while h.plugin_records.load(Acquire) != 1 {
            h.pump();
            h.render_worker_step();
            assert!(Instant::now() < deadline, "previous worker did not retire");
            std::thread::sleep(Duration::from_millis(1));
        }
        let fresh = h.plugin_progress.lock().unwrap().binding.unwrap();
        assert_ne!(fresh, original_binding);
        assert!(
            h.audio
                .as_ref()
                .unwrap()
                .status()
                .unwrap()
                .playing
                .load(Acquire)
        );
        for _ in 0..4 {
            instruments::render_completed_block(&h);
        }
        let pcm = instruments::render_completed_block(&h);
        assert!(
            pcm.iter()
                .flatten()
                .all(|sample| sample.is_finite() && *sample > 0.0)
        );
        return;
    }
    let end = Instant::now() + Duration::from_secs(10);
    while h
        .audio
        .as_ref()
        .unwrap()
        .status()
        .unwrap()
        .applied_revision
        .load(Acquire)
        <= applied
    {
        h.pump();
        if stop_while_undone {
            h.render_plugin_block();
        } else {
            instruments::render_completed_block(&h);
        }
        let status = h.audio.as_ref().unwrap().status().unwrap();
        assert!(
            status
                .rejected_revision()
                .is_none_or(|(revision, _)| revision <= applied),
            "redo callback refusal: {:?}",
            status.rejected_revision()
        );
        assert!(Instant::now() < end, "actual history handoff timed out");
    }
    h.applied(applied);
    assert_eq!(
        h.plugin_records.load(Acquire),
        1,
        "history loaded a substitute source"
    );
    if stop_while_undone {
        wait(|| h.plugin_completed.load(Acquire) == 0);
        wait(|| {
            h.audio
                .as_mut()
                .unwrap()
                .control
                .command(PlaybackCommand::Play)
                .is_ok()
        });
        for block in 0..3 {
            let output = h.render_plugin_block();
            wait(|| h.plugin_completed.load(Acquire) > block);
            let expected = if block < 2 {
                0.0
            } else {
                0.25 * (0.5 + processed_before_stop as f32 * 0.125)
            };
            assert!(
                output.iter().all(|frame| *frame == [expected; 2]),
                "history PCM: stop={stop_while_undone}, drained={drain_tail}, old DSP blocks={processed_before_stop}, block={block}, first={:?}, expected={expected}",
                output[0]
            );
        }
    }
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn native_effect_coordinator_keeps_registered_sampler_and_file_pcm_across_stop() {
    use hex_project::BeatTime;
    let _native = native_fixture();
    let mut h = ResidentHarness::with_plugins(
        host(),
        Some(EffectPresentation {
            input_frames: 0,
            output_frames: 512,
        }),
    );
    assert!(h.next().error.is_none());
    let (mut applied, _) = h.applied(0);
    let files = Files::new();
    let sampler_files = Files::new();
    h.run(Request::Import(files.wav(48_000, 4096)));
    (applied, _) = h.applied(applied);
    let added = h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::AddMidiTrack {
            name: "sampler".into(),
        },
    )));
    let Some(Created::Track(track)) = added.created else {
        panic!("sampler track")
    };
    (applied, _) = h.applied(applied);
    h.run(Request::LoadFirstSampler {
        request_id: 1,
        project_generation: 0,
        revision: added.state.revision,
        target: hex_session::service::SamplerLoadTarget::Track {
            track,
            slot: hex_session::service::SamplerLoadSlot::New(
                hex_project::InstrumentLoadPlacement::First,
            ),
        },
        path: sampler_files.wav(48_000, 4096),
        cancel: Arc::new(AtomicBool::new(false)),
    });
    (applied, _) = h.applied(applied);
    let placed = h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::ONE,
        },
    )));
    let Some(Created::Clip(clip)) = placed.created else {
        panic!("sampler midi clip")
    };
    (applied, _) = h.applied(applied);
    let original = h
        .run(Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiNote {
                clip,
                start: BeatTime::ZERO,
                duration: BeatTime::ONE,
                pitch: 60,
                channel: 0,
                velocity: 127,
            },
        )))
        .state;
    (applied, _) = h.applied(applied);
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    let dry: Vec<_> = (0..3).flat_map(|_| h.render_plugin_block()).collect();
    assert!(
        dry.iter().any(|frame| frame[0] > 0.25),
        "registered sampler did not contribute beside the original file clip"
    );
    h.audio.as_ref().unwrap().control.stop();
    h.render_plugin_block();
    assert!(
        h.run(Request::RestoreStoppedPlayback)
            .stopped_playback_restore_complete
    );
    (applied, _) = h.applied(applied);
    h.service
        .submit(Request::InsertPluginEffect(request(
            &original,
            PluginEffectDestination::Main,
        )))
        .unwrap();
    assert!(h.next().error.is_none());
    let accepted = terminal(&mut h);
    assert!(accepted.error.is_none(), "{:?}", accepted.error);
    assert!(accepted.plugin_effect_complete[0].accepted);
    assert_eq!(accepted.state.revision, original.revision + 1);
    assert_eq!(accepted.state.project.tracks(), original.project.tracks());
    assert_eq!(
        accepted.state.project.assets().collect::<Vec<_>>(),
        original.project.assets().collect::<Vec<_>>()
    );
    (applied, _) = h.applied(applied);
    for epoch in 0..2 {
        if epoch > 0 {
            h.audio.as_ref().unwrap().control.stop();
            h.render_plugin_block();
            let mut restored = h.run(Request::RestoreStoppedPlayback);
            if !restored.stopped_playback_restore_complete {
                restored = restored_terminal(&mut h);
            }
            assert!(restored.error.is_none(), "{:?}", restored.error);
            assert_eq!(restored.state.project, accepted.state.project);
            assert_eq!(restored.state.revision, accepted.state.revision);
            (applied, _) = h.applied(applied);
        }
        wait(|| h.plugin_completed.load(Acquire) == 0);
        wait(|| {
            h.audio
                .as_mut()
                .unwrap()
                .control
                .command(PlaybackCommand::Play)
                .is_ok()
        });
        let mut output = Vec::new();
        for block in 0..5 {
            output.extend(h.render_plugin_block());
            wait(|| h.plugin_completed.load(Acquire) > block);
        }
        assert!(output[..512].iter().all(|frame| *frame == [0.0; 2]));
        for (index, (actual, reference)) in output[512..].iter().zip(&dry).enumerate() {
            let scale = 0.5 + (epoch * 5 + index / 256) as f32 * 0.125;
            assert_eq!(
                *actual,
                reference.map(|sample| sample * scale),
                "original mixed PCM: epoch={epoch}, frame={index}"
            );
        }
    }
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn running_main_vst3_replacement_keeps_original_until_the_exact_slot_install() {
    assert_running_vst3_effect_replacement(ReplacementBus::Main);
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn running_return_vst3_replacement_keeps_original_wet_send_until_exact_install() {
    assert_running_vst3_effect_replacement(ReplacementBus::Return);
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn running_track_vst3_replacement_keeps_original_until_exact_install() {
    assert_running_vst3_effect_replacement(ReplacementBus::Track);
}

enum ReplacementBus {
    Main,
    Return,
    Track,
}

fn assert_running_vst3_effect_replacement(bus: ReplacementBus) {
    use hex_session::service::{DeviceInsertOutcome, GraphEditOperation};

    let _native = native_fixture();
    let files = Files::new();
    let directory = files.0.canonicalize().unwrap();
    let selected = selection();
    hex_ui::write_plugin_effect_test_catalog(&directory, &selected, "Fx", 0).unwrap();
    let mut h = ResidentHarness::with_plugins_and_catalog(
        host(),
        Some(EffectPresentation {
            input_frames: 0,
            output_frames: 512,
        }),
        directory.join("plugin-catalog.json"),
    );
    h.next();
    let (mut applied, _) = h.applied(0);
    let imported = h.run(Request::Import(files.wav(48_000, 8192)));
    (applied, _) = h.applied(applied);
    let audio_track = imported.state.project.tracks()[0].id();
    let destination = match bus {
        ReplacementBus::Main => PluginEffectDestination::Main,
        ReplacementBus::Track => PluginEffectDestination::Track(audio_track),
        ReplacementBus::Return => {
            let added = h.run(Request::Edit(Command::from(
                hex_project::TrackCommand::AddReturnTrack {
                    name: "replacement send".into(),
                },
            )));
            let Some(Created::ReturnTrack(return_track)) = added.created else {
                panic!("return track");
            };
            (applied, _) = h.applied(applied);
            h.run(Request::Edit(Command::from(
                hex_project::TrackCommand::SetReturnSend {
                    track: audio_track,
                    return_track,
                    gain: 0.5,
                },
            )));
            (applied, _) = h.applied(applied);
            PluginEffectDestination::Return(return_track)
        }
    };
    // The constant dry bed is 0.25. On Return, the observed audio has to
    // include the hosted send above that dry level.
    let minimum = if matches!(destination, PluginEffectDestination::Return(_)) {
        0.251
    } else {
        0.001
    };
    let project = h.run(Request::Edit(Command::from(
        hex_project::TrackCommand::SetLoopRegion {
            start: 0,
            end: 8192,
            enabled: true,
        },
    )));
    (applied, _) = h.applied(applied);
    h.run(Request::InsertPluginEffect(request(
        &project.state,
        destination,
    )));
    let original = terminal(&mut h);
    assert!(
        original.plugin_effect_complete[0].accepted,
        "{:?}",
        original.error
    );
    h.applied(applied);
    let effect_ids = |project: &hex_project::Project| {
        match destination {
            PluginEffectDestination::Track(track) => project.track(track).unwrap().devices(),
            PluginEffectDestination::Return(return_track) => project
                .return_tracks()
                .iter()
                .find(|bus| bus.id() == return_track)
                .unwrap()
                .devices(),
            PluginEffectDestination::Main => project.main_devices(),
            _ => panic!("serial effect replacement fixture"),
        }
        .iter()
        .map(hex_project::Device::id)
        .collect::<Vec<_>>()
    };
    let old = effect_ids(&original.state.project)[0];
    let binding = |h: &ResidentHarness| {
        h.plugin_progress.lock().unwrap().source_bindings[0]
            .unwrap()
            .1
    };
    let old_binding = binding(&h);
    let source = |h: &ResidentHarness| {
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .recording_source()
            .unwrap()
    };
    let old_source = source(&h);
    let replacement = || {
        let target = match destination {
            PluginEffectDestination::Track(track) => PluginEffectDestination::ReplaceTrackEffect {
                track,
                replacing: old,
            },
            PluginEffectDestination::Return(return_track) => {
                PluginEffectDestination::ReplaceReturnEffect {
                    return_track,
                    replacing: old,
                }
            }
            PluginEffectDestination::Main => {
                PluginEffectDestination::ReplaceMainEffect { replacing: old }
            }
            _ => panic!("serial effect replacement fixture"),
        };
        request(&original.state, target)
    };
    h.enable_confirmed_device_inserts();
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    for _ in 0..4 {
        instruments::render_completed_block(&h);
    }
    let cancel = replacement();
    let control = Arc::clone(&cancel.control);
    h.run(Request::InsertPluginEffect(cancel));
    wait(|| {
        h.pump();
        let pcm = instruments::render_completed_block(&h);
        assert!(pcm.iter().flatten().any(|sample| sample.abs() > minimum));
        assert_eq!(source(&h), old_source);
        assert_eq!(binding(&h), old_binding);
        h.plugin_progress
            .lock()
            .unwrap()
            .newest_source
            .is_some_and(|(id, candidate, accepted)| {
                id == original.state.project.next_identity()
                    && candidate != old_binding
                    && !accepted
            })
    });
    assert!(control.cancel());
    let cancelled = terminal(&mut h);
    assert!(!cancelled.plugin_effect_complete[0].accepted);
    assert_eq!(cancelled.state.project, original.state.project);
    assert_eq!(cancelled.state.revision, original.state.revision);
    assert_eq!(cancelled.state.can_undo, original.state.can_undo);
    assert_eq!(cancelled.state.can_redo, original.state.can_redo);
    assert_eq!(source(&h), old_source);
    assert_eq!(binding(&h), old_binding);
    // Let the cancelled constructor return its native resources before
    // exercising approval independently of that teardown.
    wait(|| {
        h.pump();
        instruments::render_completed_block(&h);
        h.plugin_records.load(Acquire) == 1
    });
    assert_eq!(source(&h), old_source);

    h.run(Request::InsertPluginEffect(replacement()));
    let mut terminal = None;
    let mut approved_basis = None;
    wait(|| {
        h.pump();
        if let Ok(event) = h.service.try_event() {
            if let Some(offer) = &event.device_insert_confirmation {
                assert_eq!(offer.operation(), GraphEditOperation::ReplaceDevice);
                assert_eq!(event.state.project, original.state.project);
                assert_eq!(source(&h), old_source);
                assert!(offer.proceed());
                assert!(approved_basis.replace(offer.submission()).is_none());
            }
            if !event.plugin_effect_complete.is_empty() {
                terminal = Some(event);
                return true;
            }
        }
        instruments::render_completed_block(&h);
        false
    });
    let installed = terminal.unwrap();
    assert!(
        installed.plugin_effect_complete[0].accepted,
        "{:?}",
        installed.error
    );
    let receipt = installed.device_insert_complete.unwrap();
    let approved_basis = approved_basis.unwrap();
    assert_eq!(receipt.outcome, DeviceInsertOutcome::Installed);
    assert_eq!(receipt.submission.context, approved_basis.context);
    assert_eq!(
        receipt.submission.output_identity,
        approved_basis.output_identity
    );
    assert_ne!(
        receipt.submission.audio_revision,
        approved_basis.audio_revision
    );
    assert_eq!(source(&h).audio_revision, receipt.submission.audio_revision);
    assert_eq!(source(&h).output_identity, old_source.output_identity);
    assert_eq!(installed.state.revision, original.state.revision + 1);
    if !matches!(destination, PluginEffectDestination::Main) {
        assert_eq!(
            installed.state.project.main_devices(),
            original.state.project.main_devices()
        );
    }
    if !matches!(destination, PluginEffectDestination::Return(_)) {
        assert_eq!(
            installed.state.project.return_tracks(),
            original.state.project.return_tracks()
        );
    }
    if !matches!(destination, PluginEffectDestination::Track(_)) {
        assert_eq!(
            installed.state.project.tracks(),
            original.state.project.tracks()
        );
    }
    let installed_devices = effect_ids(&installed.state.project);
    let [new] = installed_devices.as_slice() else {
        panic!("occupied slot must be replaced atomically");
    };
    assert_eq!(new.value(), original.state.project.next_identity());
    assert!(installed.state.project.device(old).is_none());
    wait(|| {
        h.pump();
        instruments::render_completed_block(&h);
        h.plugin_records.load(Acquire) == 1
            && h.plugin_progress.lock().unwrap().source_bindings[0]
                .is_some_and(|(id, fresh, _)| id == new.value() && fresh != old_binding)
    });
    assert!(
        instruments::render_completed_block(&h)
            .iter()
            .flatten()
            .any(|sample| sample.abs() > minimum)
    );
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn native_effect_coordinator_live_bypass_and_removal_keep_original_clock_and_tail_pcm() {
    let _native = native_fixture();
    let files = Files::new();
    let directory = files.0.canonicalize().unwrap();
    hex_ui::write_plugin_effect_test_catalog(&directory, &selection(), "Fx", 0).unwrap();
    let mut h = ResidentHarness::with_plugins_and_catalog(
        host(),
        Some(EffectPresentation {
            input_frames: 0,
            output_frames: 512,
        }),
        directory.join("plugin-catalog.json"),
    );
    assert!(h.next().error.is_none());
    let (mut applied, _) = h.applied(0);
    let original = h.run(Request::Import(files.wav(48_000, 4096))).state;
    (applied, _) = h.applied(applied);
    h.service
        .submit(Request::InsertPluginEffect(request(
            &original,
            PluginEffectDestination::Main,
        )))
        .unwrap();
    assert!(h.next().error.is_none());
    let inserted = terminal(&mut h);
    assert!(inserted.error.is_none(), "{:?}", inserted.error);
    let device = inserted.state.project.main_devices()[0].id();
    (applied, _) = h.applied(applied);
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    h.render_plugin_block();
    wait(|| h.plugin_completed.load(Acquire) == 1);
    for bypassed in [true, false] {
        let cut = h
            .audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .performance_frame
            .load(Acquire);
        let changed = same_source_edit(
            &mut h,
            Request::Edit(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
                device,
                bypassed,
            })),
        );
        assert_eq!(
            changed.state.project.device(device).unwrap().bypassed(),
            bypassed
        );
        assert_eq!(changed.state.project.tracks(), original.project.tracks());
        (applied, _) = h.applied(applied);
        let start = h
            .audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .performance_frame
            .load(Acquire);
        for block in 0..3 {
            let before = h.plugin_completed.load(Acquire);
            let output = h.render_plugin_block();
            wait(|| h.plugin_completed.load(Acquire) > before);
            for (offset, frame) in output.into_iter().enumerate() {
                let absolute = start + block * 256 + offset as u64;
                let expected = if absolute < 512 {
                    0.0
                } else {
                    // The published bypass fades between the same wet and dry
                    // histories over five milliseconds without moving the clock.
                    let progress = ((absolute - cut + 1) as f32 / 240.0).min(1.0);
                    let wet_gain = if bypassed { 1.0 - progress } else { progress };
                    let wet = 0.25 * (0.5 + ((absolute - 512) / 256) as f32 * 0.125);
                    0.25 + (wet - 0.25) * wet_gain
                };
                assert!(
                    frame.iter().all(|sample| (sample - expected).abs() < 1e-6),
                    "bypass={bypassed}, frame={absolute}, actual={frame:?}, expected={expected}"
                );
            }
        }
        assert_eq!(h.plugin_records.load(Acquire), 1);
    }
    let cut = h
        .audio
        .as_ref()
        .unwrap()
        .status()
        .unwrap()
        .performance_frame
        .load(Acquire);
    let original_binding = h.plugin_progress.lock().unwrap().newest_source.unwrap().1;
    let removed = same_source_edit(
        &mut h,
        Request::Edit(Command::from(hex_project::DeviceCommand::RemoveDevice(
            device,
        ))),
    );
    assert_eq!(h.plugin_records.load(Acquire), 1);
    assert!(removed.state.project.main_devices().is_empty());
    assert_eq!(removed.state.project.tracks(), original.project.tracks());
    assert_eq!(
        removed.state.project.assets().collect::<Vec<_>>(),
        original.project.assets().collect::<Vec<_>>()
    );
    let (applied, _) = h.applied(applied);
    let start = h
        .audio
        .as_ref()
        .unwrap()
        .status()
        .unwrap()
        .performance_frame
        .load(Acquire);
    for block in 0..4 {
        let output = h.render_plugin_block();
        state::edits::workers_idle(&h);
        for (offset, frame) in output.into_iter().enumerate() {
            let absolute = start + block * 256 + offset as u64;
            let tail = if absolute >= 512 && absolute < cut + 512 {
                0.25 * (0.5 + ((absolute - 512) / 256) as f32 * 0.125)
            } else {
                0.0
            };
            assert_eq!(
                frame,
                [0.25 + tail; 2],
                "removed Main original tail: cut={cut}, frame={absolute}"
            );
        }
    }
    assert!(
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .native_effect_source()
            .is_none()
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    while h.plugin_records.load(Acquire) != 0 {
        h.render_plugin_block();
        h.pump();
        assert!(
            Instant::now() < deadline,
            "deleted playing worker stayed warm for history"
        );
        std::thread::yield_now();
    }
    h.service.submit(Request::Undo).unwrap();
    let restored = state::edits::ordinary_terminal(&mut h);
    assert!(restored.error.is_none(), "{:?}", restored.error);
    assert_eq!(restored.state.project, inserted.state.project);
    h.applied(applied);
    let (restored_device, binding, installed) =
        h.plugin_progress.lock().unwrap().newest_source.unwrap();
    assert_eq!(restored_device, device.value());
    assert!(installed);
    assert_ne!(binding, original_binding);
    assert!(
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .playing
            .load(Acquire)
    );
    assert_eq!(hex_audio::audio_lifecycle_failure(), None);
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn native_effect_coordinator_reorder_main_playing() {
    check_bus_reorder_history(ReorderBus::Main, true);
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn native_effect_coordinator_reorder_main_stopped() {
    check_bus_reorder_history(ReorderBus::Main, false);
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn native_effect_coordinator_reorder_return_playing() {
    check_bus_reorder_history(ReorderBus::Return, true);
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn native_effect_coordinator_reorder_return_stopped() {
    check_bus_reorder_history(ReorderBus::Return, false);
}

enum ReorderBus {
    Main,
    Return,
}

fn check_bus_reorder_history(bus: ReorderBus, playing: bool) {
    use hex_project::{DeviceChainOwner, DeviceSelectionIds};
    use hex_session::service::DeviceInsertOutcome;

    // The default fixture writes a block counter it refuses to restore.
    if std::env::var_os("HEX_RESTART_FIXTURE_CHILD").is_none() {
        return state::run_restart_fixture("37");
    }
    let _native = native_fixture();
    let files = Files::new();
    let directory = files.0.canonicalize().unwrap();
    hex_ui::write_plugin_effect_test_catalog(&directory, &selection(), "Fx", 0).unwrap();
    let mut h = ResidentHarness::with_plugins_at_rate_and_catalog(
        host(),
        Some(EffectPresentation {
            input_frames: 0,
            output_frames: 512,
        }),
        48_000,
        directory.join("plugin-catalog.json"),
        8 * 131_072,
    );
    assert!(h.next().error.is_none());
    let mut applied = h.applied(0).0;
    let imported = h.run(Request::Import(files.wav(48_000, 131_072)));
    applied = h.applied(applied).0;
    let state = hex_engine::default_native_device_state(hex_engine::DeviceTypeId::from_static(
        "hex.utility",
    ))
    .unwrap();
    let (owner, destination, insert, ramp) = match bus {
        ReorderBus::Main => (
            DeviceChainOwner::Main,
            PluginEffectDestination::Main,
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state,
            },
            0.03125,
        ),
        ReorderBus::Return => {
            let added = h.run(Request::Edit(Command::from(
                hex_project::TrackCommand::AddReturnTrack {
                    name: "reorder send".into(),
                },
            )));
            let Some(Created::ReturnTrack(return_track)) = added.created else {
                panic!("return track")
            };
            applied = h.applied(applied).0;
            h.run(Request::Edit(Command::from(
                hex_project::TrackCommand::SetReturnSend {
                    track: imported.state.project.tracks()[0].id(),
                    return_track,
                    gain: 0.5,
                },
            )));
            applied = h.applied(applied).0;
            (
                DeviceChainOwner::Return(return_track),
                PluginEffectDestination::Return(return_track),
                hex_project::DeviceCommand::InsertReturnDevice {
                    return_track,
                    before: None,
                    state,
                },
                0.015625,
            )
        }
    };
    let added = h.run(Request::Edit(Command::from(insert)));
    let Some(Created::Device(utility)) = added.created else {
        panic!("utility")
    };
    applied = h.applied(applied).0;
    h.run(Request::InsertPluginEffect(request(
        &added.state,
        destination,
    )));
    let inserted = terminal(&mut h);
    assert!(inserted.error.is_none(), "{:?}", inserted.error);
    let Some(Created::Device(native)) = inserted.created else {
        panic!("signed bus effect")
    };
    h.applied(applied);
    h.enable_confirmed_device_inserts();
    let play = |h: &mut ResidentHarness| {
        h.audio
            .as_mut()
            .unwrap()
            .control
            .command(PlaybackCommand::Play)
            .unwrap();
    };
    let installed_source = |h: &ResidentHarness| {
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .recording_source()
            .unwrap()
    };
    let mut previous = inserted.state;
    let mut source = installed_source(&h);
    let reorder = Request::ReorderDevices {
        project_generation: source.context.project_generation,
        revision: previous.revision,
        owner,
        selected: DeviceSelectionIds::new(&[utility]).unwrap(),
        before: None,
    };
    // Give the bridge and cut fade time to settle. The signed processor
    // increments its gain by 1/8 per quantum, unlike a dry bypass.
    let check_processing = |h: &ResidentHarness| {
        for _ in 0..4 {
            instruments::render_replay_block(h);
        }
        let first = instruments::render_replay_block(h);
        let second = instruments::render_replay_block(h);
        assert_eq!(second[255][0] - first[255][0], ramp);
    };
    if playing {
        play(&mut h);
        check_processing(&h);
    }
    for (request, order) in [
        (reorder, [native, utility]),
        (Request::Undo, [utility, native]),
        (Request::Redo, [native, utility]),
    ] {
        let mut contention = (playing && matches!(bus, ReorderBus::Return))
            .then(|| h.probe_next_native_publication());
        h.service.submit(request).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let installed = 'events: loop {
            h.pump();
            if contention
                .as_ref()
                .is_some_and(|(ready, _, _)| ready.try_recv().is_ok())
            {
                let (_, resume, busy) = contention.take().unwrap();
                let (release, holder) = state::edits::hold_prepared_graph(&h, resume, busy);
                release.send(()).unwrap();
                holder.join().unwrap();
                assert_eq!(installed_source(&h), source);
            }
            while let Ok(event) = h.service.try_event() {
                assert!(
                    event.error.is_none(),
                    "{:?} {:?}",
                    event.error,
                    event.status
                );
                if event.request_complete {
                    break 'events event;
                }
                assert_eq!(event.state.project, previous.project);
                assert_eq!(event.state.revision, previous.revision);
                if let Some(offer) = event.device_insert_confirmation {
                    assert_eq!(installed_source(&h), source);
                    assert!(offer.proceed());
                }
            }
            assert!(Instant::now() < deadline);
            instruments::render_replay_block(&h);
            std::thread::sleep(Duration::from_millis(1));
        };
        let current = installed_source(&h);
        assert!(contention.is_none());
        let receipt = installed.device_insert_complete.expect("bus move receipt");
        assert_eq!(receipt.outcome, DeviceInsertOutcome::Installed);
        assert_eq!(current.context, receipt.submission.context);
        assert_eq!(current.audio_revision, receipt.submission.audio_revision);
        assert_eq!(current.output_identity, receipt.submission.output_identity);
        assert!(current.audio_revision > source.audio_revision);
        assert_eq!(current.context.editor_revision, installed.state.revision);
        assert_eq!(
            current.context.project_generation,
            source.context.project_generation
        );
        assert_eq!(current.output_identity, source.output_identity);
        assert_eq!(current.context.editor_revision, previous.revision + 1);
        assert_eq!(
            installed.state.project.tracks(),
            added.state.project.tracks()
        );
        assert_eq!(
            match bus {
                ReorderBus::Main => installed.state.project.main_devices(),
                ReorderBus::Return => installed.state.project.return_tracks()[0].devices(),
            }
            .iter()
            .map(|d| d.id())
            .collect::<Vec<_>>(),
            order
        );
        assert_eq!(
            h.audio
                .as_ref()
                .unwrap()
                .status()
                .unwrap()
                .playing
                .load(Acquire),
            playing
        );
        if playing {
            check_processing(&h);
        } else {
            assert_eq!(instruments::render_replay_block(&h), [[0.0; 2]; 256]);
        }
        source = current;
        previous = installed.state;
    }
    if !playing {
        play(&mut h);
        check_processing(&h);
    }
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn parameter_inventory_reaches_session_from_the_hosted_controller() {
    const CHILD: &str = "HEX_DESKTOP_TEST_PARAMETER_INVENTORY_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let name = std::thread::current().name().unwrap().to_owned();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--ignored", "--nocapture"])
            .env(CHILD, "1")
            .env("HEX_ORIGINAL_INSTANCE_VARIANT", "37")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    }
    let _native = native_fixture();
    let mut h = ResidentHarness::with_plugins(
        host(),
        Some(EffectPresentation {
            input_frames: 0,
            output_frames: 512,
        }),
    );
    let initial = h.next();
    h.applied(0);
    h.run(Request::InsertPluginEffect(request(
        &initial.state,
        PluginEffectDestination::Main,
    )));
    let accepted = terminal(&mut h);
    assert!(accepted.error.is_none(), "{:?}", accepted.error);
    let (_, metadata) = h.applied(1);
    let device = accepted.state.project.main_devices()[0].id();
    let query = hex_session::service::PluginParameterQuery {
        context: metadata.context,
        device,
        output_identity: h.audio.as_ref().unwrap().control.output_identity().unwrap(),
        request_id: 1,
        page_first: None,
    };
    let admitted = h.run(Request::QueryPluginParameters(query));
    assert_eq!(admitted.state.revision, accepted.state.revision);
    let received = h
        .next()
        .plugin_parameters
        .expect("native controller inventory");
    assert_eq!(received.query, query);
    let source = received.source.expect("exact loaded controller source");
    let signature = received
        .descriptor_signature
        .expect("complete descriptor signature");
    assert_eq!(received.total, 1);
    let rows = received.rows.expect("original controller reply");
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].id, rows[0].name.as_str()), (7, "gain"));
    assert!(!rows[0].value.is_empty());
    let selected = hex_session::service::PluginParameterQuery {
        page_first: Some(0),
        request_id: 2,
        ..query
    };
    h.run(Request::QueryPluginParameters(selected));
    let page = h.next().plugin_parameters.expect("single live page");
    assert_eq!(page.query, selected);
    assert_eq!(page.source, Some(source));
    assert_eq!(page.descriptor_signature, Some(signature));
    assert_eq!(page.total, 1);
    assert_eq!(page.rows.unwrap(), rows);
    let stale = hex_session::service::PluginParameterQuery {
        context: initial
            .state
            .canonical_audio_source
            .as_ref()
            .unwrap()
            .context(),
        request_id: 3,
        ..query
    };
    let refused = h
        .run(Request::QueryPluginParameters(stale))
        .plugin_parameters
        .unwrap();
    assert_eq!(refused.query, stale);
    assert!(refused.rows.is_err());
    let conversion = hex_session::service::PluginParameterConversionQuery {
        context: query.context,
        device,
        output_identity: query.output_identity,
        request_id: 4,
        source,
        parameter: 7,
        operation: hex_session::service::PluginParameterConversion::Parse(
            hex_session::service::PluginParameterText::new("double").unwrap(),
        ),
    };
    h.run(Request::QueryPluginParameterConversion(conversion));
    assert_eq!(
        h.next()
            .plugin_parameter_conversion
            .unwrap()
            .value
            .unwrap_err(),
        "vst3 parameter conversion unsupported"
    );
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn parameter_conversion_reaches_the_exact_hosted_controller_without_editing() {
    use hex_session::service::{
        PluginParameterConversion as Conversion, PluginParameterConversionQuery,
        PluginParameterText,
    };
    const CHILD: &str = "HEX_DESKTOP_TEST_PARAMETER_CONVERSION_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let name = std::thread::current().name().unwrap().to_owned();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--ignored", "--nocapture"])
            .env(CHILD, "1")
            .env("HEX_ORIGINAL_INSTANCE_VARIANT", "91")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    }
    let _native = native_fixture();
    let mut h = ResidentHarness::with_plugins(
        host(),
        Some(EffectPresentation {
            input_frames: 0,
            output_frames: 512,
        }),
    );
    let initial = h.next();
    h.applied(0);
    h.run(Request::InsertPluginEffect(request(
        &initial.state,
        PluginEffectDestination::Main,
    )));
    let accepted = terminal(&mut h);
    assert!(accepted.error.is_none());
    let (_, metadata) = h.applied(1);
    let device = accepted.state.project.main_devices()[0].id();
    let output_identity = h.audio.as_ref().unwrap().control.output_identity().unwrap();
    h.run(Request::QueryPluginParameters(
        hex_session::service::PluginParameterQuery {
            context: metadata.context,
            device,
            output_identity,
            request_id: 1,
            page_first: Some(0),
        },
    ));
    let source = h.next().plugin_parameters.unwrap().source.unwrap();
    let query = PluginParameterConversionQuery {
        context: metadata.context,
        device,
        output_identity,
        request_id: 2,
        source,
        parameter: 7,
        operation: Conversion::Parse(PluginParameterText::new("double").unwrap()),
    };
    let admitted = h.run(Request::QueryPluginParameterConversion(query.clone()));
    assert!(admitted.plugin_parameter_observation);
    assert_eq!(admitted.state.revision, accepted.state.revision);
    let result = h.next();
    assert_eq!(result.state.project, accepted.state.project);
    let converted = result.plugin_parameter_conversion.unwrap();
    assert_eq!(converted.query, query);
    let value = converted.value.unwrap();
    assert_eq!(value.normalized, 0.5);
    assert_eq!(value.display.as_deref(), Some("double"));

    let format = PluginParameterConversionQuery {
        request_id: 3,
        operation: Conversion::Format(0.25),
        ..query.clone()
    };
    h.run(Request::QueryPluginParameterConversion(format));
    assert_eq!(
        h.next()
            .plugin_parameter_conversion
            .unwrap()
            .value
            .unwrap()
            .display
            .as_deref(),
        Some("unity")
    );

    let refused = PluginParameterConversionQuery {
        request_id: 4,
        operation: Conversion::Parse(PluginParameterText::new("not a value").unwrap()),
        ..query.clone()
    };
    h.run(Request::QueryPluginParameterConversion(refused));
    assert!(h.next().plugin_parameter_conversion.unwrap().value.is_err());

    let missing = PluginParameterConversionQuery {
        request_id: 5,
        parameter: 8,
        ..query.clone()
    };
    h.run(Request::QueryPluginParameterConversion(missing));
    assert!(h.next().plugin_parameter_conversion.unwrap().value.is_err());

    let invalid = PluginParameterConversionQuery {
        request_id: 6,
        operation: Conversion::Format(f64::NAN),
        ..query.clone()
    };
    assert!(
        h.run(Request::QueryPluginParameterConversion(invalid))
            .plugin_parameter_conversion
            .unwrap()
            .value
            .is_err()
    );

    // A background page and a user conversion share one controller mailbox.
    // The page may complete or yield, but neither observation may be lost.
    h.service
        .submit(Request::QueryPluginParameters(
            hex_session::service::PluginParameterQuery {
                context: query.context,
                device,
                output_identity,
                request_id: 7,
                page_first: Some(0),
            },
        ))
        .unwrap();
    h.service
        .submit(Request::QueryPluginParameterConversion(
            PluginParameterConversionQuery {
                request_id: 8,
                operation: Conversion::Format(0.25),
                ..query.clone()
            },
        ))
        .unwrap();
    let (mut page_seen, mut conversion_seen) = (false, false);
    while !page_seen || !conversion_seen {
        let event = h.next();
        if let Some(page) = event.plugin_parameters {
            assert_eq!(page.query.request_id, 7);
            page_seen = true;
        }
        if let Some(conversion) = event.plugin_parameter_conversion {
            assert_eq!(conversion.query.request_id, 8);
            assert_eq!(conversion.value.unwrap().display.as_deref(), Some("unity"));
            conversion_seen = true;
        }
    }
    let mut stale = query;
    stale.source.epoch += 1;
    assert!(
        h.run(Request::QueryPluginParameterConversion(stale))
            .plugin_parameter_conversion
            .unwrap()
            .value
            .is_err()
    );
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn admitted_parameter_conversion_survives_output_close() {
    use hex_session::service::{
        PluginParameterConversion, PluginParameterConversionQuery, PluginParameterQuery,
    };
    const CHILD: &str = "HEX_DESKTOP_TEST_CONVERSION_CLOSE_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let gates = Files::new();
        std::fs::write(gates.0.join("release"), b"allow inventory").unwrap();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--ignored",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("HEX_ORIGINAL_INSTANCE_VARIANT", "93")
            .env("HEX_ORIGINAL_INSTANCE_RELEASE", gates.0.join("release"))
            .env("HEX_ORIGINAL_INSTANCE_TRACE", gates.0.join("trace"))
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    }
    let _native = native_fixture();
    let mut h = ResidentHarness::with_plugins(
        host(),
        Some(EffectPresentation {
            input_frames: 0,
            output_frames: 512,
        }),
    );
    let initial = h.next();
    h.applied(0);
    h.run(Request::InsertPluginEffect(request(
        &initial.state,
        PluginEffectDestination::Main,
    )));
    let inserted = terminal(&mut h);
    assert!(inserted.error.is_none());
    let (_, metadata) = h.applied(1);
    let device = inserted.state.project.main_devices()[0].id();
    let output = h.audio.as_ref().unwrap().control.output_identity().unwrap();
    h.run(Request::QueryPluginParameters(PluginParameterQuery {
        context: metadata.context,
        device,
        output_identity: output,
        request_id: 1,
        page_first: Some(0),
    }));
    let source = h.next().plugin_parameters.unwrap().source.unwrap();
    let release = PathBuf::from(std::env::var_os("HEX_ORIGINAL_INSTANCE_RELEASE").unwrap());
    let trace = PathBuf::from(std::env::var_os("HEX_ORIGINAL_INSTANCE_TRACE").unwrap());
    std::fs::remove_file(&release).unwrap();
    let _ = std::fs::remove_file(&trace);
    let query = PluginParameterConversionQuery {
        context: metadata.context,
        device,
        output_identity: output,
        request_id: 2,
        source,
        parameter: 7,
        operation: PluginParameterConversion::Format(0.25),
    };
    assert!(
        h.run(Request::QueryPluginParameterConversion(query.clone()))
            .plugin_parameter_conversion
            .is_none()
    );
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        h.pump();
        let stage = std::fs::read(&trace)
            .ok()
            .and_then(|bytes| Some(i32::from_ne_bytes(bytes.get(..4)?.try_into().ok()?)));
        if stage == Some(26) {
            break;
        }
        assert!(
            Instant::now() < until,
            "conversion did not enter the original controller"
        );
        std::thread::yield_now();
    }
    // Restart must capture current state and can refuse while the controller
    // is held. Replace the document to actually close the output mid-query.
    let replacement = h.run(Request::NewWithAudioMode {
        mode: DocumentAudioMode::Resident,
        reservation: None,
    });
    assert!(replacement.project_replaced);
    assert!(replacement.plugin_parameter_conversion.is_none());
    h.release_relinquished_output();
    let held_until = Instant::now() + Duration::from_millis(50);
    let mut terminal = None;
    while Instant::now() < held_until {
        h.pump();
        while let Ok(event) = h.service.try_event() {
            if let Some(result) = event.plugin_parameter_conversion {
                assert!(
                    terminal.replace(result).is_none(),
                    "duplicate conversion terminal"
                );
            }
        }
        std::thread::yield_now();
    }
    std::fs::write(&release, b"release controller").unwrap();
    h.wait_fresh_output(output);
    let result = match terminal {
        Some(result) => result,
        None => loop {
            let event = h.next();
            if let Some(result) = event.plugin_parameter_conversion {
                break result;
            }
        },
    };
    assert_eq!(result.query, query);
    assert!(result.value.is_err());
    let until = Instant::now() + Duration::from_millis(50);
    while Instant::now() < until {
        h.pump();
        while let Ok(event) = h.service.try_event() {
            assert!(
                event.plugin_parameter_conversion.is_none(),
                "late duplicate conversion terminal"
            );
        }
        std::thread::yield_now();
    }
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn native_effect_real_work_contention_returns_through_session_for_both_timing_modes() {
    let _native = native_fixture();
    for known_presentation in [false, true] {
        let (reached, facts) = mpsc::sync_channel(1);
        let (resume, resumed) = mpsc::sync_channel(1);
        let mut h = ResidentHarness::with_plugins_paused_at_facts(
            host(),
            known_presentation.then_some(EffectPresentation {
                input_frames: 0,
                output_frames: 512,
            }),
            crate::native_audio::plugins::FactsGate::new(reached, resumed),
            None,
        );
        let initial = h.next();
        assert!(initial.error.is_none());
        h.applied(0);
        h.enable_confirmed_device_inserts();
        let input = request(&initial.state, PluginEffectDestination::Main);
        h.service
            .submit(Request::InsertPluginEffect(input.clone()))
            .unwrap();
        facts.recv_timeout(Duration::from_secs(10)).unwrap();
        let (held, observed_hold) = mpsc::sync_channel(1);
        let (release, released) = mpsc::sync_channel(1);
        let holder = h.hold_native_work_on_control(held, released);
        observed_hold.recv_timeout(Duration::from_secs(10)).unwrap();
        let before_attempt = h.plugin_progress.lock().unwrap().attempts;
        resume.send(()).unwrap();
        wait(|| h.plugin_progress.lock().unwrap().attempts > before_attempt);
        assert!(
            h.plugin_progress.lock().unwrap().facts_attempt_from_session,
            "Facts must retry through the matching Session continuation"
        );
        let pending = h.next();
        release.send(()).unwrap();
        holder.join().unwrap();
        assert!(
            pending.error.is_none(),
            "actual Work contention became a terminal: {:?}",
            pending.error
        );
        assert!(pending.request_complete && pending.plugin_effect_complete.is_empty());
        assert_eq!(pending.state.project, initial.state.project);
        assert_eq!(pending.state.revision, initial.state.revision);
        let finished = terminal(&mut h);
        assert!(Arc::ptr_eq(
            &finished.plugin_effect_complete[0].control,
            &input.control
        ));
        assert!(finished.plugin_effect_complete[0].accepted);
        assert_eq!(
            finished.device_insert_complete.unwrap().outcome,
            hex_session::service::DeviceInsertOutcome::Installed,
        );
        assert!(finished.error.is_none(), "{:?}", finished.error);
        assert_eq!(finished.state.revision, initial.state.revision + 1);
        assert_eq!(finished.state.project.main_devices().len(), 1);
    }
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn native_effect_coordinator_preserves_history_when_plugin_refuses_presentation() {
    const CHILD: &str = "HEX_DESKTOP_PRESENTATION_REFUSAL_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--ignored",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("HEX_ORIGINAL_INSTANCE_VARIANT", "17")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        return;
    }
    let _native = native_fixture();
    let mut h = ResidentHarness::with_plugins(host(), None);
    let initial = h.next();
    assert!(initial.error.is_none());
    h.applied(0);
    let input = request(&initial.state, PluginEffectDestination::Main);
    h.service
        .submit(Request::InsertPluginEffect(input.clone()))
        .unwrap();
    let mut refused = h.next();
    if refused.plugin_effect_complete.is_empty() {
        refused = terminal(&mut h);
    }
    assert!(
        refused.error.as_ref().unwrap().contains("presentation"),
        "unexpected native refusal: {:?}",
        refused.error
    );
    assert_eq!(refused.state.project, initial.state.project);
    assert!(!refused.state.can_undo);
    assert!(!refused.plugin_effect_complete[0].accepted);
    assert!(Arc::ptr_eq(
        &refused.plugin_effect_complete[0].control,
        &input.control
    ));
    let end = Instant::now() + Duration::from_secs(10);
    while h.plugin_records.load(Acquire) != 0 {
        h.render();
        assert!(
            Instant::now() < end,
            "original refused source did not reach actual report recovery"
        );
        std::thread::yield_now();
    }
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn native_effect_coordinator_cancel_or_stop_before_ack_preserves_history_and_recovers_original() {
    let _native = native_fixture();
    for stop in [false, true] {
        let mut h = ResidentHarness::with_plugins(
            host(),
            Some(EffectPresentation {
                input_frames: 0,
                output_frames: 512,
            }),
        );
        let initial = h.next();
        assert!(initial.error.is_none(), "{:?}", initial.error);
        h.applied(0);
        let first = request(&initial.state, PluginEffectDestination::Main);
        h.service
            .submit(Request::InsertPluginEffect(first.clone()))
            .unwrap();
        let pending = h.next();
        assert!(pending.error.is_none(), "{:?}", pending.error);
        assert!(pending.plugin_effect_complete.is_empty());
        wait(|| h.plugin_queued.load(Acquire));
        if stop {
            h.audio.as_ref().unwrap().control.stop();
        } else {
            assert!(first.control.cancel());
        }
        let refused = terminal(&mut h);
        assert!(!refused.request_complete);
        assert!(refused.error.is_some());
        assert_eq!(refused.state.project, initial.state.project);
        assert_eq!(refused.state.revision, initial.state.revision);
        assert!(!refused.state.can_undo);
        assert_eq!(refused.plugin_effect_complete.len(), 1);
        assert!(!refused.plugin_effect_complete[0].accepted);
        assert!(Arc::ptr_eq(
            &refused.plugin_effect_complete[0].control,
            &first.control
        ));
        let end = Instant::now() + Duration::from_secs(10);
        while h.plugin_records.load(Acquire) != 0 {
            h.render();
            assert!(
                Instant::now() < end,
                "original source/endpoint did not reach report recovery"
            );
            std::thread::yield_now();
        }
        let next = request(&refused.state, PluginEffectDestination::Main);
        h.service
            .submit(Request::InsertPluginEffect(next.clone()))
            .unwrap();
        let pending = h.next();
        assert!(pending.error.is_none(), "{:?}", pending.error);
        let accepted = if pending.plugin_effect_complete.is_empty() {
            terminal(&mut h)
        } else {
            pending
        };
        assert!(accepted.error.is_none(), "{:?}", accepted.error);
        assert_eq!(accepted.state.revision, initial.state.revision + 1);
        assert!(
            matches!(accepted.created, Some(Created::Device(id)) if id.value() == initial.state.project.next_identity())
        );
        assert!(accepted.plugin_effect_complete[0].accepted);
        assert!(Arc::ptr_eq(
            &accepted.plugin_effect_complete[0].control,
            &next.control
        ));
    }
}

#[test]
#[ignore = "requires signed SDK receipts and an explicit installed effect catalog entry"]
fn installed_vst3_effect_inserts_and_renders_in_desktop_audio_graph() {
    let _native = native_fixture();
    let bundle = std::env::var("HEX_TEST_VST3_EFFECT_BUNDLE").unwrap();
    let catalog = PathBuf::from(std::env::var_os("HEX_TEST_VST3_EFFECT_CATALOG").unwrap());
    let files = Files::new();
    let rate = 44_100;
    let mut h = ResidentHarness::with_plugins_at_rate(
        host(),
        Some(EffectPresentation {
            input_frames: 0,
            output_frames: 512,
        }),
        rate,
    );
    assert!(h.next().error.is_none());
    let (applied, _) = h.applied(0);
    let imported = h.run(Request::Import(files.wav(rate, 8192)));
    let (applied, _) = h.applied(applied);
    let track = imported.state.project.tracks()[0].id();
    let mut insertion = request(&imported.state, PluginEffectDestination::Track(track));
    insertion.selection =
        installed_selection(&catalog, &bundle, hex_plugin_catalog::PluginRole::Effect).into();
    h.service
        .submit(Request::InsertPluginEffect(insertion))
        .unwrap();
    let accepted = terminal(&mut h);
    assert!(accepted.error.is_none(), "{:?}", accepted.error);
    assert!(accepted.plugin_effect_complete[0].accepted);
    let target = &accepted.state.project.tracks()[0];
    assert_eq!(target.id(), track);
    assert!(accepted.state.project.main_devices().is_empty());
    assert_eq!(target.devices().len(), 1);
    let device = &target.devices()[0];
    let state = hex_plugin_state::decode(device.state()).unwrap();
    assert!(state.component.is_some());
    h.applied(applied);
    assert_eq!(
        h.submitted_observation()
            .unwrap()
            .foreign_processor(device.id().value(), device.state().type_id()),
        Some(true)
    );
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    let mut peak = 0.0_f32;
    for block in 0..24 {
        for sample in h.render_plugin_block().iter().flatten() {
            peak = peak.max(sample.abs());
        }
        wait(|| h.plugin_completed.load(Acquire) > block);
    }
    assert!(peak > 0.001, "{bundle} returned silent PCM");
    println!("{bundle} arrangement effect at {rate} hz peak={peak}");
}

#[test]
#[ignore = "explicit original SDK helper receipt required"]
fn native_effect_profile_admits_signed_host_and_all_control_records() {
    let _native = native_fixture();
    let policy = AudioPolicy::new().unwrap();
    let mut plugins = crate::native_audio::plugins::Plugins::with_fixture(host(), None);
    let (mut output, backend) =
        hex_audio::worker_fixture::open_after_retirement(44_100, false).unwrap();
    let control = output.publication.control().unwrap();
    policy.configure(control).unwrap();
    plugins.configure(control, policy.plugins).unwrap();
    assert!(plugins.pool_held);
    drop(backend);
    output.publication.close();
}

#[test]
#[ignore = "explicit original SDK helper receipt required"]
fn native_effect_metadata_hold_survives_profile_refusal_without_opening_a_device() {
    let (sender, _events) = mpsc::sync_channel(4);
    let mut sink = NativeAudioSink::new(sender);
    sink.plugins = crate::native_audio::plugins::Plugins::with_fixture(host(), None);
    assert!(!sink.plugins.pool_held);
    let held = sink.native_sampler_hold();
    let reservation = sink.policy.as_ref().unwrap().plugins.control_bytes;
    assert_eq!(held.retained_bytes, reservation);
    assert_eq!(held.construction_bytes, reservation);
    sink.plugins
        .refuse_profile("fixture backend profile unavailable".into());
    sink.plugins.fresh_output();
    assert!(!sink.plugins.pool_held);
    let retained = sink.native_sampler_hold();
    assert_eq!(retained.retained_bytes, held.retained_bytes);
    assert_eq!(retained.construction_bytes, held.construction_bytes);
    assert!(!sink.plugins.wants_profile());
}

#[test]
#[ignore = "explicit original SDK helper receipt required"]
fn native_effect_profile_recovers_on_a_new_output_at_the_same_rate() {
    let _native = native_fixture();
    let (sender, events) = mpsc::sync_channel(4);
    let mut sink = NativeAudioSink::new(sender);
    sink.plugins = crate::native_audio::plugins::Plugins::with_fixture(host(), None);
    let service = Service::new(44_100, 8, 0).unwrap();
    let source = unsealed_admission::next_snapshot(&service);
    let generation = source.context().project_generation;
    sink.canonical_changed(source);

    // Reproduce a failed bridge open followed by an unavailable fallback.
    sink.restart_audio(generation, 2).unwrap();
    let missing = "selected audio output device is unavailable";
    sink.plugins.refuse_profile(missing.into());
    sink.hooks.output_factory = Some(Box::new(move |_| Err(missing.into())));
    sink.poll();
    assert!(matches!(
        events.try_recv(),
        Ok(EditorAudioEvent::Unavailable {
            restart_request: Some(2),
            ..
        })
    ));
    assert!(!sink.plugins.wants_profile());

    let (output, backend) = hex_audio::worker_fixture::open_after_retirement(44_100, true).unwrap();
    let mut replacement = Some(output);
    sink.hooks.output_factory = Some(Box::new(move |_| Ok(replacement.take())));
    sink.restart_audio(generation, 3).unwrap();
    assert!(sink.plugins.wants_profile());
    assert!(!sink.plugins.pool_held);
    sink.poll();
    assert!(matches!(
        events.try_recv(),
        Ok(EditorAudioEvent::Opened {
            restart_request: Some(3),
            ..
        })
    ));
    assert!(sink.plugins.pool_held);
    drop(backend);
    sink.close();
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn staged_vst3_cancel_and_install_compete_while_the_session_worker_is_parked() {
    use hex_session::service::{DeviceInsertCompletion, DeviceInsertOutcome};

    let _native = native_fixture();
    for cancel_first in [true, false] {
        let mut h = ResidentHarness::with_plugins(
            host(),
            Some(EffectPresentation {
                input_frames: 0,
                output_frames: 512,
            }),
        );
        let initial = h.next();
        assert!(initial.error.is_none(), "{:?}", initial.error);
        h.applied(0);
        let predecessor = h
            .audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .recording_source()
            .unwrap();
        let (prepared, enqueue, _busy) = h.probe_next_native_publication();
        let (submitted, resume) = h.probe_next_submitted_device_insert();
        let input = request(&initial.state, PluginEffectDestination::Main);
        h.service
            .submit(Request::InsertPluginEffect(input.clone()))
            .unwrap();
        let preparing = h.next();
        assert!(preparing.error.is_none(), "{:?}", preparing.error);
        assert_eq!(preparing.state.project, initial.state.project);
        // Pump the original SDK endpoint to readiness. Stop driving the real
        // callback at the pre-enqueue gate, then park the worker on the other
        // side of enqueue so the test alone chooses the admission ordering.
        let deadline = Instant::now() + Duration::from_secs(2);
        while prepared.try_recv().is_err() {
            h.pump();
            h.render_worker_step();
            if let Ok(event) = h.service.try_event() {
                panic!(
                    "insert completed before preparing its graph: {:?}",
                    event.error
                );
            }
            assert!(Instant::now() < deadline, "graph preparation stalled");
            std::thread::yield_now();
        }
        enqueue.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let submission = loop {
            if let Ok(submission) = submitted.try_recv() {
                break submission;
            }
            h.pump();
            if let Ok(event) = h.service.try_event() {
                panic!(
                    "insert completed before graph submission: {:?}",
                    event.error
                );
            }
            assert!(
                Instant::now() < deadline,
                "graph submission stalled: {:?}",
                *h.plugin_failure.lock().unwrap(),
            );
            std::thread::yield_now();
        };
        assert_eq!(submission.output_identity, predecessor.output_identity);
        assert!(submission.audio_revision > predecessor.audio_revision);
        assert!(h.service.try_event().is_err());

        if cancel_first {
            assert!(input.control.cancel());
        }
        assert_eq!(h.render(), [[0.0; 2]; 64]);
        let installed = h
            .audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .recording_source()
            .unwrap();
        if cancel_first {
            assert_eq!(installed, predecessor);
        } else {
            assert_eq!(installed.audio_revision, submission.audio_revision);
            assert_eq!(installed.context, submission.context);
            assert!(!input.control.cancel());
        }
        resume.send(()).unwrap();

        let event = terminal(&mut h);
        assert_eq!(
            event.device_insert_complete,
            Some(DeviceInsertCompletion {
                submission,
                outcome: if cancel_first {
                    DeviceInsertOutcome::Cancelled
                } else {
                    DeviceInsertOutcome::Installed
                },
            }),
        );
        assert_eq!(event.plugin_effect_complete[0].accepted, !cancel_first);
        assert_eq!(
            event.state.project.main_devices().len(),
            usize::from(!cancel_first)
        );
        assert_eq!(event.state.can_undo, !cancel_first);
    }
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn confirmed_vst3_insert_keeps_the_prepared_worker_and_output() {
    use hex_session::service::DeviceInsertOutcome;

    fn status(h: &ResidentHarness) -> &hex_audio::prepared::Status {
        h.audio.as_ref().unwrap().status().unwrap()
    }

    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_plugins(
        host(),
        Some(EffectPresentation {
            input_frames: 0,
            output_frames: 512,
        }),
    );
    assert!(h.next().error.is_none());
    let (applied, _) = h.applied(0);
    assert!(
        h.run(Request::Import(files.wav(48_000, 8192)))
            .error
            .is_none()
    );
    let (applied, _) = h.applied(applied);
    let original = h
        .run(Request::Edit(Command::from(
            hex_project::TrackCommand::SetLoopRegion {
                start: 0,
                end: 8192,
                enabled: true,
            },
        )))
        .state;
    h.applied(applied);
    let predecessor = status(&h).recording_source().unwrap();
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    assert_eq!(h.render(), [[0.25; 2]; 64]);

    let (submitted, resume) = h.probe_next_submitted_device_insert();
    let input = request(&original, PluginEffectDestination::Main);
    h.run(Request::InsertPluginEffect(input.clone()));
    let mut first = None;
    wait(|| {
        first = submitted.try_recv().ok();
        if first.is_some() {
            return true;
        }
        if let Ok(event) = h.service.try_event() {
            panic!(
                "hosted insert completed before graph admission: {:?}",
                event.error
            );
        }
        h.pump();
        h.render();
        false
    });
    let first = first.unwrap();
    let binding = h.plugin_progress.lock().unwrap().binding.unwrap();
    h.render();
    resume.send(()).unwrap();
    let offer = loop {
        let offered = h.next();
        assert!(offered.error.is_none(), "{:?}", offered.error);
        assert_eq!(offered.state.project, original.project);
        assert!(offered.device_insert_complete.is_none());
        if let Some(offer) = offered.device_insert_confirmation {
            break offer;
        }
    };
    assert_eq!(offer.submission(), first);
    assert_eq!(status(&h).recording_source(), Some(predecessor));
    // Measure away from the source's own loop-edge fade, after a full pass
    // so the Arrangement and performance clocks are demonstrably different.
    let away_from_loop_edge = |h: &ResidentHarness| {
        status(h).performance_frame.load(Acquire) >= 8192
            && (512..7168).contains(&status(h).position.load(Acquire))
    };
    for _ in 0..256 {
        if away_from_loop_edge(&h) {
            break;
        }
        h.render();
    }
    assert!(away_from_loop_edge(&h));
    assert_eq!(h.render(), [[0.25; 2]; 64]);

    let (submitted, resume) = h.probe_next_submitted_device_insert();
    assert!(offer.proceed());
    let confirmed = submitted.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(confirmed.context, first.context);
    assert_eq!(confirmed.output_identity, predecessor.output_identity);
    assert_ne!(confirmed.audio_revision, first.audio_revision);
    resume.send(()).unwrap();
    let position = status(&h).position.load(Acquire);
    let performance = status(&h).performance_frame.load(Acquire);
    let faded = h.render_plugin_block();
    assert_eq!(faded[0], [0.25 * 127.0 / 128.0; 2]);
    assert!(faded[127..].iter().all(|frame| *frame == [0.0; 2]));
    assert_eq!(status(&h).recording_source(), Some(predecessor));
    assert_eq!(
        status(&h).performance_frame.load(Acquire),
        performance + 128
    );
    assert_eq!(status(&h).position.load(Acquire), (position + 128) % 8192);

    let first_block = h.render_plugin_block();
    let installed = h.next();
    assert!(installed.error.is_none(), "{:?}", installed.error);
    assert_eq!(
        installed.device_insert_complete.unwrap().submission,
        confirmed
    );
    assert_eq!(
        installed.device_insert_complete.unwrap().outcome,
        DeviceInsertOutcome::Installed
    );
    assert!(installed.plugin_effect_complete[0].accepted);
    assert!(Arc::ptr_eq(
        &installed.plugin_effect_complete[0].control,
        &input.control
    ));
    assert_eq!(installed.state.revision, original.revision + 1);
    let device = installed.state.project.main_devices()[0].id().value();
    assert_eq!(status(&h).position.load(Acquire), (position + 384) % 8192);
    assert_eq!(
        status(&h).performance_frame.load(Acquire),
        performance + 384
    );
    assert!(status(&h).playing.load(Acquire));
    wait(|| {
        h.plugin_progress
            .lock()
            .unwrap()
            .source_bindings
            .iter()
            .flatten()
            .any(|&(id, active, _)| id == device && active == binding)
    });
    assert_eq!(h.plugin_records.load(Acquire), 1);
    assert_eq!(first_block, [[0.0; 2]; 256]);
    wait(|| h.plugin_completed.load(Acquire) >= 1);
    assert_eq!(h.render_plugin_block(), [[0.0; 2]; 256]);
    wait(|| h.plugin_completed.load(Acquire) >= 2);
    assert_eq!(h.render_plugin_block(), [[0.125; 2]; 256]);
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn resident_vst3_insertion_keeps_an_eq_write_accepted_while_native_facts_wait() {
    held_vst3_preparation_accepts_eq_change(false);
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn resident_vst3_insertion_waits_for_the_eq_gesture_and_keeps_its_endpoint() {
    held_vst3_preparation_accepts_eq_change(true);
}

fn held_vst3_preparation_accepts_eq_change(through_gesture: bool) {
    use hex_session::device_gesture::{
        GestureKey, GestureRequest, GestureTarget, ParameterId, ParameterValue,
    };

    let _native = native_fixture();
    let files = Files::new();
    let (reached, facts) = mpsc::sync_channel(1);
    let (resume, resumed) = mpsc::sync_channel(1);
    let mut h = ResidentHarness::with_plugins_paused_at_facts(
        host(),
        Some(EffectPresentation {
            input_frames: 0,
            output_frames: 512,
        }),
        crate::native_audio::plugins::FactsGate::new(reached, resumed),
        None,
    );
    assert!(h.next().error.is_none());
    let (applied, _) = h.applied(0);
    h.run(Request::Import(files.wav(48_000, 8192)));
    let (applied, _) = h.applied(applied);
    h.run(Request::Edit(Command::from(
        hex_project::TrackCommand::SetLoopRegion {
            start: 0,
            end: 8192,
            enabled: true,
        },
    )));
    let (applied, _) = h.applied(applied);
    let eq = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Effect,
        hex_engine::DeviceTypeId::from_static("hex.eq"),
    )
    .unwrap();
    let before = h.run(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertMainDevice {
            before: None,
            state: eq,
        },
    )));
    let (applied, _) = h.applied(applied);
    let device = before.state.project.main_devices()[0].id();
    h.enable_confirmed_device_inserts();
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    assert_eq!(h.render(), [[0.25; 2]; 64]);

    let request = request(&before.state, PluginEffectDestination::Main);
    h.run(Request::InsertPluginEffect(request.clone()));
    facts.recv_timeout(Duration::from_secs(2)).unwrap();
    let binding = h.plugin_progress.lock().unwrap().binding.unwrap();
    let parameter = ParameterId::from_static(202);
    let value = ParameterValue::Float(0.5);
    let assert_eq_gain = |h: &ResidentHarness| {
        for _ in 0..16 {
            h.render();
        }
        let settled = h.render();
        assert!(
            settled
                .into_iter()
                .flatten()
                .all(|sample| (sample - 0.125).abs() < 1e-5),
            "accepted EQ output gain did not settle: first={:?}, last={:?}",
            settled[0],
            settled[63],
        );
    };
    let edited = if through_gesture {
        let key = GestureKey {
            generation: request.context.project_generation,
            token: 1,
        };
        let begin = h.run(Request::device_gesture(GestureRequest::Begin {
            key,
            target: GestureTarget::DeviceParameter { device, parameter },
        }));
        assert!(begin.gesture_ack.unwrap().accepted);
        let change = h.run(Request::device_gesture(GestureRequest::Change {
            key,
            sequence: 1,
            value,
        }));
        assert!(change.gesture_ack.unwrap().accepted);
        assert_eq!(change.state.project, before.state.project);
        assert!(change.plugin_effect_complete.is_empty());
        // The live parameter changes PCM without publishing another graph.
        assert_eq_gain(&h);
        let status = h.audio.as_ref().unwrap().status().unwrap();
        assert_eq!(status.applied_revision.load(Acquire), applied);

        resume.send(()).unwrap();
        let during = h.run(Request::QueryDeviceAutomationCloseSafety { request_id: 7 });
        assert_eq!(during.active_device_gesture.unwrap().key, key);
        assert!(during.plugin_effect_complete.is_empty());
        assert!(!h.plugin_progress.lock().unwrap().facts_attempt_from_session);
        let terminal = h.run(Request::device_gesture(GestureRequest::Commit {
            key,
            sequence: 2,
            manual_edit: true,
            value,
        }));
        assert!(terminal.gesture_ack.as_ref().unwrap().accepted);
        assert!(terminal.active_device_gesture.is_none());
        terminal
    } else {
        h.run(Request::SetDeviceParameter {
            device,
            parameter,
            value,
        })
    };
    assert!(edited.plugin_effect_complete.is_empty());
    assert_eq!(edited.state.revision, before.state.revision + 1);
    let (_, metadata) = h.applied(applied);
    assert_eq!(metadata.context.editor_revision, edited.state.revision);
    assert_eq_gain(&h);

    if !through_gesture {
        resume.send(()).unwrap();
    }
    let mut installed = None;
    wait(|| {
        h.pump();
        h.render();
        if let Ok(event) = h.service.try_event() {
            assert!(event.error.is_none(), "{:?}", event.error);
            if let Some(offer) = &event.device_insert_confirmation {
                assert!(offer.proceed());
            }
            if !event.plugin_effect_complete.is_empty() {
                installed = Some(event);
            }
        }
        installed.is_some()
    });
    let installed = installed.unwrap();
    assert!(installed.plugin_effect_complete[0].accepted);
    assert!(Arc::ptr_eq(
        &installed.plugin_effect_complete[0].control,
        &request.control
    ));
    assert_eq!(installed.state.revision, edited.state.revision + 1);
    assert_eq!(installed.state.project.main_devices().len(), 2);
    assert_eq!(
        installed.state.project.device(device),
        edited.state.project.device(device)
    );
    assert_eq!(h.plugin_progress.lock().unwrap().binding, Some(binding));
    let terminal = installed.device_insert_complete.unwrap();
    assert_eq!(
        terminal.outcome,
        hex_session::service::DeviceInsertOutcome::Installed
    );
    let source = h
        .audio
        .as_ref()
        .unwrap()
        .status()
        .unwrap()
        .recording_source()
        .unwrap();
    assert_eq!(source.context, terminal.submission.context);
    assert_eq!(source.audio_revision, terminal.submission.audio_revision);
}
