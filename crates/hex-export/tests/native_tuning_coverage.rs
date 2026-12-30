//! Actual WAV export of current registered generators; no audio backend or MTS.
use hex_devices::SineTable;
use hex_engine::{NativeDeviceClass, PreparedRevision};
use hex_lattice_contract::{DeviceTypeId, NativeDeviceState, ParameterId, ParameterValue};
use hex_project::{BeatTime, Command, Created, Editor, Project};
use hex_tuning::{Audition, MAX_DEGREES, ProjectTuning, Scale};
use std::{collections::BTreeMap, fs, path::PathBuf, sync::Arc};

const RATE: u32 = 48_000;
const FRAMES: usize = 8192;
struct Scratch(PathBuf);
impl Scratch {
    fn new(kind: &str) -> Self {
        use std::sync::{
            OnceLock,
            atomic::{AtomicU64, Ordering},
        };
        static START: OnceLock<u128> = OnceLock::new();
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let epoch = *START.get_or_init(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        });
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "hex-native-tuning-export-{kind}-{}-{epoch}-{seq}",
            std::process::id(),
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn patch(state: NativeDeviceState, id: u32, value: ParameterValue) -> NativeDeviceState {
    hex_engine::patch_native_device_parameter_for_class(
        NativeDeviceClass::Instrument,
        &state,
        ParameterId::from_static(id),
        value,
    )
    .unwrap()
}
fn tone(kind: DeviceTypeId, vector: bool) -> NativeDeviceState {
    let mut state =
        hex_engine::default_native_device_state_for_class(NativeDeviceClass::Instrument, kind)
            .unwrap();
    if kind == DeviceTypeId::from_static("hex.test.sine") {
        return state;
    }
    if kind == hex_devices::dyadra::TYPE_ID {
        // Isolate the first layer as a sine for the independent tuning oracle.
        state = patch(state, 2, ParameterValue::Float(0.0));
        return patch(state, 26, ParameterValue::Choice(0));
    }
    // Stable registered parameter IDs: oscillator level, directed FM, carrier.
    // This is an independently configured single carrier, not factory-default FM.
    for op in 1..=4 {
        let level = if op == 1 { 1.0 } else { 0.0 };
        state = patch(state, (op - 1) * 3 + 2, ParameterValue::Float(level));
        state = patch(state, 28 + op, ParameterValue::Float(level));
        for target in 1..=4 {
            if target != op {
                state = patch(
                    state,
                    12 + (op - 1) * 4 + target,
                    ParameterValue::Float(0.0),
                );
            }
        }
    }
    if vector {
        assert_eq!(
            hex_engine::native_device_parameter_for_class(
                NativeDeviceClass::Instrument,
                &state,
                ParameterId::from_static(608)
            )
            .unwrap(),
            ParameterValue::Choice(1),
            "exercise the current Vector renderer"
        );
    }
    let envelope: &[(u32, f32)] = if vector {
        // Initial/peak/sustain/attack/decay. Keep current mode1 and its quality.
        &[(33, 1.0), (34, 1.0), (35, 1.0), (36, 0.0), (37, 0.001)]
    } else {
        &[(33, 0.0), (34, 0.0), (35, 1.0)]
    };
    for &(id, value) in envelope {
        state = patch(state, id, ParameterValue::Float(value));
    }
    state
}
fn tone_editor(kind: DeviceTypeId, vector: bool) -> Editor {
    let mut editor = Editor::new(Project::new(RATE).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "export oracle".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    if editor
        .project()
        .track(track)
        .unwrap()
        .instrument()
        .is_some()
    {
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::RemoveInstrument { track },
            ))
            .unwrap();
    }
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track,
                state: tone(kind, vector),
            },
        ))
        .unwrap();
    let mut cents = [0.0; MAX_DEGREES];
    cents[..5].copy_from_slice(&[0.0, 177.0, 393.0, 786.0, 1270.0]);
    let scale = Scale::new(5, cents, 64, 337.45, 2, 1901.955).unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetTuning(
            ProjectTuning::new(true, scale, Audition::default()).unwrap(),
        )))
        .unwrap();
    let Created::Clip(clip) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::ONE,
        }))
        .unwrap()
    else {
        panic!("clip")
    };
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::ONE,
            pitch: 69,
            channel: 0,
            velocity: 127,
        }))
        .unwrap();
    editor
}
fn prepare(project: &Project) -> Arc<PreparedRevision> {
    Arc::new(
        PreparedRevision::prepare(project, &BTreeMap::new(), Arc::new(SineTable::new()), None)
            .unwrap(),
    )
}
fn observed_hz(pcm: &[i16]) -> f64 {
    let mut crossings = Vec::new();
    for (index, pair) in pcm.windows(2).enumerate().skip(960) {
        if pair[0] <= 0 && pair[1] > 0 {
            let left = f64::from(pair[0]);
            crossings.push(index as f64 - left / (f64::from(pair[1]) - left));
        }
    }
    assert!(crossings.len() >= 8);
    f64::from(RATE) * (crossings.len() - 1) as f64 / (crossings.last().unwrap() - crossings[0])
}
#[test]
fn native_tuning_current_generators_export_non_octave_pitch_and_exact_rendered_pcm() {
    for (name, kind) in [
        ("sine", "hex.test.sine"),
        ("operator", "hex.instrument.operator"),
        ("dyadra", "hex.instrument.dyadra"),
    ] {
        let kind = DeviceTypeId::from_static(kind);
        let revision = prepare(tone_editor(kind, name == "operator").project());
        let scratch = Scratch::new(name);
        let path = scratch.0.join("tuned.wav");
        let report =
            hex_export::render_prepared_new(&path, Arc::clone(&revision), 0, FRAMES as u64)
                .unwrap();
        assert_eq!(report.frames, FRAMES as u64);
        let bytes = fs::read(&path).unwrap();
        assert_eq!(&bytes[..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        assert_eq!(&bytes[36..40], b"data");
        assert_eq!(bytes.len(), 44 + FRAMES * 4);
        let mut playback = hex_engine::playback::Playback::from_prepared(Arc::clone(&revision));
        playback.apply(hex_engine::playback::PlaybackCommand::Play);
        let mut direct = vec![[0.0; 2]; FRAMES + 2048];
        for block in direct.chunks_mut(137) {
            playback.render(block).unwrap();
        }
        let mut pcm = Vec::with_capacity(FRAMES);
        for (frame, (samples, expected)) in bytes[44..].chunks_exact(4).zip(&direct).enumerate() {
            let left = i16::from_le_bytes([samples[0], samples[1]]);
            let right = i16::from_le_bytes([samples[2], samples[3]]);
            // Channels carry independent dither, so centred mono differs by
            // at most two LSB between channels.
            assert!(
                (i32::from(left) - i32::from(right)).abs() <= 2,
                "{name} stereo frame{frame}"
            );
            for (actual, value) in [left, right].into_iter().zip(expected) {
                assert_pcm16_near(actual, *value, &format!("{name} rendered frame{frame}"));
            }
            pcm.push(left);
        }
        // Key69-root64+rootdegree2=7: degree2 plus one tritave,
        // minus the root's own degree2 offset. No effective-table getter oracle.
        let expected_hz = 337.45 * 2.0_f64.powf(f64::from(1901.955_f32) / 1200.0);
        assert!((observed_hz(&pcm) - expected_hz).abs() < 0.01, "{name}");
        // Real float bounce at a nonzero range uses the control-side preroll,
        // including current Vector history, rather than raw callback Seek.
        let bounce_path = scratch.0.join("tuned-bounce.wav");
        hex_export::render_bounce_new(&bounce_path, revision, 2048, FRAMES as u64, 1.0).unwrap();
        let bounce = fs::read(bounce_path).unwrap();
        assert_eq!(u16::from_le_bytes([bounce[20], bounce[21]]), 3);
        assert_eq!(
            bounce.len(),
            hex_export::FLOAT32_WAV_HEADER_BYTES as usize + FRAMES * 8
        );
        for (frame, (bytes, expected)) in bounce[hex_export::FLOAT32_WAV_HEADER_BYTES as usize..]
            .chunks_exact(8)
            .zip(&direct[2048..])
            .enumerate()
        {
            for (channel, expected) in bytes.chunks_exact(4).zip(expected) {
                let actual = f32::from_le_bytes(channel.try_into().unwrap());
                assert_eq!(
                    actual, *expected,
                    "{name} nonzero-range bounce frame{frame}"
                );
            }
        }
        // A second create-new export must preserve the original successful WAV.
        assert!(
            hex_export::render_prepared_new(
                &path,
                prepare(tone_editor(kind, name == "operator").project()),
                0,
                137
            )
            .is_err()
        );
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
}

/// PCM16 export applies ±1 LSB TPDF dither, so each sample lands within one
/// LSB of plain rounding.
fn assert_pcm16_near(actual: i16, expected: f32, context: &str) {
    let rounded = (expected.clamp(-1.0, 1.0) * 32_767.0).round() as i32;
    assert!(
        (i32::from(actual) - rounded).abs() <= 1,
        "{context}: {actual} not within one lsb of {rounded}"
    );
}

#[test]
fn recalled_note_clocks_survive_nonzero_bounce_preroll() {
    use hex_devices::{
        modulation::{lfo, random_hold},
        operator_state::{OPERATOR_TYPE_ID, parameter},
    };
    use hex_project::{
        DeviceAutomationTarget, DeviceModulation, DeviceModulationRoute, ModulationAmount,
        ModulationDestination, ModulationOutputId, ModulationRange, ModulationRouteId,
        ModulationSourceId, Modulator,
    };
    let scratch = Scratch::new("voices");
    let mut editor = tone_editor(OPERATOR_TYPE_ID, true);
    let track = &editor.project().tracks()[0];
    let device = track.instrument().unwrap().id();
    let clip = track.midi_clips()[0].id();
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::from_raw(BeatTime::ONE.raw() / 16),
            duration: BeatTime::from_raw(BeatTime::ONE.raw() / 2),
            pitch: 64,
            channel: 0,
            velocity: 120,
        }))
        .unwrap();
    let next = editor.project().next_identity();
    let states = [
        lfo::Settings {
            rate: lfo::Rate::Hertz(93.),
            trigger: lfo::Trigger::Note,
            per_voice: true,
            ..Default::default()
        }
        .encode()
        .unwrap(),
        random_hold::Settings {
            seed: 42,
            trigger: random_hold::Trigger::Note,
            per_voice: true,
            ..Default::default()
        }
        .encode()
        .unwrap(),
    ];
    let mut slots = Vec::new();
    let mut routes = Vec::new();
    for (index, state) in states.into_iter().enumerate() {
        let source = ModulationSourceId::new(next + index as u64).unwrap();
        slots.push(Modulator {
            input_track: None,
            scale: Default::default(),
            id: source,
            color: Default::default(),
            enabled: true,
            state,
        });
        routes.push(DeviceModulationRoute {
            id: ModulationRouteId::new(next + 2 + index as u64).unwrap(),
            source,
            output: ModulationOutputId::MAIN,
            destination: ModulationDestination::Device {
                device_type: OPERATOR_TYPE_ID,
                target: DeviceAutomationTarget::Parameter(parameter::oscillator_level(1)),
                vst3_class: None,
            },
            amount: ModulationAmount::new(0.08).unwrap(),
            range: ModulationRange::default(),
            enabled: true,
        });
    }
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceModulation {
                device,
                modulation: DeviceModulation::new(slots, routes).unwrap(),
            },
        ))
        .unwrap();
    let mut direct = hex_engine::playback::Playback::from_prepared(prepare(editor.project()));
    direct.apply(hex_engine::playback::PlaybackCommand::Play);
    let mut pcm = vec![[0.; 2]; 4096];
    for chunk in pcm.chunks_mut(79) {
        direct.render(chunk).unwrap();
    }
    let recalled = hex_storage::decode(&hex_storage::encode(editor.project()).unwrap()).unwrap();
    let path = scratch.0.join("voices.wav");
    hex_export::render_bounce_new(&path, prepare(&recalled), 2048, 2048, 1.).unwrap();
    let wav = fs::read(path).unwrap();
    let audio = &wav[hex_export::FLOAT32_WAV_HEADER_BYTES as usize..];
    assert!(
        pcm[2048..]
            .iter()
            .flatten()
            .any(|sample| sample.abs() > 1e-4)
    );
    assert_eq!(audio.len(), 2048 * 8);
    for (actual, expected) in audio.chunks_exact(4).zip(pcm[2048..].iter().flatten()) {
        assert_eq!(f32::from_le_bytes(actual.try_into().unwrap()), *expected);
    }
}
