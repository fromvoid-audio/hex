//! Compressor uses ordinary publication, shared lane evaluation and runtime custody.
use super::*;
use hex_devices::compressor::{COMPRESSOR_TYPE_ID, parameter as p};
use hex_project::{AutomationInterpolation, AutomationPoint, AutomationValue};

#[test]
fn compressor_automation_callback_publication_history_and_save_reopen() -> Result<(), Box<dyn Error>>
{
    let mut editor = Editor::new(Project::new(RATE)?, 16)?;
    let Created::Imported { track, asset, .. } = editor.execute(Command::from(
        hex_project::ClipCommand::ImportPreparedAudioTrack {
            name: "compressor automation".into(),
            path: "memory/compressor.wav".into(),
            source_sample_rate: RATE,
            source_frames: (BLOCK * 3) as u64,
            playback_frames: (BLOCK * 3) as u64,
            conversion_version: hex_project::IDENTITY_CONVERSION,
        },
    ))?
    else {
        return Err("expected audio track".into());
    };
    let Created::Device(device) =
        editor.execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: hex_engine::default_native_device_state(COMPRESSOR_TYPE_ID)?,
        }))?
    else {
        return Err("expected compressor".into());
    };
    let media = BTreeMap::from([(asset, Audio::new(RATE, vec![[0.0001, -0.0001]; BLOCK * 3])?)]);
    let lane = |value| -> Result<Command, hex_project::Invalid> {
        Ok(Command::from(
            hex_project::AutomationCommand::ReplaceDeviceAutomation {
                device,
                parameter: p::DRY_WET,
                points: vec![AutomationPoint {
                    beat: BeatTime::ZERO,
                    value: AutomationValue::new(value)?,
                    outgoing: AutomationInterpolation::Linear,
                }],
            },
        ))
    };
    editor.execute(lane(0.0)?)?; // the existing mix ramp reaches fully dry.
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
    let mut output = [[0.0; 2]; BLOCK];
    measured_block(&mut callback, &mut output);
    assert!((output[0][0] - 0.0001).abs() < 1e-10);
    assert_eq!(output[BLOCK - 1], [0.0001, -0.0001]);
    editor.execute(lane(0.5)?)?;
    assert!(editor.undo());
    assert!(editor.redo());
    for parameter in [
        p::THRESHOLD,
        p::RATIO,
        p::ATTACK,
        p::RELEASE,
        p::KNEE,
        p::MAKEUP,
    ] {
        editor.execute(Command::from(
            hex_project::AutomationCommand::ReplaceDeviceAutomation {
                device,
                parameter,
                points: vec![
                    AutomationPoint {
                        beat: BeatTime::ZERO,
                        value: AutomationValue::new(0.1)?,
                        outgoing: AutomationInterpolation::Linear,
                    },
                    AutomationPoint {
                        beat: editor
                            .project()
                            .tempo_map()
                            .frame_to_beat((BLOCK * 2) as u64)?,
                        value: AutomationValue::new(0.9)?,
                        outgoing: AutomationInterpolation::Step,
                    },
                ],
            },
        ))?;
    }
    editor.execute(Command::from(
        hex_project::AutomationCommand::ReplaceDeviceAutomation {
            device,
            parameter: p::DETECTOR,
            points: vec![
                AutomationPoint {
                    beat: BeatTime::ZERO,
                    value: AutomationValue::new(0.0)?,
                    outgoing: AutomationInterpolation::Linear,
                },
                AutomationPoint {
                    beat: editor
                        .project()
                        .tempo_map()
                        .frame_to_beat((BLOCK * 2) as u64)?,
                    value: AutomationValue::new(1.0)?,
                    outgoing: AutomationInterpolation::Step,
                },
            ],
        },
    ))?;
    let temp_file = crate::common::TestTempFile::new("hex-compressor-automation", "hex");
    hex_storage::save_new(temp_file.path(), editor.project())?;
    let reopened = hex_storage::load(temp_file.path())?;
    drop(temp_file);
    assert_eq!(&reopened, editor.project());
    let next = prepare(&reopened)?;
    control
        .publish(Playback::try_from_prepared_with_session(next)?)
        .map_err(|_| "handoff")?;
    measured_block(&mut callback, &mut output);
    assert!(output.iter().all(|s| s[0].is_finite() && s[0] > 0.0));
    control.request_shutdown();
    measured_shutdown(&mut callback, &mut output);
    control.reclaim();
    Ok(())
}
