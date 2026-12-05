//! Actual owned Delay publication, rollback custody, dense delivery and retained tail.
use super::*;
use hex_devices::delay::{self as p, DEFINITION as D};
use hex_lattice_contract::{NativeDeviceMetadata, ParameterValue};
use hex_project::{AutomationInterpolation, AutomationPoint, AutomationValue};
#[test]
fn delay_mix_automation_callback_publication_history_and_save_reopen() -> Result<(), Box<dyn Error>>
{
    for variant in 0..4 {
        callback_case(variant)?;
    }
    Ok(())
}
fn callback_case(variant: u8) -> Result<(), Box<dyn Error>> {
    let mut editor = Editor::new(Project::new(RATE)?, 16)?;
    let Created::Imported { track, asset, .. } = editor.execute(Command::from(
        hex_project::ClipCommand::ImportPreparedAudioTrack {
            name: "delay mix".into(),
            path: "memory/delay-mix.wav".into(),
            source_sample_rate: RATE,
            source_frames: (BLOCK * 5) as u64,
            playback_frames: (BLOCK * 5) as u64,
            conversion_version: hex_project::IDENTITY_CONVERSION,
        },
    ))?
    else {
        return Err("audio track".into());
    };
    let mut state = D.default_state()?;
    for (id, value) in [
        (p::LEFT_SYNC, ParameterValue::Bool(false)),
        (p::TIME, ParameterValue::Float(1.0)),
        (p::FILTER, ParameterValue::Bool(true)),
        (p::HIGH_QUALITY, ParameterValue::Bool(false)),
        (p::DRY_WET, ParameterValue::Float(0.4)),
    ] {
        state = D.patch_parameter(&state, id, value)?;
    }
    let Created::Device(device) =
        editor.execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state,
        }))?
    else {
        return Err("delay".into());
    };
    let lane = |parameter, value| -> Result<Command, hex_project::Invalid> {
        Ok(Command::from(
            hex_project::AutomationCommand::ReplaceDeviceAutomation {
                device,
                parameter,
                points: vec![AutomationPoint {
                    beat: BeatTime::ZERO,
                    value: AutomationValue::new(value)?,
                    outgoing: AutomationInterpolation::Step,
                }],
            },
        ))
    };
    editor.execute(lane(p::FEEDBACK, 0.5 / 0.95)?)?;
    editor.execute(lane(p::DRY_WET, 0.4)?)?;
    let media = BTreeMap::from([(
        asset,
        Audio::new(
            RATE,
            (0..BLOCK * 5)
                .map(|i| {
                    let v = if i % 31 < 7 { 0.0001 } else { -0.0001 };
                    [v, -v]
                })
                .collect(),
        )?,
    )]);
    let table = Arc::new(SineTable::new());
    let prepare = |project: &Project| -> Result<Arc<PreparedRevision>, Box<dyn Error>> {
        Ok(Arc::new(PreparedRevision::prepare(
            project,
            &media,
            Arc::clone(&table),
            None,
        )?))
    };
    let (mut control, mut callback) = prepared::channel(RATE)?;
    control
        .publish(Playback::try_from_prepared_with_session(prepare(
            editor.project(),
        )?)?)
        .map_err(|_| "publication")?;
    control.command(PlaybackCommand::Play).map_err(|_| "play")?;
    let mut out = [[0.0; 2]; BLOCK];
    measured_block(&mut callback, &mut out);
    assert!(out.iter().flatten().all(|v| v.is_finite()));
    assert!(out.iter().flatten().any(|v| v.abs() > 0.0));
    // A second actual callback retains the old graph as an audible adoption oracle.
    let (mut old_control, mut old_callback) = prepared::channel(RATE)?;
    old_control
        .publish(Playback::try_from_prepared_with_session(prepare(
            editor.project(),
        )?)?)
        .map_err(|_| "oracle publication")?;
    old_control
        .command(PlaybackCommand::Play)
        .map_err(|_| "oracle play")?;
    let mut old_out = [[0.0; 2]; BLOCK];
    measured_block(&mut old_callback, &mut old_out);
    assert_eq!(out, old_out);
    // Publish only filter, LFO, timing or flag lanes first, so feedback/mix cannot mask absent delivery.
    if variant == 3 {
        for (parameter, value) in [
            (p::SMOOTHING, 1.0),
            (p::PING_PONG, 1.0),
            (p::FREEZE, 0.0),
            (p::FILTER, 0.0),
            (p::HIGH_QUALITY, 1.0),
            (p::EQUAL_LOUDNESS, 1.0),
        ] {
            editor.execute(lane(parameter, value)?)?;
        }
    } else if variant == 2 {
        for (parameter, value) in [
            (p::TIME, 2.5_f32.ln() / 5000.0_f32.ln()),
            (p::RIGHT_TIME, 5.0_f32.ln() / 5000.0_f32.ln()),
            (p::LEFT_SYNC, 0.0),
            (p::RIGHT_SYNC, 0.0),
            (p::LEFT_DIVISION, 0.0),
            (p::RIGHT_DIVISION, 0.0),
            (p::LEFT_OFFSET, 0.8),
            (p::RIGHT_OFFSET, 0.2),
            (p::LINK, 0.0),
        ] {
            editor.execute(lane(parameter, value)?)?;
        }
    } else if variant == 1 {
        for (parameter, value) in [
            (p::LFO_DELAY, 0.8),
            (p::LFO_FILTER, 0.8),
            (p::LFO_MODE, 0.0),
            (p::LFO_RATE, (3000.0_f32).ln() / (4000.0_f32).ln()),
            (p::LFO_TIME, 0.0),
            (p::LFO_DIVISION, 0.8),
            (p::LFO_WAVE, 1.0),
            (p::LFO_MORPH, 0.9),
        ] {
            editor.execute(lane(parameter, value)?)?;
        }
    } else {
        editor.execute(lane(p::FREQUENCY, 0.8)?)?;
        editor.execute(lane(p::WIDTH, 0.1)?)?;
    }
    control
        .publish(Playback::try_from_prepared_with_session(prepare(
            editor.project(),
        )?)?)
        .map_err(|_| "filter publication")?;
    measured_block(&mut callback, &mut out);
    measured_block(&mut old_callback, &mut old_out);
    assert!(
        out.iter()
            .zip(&old_out)
            .any(|(a, b)| (a[0] - b[0]).abs() > 1e-8)
    );
    control.reclaim();
    for (parameter, a, b) in [
        (p::FEEDBACK, 0.2 / 0.95, 0.8 / 0.95),
        (p::DRY_WET, 0.1, 0.9),
    ] {
        editor.execute(Command::from(
            hex_project::AutomationCommand::ReplaceDeviceAutomation {
                device,
                parameter,
                points: vec![
                    AutomationPoint {
                        beat: BeatTime::ZERO,
                        value: AutomationValue::new(a)?,
                        outgoing: AutomationInterpolation::Linear,
                    },
                    AutomationPoint {
                        beat: editor
                            .project()
                            .tempo_map()
                            .frame_to_beat((BLOCK * 2) as u64)?,
                        value: AutomationValue::new(b)?,
                        outgoing: AutomationInterpolation::Step,
                    },
                ],
            },
        ))?;
    }
    assert!(editor.undo());
    assert!(editor.redo());
    let temp_file = crate::common::TestTempFile::new("hex-delay-mix-automation", "hex");
    hex_storage::save_new(temp_file.path(), editor.project())?;
    let loaded = hex_storage::load(temp_file.path())?;
    drop(temp_file);
    assert_eq!(&loaded, editor.project());
    control
        .publish(Playback::try_from_prepared_with_session(prepare(&loaded)?)?)
        .map_err(|_| "handoff")?;
    measured_block(&mut callback, &mut out);
    assert!(out.iter().flatten().all(|v| v.is_finite()));
    assert!(out.iter().flatten().any(|v| v.abs() > 0.0));
    measured_block(&mut old_callback, &mut old_out);
    assert!(
        out.iter()
            .zip(&old_out)
            .any(|(a, b)| (a[0] - b[0]).abs() > 1e-8)
    );
    control.reclaim();
    editor.execute(Command::from(hex_project::DeviceCommand::RemoveDevice(
        device,
    )))?;
    control
        .publish(Playback::try_from_prepared_with_session(prepare(
            editor.project(),
        )?)?)
        .map_err(|_| "tail")?;
    measured_block(&mut callback, &mut out);
    measured_block(&mut callback, &mut out);
    assert!(out.iter().flatten().all(|v| v.is_finite()));
    assert!(out.iter().flatten().any(|v| v.abs() > 1e-20));
    old_control.request_shutdown();
    measured_shutdown(&mut old_callback, &mut old_out);
    old_control.reclaim();
    control.request_shutdown();
    measured_shutdown(&mut callback, &mut out);
    control.reclaim();
    Ok(())
}
