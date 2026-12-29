use super::tests::{fixture, poll};
use super::*;
use hex_engine::{NativeParameterApplication, NativeTransientOperation, NativeTransientValue};
use hex_lattice_contract::{DeviceAutomationTarget, HostGain};
use hex_project::{Command, TrackCommand};

#[test]
fn native_draft_keeps_its_stamp_while_the_saved_loop_switches() {
    check_draft(false);
    check_draft(true);
}

fn check_draft(turn_off: bool) {
    let (files, mut session, mut scope, mut source) = fixture();
    session
        .editor
        .execute(Command::from(TrackCommand::SetLoopRegion {
            start: 6000,
            end: 30000,
            enabled: false,
        }))
        .unwrap();
    let device = session.project().main_devices()[0].id();
    let input = hex_engine::native_parameter_input_target(
        session.project(),
        device,
        DeviceAutomationTarget::HostOutputGain,
    )
    .unwrap();
    scope.target = input.into();
    source.target = scope.target;
    let mut lane = Lane::default();
    lane.begin(&session, None, scope, source, &files.0).unwrap();
    let set = NativeParameterApplication {
        identity: input.identity(),
        operation: NativeTransientOperation::Set(NativeTransientValue::HostOutputGain(
            HostGain::from_db(-6.0).unwrap(),
        )),
        arrangement_frame: 12000,
        performance_frame: 12000,
        loop_pass: 0,
        remaining_latency_frames: 0,
    };
    let mut current = ResidentGraphSubmission {
        context: scope.context(),
        audio_revision: source.audio_revision,
        output_identity: source.output_identity,
    };
    lane.receive(
        &session,
        None,
        current.context,
        scope,
        &DeviceAutomationTakeAction::Append(Arc::from([(1, set)])),
    )
    .unwrap();
    session
        .editor
        .execute(Command::from(TrackCommand::ToggleLoopRegion))
        .unwrap();
    let before = current;
    current.context.editor_revision += 1;
    current.audio_revision += 1;
    lane.follow_loop_switch(before, current);
    assert!(lane.interrupt_if_source_changed(current.context).is_empty());
    let next = NativeParameterApplication {
        arrangement_frame: 9000,
        performance_frame: 33000,
        loop_pass: 1,
        operation: NativeTransientOperation::Set(NativeTransientValue::HostOutputGain(
            HostGain::from_db(-3.0).unwrap(),
        )),
        ..set
    };
    lane.receive(
        &session,
        None,
        current.context,
        scope,
        &DeviceAutomationTakeAction::Append(Arc::from([(2, next)])),
    )
    .unwrap();
    if turn_off {
        session
            .editor
            .execute(Command::from(TrackCommand::ToggleLoopRegion))
            .unwrap();
        let before = current;
        current.context.editor_revision += 1;
        current.audio_revision += 1;
        lane.follow_loop_switch(before, current);
        assert!(lane.interrupt_if_source_changed(current.context).is_empty());
    }
    let end = NativeParameterApplication {
        arrangement_frame: if turn_off { 36000 } else { 18000 },
        performance_frame: if turn_off { 60000 } else { 42000 },
        operation: NativeTransientOperation::Clear(DeviceAutomationTarget::HostOutputGain),
        ..next
    };
    lane.receive(
        &session,
        None,
        current.context,
        scope,
        &DeviceAutomationTakeAction::Finish(end),
    )
    .unwrap();
    let Step::Commit(command, path) = poll(&mut lane, &session, scope, current.context) else {
        panic!("the original recording should be ready to commit")
    };
    let take = CompletedAutomationTake::open_on_control(
        &path,
        DraftReadLimits {
            max_source_bytes: hex_storage::MAX_PROJECT_DOCUMENT_BYTES as u64,
        },
    )
    .unwrap();
    assert_eq!(take.provenance(), scope.stamp);
    let before = session.project().clone();
    session.editor.execute(*command).unwrap();
    assert!(
        session
            .project()
            .device(device)
            .unwrap()
            .automation_target(DeviceAutomationTarget::HostOutputGain)
            .is_some()
    );
    assert!(session.editor.undo());
    assert_eq!(&before, session.project());
}

#[test]
fn a_different_output_or_predecessor_cannot_keep_a_writer_open() {
    // An ordinary edit, a different output and a stale predecessor must
    // all interrupt an active writer while preserving its original file.
    for (has_toggle, wrong_output) in [(false, false), (true, true), (true, false)] {
        let (files, session, mut scope, mut source) = fixture();
        let device = session.project().main_devices()[0].id();
        let input = hex_engine::native_parameter_input_target(
            session.project(),
            device,
            DeviceAutomationTarget::HostOutputGain,
        )
        .unwrap();
        scope.target = input.into();
        source.target = scope.target;
        let mut lane = Lane::default();
        lane.begin(&session, None, scope, source, &files.0).unwrap();
        let mut before = ResidentGraphSubmission {
            context: scope.context(),
            audio_revision: source.audio_revision,
            output_identity: source.output_identity,
        };
        let mut after = before;
        after.context.editor_revision += 1;
        after.audio_revision += 1;
        if wrong_output {
            after.output_identity += 1;
        }
        if has_toggle && !wrong_output {
            before.audio_revision -= 1;
        }
        if has_toggle {
            lane.follow_loop_switch(before, after);
        }
        assert!(lane.interrupt_if_source_changed(after.context).is_empty());
        let Step::Progress(DeviceAutomationTakeProgress::Retained(path)) =
            poll(&mut lane, &session, scope, after.context)
        else {
            panic!("an unproven transition should interrupt capture")
        };
        let reader = hex_storage::automation_draft::DraftReader::open(
            &path,
            DraftReadLimits {
                max_source_bytes: hex_storage::MAX_PROJECT_DOCUMENT_BYTES as u64,
            },
        )
        .unwrap();
        assert_eq!(reader.provenance(), scope.stamp);
        assert_eq!(reader.source(), session.project());
    }
}
