use crate::{
    Command, Created, DeviceId, Editor, Invalid, Project, SourceId, TrackId, test_instrument_state,
};
fn editor() -> Editor {
    Editor::new(Project::new(48000).unwrap(), 32).unwrap()
}
fn track(e: &mut Editor, name: &str) -> TrackId {
    let Created::Track(id) = e
        .execute(Command::from(crate::MidiCommand::AddMidiTrack {
            name: name.into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    id
}
fn instrument(e: &mut Editor, track: TrackId) -> DeviceId {
    let Created::Device(id) = e
        .execute(Command::from(crate::DeviceCommand::InsertInstrument {
            track,
            state: test_instrument_state().unwrap(),
        }))
        .unwrap()
    else {
        panic!("instrument")
    };
    id
}
fn source(e: &mut Editor, name: &str) -> SourceId {
    let Created::NativeSource(id) = e
        .execute(Command::from(crate::LinkedSourceEdit::CreateNativeSource {
            name: name.into(),
            devices: vec![test_instrument_state().unwrap()],
            instrument_index: 0,
        }))
        .unwrap()
    else {
        panic!("source")
    };
    id
}
#[test]
fn instrument_creation_registers_once_and_unlink_delete_reuse_preserve_source_and_local_effects() {
    let mut e = editor();
    let a = track(&mut e, "first");
    let id = instrument(&mut e, a);
    let retained = e.project().track(a).unwrap().source_id().unwrap();
    assert_eq!(e.project().native_sources().len(), 1);
    let Created::Device(effect) = e
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track: a,
            before: None,
            state: test_instrument_state().unwrap(),
        }))
        .unwrap()
    else {
        panic!("effect")
    };
    let original = e.project().native_source(retained).unwrap().clone();
    e.execute(Command::from(crate::LinkedSourceEdit::BindTrackSource {
        track: a,
        source: None,
    }))
    .unwrap();
    assert!(e.project().track(a).unwrap().instrument().is_none());
    assert_eq!(e.project().track(a).unwrap().devices()[0].id(), effect);
    assert_eq!(
        e.project()
            .native_source(retained)
            .unwrap()
            .instrument()
            .id(),
        original.instrument().id()
    );
    assert_eq!(
        e.project().native_source(retained).unwrap().receiver(),
        None
    );
    assert!(e.undo());
    assert_eq!(e.project().track(a).unwrap().source_id(), Some(retained));
    assert!(e.redo());
    e.execute(Command::from(crate::TrackCommand::RemoveTrack(a)))
        .unwrap();
    assert_eq!(
        e.project().native_source(retained).unwrap().receiver(),
        None
    );
    let b = track(&mut e, "reused");
    e.execute(Command::from(crate::LinkedSourceEdit::BindTrackSource {
        track: b,
        source: Some(retained),
    }))
    .unwrap();
    assert_eq!(e.project().track(b).unwrap().instrument().unwrap().id(), id);
    assert!(e.project().track(b).unwrap().devices().is_empty());
    let saved = e.project().snapshot();
    assert_eq!(Project::from_snapshot(saved).unwrap(), *e.project());
    let bound = e.project().clone();
    e.execute(Command::from(crate::TrackCommand::RemoveTrack(b)))
        .unwrap();
    assert_eq!(
        e.project().native_source(retained).unwrap().receiver(),
        None
    );
    assert!(e.undo());
    assert_eq!(e.project(), &bound);
    assert!(e.redo());
    assert!(e.project().track(b).is_none());
    assert_eq!(
        e.project().native_source(retained).unwrap().receiver(),
        None
    );
    assert!(e.undo());
    let before = e.project().clone();
    assert!(
        e.execute(Command::from(crate::LinkedSourceEdit::RemoveNativeSource(
            retained
        )))
        .is_err()
    );
    assert_eq!(e.project(), &before);
    e.execute(Command::from(crate::DeviceCommand::RemoveInstrument {
        track: b,
    }))
    .unwrap();
    assert_eq!(
        e.project().native_source(retained).unwrap().receiver(),
        None
    );
    e.execute(Command::from(crate::LinkedSourceEdit::RemoveNativeSource(
        retained,
    )))
    .unwrap();
    assert!(e.project().native_source(retained).is_none());
    assert!(e.undo());
    assert!(e.undo());
    assert_eq!(e.project().track(b).unwrap().source_id(), Some(retained));
}
#[test]
fn source_edits_replace_bound_view_atomically_without_changing_history_or_local_effects() {
    let mut e = editor();
    let a = track(&mut e, "synth");
    let id = instrument(&mut e, a);
    let source = e.project().track(a).unwrap().source_id().unwrap();
    let Created::Device(effect) = e
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track: a,
            before: None,
            state: test_instrument_state().unwrap(),
        }))
        .unwrap()
    else {
        panic!("effect")
    };
    let before = e.project().clone();
    let state = test_instrument_state()
        .unwrap()
        .with_output_gain_millidb(-6000)
        .unwrap();
    e.execute(Command::from(crate::DeviceCommand::ReplaceDeviceState {
        device: id,
        state: state.clone(),
    }))
    .unwrap();
    assert_eq!(
        e.project().track(a).unwrap().instrument().unwrap().state(),
        &state
    );
    assert_eq!(
        e.project()
            .native_source(source)
            .unwrap()
            .instrument()
            .state(),
        &state
    );
    assert_eq!(
        before.track(a).unwrap().instrument().unwrap().state(),
        &test_instrument_state().unwrap()
    );
    assert!(before.instrument_history_delta(e.project()).is_some());
    assert_eq!(
        e.project().track(a).unwrap().devices(),
        before.track(a).unwrap().devices()
    );
    assert!(e.undo());
    assert_eq!(
        e.project().native_source(source),
        before.native_source(source)
    );
    assert!(e.redo());
    let source_before = e.project().native_source(source).unwrap().clone();
    e.execute(Command::from(crate::DeviceCommand::SetDeviceBypass {
        device: effect,
        bypassed: true,
    }))
    .unwrap();
    assert_eq!(e.project().native_source(source), Some(&source_before));
    assert!(
        e.execute_prepared(
            Command::from(crate::LinkedSourceEdit::RenameNativeSource {
                source,
                name: "refused".into()
            }),
            |_| Err::<(), _>(Invalid("preparation refused"))
        )
        .is_err()
    );
    assert_eq!(e.project().native_source(source), Some(&source_before));
}
#[test]
fn reassignment_and_unsupported_bindings_are_explicit_atomic_and_identity_scoped() {
    let mut e = editor();
    let a = track(&mut e, "a");
    let b = track(&mut e, "b");
    instrument(&mut e, a);
    let original = e.project().track(a).unwrap().source_id().unwrap();
    let other = source(&mut e, "other");
    e.execute(Command::from(crate::LinkedSourceEdit::BindTrackSource {
        track: b,
        source: Some(other),
    }))
    .unwrap();
    e.execute(Command::from(crate::LinkedSourceEdit::BindTrackSource {
        track: a,
        source: Some(other),
    }))
    .unwrap();
    assert_eq!(e.project().track(a).unwrap().source_id(), Some(other));
    assert_eq!(e.project().track(b).unwrap().source_id(), Some(other));
    assert_eq!(
        e.project().native_source(other).unwrap().receiver(),
        Some(b)
    );
    assert_eq!(
        e.project().track(a).unwrap().instrument().unwrap().id(),
        e.project().track(b).unwrap().instrument().unwrap().id()
    );
    let Created::NativeSource(chain) = e
        .execute(Command::from(crate::LinkedSourceEdit::CreateNativeSource {
            name: "chain".into(),
            devices: vec![test_instrument_state().unwrap(); 2],
            instrument_index: 1,
        }))
        .unwrap()
    else {
        panic!("chain")
    };
    let before = e.project().clone();
    assert!(
        e.execute(Command::from(crate::LinkedSourceEdit::BindTrackSource {
            track: a,
            source: Some(chain)
        }))
        .is_err()
    );
    assert_eq!(e.project(), &before);
    e.execute(Command::from(crate::LinkedSourceEdit::BindTrackSource {
        track: b,
        source: None,
    }))
    .unwrap();
    e.execute(Command::from(crate::LinkedSourceEdit::BindTrackSource {
        track: a,
        source: Some(other),
    }))
    .unwrap();
    assert!(e.project().native_source(original).is_some());
    assert_eq!(e.project().track(a).unwrap().source_id(), Some(other));
    let mut forged = e.project().snapshot();
    forged.tracks[1].instrument = forged.tracks[0].instrument.clone();
    forged.tracks[1].instrument_position = Some(0);
    let shared = Project::from_snapshot(forged.clone()).unwrap();
    assert_eq!(shared.source_contributors(other).count(), 2);
    let source_snapshot = forged
        .native_sources
        .iter_mut()
        .find(|source| source.id == other.value())
        .unwrap();
    source_snapshot.receiver = Some(999_999);
    assert!(Project::from_snapshot(forged).is_err());
    let mut forged = e.project().snapshot();
    forged.tracks[0].instrument.as_mut().unwrap().bypassed = true;
    assert!(
        Project::from_snapshot(forged).is_err(),
        "a projection cannot overwrite authoritative state"
    );
}

#[test]
fn shared_source_uses_one_explicit_receiver_and_never_promotes_contributors() {
    let mut e = editor();
    let a = track(&mut e, "receiver");
    let b = track(&mut e, "contributor");
    let device = instrument(&mut e, a);
    let source = e.project().track(a).unwrap().source_id().unwrap();
    assert_eq!(
        e.project().native_source(source).unwrap().receiver(),
        Some(a)
    );

    e.execute(Command::from(crate::LinkedSourceEdit::BindTrackSource {
        track: b,
        source: Some(source),
    }))
    .unwrap();
    assert_eq!(e.project().source_contributors(source).count(), 2);
    assert_eq!(
        e.project().track(a).unwrap().instrument().unwrap().id(),
        device
    );
    assert_eq!(
        e.project().track(b).unwrap().instrument().unwrap().id(),
        device
    );
    assert!(e.project().track(a).unwrap().receives_source_audio());
    assert!(!e.project().track(b).unwrap().receives_source_audio());

    e.execute(Command::from(
        crate::LinkedSourceEdit::SetNativeSourceReceiver {
            source,
            track: Some(b),
        },
    ))
    .unwrap();
    assert!(!e.project().track(a).unwrap().receives_source_audio());
    assert!(e.project().track(b).unwrap().receives_source_audio());
    assert!(e.undo());
    assert!(e.project().track(a).unwrap().receives_source_audio());
    assert!(!e.project().track(b).unwrap().receives_source_audio());
    assert!(e.redo());
    assert!(!e.project().track(a).unwrap().receives_source_audio());
    assert!(e.project().track(b).unwrap().receives_source_audio());

    e.execute(Command::from(
        crate::LinkedSourceEdit::SetNativeSourceReceiver {
            source,
            track: None,
        },
    ))
    .unwrap();
    assert!(e.project().track(a).unwrap().source_id().is_some());
    assert!(e.project().track(b).unwrap().source_id().is_some());
    assert!(!e.project().track(a).unwrap().receives_source_audio());
    assert!(!e.project().track(b).unwrap().receives_source_audio());

    e.execute(Command::from(crate::LinkedSourceEdit::BindTrackSource {
        track: b,
        source: None,
    }))
    .unwrap();
    assert!(e.project().track(a).unwrap().source_id().is_some());
    assert!(!e.project().track(a).unwrap().receives_source_audio());
    assert_eq!(e.project().native_source(source).unwrap().receiver(), None);

    e.execute(Command::from(
        crate::LinkedSourceEdit::SetNativeSourceReceiver {
            source,
            track: Some(a),
        },
    ))
    .unwrap();
    assert!(e.project().track(a).unwrap().receives_source_audio());
    assert!(
        e.execute(Command::from(crate::LinkedSourceEdit::RemoveNativeSource(
            source
        )))
        .is_err()
    );
    assert_eq!(
        Project::from_snapshot(e.project().snapshot()).unwrap(),
        *e.project()
    );
}
#[test]
fn legacy_inline_instruments_gain_source_identity_without_losing_devices_or_local_placement() {
    let mut e = editor();
    let a = track(&mut e, "Old Name");
    let id = instrument(&mut e, a);
    let Created::Device(effect) = e
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track: a,
            before: Some(id),
            state: test_instrument_state().unwrap(),
        }))
        .unwrap()
    else {
        panic!("effect")
    };
    let mut old = e.project().snapshot();
    old.native_sources.clear();
    let old_cursor = old.next_id;
    assert!(Project::from_snapshot(old.clone()).is_err());
    let upgraded = Project::from_legacy_snapshot(old).unwrap();
    let source = upgraded.track(a).unwrap().source_id().unwrap();
    assert_eq!(source.value(), old_cursor);
    assert_eq!(upgraded.native_source(source).unwrap().name(), "Old Name");
    assert_eq!(upgraded.track(a).unwrap().instrument().unwrap().id(), id);
    assert_eq!(upgraded.track(a).unwrap().instrument_position(), Some(1));
    assert_eq!(upgraded.track(a).unwrap().devices()[0].id(), effect);
    assert_eq!(
        Project::from_legacy_snapshot(upgraded.snapshot()).unwrap(),
        upgraded,
        "layered migration does not allocate again"
    );
    let mut exhausted = upgraded.snapshot();
    exhausted.native_sources.clear();
    exhausted.next_id = u64::MAX;
    assert!(Project::from_legacy_snapshot(exhausted).is_err());
}
#[test]
fn legacy_inline_receiver_is_rebuilt_after_owner_removal_or_instrument_move() {
    let mut e = editor();
    let a = track(&mut e, "a");
    let b = track(&mut e, "b");
    instrument(&mut e, a);
    let source = e.project().track(a).unwrap().source_id().unwrap();
    let mut removed = e.project().snapshot();
    removed.tracks.retain(|track| track.id != a.value());
    assert!(Project::from_snapshot(removed.clone()).is_err());
    let recovered = Project::from_legacy_snapshot(removed).unwrap();
    assert_eq!(recovered.native_source(source).unwrap().receiver(), None);
    assert_eq!(recovered.native_sources().len(), 1);

    let mut moved = e.project().snapshot();
    let old_track = moved
        .tracks
        .iter_mut()
        .find(|track| track.id == a.value())
        .unwrap();
    old_track.instrument_position = None;
    let instrument = old_track.instrument.take();
    let new_track = moved
        .tracks
        .iter_mut()
        .find(|track| track.id == b.value())
        .unwrap();
    new_track.instrument = instrument;
    new_track.instrument_position = Some(0);
    assert!(Project::from_snapshot(moved.clone()).is_err());
    let recovered = Project::from_legacy_snapshot(moved).unwrap();
    assert_eq!(recovered.native_source(source).unwrap().receiver(), Some(b));
    assert_eq!(recovered.track(b).unwrap().source_id(), Some(source));
}

#[test]
fn explicit_track_duplication_copies_source_but_instrument_move_preserves_its_identity() {
    let mut e = editor();
    let a = track(&mut e, "a");
    let b = track(&mut e, "b");
    let id = instrument(&mut e, a);
    let original = e.project().track(a).unwrap().source_id().unwrap();
    e.execute(Command::from(crate::DeviceCommand::MoveTrackDevice {
        device: id,
        track: b,
        before: None,
    }))
    .unwrap();
    assert!(e.project().track(a).unwrap().source_id().is_none());
    assert_eq!(e.project().track(b).unwrap().source_id(), Some(original));
    assert!(e.project().track(b).unwrap().receives_source_audio());
    e.execute(Command::from(crate::TrackCommand::DuplicateTracks {
        tracks: crate::TrackSelectionIds::new(&[b]).unwrap(),
        without_clips: true,
    }))
    .unwrap();
    let copy = e.project().tracks().last().unwrap();
    let copied = copy.source_id().unwrap();
    assert_ne!(copied, original);
    assert_ne!(copy.instrument().unwrap().id(), id);
    assert_eq!(
        copy.instrument().unwrap().state(),
        e.project()
            .native_source(original)
            .unwrap()
            .instrument()
            .state()
    );
    assert_eq!(e.project().native_sources().len(), 2);
    assert!(copy.receives_source_audio());
}

#[test]
fn midi_processor_source_prefix_binds_and_admits_touch_while_audio_prefix_stays_refused() {
    use hex_lattice_contract::{
        DeviceAutomationTarget, DeviceTypeId, NativeDeviceState, ParameterId,
    };

    let mut e = editor();
    let t = track(&mut e, "synth");
    let midi_pitch = NativeDeviceState::new(
        DeviceTypeId::from_static("hex.midi.pitch"),
        1,
        vec![0, 0, 127, 0],
    )
    .unwrap();
    let utility =
        NativeDeviceState::new(DeviceTypeId::from_static("hex.utility"), 1, vec![0; 16]).unwrap();
    let inst = test_instrument_state().unwrap();

    // 1. Valid pre-instrument MIDI processor prefix + instrument + post-instrument effect binds cleanly.
    let Created::NativeSource(valid_source) = e
        .execute(Command::from(crate::LinkedSourceEdit::CreateNativeSource {
            name: "midi-prefix".into(),
            devices: vec![midi_pitch.clone(), inst.clone(), utility.clone()],
            instrument_index: 1,
        }))
        .unwrap()
    else {
        panic!("valid_source");
    };
    e.execute(Command::from(crate::LinkedSourceEdit::BindTrackSource {
        track: t,
        source: Some(valid_source),
    }))
    .unwrap();
    let src = e.project().native_source(valid_source).unwrap();
    assert!(src.has_valid_midi_prefix());
    assert_eq!(src.pre_instrument_devices().len(), 1);
    assert_eq!(src.post_instrument_effects().len(), 1);
    let prefix_id = src.pre_instrument_devices()[0].id();
    let suffix_id = src.post_instrument_effects()[0].id();

    let span = crate::DeviceAutomationTouchSpan {
        start: crate::BeatTime::ZERO,
        end: crate::BeatTime::from_quarters(1).unwrap(),
        steps: vec![crate::DeviceAutomationTouchStep {
            beat: crate::BeatTime::ZERO,
            value: crate::AutomationValue::new(0.75).unwrap(),
        }],
    };
    // Touch splice succeeds on prefix MIDI processor parameter and suffix effect target.
    e.execute(Command::from(
        crate::AutomationCommand::SpliceDeviceAutomationTouch {
            device: prefix_id,
            target: DeviceAutomationTarget::Parameter(ParameterId::from_static(1)),
            vst3_class: None,
            spans: vec![span.clone()],
        },
    ))
    .unwrap();
    e.execute(Command::from(
        crate::AutomationCommand::SpliceDeviceAutomationTouch {
            device: suffix_id,
            target: DeviceAutomationTarget::HostOutputGain,
            vst3_class: None,
            spans: vec![span.clone()],
        },
    ))
    .unwrap();
    // Prefix MIDI processor still refuses host gain touch targets.
    assert!(
        e.execute(Command::from(
            crate::AutomationCommand::SpliceDeviceAutomationTouch {
                device: prefix_id,
                target: DeviceAutomationTarget::HostInputGain,
                vst3_class: None,
                spans: vec![span.clone()],
            },
        ))
        .is_err()
    );

    // 2. Audio effect before instrument remains refused on bind and touch splice.
    let Created::NativeSource(bad_source) = e
        .execute(Command::from(crate::LinkedSourceEdit::CreateNativeSource {
            name: "audio-prefix".into(),
            devices: vec![utility, inst],
            instrument_index: 1,
        }))
        .unwrap()
    else {
        panic!("bad_source");
    };
    assert!(
        !e.project()
            .native_source(bad_source)
            .unwrap()
            .has_valid_midi_prefix()
    );
    assert!(
        e.execute(Command::from(crate::LinkedSourceEdit::BindTrackSource {
            track: t,
            source: Some(bad_source),
        }))
        .is_err()
    );
    let bad_prefix_id = e
        .project()
        .native_source(bad_source)
        .unwrap()
        .pre_instrument_devices()[0]
        .id();
    assert!(
        e.execute(Command::from(
            crate::AutomationCommand::SpliceDeviceAutomationTouch {
                device: bad_prefix_id,
                target: DeviceAutomationTarget::Parameter(ParameterId::from_static(1)),
                vst3_class: None,
                spans: vec![span],
            },
        ))
        .is_err()
    );
}
