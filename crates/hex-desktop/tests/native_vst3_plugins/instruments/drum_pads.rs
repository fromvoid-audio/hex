//! A real instrument worker stays bound to its pad across project replacement.
use super::*;

#[test]
#[ignore = "requires explicit source-bound SDK receipts"]
fn pad_worker_plays_the_rack_key_and_recalls_its_own_instrument() {
    const CHILD: &str = "HEX_DESKTOP_PAD_WORKER_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let name = std::thread::current().name().unwrap().to_owned();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--ignored", "--nocapture"])
            .env(CHILD, "1")
            .env("HEX_ORIGINAL_INSTANCE_VARIANT", "127")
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
    let files = Files::new();
    let directory = files.0.canonicalize().unwrap();
    let mut selected = selection();
    let module = directory.join("pad.vst3");
    super::super::ui::copy_original_module(&selected.module, &module);
    selected.module = module;
    hex_ui::write_plugin_effect_test_catalog(&directory, &selected, "Instrument|Synth", 0).unwrap();
    let mut h = ResidentHarness::with_plugins_at_rate_and_catalog_recovery(
        host(),
        Some(EffectPresentation {
            input_frames: 0,
            output_frames: 512,
        }),
        48_000,
        2_000_000,
        directory.join("plugin-catalog.json"),
        directory.join("kit.hex-journal"),
    );
    assert!(h.next().error.is_none());
    let (applied, _) = h.applied(0);
    let kit = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Instrument,
        hex_engine::DeviceTypeId::from_static("hex.rack.drum"),
    )
    .unwrap();
    let key = hex_engine::drum_rack_drop::full_grid(&kit)
        .unwrap()
        .into_iter()
        .find(|pad| pad.receive_note == 36)
        .unwrap();
    let added = h.run(Request::Edit(
        hex_project::TrackCommand::InsertTrackWithDevice {
            name: "kit".into(),
            before_track: None,
            slot: hex_project::TrackDeviceSlot::Instrument,
            state: kit.clone(),
        }
        .into(),
    ));
    let Some(Created::Track(rack)) = added.created else {
        panic!("rack: {:?}", added.error)
    };
    let (applied, _) = h.applied(applied);
    let placed = h.run(Request::Edit(
        hex_project::MidiCommand::PlaceMidiClip {
            track: rack,
            start: BeatTime::ZERO,
            length: BeatTime::from_quarters(1).unwrap(),
        }
        .into(),
    ));
    let Some(Created::Clip(clip)) = placed.created else {
        panic!("clip: {:?}", placed.error)
    };
    let (applied, _) = h.applied(applied);
    let note = h.run(Request::Edit(
        hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::from_ratio(1, 2).unwrap(),
            pitch: key.receive_note,
            channel: 0,
            velocity: 100,
        }
        .into(),
    ));
    let (applied, _) = h.applied(applied);
    let next = note.state.project.next_identity();
    let mut insertion = request(
        &note.state,
        PluginEffectDestination::NewDrumPad {
            rack,
            receive_note: key.receive_note,
            play_note: key.play_note,
            track_identity: next,
        },
    );
    insertion.selection = selected.into();
    insertion.track_device_name = Some("glass".into());
    h.service
        .submit(Request::InsertPluginEffect(insertion))
        .unwrap();
    let inserted = terminal(&mut h);
    assert!(inserted.error.is_none(), "{:?}", inserted.error);
    assert!(inserted.created.is_none(), "keep the rack selected");
    h.applied(applied);
    let project = &inserted.state.project;
    assert_eq!(
        project.track(rack).unwrap().instrument().unwrap().state(),
        &kit
    );
    let pad = project.drum_pad_track(rack, key.receive_note).unwrap();
    let device = pad.instrument().unwrap();
    assert_eq!(pad.id().value(), next);
    assert_eq!(device.id().value(), next + 1);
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
    let peak = (0..6)
        .flat_map(|_| render_completed_block(&h))
        .flatten()
        .map(f32::abs)
        .fold(0.0, f32::max);
    assert!(peak > 0.0, "pad is silent");
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Pause)
        .unwrap();
    render_completed_block(&h);
    let path = directory.join("kit.hex");
    let saved = h.run(Request::SaveNew(path.clone()));
    assert!(saved.error.is_none(), "{:?}", saved.error);
    let reopened = replay_reopened_instrument(&mut h, &path, device.id(), 6);
    assert!(reopened.iter().flatten().any(|sample| sample.abs() > 0.0));
}
