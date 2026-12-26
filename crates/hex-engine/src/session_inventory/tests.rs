use super::*;
use hex_project::{BeatTime, Command, Created, Editor, Tempo};

fn beat(value: u64) -> BeatTime {
    BeatTime::from_quarters(value).expect("valid beat")
}

fn add_track(editor: &mut Editor, name: &str) -> TrackId {
    match editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: name.into(),
        }))
        .expect("add instrument track")
    {
        Created::Track(id) => id,
        _ => panic!("track result"),
    }
}

fn add_scene(editor: &mut Editor, name: &str) -> SceneId {
    match editor
        .execute(Command::from(hex_project::ClipCommand::AddScene {
            name: name.into(),
        }))
        .expect("add scene")
    {
        Created::Scene(id) => id,
        _ => panic!("scene result"),
    }
}

fn add_audio_track(editor: &mut Editor, name: &str) -> TrackId {
    match editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: name.into(),
        }))
        .expect("add audio track")
    {
        Created::Track(id) => id,
        _ => panic!("track result"),
    }
}

fn add_cell(editor: &mut Editor, track: TrackId, scene: SceneId, name: &str) -> ClipId {
    match editor
        .execute(Command::from(
            hex_project::ClipCommand::CreateSessionMidiClip {
                track,
                scene,
                name: name.into(),
                source_length: beat(4),
            },
        ))
        .expect("create Session clip")
    {
        Created::SessionClip(id) => id,
        _ => panic!("Session clip result"),
    }
}

fn add_note(editor: &mut Editor, clip: ClipId, pitch: u8) {
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: beat(1),
            pitch,
            channel: 0,
            velocity: 100,
        }))
        .expect("add MIDI note");
}

#[test]
fn remote_single_contributor_requires_shared_source_admission() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let receiver = add_track(&mut editor, "receiver");
    let contributor = add_track(&mut editor, "contributor");
    assert!(!requires_shared_source_admission(Some(receiver), []));
    assert!(!requires_shared_source_admission(
        Some(receiver),
        [receiver]
    ));
    assert!(requires_shared_source_admission(
        Some(receiver),
        [contributor]
    ));
    assert!(requires_shared_source_admission(
        Some(receiver),
        [receiver, contributor]
    ));
    assert!(!requires_shared_source_admission(None, [contributor]));
}

#[test]
fn shared_source_retains_independent_console_cells_and_bounds_combined_voices() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 128).unwrap();
    let first = add_track(&mut editor, "receiver");
    let second = add_track(&mut editor, "contributor");
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track: first,
                state: hex_project::test_instrument_state().unwrap(),
            },
        ))
        .unwrap();
    let source = editor.project().track(first).unwrap().source_id().unwrap();
    editor
        .execute(Command::from(
            hex_project::LinkedSourceEdit::BindTrackSource {
                track: second,
                source: Some(source),
            },
        ))
        .unwrap();
    let scene = add_scene(&mut editor, "scene");
    let first_clip = add_cell(&mut editor, first, scene, "first");
    let second_clip = add_cell(&mut editor, second, scene, "second");
    add_note(&mut editor, first_clip, 60);
    add_note(&mut editor, second_clip, 67);
    let inventory =
        PreparedSessionInventory::prepare(editor.project(), Arc::new(SineTable::new()), None)
            .unwrap();
    assert_eq!(inventory.midi_clip(first_clip).unwrap().track, first);
    assert_eq!(inventory.midi_clip(second_clip).unwrap().track, second);
    assert!(
        inventory
            .midi_clip(first_clip)
            .unwrap()
            .instrument_enabled()
    );
    assert!(
        inventory
            .midi_clip(second_clip)
            .unwrap()
            .instrument_enabled()
    );
    assert_eq!(inventory.work().active_voices, 2);
    for pitch in 0..32 {
        add_note(&mut editor, first_clip, pitch);
        add_note(&mut editor, second_clip, pitch + 32);
    }
    let rejected =
        PreparedSessionInventory::prepare(editor.project(), Arc::new(SineTable::new()), None);
    assert!(matches!(
        rejected,
        Err(crate::Invalid(
            "shared session source exceeds its aggregate work capacity"
        ))
    ));
}

#[test]
fn scene_cell_index_matches_canonical_filter_for_interleaved_and_empty_scenes() {
    let mut editor = Editor::new(Project::new(48_000).expect("project"), 16).expect("editor");
    let first_track = add_track(&mut editor, "first");
    let second_track = add_track(&mut editor, "second");
    let scene_a = add_scene(&mut editor, "a");
    let scene_b = add_scene(&mut editor, "b");
    let empty_scene = add_scene(&mut editor, "empty");

    add_cell(&mut editor, first_track, scene_a, "first a");
    add_cell(&mut editor, first_track, scene_b, "first b");
    add_cell(&mut editor, second_track, scene_a, "second a");
    editor
        .execute(Command::from(
            hex_project::ClipCommand::SetSessionStopCell {
                track: second_track,
                scene: scene_b,
            },
        ))
        .expect("set stop cell");

    let mut snapshot = editor.project().snapshot();
    snapshot.session.scenes.reverse();
    let reordered = Project::from_snapshot(snapshot).expect("reordered scene fixture");
    let inventory = PreparedSessionInventory::prepare(&reordered, Arc::new(SineTable::new()), None)
        .expect("prepare inventory");

    assert_eq!(
        inventory
            .cells()
            .iter()
            .map(|cell| (cell.track, cell.scene))
            .collect::<Vec<_>>(),
        [
            (first_track, scene_a),
            (first_track, scene_b),
            (second_track, scene_a),
            (second_track, scene_b),
        ]
    );
    assert_eq!(
        inventory
            .scenes()
            .iter()
            .map(|scene| scene.id)
            .collect::<Vec<_>>(),
        [empty_scene, scene_b, scene_a]
    );
    for scene in inventory.scenes() {
        let expected = inventory
            .cells()
            .iter()
            .enumerate()
            .filter_map(|(index, cell)| (cell.scene == scene.id).then_some(index))
            .collect::<Vec<_>>();
        let (start, end) = inventory
            .scene_cell_range(scene.id)
            .expect("every canonical scene has an index range");
        let indexed = inventory
            .scene_cell_indices
            .get(start..end)
            .expect("prepared scene bounds stay in range");
        assert_eq!(indexed, expected);
        assert_eq!(
            indexed
                .iter()
                .filter_map(|index| inventory.cells().get(*index))
                .map(|cell| (cell.track, cell.scene))
                .collect::<Vec<_>>(),
            inventory
                .cells()
                .iter()
                .filter(|cell| cell.scene == scene.id)
                .map(|cell| (cell.track, cell.scene))
                .collect::<Vec<_>>()
        );
    }
    let (start, end) = inventory
        .scene_cell_range(empty_scene)
        .expect("empty scene remains indexed");
    assert_eq!(start, end);
}

#[test]
fn inventory_preserves_sparse_cell_order_reuses_unchanged_templates_and_sums_track_maxima() {
    let mut editor = Editor::new(Project::new(48_000).expect("project"), 32).expect("editor");
    let first_track = add_track(&mut editor, "first");
    let second_track = add_track(&mut editor, "second");
    let audio_track = add_audio_track(&mut editor, "audio");
    let scene_a = add_scene(&mut editor, "one");
    let scene_b = add_scene(&mut editor, "two");
    let scene_c = add_scene(&mut editor, "three");
    let first = add_cell(&mut editor, first_track, scene_a, "a");
    let alternate = add_cell(&mut editor, first_track, scene_b, "b");
    let third = add_cell(&mut editor, second_track, scene_a, "c");
    let fourth = add_cell(&mut editor, second_track, scene_b, "d");
    let empty = add_cell(&mut editor, second_track, scene_c, "empty");
    for pitch in 60..64 {
        add_note(&mut editor, first, pitch);
    }
    add_note(&mut editor, alternate, 64);
    add_note(&mut editor, third, 65);
    for pitch in 66..69 {
        add_note(&mut editor, fourth, pitch);
    }
    editor
        .execute(Command::from(
            hex_project::ClipCommand::SetSessionStopCell {
                track: audio_track,
                scene: scene_b,
            },
        ))
        .expect("set stop cell");

    let table = Arc::new(SineTable::new());
    let initial = PreparedSessionInventory::prepare(editor.project(), Arc::clone(&table), None)
        .expect("prepare inventory");
    assert_eq!(
        initial
            .scenes()
            .iter()
            .map(|item| item.id)
            .collect::<Vec<_>>(),
        [scene_a, scene_b, scene_c]
    );
    assert_eq!(initial.cells().len(), 6);
    assert_eq!(
        initial.cell(first_track, scene_a),
        Some(PreparedSessionCellContent::Midi(first))
    );
    assert_eq!(
        initial.cell(first_track, scene_b),
        Some(PreparedSessionCellContent::Midi(alternate))
    );
    assert_eq!(
        initial.cell(second_track, scene_a),
        Some(PreparedSessionCellContent::Midi(third))
    );
    assert_eq!(
        initial.cell(second_track, scene_b),
        Some(PreparedSessionCellContent::Midi(fourth))
    );
    assert_eq!(
        initial.cell(second_track, scene_c),
        Some(PreparedSessionCellContent::Midi(empty))
    );
    assert_eq!(
        initial.cell(audio_track, scene_b),
        Some(PreparedSessionCellContent::Stop)
    );
    assert_eq!(initial.cell(first_track, scene_c), None);
    assert_eq!(
        initial
            .midi_clips()
            .iter()
            .map(|clip| clip.id)
            .collect::<Vec<_>>(),
        [first, alternate, third, fourth, empty]
    );
    assert_eq!(initial.midi_clip(empty).unwrap().work.active_voices, 0);
    assert_eq!(initial.tracks()[0].work.active_voices, 4);
    assert_eq!(initial.tracks()[1].work.active_voices, 3);
    assert_eq!(initial.tracks()[2].work.active_voices, 0);
    assert_eq!(initial.tracks()[0].work.query_onsets, 4);
    assert_eq!(initial.tracks()[1].work.query_onsets, 3);
    assert_eq!(initial.tracks()[0].work.span_hits, 8);
    assert_eq!(initial.tracks()[1].work.span_hits, 6);
    assert_eq!(initial.work().active_voices, 7);
    assert_eq!(initial.work().query_onsets, 7);
    assert_eq!(initial.work().span_hits, 14);
    // One source per nonempty MIDI track, with 21 tree levels, 192 hits
    // and two boundary paths per intro or repeat window.
    let per_source = 21 * (192 + 2 * (1 + 326));
    assert_eq!(initial.work().query_visit_ceiling, 2 * per_source);
    let first_bank = initial.midi_clip(first).unwrap().instrument.note_bank();
    assert!(Arc::ptr_eq(
        first_bank,
        initial.midi_clip(alternate).unwrap().instrument.note_bank()
    ));
    assert!(!Arc::ptr_eq(
        first_bank,
        initial.midi_clip(third).unwrap().instrument.note_bank()
    ));
    assert_eq!(
        initial
            .midi_clips()
            .iter()
            .filter(|clip| clip.scene == scene_a)
            .map(|clip| clip.work.active_voices)
            .sum::<usize>(),
        5
    );
    assert_eq!(
        initial
            .midi_clips()
            .iter()
            .filter(|clip| clip.scene == scene_b)
            .map(|clip| clip.work.active_voices)
            .sum::<usize>(),
        4
    );

    let old_template = initial
        .midi_clip(first)
        .expect("prepared source")
        .source_template();
    editor
        .execute(Command::from(hex_project::TrackCommand::Gain {
            track: first_track,
            gain: 0.5,
        }))
        .expect("edit track mix");
    let reused =
        PreparedSessionInventory::prepare(editor.project(), Arc::clone(&table), Some(&initial))
            .expect("reuse unchanged source");
    let reused_template = reused
        .midi_clip(first)
        .expect("reused source")
        .source_template();
    assert!(std::ptr::eq(old_template, reused_template));
    assert!(Arc::ptr_eq(
        initial.midi_clip(first).unwrap().instrument.note_bank(),
        reused.midi_clip(alternate).unwrap().instrument.note_bank()
    ));

    add_note(&mut editor, first, 70);
    let detached =
        PreparedSessionInventory::prepare(editor.project(), Arc::clone(&table), Some(&reused))
            .expect("prepare changed source");
    let changed_template = detached
        .midi_clip(first)
        .expect("changed source")
        .source_template();
    assert!(!std::ptr::eq(reused_template, changed_template));
    assert!(!Arc::ptr_eq(
        reused.midi_clip(first).unwrap().instrument.note_bank(),
        detached.midi_clip(first).unwrap().instrument.note_bank()
    ));

    editor
        .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
            beat: BeatTime::ZERO,
            tempo: Tempo::new(90_000_000).expect("tempo"),
        }))
        .expect("tempo change");
    let changed_timing =
        PreparedSessionInventory::prepare(editor.project(), Arc::clone(&table), Some(&detached))
            .expect("prepare changed timing");
    assert!(!std::ptr::eq(
        changed_template,
        changed_timing.midi_clip(first).unwrap().source_template()
    ));
    let different_kernel = PreparedSessionInventory::prepare(
        editor.project(),
        Arc::new(SineTable::new()),
        Some(&changed_timing),
    )
    .expect("prepare new kernel");
    assert!(!std::ptr::eq(
        changed_timing.midi_clip(first).unwrap().source_template(),
        different_kernel.midi_clip(first).unwrap().source_template()
    ));
}
#[test]
fn indexed_program_query_checks_receiver_device_and_bounds() {
    use hex_lattice_contract::NativeDeviceMetadata;
    let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
    let state = hex_devices::operator_state::OPERATOR_METADATA
        .default_state()
        .unwrap();
    let first = add_track(&mut editor, "first");
    let second = add_track(&mut editor, "second");
    for track in [first, second] {
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertInstrument {
                    track,
                    state: state.clone(),
                },
            ))
            .unwrap();
    }
    let device = editor
        .project()
        .track(first)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let other = editor
        .project()
        .track(second)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let mut inventory =
        PreparedSessionInventory::prepare(editor.project(), Arc::new(SineTable::new()), None)
            .unwrap();
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::ReplaceDeviceAutomation {
                device,
                parameter: hex_devices::operator_state::parameter::oscillator_level(1),
                points: vec![hex_project::AutomationPoint {
                    beat: BeatTime::ZERO,
                    value: hex_project::AutomationValue::new(0.25).unwrap(),
                    outgoing: hex_project::AutomationInterpolation::Step,
                }],
            },
        ))
        .unwrap();
    let program = instrument_automation::prepare(
        editor.project().device(device).unwrap(),
        &hex_devices::operator_state::OPERATOR_METADATA,
        inventory.mutable_instruments[0].factory.as_ref(),
    )
    .unwrap();
    inventory.instrument_automation_storage_bytes = program
        .as_ref()
        .and_then(|program| program.values.storage_bytes())
        .unwrap();
    inventory.mutable_instruments[0].automation = program;
    inventory.instrument_automation_indices[0] = Some(0);
    assert!(std::ptr::eq(
        inventory.instrument_automation_at(0, device).unwrap(),
        inventory.instrument_automation(first, device).unwrap(),
    ));
    assert!(inventory.instrument_automation_at(0, other).is_none());
    assert!(
        inventory
            .instrument_automation_at(usize::MAX, device)
            .is_none()
    );
    inventory.instrument_automation_indices[1] = Some(0);
    assert!(
        inventory.instrument_automation_at(1, device).is_none(),
        "misbound receiver index refuses"
    );
}
