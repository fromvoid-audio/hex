use super::*;
use hex_devices::operator_state::OPERATOR_METADATA;
use hex_lattice_contract::{NativeDeviceMetadata, ParameterId, ParameterValue};
fn fixture() -> Project {
    fixture_duration(8 << 32)
}
fn fixture_duration(duration: u64) -> Project {
    let mut snapshot = project(1.0, 0, duration).snapshot();
    let mut state = crate::operator_legacy_test::legacy_operator_state();
    for (id, v) in [
        (1, 1.0),
        (2, 1.0),
        (29, 1.0),
        (33, 1.0),
        (34, 1.0),
        (35, 1.0),
        (36, 0.0),
        (37, 0.001),
        (38, 0.01),
    ] {
        state = OPERATOR_METADATA
            .patch_parameter(
                &state,
                ParameterId::from_static(id),
                ParameterValue::Float(v),
            )
            .unwrap();
    }
    let id = snapshot.next_id;
    snapshot.next_id += 1;
    snapshot.tracks[0].instrument = Some(DeviceSnapshot {
        modulation: Default::default(),
        parent: None,
        automation: Vec::new(),
        comparison: None,
        id,
        bypassed: false,
        state,
    });
    snapshot.tracks[0].instrument_position = Some(0);
    Project::from_legacy_snapshot(snapshot).unwrap()
}
fn enable(source: &Project) -> Project {
    let mut editor = Editor::new(source.clone(), 16).unwrap();
    let instrument = editor.project().tracks()[0].instrument().unwrap();
    let device = instrument.id();
    let mut state = instrument.state().clone();
    for (id, value) in [
        (20_001, ParameterValue::Bool(true)),
        (20_005, ParameterValue::Float(20.0)),
    ] {
        state = OPERATOR_METADATA
            .patch_parameter(&state, ParameterId::from_static(id), value)
            .unwrap();
    }
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceState { device, state },
        ))
        .unwrap();
    editor.project().clone()
}

fn modulation(source: Project, kind: u8) -> Project {
    let mut editor = Editor::new(source, 16).unwrap();
    let instrument = editor.project().tracks()[0].instrument().unwrap();
    let device = instrument.id();
    let mut state = instrument.state().clone();
    if kind > 0 {
        state = OPERATOR_METADATA
            .patch_parameter(
                &state,
                ParameterId::from_static(78),
                ParameterValue::Float(0.4),
            )
            .unwrap();
    }
    if kind == 2 {
        for (id, v) in [
            (82, ParameterValue::Bool(true)),
            (87, ParameterValue::Float(35.0)),
            (85, ParameterValue::Float(7.0)),
        ] {
            state = OPERATOR_METADATA
                .patch_parameter(&state, ParameterId::from_static(id), v)
                .unwrap();
        }
    }
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceState { device, state },
        ))
        .unwrap();
    editor.project().clone()
}
#[test]
fn operator_filter_imports_sounding_analytic_notes_without_retrigger_or_duplicate_release() {
    for kind in 0..3 {
        for session in [false, true] {
            let source = if session {
                session_only_project(&fixture())
            } else {
                fixture()
            };
            let source = modulation(source, kind);
            let table = Arc::new(hex_devices::SineTable::new());
            let old = revision(&source, Arc::clone(&table));
            let mut previous = SessionPlayback::new(Arc::clone(&old)).unwrap();
            let mut dry = SessionPlayback::new(Arc::clone(&old)).unwrap();
            for p in [&mut previous, &mut dry] {
                if session {
                    p.apply(SessionPlaybackCommand::LaunchClip {
                        clip: old.session().midi_clips()[0].id,
                        quantization: LaunchQuantization::Immediate,
                    })
                    .unwrap();
                }
                p.apply(SessionPlaybackCommand::Play).unwrap();
                render_checkpoint_prefix(p, 128);
            }
            let new = Arc::new(
                PreparedRevision::prepare(
                    &enable(&source),
                    &BTreeMap::new(),
                    table,
                    Some(old.session()),
                )
                .unwrap(),
            );
            let mut target = SessionPlayback::new(new).unwrap();
            let scratch_pointers = (
                target.analytic_state.analytic_import.seeds.as_ptr(),
                target.analytic_state.analytic_import.proofs.as_ptr(),
            );
            if kind == 0 {
                // Reuse the real candidate scratch across a successful query and
                // a declined source, then perform the normal two-phase handoff.
                let clock = previous.timing_view();
                assert!(
                    SessionPlayback::analytic_import_plan(
                        &previous,
                        0,
                        &target.revision,
                        0,
                        &clock,
                        &mut target.spans,
                        &mut target.analytic_state.analytic_import,
                    )
                    .unwrap()
                );
                assert_eq!(target.analytic_state.analytic_import.len, 1);
                assert!(
                    !SessionPlayback::analytic_import_plan(
                        &previous,
                        0,
                        &old,
                        0,
                        &clock,
                        &mut target.spans,
                        &mut target.analytic_state.analytic_import,
                    )
                    .unwrap()
                );
                assert_eq!(target.analytic_state.analytic_import.len, 0);
            }
            target.try_inherit_state_from(&mut previous).unwrap();
            assert_eq!(
                scratch_pointers,
                (
                    target.analytic_state.analytic_import.seeds.as_ptr(),
                    target.analytic_state.analytic_import.proofs.as_ptr(),
                )
            );
            assert_eq!(target.performance_frame(), 128);
            assert_eq!(
                target.mutable_instruments[0]
                    .as_ref()
                    .unwrap()
                    .occurrence_proofs()
                    .len(),
                1
            );
            assert!(target.route_state.releases.is_empty());
            let mut a = [[0.0; 2]; 1];
            let mut b = a;
            target.render(&mut a).unwrap();
            dry.render(&mut b).unwrap();
            assert_eq!(
                a, b,
                "activation boundary must retain dry phase and amplitude"
            );
            assert!(a[0][0] != 0.0);
            render_checkpoint_prefix(&mut target, 4096);
            let muted = render_checkpoint_prefix(&mut target, 256);
            let dry_pcm = render_checkpoint_prefix(&mut dry, 256);
            let energy =
                |x: &Vec<crate::Frame>| x.iter().map(|f| f64::from(f[0]).powi(2)).sum::<f64>();
            if kind == 0 {
                assert!(energy(&muted) < energy(&dry_pcm) * 0.01);
            } else {
                // Feedback may generate DC and LFO sidebands below cutoff;
                // a low-pass must preserve them rather than promise total RMS rejection.
                assert_ne!(muted, dry_pcm);
                assert!(muted.iter().flatten().all(|x| x.is_finite()));
            }
            assert_eq!(
                target.mutable_instruments[0]
                    .as_ref()
                    .unwrap()
                    .occurrence_proofs()
                    .len(),
                1
            );
        }
    }
}

#[test]
fn operator_filter_pause_seek_stop_and_saved_snapshot_preserve_expected_history() {
    let source = enable(&fixture());
    let saved = Project::from_legacy_snapshot(source.snapshot()).unwrap();
    assert_eq!(source.snapshot(), saved.snapshot());
    let table = Arc::new(hex_devices::SineTable::new());
    let prepared = revision(&source, Arc::clone(&table));
    let mut active = SessionPlayback::new(Arc::clone(&prepared)).unwrap();
    let mut continuous = SessionPlayback::new(Arc::clone(&prepared)).unwrap();
    for p in [&mut active, &mut continuous] {
        p.apply(SessionPlaybackCommand::Play).unwrap();
        render_checkpoint_prefix(p, 333);
    }
    active.apply(SessionPlaybackCommand::Pause).unwrap();
    let at = active.performance_frame();
    continuous
        .apply(SessionPlaybackCommand::StopTrack {
            track: source.tracks()[0].id(),
            quantization: LaunchQuantization::Immediate,
        })
        .unwrap();
    let mut released = [[0.0; 2]; 128];
    let mut expected_release = released;
    active.render(&mut released).unwrap();
    continuous.render(&mut expected_release).unwrap();
    assert_eq!(
        released, expected_release,
        "Pause preserves the one native kernel while releasing authored gates"
    );
    assert_eq!(active.performance_frame(), at);
    active.apply(SessionPlaybackCommand::Play).unwrap();
    assert_eq!(
        render_checkpoint_prefix(&mut active, 257),
        render_checkpoint_prefix(&mut continuous, 257)
    );
    assert_eq!(
        active.apply(SessionPlaybackCommand::Seek(0)),
        Err(SessionPlaybackError::MutableInstrumentActive)
    );
    assert_eq!(
        render_checkpoint_prefix(&mut active, 128),
        render_checkpoint_prefix(&mut continuous, 128)
    );
    active.apply(SessionPlaybackCommand::Stop).unwrap();
    active.apply(SessionPlaybackCommand::Seek(0)).unwrap();
    active.apply(SessionPlaybackCommand::Play).unwrap();
    let mut fresh = SessionPlayback::new(revision(&saved, Arc::clone(&table))).unwrap();
    fresh.apply(SessionPlaybackCommand::Play).unwrap();
    assert_eq!(
        render_checkpoint_prefix(&mut active, 512),
        render_checkpoint_prefix(&mut fresh, 512)
    );
}

#[test]
fn operator_filter_refuses_ambiguous_reloaded_sounding_sources_without_changing_old_audio() {
    let source = fixture();
    let table = Arc::new(hex_devices::SineTable::new());
    let prepared = revision(&source, Arc::clone(&table));
    let mut old = SessionPlayback::new(Arc::clone(&prepared)).unwrap();
    let mut reference = SessionPlayback::new(Arc::clone(&prepared)).unwrap();
    for p in [&mut old, &mut reference] {
        p.apply(SessionPlaybackCommand::Play).unwrap();
        render_checkpoint_prefix(p, 128);
    }
    // Identical serialized notes have a new runtime source identity after reload.
    let reloaded = Project::from_legacy_snapshot(enable(&source).snapshot()).unwrap();
    let candidate = Arc::new(
        PreparedRevision::prepare(&reloaded, &BTreeMap::new(), table, Some(prepared.session()))
            .unwrap(),
    );
    let mut next = SessionPlayback::new(candidate).unwrap();
    assert!(next.try_inherit_state_from(&mut old).is_err());
    assert_eq!(
        render_checkpoint_prefix(&mut old, 256),
        render_checkpoint_prefix(&mut reference, 256)
    );
}

#[test]
fn operator_filter_imports_released_analytic_voice_with_original_gate_and_finite_end() {
    let source = fixture_duration(1 << 24);
    let table = Arc::new(hex_devices::SineTable::new());
    let prepared = revision(&source, Arc::clone(&table));
    let mut old = SessionPlayback::new(Arc::clone(&prepared)).unwrap();
    let mut reference = SessionPlayback::new(Arc::clone(&prepared)).unwrap();
    for p in [&mut old, &mut reference] {
        p.apply(SessionPlaybackCommand::Play).unwrap();
        render_checkpoint_prefix(p, 128);
    }
    let next_revision = Arc::new(
        PreparedRevision::prepare(
            &enable(&source),
            &BTreeMap::new(),
            table,
            Some(prepared.session()),
        )
        .unwrap(),
    );
    let mut next = SessionPlayback::new(next_revision).unwrap();
    next.try_inherit_state_from(&mut old).unwrap();
    assert_eq!(
        render_checkpoint_prefix(&mut next, 1),
        render_checkpoint_prefix(&mut reference, 1)
    );
    assert!(next.route_state.releases.is_empty());
    let release = next.mutable_instruments[0]
        .as_ref()
        .unwrap()
        .max_release_tail_frames() as usize;
    render_checkpoint_prefix(&mut next, release + 128);
    assert!(
        next.mutable_instruments[0]
            .as_ref()
            .unwrap()
            .committed_is_quiescent()
    );
    assert!(
        render_checkpoint_prefix(&mut next, 128)
            .iter()
            .all(|f| *f == [0.0; 2])
    );
}

#[test]
fn operator_filter_does_not_import_an_active_analytic_enable_continuation() {
    let source = fixture();
    let table = Arc::new(hex_devices::SineTable::new());
    let prepared = revision(&source, Arc::clone(&table));
    let mut old = SessionPlayback::new(Arc::clone(&prepared)).unwrap();
    old.apply(SessionPlaybackCommand::Play).unwrap();
    render_checkpoint_prefix(&mut old, 128);
    let mut editor = Editor::new(source, 16).unwrap();
    let instrument = editor.project().tracks()[0].instrument().unwrap();
    let device = instrument.id();
    let state = OPERATOR_METADATA
        .patch_parameter(
            instrument.state(),
            ParameterId::from_static(513),
            ParameterValue::Bool(false),
        )
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceState { device, state },
        ))
        .unwrap();
    let changed = Arc::new(
        PreparedRevision::prepare(
            editor.project(),
            &BTreeMap::new(),
            Arc::clone(&table),
            Some(prepared.session()),
        )
        .unwrap(),
    );
    let mut active = SessionPlayback::new(Arc::clone(&changed)).unwrap();
    active.try_inherit_state_from(&mut old).unwrap();
    render_checkpoint_prefix(&mut active, 17);
    assert!(
        active
            .analytic_state
            .analytic_continuations
            .iter()
            .flatten()
            .any(|r| r.elapsed_at(active.performance_frame()).unwrap() < r.duration())
    );
    // Since #13261 unified Operator's mutable execution on `harmonic_runtime`,
    // enabling the filter imports an active analytic enable continuation
    // smoothly, while an incompatible law change (e.g., oscillator ratio)
    // still refuses without advancing the active runtime.
    let incompatible = {
        let mut bad_editor = Editor::new(enable(editor.project()), 16).unwrap();
        let inst = bad_editor.project().tracks()[0].instrument().unwrap();
        let bad_device = inst.id();
        let bad_state = OPERATOR_METADATA
            .patch_parameter(
                inst.state(),
                hex_devices::operator_state::parameter::oscillator_ratio(1),
                ParameterValue::Float(2.0),
            )
            .unwrap();
        bad_editor
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceState {
                    device: bad_device,
                    state: bad_state,
                },
            ))
            .unwrap();
        Arc::new(
            PreparedRevision::prepare(
                bad_editor.project(),
                &BTreeMap::new(),
                Arc::clone(&table),
                Some(changed.session()),
            )
            .unwrap(),
        )
    };
    let mut refused = SessionPlayback::new(incompatible).unwrap();
    let before = active.performance_frame();
    assert!(refused.try_inherit_state_from(&mut active).is_err());
    assert_eq!(active.performance_frame(), before);
    assert!(active.mutable_instruments[0].is_none());

    let filtered = Arc::new(
        PreparedRevision::prepare(
            &enable(editor.project()),
            &BTreeMap::new(),
            table,
            Some(changed.session()),
        )
        .unwrap(),
    );
    let mut next = SessionPlayback::new(filtered).unwrap();
    next.try_inherit_state_from(&mut active).unwrap();
    assert!(next.mutable_instruments[0].is_some());
    let suffix = render_checkpoint_prefix(&mut next, 64);
    assert!(suffix.iter().flatten().all(|sample| sample.is_finite()));
    assert!(suffix.iter().any(|frame| frame[0].abs() > 1.0e-6));
}

#[test]
fn note_chase_off_imports_only_the_admitted_analytic_voice() {
    let run = |keep_historical: bool| {
        let mut snapshot = fixture_duration(1 << 30).snapshot();
        let id = snapshot.next_id;
        snapshot.next_id += 1;
        let clips = match &mut snapshot.tracks[0].content {
            TrackContentSnapshot::Instrument(clips)
            | TrackContentSnapshot::Hybrid {
                midi_clips: clips, ..
            } => clips,
            TrackContentSnapshot::Audio(_) => panic!("midi fixture"),
        };
        clips[0].notes.push(MidiNoteSnapshot {
            active: true,
            id,
            start_raw: 1 << 27,
            duration_raw: 1 << 29,
            pitch: 64,
            channel: 0,
            velocity: 100,
            expression: Default::default(),
            expression_points: Vec::new(),
        });
        if !keep_historical {
            clips[0].notes.remove(0);
        }
        let source = Project::from_snapshot(snapshot).unwrap();
        let table = Arc::new(hex_devices::SineTable::new());
        let mut old = SessionPlayback::new(revision(&source, Arc::clone(&table))).unwrap();
        old.play_from_with_note_chase(750, crate::NoteChase::Off)
            .unwrap();
        old.render(&mut [[0.0; 2]; 17]).unwrap();
        let custom = enable(&source);
        let prepared = Arc::new(
            PreparedRevision::prepare(
                &custom,
                &BTreeMap::new(),
                table,
                Some(old.revision.session()),
            )
            .unwrap(),
        );
        let mut next = SessionPlayback::new(prepared).unwrap();
        next.try_inherit_state_from(&mut old).unwrap();
        assert_eq!(
            next.mutable_instruments[0]
                .as_ref()
                .unwrap()
                .proofs()
                .count(),
            1
        );
        render_checkpoint_partitioned(&mut next, &[1, 7, 64], 128)
    };
    let expected = run(false);
    assert!(expected.iter().flatten().any(|sample| *sample != 0.0));
    assert_eq!(run(true), expected);
}

#[test]
fn selected_session_off_imports_only_the_admitted_boundary_voice() {
    let run = |oracle| {
        let source = super::session_note_chase::with_window(&fixture_duration(1 << 30), oracle);
        let table = Arc::new(hex_devices::SineTable::new());
        let original = revision(&source, Arc::clone(&table));
        assert!(
            !original.session().midi_clips()[0]
                .instrument_template()
                .is_event_source(),
            "the donor must use the analytic class"
        );
        let mut old = super::session_note_chase::start(Arc::clone(&original));
        let prefix = super::session_note_chase::render(&mut old, 16);
        assert!(prefix.iter().flatten().any(|s| *s != 0.0));
        let changed = enable(&source);
        let candidate = Arc::new(
            PreparedRevision::prepare(&changed, &BTreeMap::new(), table, Some(original.session()))
                .unwrap(),
        );
        assert!(
            candidate.session().midi_clips()[0]
                .instrument_template()
                .is_event_source(),
            "the receiver must exercise mutable import"
        );
        let mut next = Playback::try_from_prepared_with_session(candidate).unwrap();
        next.try_inherit_runtime_from(&mut old).unwrap();
        super::session_note_chase::render(&mut next, 128)
    };
    let expected = run(true);
    assert!(
        expected.iter().flatten().any(|s| *s != 0.0),
        "the real boundary gate must import and remain audible"
    );
    assert_eq!(
        run(false),
        expected,
        "import must not reconstruct the skipped clipped intro"
    );
}

#[test]
fn operator_live_envelope_pair_matches_authored_audio_and_clears() {
    check_live_pair(enable(&fixture()), [(35, 0.2), (37, 0.005)]);
}

#[test]
fn operator_live_peak_attack_matches_authored_audio_and_clears() {
    check_live_pair(enable(&fixture()), [(34, 0.3), (36, 0.004)]);
}

#[test]
fn operator_live_pitch_attack_peak_matches_authored_audio_and_clears() {
    let source = enable(&fixture());
    let instrument = source.tracks()[0].instrument().unwrap();
    let device = instrument.id();
    let mut state = instrument.state().clone();
    for (id, value) in [
        (650, ParameterValue::Bool(true)),
        (651, ParameterValue::Float(100.0)),
    ] {
        state = OPERATOR_METADATA
            .patch_parameter(&state, ParameterId::from_static(id), value)
            .unwrap();
    }
    let mut editor = Editor::new(source, 16).unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceState { device, state },
        ))
        .unwrap();
    check_live_pair(editor.project().clone(), [(657, 0.004), (654, 12.0)]);
}

fn check_live_pair(source: Project, coordinates: [(u32, f32); 2]) {
    let track = &source.tracks()[0];
    let instrument = track.instrument().unwrap();
    let device = instrument.id();
    let prepare = |project: &Project| {
        Arc::new(
            PreparedRevision::prepare_with_armed_automation_tracks(
                project,
                &BTreeMap::new(),
                Arc::new(hex_devices::SineTable::new()),
                None,
                &crate::audio_transform::AudioTransformPreparation::default(),
                &[track.id()],
            )
            .unwrap(),
        )
    };
    let base = prepare(&source);
    let params =
        coordinates.map(|(id, value)| (ParameterId::from_static(id), ParameterValue::Float(value)));
    let analytic = fixture();
    assert!(
        crate::build_live_parameter_preview_batch(
            &analytic,
            Some(&prepare(&analytic)),
            device,
            &params
        )
        .unwrap()
        .is_none()
    );
    let mut unsupported = params;
    unsupported[1].0 = ParameterId::from_static(33);
    assert!(
        crate::build_live_parameter_preview_batch(&source, Some(&base), device, &unsupported)
            .unwrap()
            .is_none()
    );
    let batch = crate::build_live_parameter_preview_batch(&source, Some(&base), device, &params)
        .unwrap()
        .expect("both envelope coordinates should be live");
    let mut state = instrument.state().clone();
    for (id, value) in params {
        state = OPERATOR_METADATA
            .patch_parameter(&state, id, value)
            .unwrap();
    }
    let mut editor = Editor::new(source.clone(), 16).unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceState { device, state },
        ))
        .unwrap();
    let start = |revision| {
        let mut p = SessionPlayback::new(revision).unwrap();
        p.apply(SessionPlaybackCommand::Play).unwrap();
        p
    };
    let mut live = start(base.clone());
    let mut original = start(base.clone());
    let began = std::time::Instant::now();
    let prepared = prepare(editor.project());
    let full = began.elapsed();
    let mut authored = start(prepared);
    let mut build = std::time::Duration::ZERO;
    let mut stage = std::time::Duration::ZERO;
    for step in 0..8 {
        let mut pair = params;
        pair[0].1 = ParameterValue::Float(0.1 * step as f32);
        let began = std::time::Instant::now();
        let next = crate::build_live_parameter_preview_batch(&source, Some(&base), device, &pair)
            .unwrap()
            .unwrap();
        build += began.elapsed();
        let began = std::time::Instant::now();
        live.set_live_parameter_preview(next).unwrap();
        stage += began.elapsed();
        assert_eq!(live.live_parameter_preview(), Some(next));
    }
    eprintln!(
        "full prepare {full:?}, mean pair build {:?}, runtime stage {:?}",
        build / 8,
        stage / 8
    );
    live.set_live_parameter_preview(batch).unwrap();
    let render = |p: &mut SessionPlayback| {
        let mut out = [[0.0; 2]; 128];
        p.render(&mut out).unwrap();
        out
    };
    let changed = render(&mut live);
    assert_ne!(changed, render(&mut original));
    assert_eq!(changed, render(&mut authored));
    live.clear_live_parameter_preview();
    assert!(live.live_parameter_preview().is_none());
    for p in [&mut live, &mut original] {
        p.apply(SessionPlaybackCommand::Stop).unwrap();
        p.apply(SessionPlaybackCommand::Play).unwrap();
    }
    assert_eq!(render(&mut live), render(&mut original));
}
