//! Actual prepared-callback coverage for Vector global/controller transitions.
use allocation_counter::measure;
use hex_audio::prepared::{self, PublicationPolicy};
use hex_devices::SineTable;
use hex_engine::{
    NativeDeviceClass, PreparedRevision,
    live_expression::{LiveExpressionInput, Snapshot},
    playback::{Playback, PlaybackCommand},
};
use hex_lattice_contract::{DeviceTypeId, ParameterId, ParameterValue};
use hex_project::{BeatTime, Command, Created, Editor, Project};
use std::{collections::BTreeMap, error::Error, sync::Arc};

#[test]
fn controller_flood_algorithm_handoff_cancel_and_shutdown_do_not_allocate_or_deallocate()
-> Result<(), Box<dyn Error>> {
    let mut editor = Editor::new(Project::new(48_000)?, 16)?;
    let Created::Track(track) = editor.execute(Command::from(
        hex_project::TrackCommand::InsertTrackWithDevice {
            name: "vector globals".into(),
            before_track: None,
            slot: hex_project::TrackDeviceSlot::Instrument,
            state: hex_project::default_instrument_state()?,
        },
    ))?
    else {
        return Err("track missing".into());
    };
    let device = editor
        .project()
        .track(track)
        .and_then(|track| track.instrument())
        .ok_or("instrument missing")?
        .id();
    let class = NativeDeviceClass::Instrument;
    let mut state = hex_engine::default_native_device_state_for_class(
        class,
        DeviceTypeId::from_static("hex.instrument.operator"),
    )?;
    for (id, value) in [
        (608, ParameterValue::Choice(1)),
        (601, ParameterValue::Choice(1)), // Two sounding voices, three admitted notes.
        (5, ParameterValue::Float(0.7)),
        (8, ParameterValue::Float(0.35)),
        (11, ParameterValue::Float(0.25)),
        (82, ParameterValue::Bool(true)),
        (87, ParameterValue::Float(20.0)),
        (20001, ParameterValue::Bool(true)),
        (20002, ParameterValue::Choice(4)),
        (628, ParameterValue::Choice(7)),
        (629, ParameterValue::Float(100.0)),
        (636, ParameterValue::Choice(9)),
        (637, ParameterValue::Float(50.0)),
        (638, ParameterValue::Choice(10)),
        (639, ParameterValue::Float(-25.0)),
        (617, ParameterValue::Float(-25.0)), // Global time (-25%)
        (618, ParameterValue::Float(60.0)),  // Global tone (60%)
        (619, ParameterValue::Float(-3.0)),  // Global volume (-3 dB)
        (640, ParameterValue::Float(5.0)),   // Global transpose (+5 st)
        (641, ParameterValue::Float(45.0)),  // Global spread (45%)
        (642, ParameterValue::Bool(true)),   // Glide enabled
        (643, ParameterValue::Float(0.04)),  // Glide time (40 ms)
        (650, ParameterValue::Bool(true)),   // Pitch env enabled
        (651, ParameterValue::Float(60.0)),  // Pitch env amount (60%)
        (654, ParameterValue::Float(12.0)),  // Pitch env peak (+12 st)
        (671, ParameterValue::Float(36.0)),  // Filter env amount (+36 st)
        (685, ParameterValue::Float(40.0)),  // Filter freq<vel (+40%)
        (686, ParameterValue::Float(50.0)),  // Filter freq<key (+50%)
        (20004, ParameterValue::Choice(2)),  // Nonlinear filter circuit (ms2)
        (690, ParameterValue::Float(14.0)),  // Filter drive (+14 dB)
        (687, ParameterValue::Choice(3)),    // Shaper type (sine)
        (688, ParameterValue::Float(55.0)),  // Shaper drive (55%)
        (689, ParameterValue::Float(75.0)),  // Shaper dry/wet (75%)
        (362, ParameterValue::Choice(5)),    // Op1 envelope loop = note-pitch
        (691, ParameterValue::Float(45.0)),  // Op1 attack slope (+45%)
        (692, ParameterValue::Float(-35.0)), // Op1 decay slope (-35%)
        (693, ParameterValue::Float(25.0)),  // Op1 release slope (+25%)
        (694, ParameterValue::Float(0.15)),  // Op1 end level (0.15)
        (695, ParameterValue::Float(2.0)),   // Op1 loop note ratio (2x)
        (83, ParameterValue::Choice(6)),     // LFO waveform (noise)
        (711, ParameterValue::Choice(1)),    // LFO range (high)
        (712, ParameterValue::Bool(true)),   // LFO filter destination
        (713, ParameterValue::Float(50.0)),  // LFO r<key (+50%)
        (714, ParameterValue::Float(40.0)),  // LFO amt<vel (+40%)
        (715, ParameterValue::Bool(true)),   // LFO env enabled
    ] {
        state = hex_engine::patch_native_device_parameter_for_class(
            class,
            &state,
            ParameterId::from_static(id),
            value,
        )?;
    }
    editor.execute(Command::from(
        hex_project::DeviceCommand::ReplaceDeviceState { device, state },
    ))?;
    let Created::Clip(clip) =
        editor.execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::from_quarters(8)?,
        }))?
    else {
        return Err("clip missing".into());
    };
    for pitch in [60, 64, 67] {
        editor.execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::from_quarters(4)?,
            pitch,
            channel: 0,
            velocity: 100,
        }))?;
    }
    let table = Arc::new(SineTable::new());
    let mut revision = Arc::new(PreparedRevision::prepare(
        editor.project(),
        &BTreeMap::new(),
        Arc::clone(&table),
        None,
    )?);
    let input = Arc::new(LiveExpressionInput::new(1, track, device));
    let mut playback = Playback::try_from_prepared_with_session(Arc::clone(&revision))?;
    playback.prepare_live_expression(editor.project(), Arc::clone(&input))?;
    let mut oracle = Playback::try_from_prepared_with_session(Arc::clone(&revision))?;
    oracle.prepare_live_expression(editor.project(), Arc::clone(&input))?;
    oracle.apply(PlaybackCommand::Play);
    let (mut control, mut callback) = prepared::channel(48_000)?;
    control
        .publish_with_policy_and_context_generation(playback, PublicationPolicy::InheritRuntime, 1)
        .map_err(|error| error.reason)?;
    control
        .command(PlaybackCommand::Play)
        .map_err(|_| "play refused")?;
    let mut actual = [[0.0; 2]; 128];
    let mut expected = actual;
    for step in 0..4 {
        if step == 1 {
            // Native input is represented by its exact atomic producer. Floods
            // coalesce before the callback and never grow its event workload.
            for value in 0..50_000 {
                input.publish(
                    Snapshot::new(
                        (value % 128) as u8,
                        (value % 16384 - 8192) as i16,
                        (value % 128) as u8,
                    )
                    .ok_or("invalid fixture")?,
                );
            }
            input.publish(Snapshot::new(80, 4096, 100).ok_or("invalid fixture")?);
        } else if step == 2 {
            let state = hex_engine::patch_native_device_parameter_for_class(
                class,
                editor
                    .project()
                    .device(device)
                    .ok_or("device missing")?
                    .state(),
                ParameterId::from_static(600),
                ParameterValue::Choice(8),
            )?;
            editor.execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceState { device, state },
            ))?;
            let next = Arc::new(PreparedRevision::prepare(
                editor.project(),
                &BTreeMap::new(),
                Arc::clone(&table),
                Some(revision.session()),
            )?);
            let mut candidate = Playback::try_from_prepared_with_session(Arc::clone(&next))?;
            candidate.prepare_live_expression(editor.project(), Arc::clone(&input))?;
            let mut next_oracle = Playback::try_from_prepared_with_session(Arc::clone(&next))?;
            next_oracle.prepare_live_expression(editor.project(), Arc::clone(&input))?;
            next_oracle
                .try_inherit_runtime_from(&mut oracle)
                .map_err(|_| "oracle handoff refused")?;
            control
                .publish_with_policy_and_context_generation(
                    candidate,
                    PublicationPolicy::InheritRuntime,
                    1,
                )
                .map_err(|error| error.reason)?;
            oracle = next_oracle;
            revision = next;
        } else if step == 3 {
            input.cancel();
            assert_eq!(input.snapshot(), Snapshot::default());
        }
        oracle.render(&mut expected)?;
        let mut rendered = None;
        let counts = measure(|| {
            callback.begin_block();
            rendered = Some(callback.render(&mut actual));
        });
        rendered.ok_or("render not called")??;
        assert_eq!(
            (
                counts.count_total,
                counts.bytes_total,
                counts.count_current,
                counts.bytes_current
            ),
            (0, 0, 0, 0),
            "transition {step}"
        );
        assert_eq!(
            actual, expected,
            "actual callback must preserve the validated engine PCM"
        );
        assert!(actual.iter().flatten().all(|sample| sample.is_finite()));
        assert!(actual.iter().flatten().any(|sample| *sample != 0.0));
        control.reclaim();
    }
    control.request_shutdown();
    let mut rendered = None;
    let counts = measure(|| {
        callback.begin_block();
        rendered = Some(callback.render(&mut actual));
    });
    rendered.ok_or("shutdown not rendered")??;
    assert_eq!(
        (
            counts.count_total,
            counts.bytes_total,
            counts.count_current,
            counts.bytes_current
        ),
        (0, 0, 0, 0)
    );
    control.reclaim();
    Ok(())
}
