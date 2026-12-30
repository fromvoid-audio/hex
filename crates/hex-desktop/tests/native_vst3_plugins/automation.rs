//! Signed controller eligibility and ordinary Session authoring.
use super::*;
use hex_project::{
    AutomationInterpolation, AutomationPoint, AutomationValue, BeatTime, DeviceAutomationTarget,
};

#[test]
#[ignore = "explicit source-bound signed SDK receipts required"]
fn fresh_selected_lookup_finds_raw_zero_beyond_the_first_page_without_inventory() {
    const CHILD: &str = "HEX_DESKTOP_SELECTED_LOOKUP_CHILD";
    const INVENTORY: u16 = 4274;
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--ignored",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("HEX_ORIGINAL_INSTANCE_VARIANT", "80")
            .env("HEX_ORIGINAL_PARAMETER_INVENTORY", INVENTORY.to_string())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        print!("{}", String::from_utf8_lossy(&output.stdout));
        return;
    }
    let _native = native_fixture();
    let (mut output, mut backend) = hex_audio::worker_fixture::open(48_000).unwrap();
    let control = output.publication.control().unwrap();
    control
        .configure_device_resource_publication_on_control(
            hex_engine::AudioStorageLedgerReservation {
                data_rows: 4096,
                handle_rows: 4096,
                root_rows: 128,
                max_retained_bytes: 32 * 1024 * 1024,
                max_construction_peak_bytes: 32 * 1024 * 1024,
            },
        )
        .unwrap();
    let source = Hosting::source_data_reservation().unwrap();
    let (retained, peak) = source.pool_data_bytes(1).unwrap();
    control
        .configure_ordinary_streaming_on_control(
            hex_audio::AudioCandidateDomainReservation {
                max_retained_data_bytes: retained + 192 * 1024 * 1024,
                max_construction_peak_data_bytes: peak + 192 * 1024 * 1024,
            },
            3,
            4096,
        )
        .unwrap();
    control
        .configure_native_source_preparation(1, source)
        .unwrap();
    let host = host();
    let selected = selection();
    let binding = host
        .begin_on_control(
            control,
            hex_audio::plugin_effects::BeginEffectRequest {
                selection: hex_audio::plugin_effects::EffectSelection {
                    module: &selected.module,
                    executable: &selected.executable,
                    cid: selected.cid,
                    executable_sha256: &selected.executable_sha256,
                    info_sha256: &selected.info_sha256,
                },
                owner: PluginEffectDestination::Main.owner(),
                device_id: 1,
                graph: 1,
                sample_rate: 48_000,
                profile: hex_audio::plugin_effects::PluginProfile::Effect,
                restore: None,
                timings: None,
            },
        )
        .unwrap();
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        match control.native_source_preparation_progress(binding) {
            Some(hex_audio::NativeSourcePreparationProgress::Facts(_)) => host
                .complete_on_control(
                    control,
                    binding,
                    hex_audio::plugin_effects::EffectPresentationPlan::KnownOutput(512),
                )
                .unwrap(),
            Some(hex_audio::NativeSourcePreparationProgress::Prepared { presentation, .. }) => {
                assert_eq!(
                    presentation,
                    hex_audio::plugin_effects::EffectPresentationReceipt::OutputKnown,
                );
                control
                    .start_native_effect_with_authored_selection(binding, None)
                    .unwrap();
            }
            Some(hex_audio::NativeSourcePreparationProgress::Effect { .. }) => break,
            _ => {
                assert!(Instant::now() < until);
                std::thread::yield_now();
            }
        }
    }
    // The signed fixture puts raw ID zero last in enumeration order.
    let page_size = u16::try_from(hex_audio::plugin_worker::PARAMETER_PAGE_SIZE).unwrap();
    let last_page = (INVENTORY - 1) / page_size * page_size;
    assert!(last_page > page_size, "fixture needs a stale middle page");
    for hint in [None, Some(last_page), Some(page_size)] {
        assert_eq!(
            crate::native_audio::plugins::Plugins::lookup_authored_target_for_test(
                control, binding, 0, hint
            )
            .unwrap(),
            (0, last_page)
        );
    }
    assert!(
        crate::native_audio::plugins::Plugins::lookup_authored_target_for_test(
            control,
            binding,
            i32::MAX as u32,
            None
        )
        .is_err()
    );
    assert!(
        crate::native_audio::plugins::Plugins::lookup_authored_target_for_test(
            control,
            hex_audio::plugin_effects::EffectBinding {
                epoch: binding.epoch + 1,
                ..binding
            },
            0,
            None
        )
        .is_err()
    );
    control.retire_native_source_preparation(binding);
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        control.reclaim();
        if control.recover_native_source_preparation(binding).is_some() {
            break;
        }
        assert!(Instant::now() < until, "lookup source disposal");
        std::thread::yield_now();
    }
    drop(output);
    backend.close();
}

pub(super) fn edit_with_running_callback(h: &mut ResidentHarness, request: Request) -> Event {
    h.service.submit(request).unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        h.pump();
        // This is a headless callback driver, not a physical device clock.
        // Observe actual native completion before accelerating another quantum;
        // otherwise this control loop can manufacture missed worker deadlines.
        h.render_worker_step();
        if let Ok(event) = h.service.try_event() {
            return event;
        }
        assert!(Instant::now() < until, "vst3 lane edit did not complete");
        std::thread::yield_now();
    }
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn signed_vst3_rows_admit_only_matching_arrangement_lane_edits() {
    const CHILD: &str = "HEX_DESKTOP_TEST_VST3_LANES_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let name = std::thread::current().name().unwrap().to_owned();
        for variant in ["92", "81", "83", "84"] {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &name, "--ignored", "--nocapture"])
                .env(CHILD, variant)
                .env("HEX_ORIGINAL_INSTANCE_VARIANT", variant)
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "variant {variant}\n{}\n{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
        }
        return;
    }
    let variant = std::env::var(CHILD).unwrap();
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
    let insert = request(&initial.state, PluginEffectDestination::Main);
    let exact_class = vst3_class(&insert.selection);
    h.run(Request::InsertPluginEffect(insert));
    let accepted = terminal(&mut h);
    assert!(accepted.error.is_none(), "{:?}", accepted.error);
    let (applied, metadata) = h.applied(1);
    let device = accepted.state.project.main_devices()[0].id();
    let query = hex_session::service::PluginParameterQuery {
        context: metadata.context,
        device,
        output_identity: h.audio.as_ref().unwrap().control.output_identity().unwrap(),
        request_id: 1,
        page_first: None,
    };
    assert_eq!(
        h.run(Request::QueryPluginParameters(query)).state.revision,
        accepted.state.revision
    );
    let observed = h.next();
    assert_eq!(observed.state.project, accepted.state.project);
    let observed = observed.plugin_parameters.unwrap();
    let original_binding = observed.source.unwrap();
    let rows = observed.rows.unwrap();
    let [row] = rows.as_slice() else {
        panic!("expected one SDK parameter")
    };
    let eligible = variant == "92" || variant == "81";
    assert_eq!(row.automation_class, eligible.then_some(exact_class));
    assert_eq!(row.editable, eligible);
    assert_eq!(row.id, if variant == "92" { 0 } else { 7 });
    assert_eq!(row.steps, if variant == "81" { 3 } else { 0 });

    let target = DeviceAutomationTarget::Vst3 { parameter: row.id };
    let point = |beat, value, outgoing| AutomationPoint {
        beat,
        value: AutomationValue::new(value).unwrap(),
        outgoing,
    };
    let points = vec![
        point(
            BeatTime::ZERO,
            0.0,
            if row.steps == 0 {
                AutomationInterpolation::Linear
            } else {
                AutomationInterpolation::Step
            },
        ),
        point(
            BeatTime::from_ratio(1, 1).unwrap(),
            1.0,
            AutomationInterpolation::Step,
        ),
    ];
    let edit = |revision, vst3_class, points| Request::DeviceAutomation {
        track: None,
        project_generation: metadata.context.project_generation,
        revision,
        device,
        target,
        vst3_class,
        points,
    };
    let revision = accepted.state.revision;
    for refused in [
        edit(revision - 1, Some(exact_class), points.clone()),
        edit(revision, Some([0xa3; 16]), points.clone()),
    ] {
        h.service.submit(refused).unwrap();
        let refused = h.next();
        assert!(refused.error.is_some());
        assert_eq!(refused.state.project, accepted.state.project);
        assert_eq!(refused.state.revision, revision);
    }
    let event =
        edit_with_running_callback(&mut h, edit(revision, Some(exact_class), points.clone()));
    if !eligible {
        assert!(
            event.error.is_some(),
            "unsupported SDK parameter was admitted"
        );
        assert_eq!(event.state.project, accepted.state.project);
        assert_eq!(event.state.revision, revision);
        return;
    }
    assert!(event.error.is_none(), "{:?}", event.error);
    assert_eq!(event.state.revision, revision + 1);
    let (mut applied, applied_metadata) = h.applied(applied);
    if variant == "92" {
        assert!(
            !h.audio
                .as_ref()
                .unwrap()
                .status()
                .unwrap()
                .playing
                .load(Acquire)
        );
        let query = hex_session::service::PluginParameterQuery {
            context: applied_metadata.context,
            request_id: 2,
            ..query
        };
        h.run(Request::QueryPluginParameters(query));
        let observed = h.next().plugin_parameters.unwrap();
        let successor = observed.source.unwrap();
        assert_eq!(
            successor, original_binding,
            "lane-only automation edit retains the effect's original worker"
        );
    }
    let lane = event
        .state
        .project
        .device(device)
        .unwrap()
        .automation_target(target)
        .unwrap();
    assert_eq!(lane.vst3_class, Some(exact_class));
    assert_eq!(lane.points, points);

    let undone = edit_with_running_callback(&mut h, Request::Undo);
    assert!(undone.error.is_none(), "{:?}", undone.error);
    assert_eq!(undone.state.project, accepted.state.project);
    applied = h.applied(applied).0;
    let redone = edit_with_running_callback(&mut h, Request::Redo);
    assert!(redone.error.is_none(), "{:?}", redone.error);
    assert_eq!(redone.state.project, event.state.project);
    let applied = h.applied(applied).0;

    let files = Files::new();
    let path = files.0.join("authored-vst3.hex");
    hex_storage::save_new(&path, &redone.state.project).unwrap();
    assert_eq!(hex_storage::load(&path).unwrap(), *redone.state.project);

    if variant == "92" {
        use hex_project::AutomationReadSelection as Read;
        use hex_session::service::DeviceAutomationControlEdit as Edit;
        h.audio
            .as_mut()
            .unwrap()
            .control
            .command(PlaybackCommand::Play)
            .unwrap();
        h.render();
        assert!(
            h.audio
                .as_ref()
                .unwrap()
                .status()
                .unwrap()
                .playing
                .load(Acquire)
        );
        let select = |revision, class, selection| Request::DeviceAutomationControl {
            project_generation: metadata.context.project_generation,
            revision,
            edit: Edit::ReadSelection {
                device,
                target,
                vst3_class: Some(class),
                selection,
            },
        };
        let refused = edit_with_running_callback(
            &mut h,
            select(redone.state.revision, [0x35; 16], Read::Base),
        );
        assert!(refused.error.is_some());
        assert_eq!(refused.state.project, redone.state.project);
        assert_eq!(refused.state.revision, redone.state.revision);
        let overridden = edit_with_running_callback(
            &mut h,
            select(redone.state.revision, exact_class, Read::Base),
        );
        assert!(overridden.error.is_none(), "{:?}", overridden.error);
        let mut expected = lane.clone();
        expected.read_selection = Read::Base;
        assert_eq!(
            overridden
                .state
                .project
                .device(device)
                .unwrap()
                .automation_target(target),
            Some(&expected)
        );
        assert_eq!(overridden.state.revision, redone.state.revision + 1);
        let applied = h.applied(applied).0;
        let restored = edit_with_running_callback(
            &mut h,
            select(overridden.state.revision, exact_class, Read::Authored),
        );
        assert!(restored.error.is_none(), "{:?}", restored.error);
        assert_eq!(restored.state.project, redone.state.project);
        let applied = h.applied(applied).0;
        let undone = edit_with_running_callback(&mut h, Request::Undo);
        assert!(undone.error.is_none(), "{:?}", undone.error);
        assert_eq!(undone.state.project, overridden.state.project);
        let applied = h.applied(applied).0;
        let redone = edit_with_running_callback(&mut h, Request::Redo);
        assert!(redone.error.is_none(), "{:?}", redone.error);
        assert_eq!(redone.state.project, restored.state.project);
        let (applied, source) = h.applied(applied);

        // A held edit must reach the running worker before the canonical
        // request, then commit exactly once without replacing that worker.
        use crate::native_audio::tests::resident_preview::APPLIED_LIVE_PREVIEWS;
        let receipts = APPLIED_LIVE_PREVIEWS.load(Acquire);
        let mut changed = points.clone();
        changed[0].value = AutomationValue::new(0.75).unwrap();
        h.service.audition_arrangement_automation(Some(
            hex_session::service::ArrangementAutomationAudition {
                track: None,
                context: source.context,
                device,
                target,
                vst3_class: Some(exact_class),
                points: changed.clone().into(),
            },
        ));
        // A curve patch on an existing lane is acknowledged in place.
        // This isolated SDK child has exactly one live preview.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while APPLIED_LIVE_PREVIEWS.load(Acquire) == receipts {
            h.pump();
            h.render_worker_step();
            assert!(
                std::time::Instant::now() < deadline,
                "held curve was not applied"
            );
            std::thread::yield_now();
        }
        let status = h.audio.as_ref().unwrap().status().unwrap();
        assert_eq!(status.applied_revision.load(Acquire), applied);
        assert_eq!(status.recording_source().unwrap().context, source.context);
        h.service.finish_arrangement_automation_audition();
        let committed = edit_with_running_callback(
            &mut h,
            edit(redone.state.revision, Some(exact_class), changed),
        );
        assert!(committed.error.is_none(), "{:?}", committed.error);
        assert_eq!(committed.state.revision, redone.state.revision + 1);
        let (_, updated) = h.applied(applied);
        h.run(Request::QueryPluginParameters(
            hex_session::service::PluginParameterQuery {
                context: updated.context,
                request_id: 3,
                ..query
            },
        ));
        assert_eq!(
            h.next().plugin_parameters.unwrap().source,
            Some(original_binding)
        );
    }
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn eq_creation_commits_and_cancels_after_vst3_worker_receives_the_preview() {
    use hex_devices::eq::{EqState, Node, NodeId};
    use hex_session::device_gesture::{EqNodeCreationSnapshot, GestureKey, GestureRequest};

    const CHILD: &str = "HEX_DESKTOP_EQ_VST3_PREVIEW_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--ignored",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("HEX_ORIGINAL_INSTANCE_VARIANT", "92")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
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
    assert!(initial.error.is_none());
    let (mut applied, _) = h.applied(0);
    let added = h.run(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertMainDevice {
            before: None,
            state: EqState::default().encode().unwrap(),
        },
    )));
    let Some(Created::Device(eq)) = added.created else {
        panic!("eq device");
    };
    (applied, _) = h.applied(applied);

    let insert = request(&added.state, PluginEffectDestination::Main);
    let class = vst3_class(&insert.selection);
    h.run(Request::InsertPluginEffect(insert));
    let accepted = terminal(&mut h);
    assert!(accepted.plugin_effect_complete[0].accepted);
    let plugin = accepted.state.project.main_devices()[1].id();
    let (revision, metadata) = h.applied(applied);
    let generation = metadata.context.project_generation;
    let authored = edit_with_running_callback(
        &mut h,
        Request::DeviceAutomation {
            track: None,
            project_generation: generation,
            revision: accepted.state.revision,
            device: plugin,
            target: DeviceAutomationTarget::Vst3 { parameter: 0 },
            vst3_class: Some(class),
            points: vec![AutomationPoint {
                beat: BeatTime::ZERO,
                value: AutomationValue::new(0.4).unwrap(),
                outgoing: AutomationInterpolation::Step,
            }],
        },
    );
    assert!(authored.error.is_none(), "{:?}", authored.error);
    (applied, _) = h.applied(revision);
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();

    let before = &authored.state.project;
    let begin = |h: &mut ResidentHarness, token, project: &hex_project::Project| {
        let key = GestureKey { generation, token };
        let next = project.next_identity();
        let node = Node::new(NodeId::new(next).unwrap(), 750.0, 12.0, 0).unwrap();
        let draft =
            EqNodeCreationSnapshot::new(node, project.device(eq).unwrap().active_variant(), next)
                .unwrap();
        let event = h.run(Request::device_gesture(GestureRequest::BeginEqCreation {
            key,
            device: eq,
            snapshot: draft,
        }));
        assert!(event.gesture_ack.unwrap().accepted);
        (key, draft)
    };
    let render_preview = |h: &mut ResidentHarness, applied, key, sequence, draft| {
        let request = Request::device_gesture(GestureRequest::ChangeEqCreation {
            key,
            sequence,
            snapshot: draft,
        });
        let event = if key.token == 1 && sequence == 1 {
            // Force a real busy borrow after source selection, before compilation.
            let (attempt, resume) = h.probe_next_native_definition();
            h.service.submit(request).unwrap();
            let timeout = Duration::from_secs(2);
            attempt.recv_timeout(timeout).unwrap();
            let (held, observed) = std::sync::mpsc::sync_channel(1);
            let (release, released) = std::sync::mpsc::sync_channel(1);
            let holder = h.hold_native_work_on_control(held, released);
            observed.recv_timeout(timeout).unwrap();
            resume.send(()).unwrap();
            let busy = attempt.recv_timeout(timeout);
            release.send(()).unwrap();
            holder.join().unwrap();
            busy.expect("observed native definition contention");
            h.next()
        } else {
            edit_with_running_callback(h, request)
        };
        let ack = event.gesture_ack.unwrap();
        assert!(ack.accepted, "{ack:?}");
        assert_eq!((ack.key, ack.sequence), (key, sequence));
        let applied = if sequence == 1 {
            let (revision, metadata) = h.applied(applied);
            let preview = metadata.device_preview.unwrap();
            assert_eq!((preview.key, preview.sequence), (key, sequence));
            revision
        } else {
            // Held motion updates the installed preview in place.
            let (revision, metadata) = h.submitted.unwrap();
            assert_eq!(revision, applied);
            let preview = metadata.device_preview.unwrap();
            assert_eq!((preview.key, preview.sequence), (key, 1));
            applied
        };
        for _ in 0..8 {
            h.render_worker_step();
        }
        applied
    };
    let (key, mut draft) = begin(&mut h, 1, before);
    applied = render_preview(&mut h, applied, key, 1, draft);
    draft.node.gain_db = -6.0;
    applied = render_preview(&mut h, applied, key, 2, draft);
    let committed = edit_with_running_callback(
        &mut h,
        Request::device_gesture(GestureRequest::CommitEqCreation {
            key,
            sequence: 3,
            snapshot: draft,
        }),
    );
    let ack = committed.gesture_ack.unwrap();
    assert!(ack.accepted, "{ack:?}");
    assert_eq!(committed.state.revision, authored.state.revision + 1);
    assert_eq!(
        EqState::decode(committed.state.project.device(eq).unwrap().state())
            .unwrap()
            .nodes
            .as_slice(),
        &[draft.node],
    );
    let (revision, metadata) = h.applied(applied);
    assert!(metadata.device_preview.is_none());

    let undone = edit_with_running_callback(&mut h, Request::Undo);
    assert_eq!(undone.state.project.device(eq), before.device(eq));
    (applied, _) = h.applied(revision);
    let redone = edit_with_running_callback(&mut h, Request::Redo);
    assert_eq!(redone.state.project, committed.state.project);
    (applied, _) = h.applied(applied);

    let (key, draft) = begin(&mut h, 2, &redone.state.project);
    applied = render_preview(&mut h, applied, key, 1, draft);
    let cancelled = edit_with_running_callback(
        &mut h,
        Request::device_gesture(GestureRequest::Cancel { key }),
    );
    assert!(cancelled.gesture_ack.unwrap().accepted);
    assert_eq!(cancelled.state.project, redone.state.project);
    assert_eq!(cancelled.state.revision, redone.state.revision);
    let (applied, metadata) = h.applied(applied);
    assert!(metadata.device_preview.is_none());

    // Recording a later band commits two lanes alongside the hosted
    // automation, even after the preceding preview has been cancelled.
    let (key, mut draft) = begin(&mut h, 3, &cancelled.state.project);
    let clock = |frame| hex_session::automation_pass::AutomationPassClock {
        performance_frame: frame,
        content_frame: frame,
        loop_pass: 0,
    };
    let position = |h: &ResidentHarness| {
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .position
            .load(Acquire)
    };
    let mut take = hex_session::device_gesture::EqCreationRecording::new(key, draft);
    take.push(draft, clock(position(&h))).unwrap();
    let applied = render_preview(&mut h, applied, key, 1, draft);
    draft.node.frequency_hz = 1300.;
    draft.node.gain_db = 3.;
    let release = position(&h);
    take.push(draft, clock(release)).unwrap();
    let recorded = edit_with_running_callback(
        &mut h,
        Request::device_gesture(GestureRequest::CommitRecordedEqCreation {
            key,
            sequence: 2,
            snapshot: draft,
            recording: std::sync::Arc::new(take),
            end: clock(release + 1),
        }),
    );
    let ack = recorded.gesture_ack.unwrap();
    assert!(ack.accepted, "{ack:?}");
    assert_eq!(
        recorded
            .state
            .project
            .device(eq)
            .unwrap()
            .automation()
            .len(),
        2
    );
    assert_eq!(
        recorded.state.project.device(plugin).unwrap().automation(),
        before.device(plugin).unwrap().automation()
    );
    let (_, metadata) = h.applied(applied);
    assert!(metadata.device_preview.is_none());
    let status = h.audio.as_ref().unwrap().status().unwrap();
    assert!(status.playing.load(Acquire));
    assert!(h.publication_refusals.is_empty());
}
