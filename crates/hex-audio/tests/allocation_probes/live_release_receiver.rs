//! Terminal live-input retirement and fresh instrument power-on through
//! prepared callback publication, with independent wet and dry references.
use allocation_counter::measure;
use hex_audio::{
    audio_diagnostics::{AudioDiagnosticKind, AudioDiagnosticsFlags},
    prepared,
};
use hex_devices::SineTable;
use hex_engine::{
    PreparedRevision,
    native_device_resources::{
        PreparedDeviceResources, ResidentDeviceAssets, ResourcePreparationError,
    },
    playback::{Playback, PlaybackCommand},
};
use hex_lattice_contract::{DeviceAssetKey, DeviceAssetReference, DeviceAssetSlot};
use hex_live_input::ComputerKeyboardInput;
use hex_project::{BeatTime, Command, Created, Editor, Project};
use std::{
    collections::BTreeMap,
    sync::{Arc, atomic::AtomicBool},
};

fn prepare(
    project: &Project,
    store: &ResidentDeviceAssets,
) -> (Arc<PreparedRevision>, PreparedDeviceResources) {
    let cancel = AtomicBool::new(false);
    let resources =
        PreparedDeviceResources::prepare_on_control(store, project, 20_000_000, &cancel).unwrap();
    let revision = PreparedRevision::prepare_with_device_resources(
        project,
        &BTreeMap::new(),
        hex_engine::PreparedDeviceResourcesInputs {
            sine_table: Arc::new(SineTable::new()),
            previous_session: None,
            transforms: &hex_engine::audio_transform::AudioTransformPreparation::default(),
            resources: &resources,
            max_scan_frames: resources.compiler_scan_work_on_control(project).unwrap(),
            cancel: &cancel,
        },
    )
    .unwrap();
    (Arc::new(revision), resources)
}

#[test]
fn live_source_power_cycle_and_new_generation_have_zero_callback_allocations() {
    for key_up in ["before-disable", "while-disabled", "after-reenable"] {
        for block in [1, 7, 64, 512] {
            check(key_up, block, false);
        }
    }
}

#[test]
fn loaded_sampler_host_trim_and_power_fade_have_zero_callback_allocations() {
    check("before-disable", 64, true);
}

fn check(key_up: &str, block: usize, host_output: bool) {
    let mut editor = Editor::new(Project::new(8000).unwrap(), 32).unwrap();
    let Created::Asset(asset) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::ImportDeviceAsset {
                path: "memory/release.wav".into(),
                sample_rate: 8000,
                frames: 4,
            },
        ))
        .unwrap()
    else {
        panic!("asset");
    };
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "sampler".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    let mut sampler = hex_devices::sampler::state::SamplerState::for_source_frames(4).unwrap();
    sampler.mode = hex_devices::sampler::state::AuthoredMode::Classic {
        loop_enabled: true,
        loop_region: sampler.region,
    };
    sampler.envelope = hex_devices::sampler::Envelope {
        attack_seconds: 0.0,
        decay_seconds: 0.0,
        sustain: 1.0,
        release_seconds: 0.1,
    };
    let state = sampler
        .to_native()
        .unwrap()
        .with_asset_references(vec![DeviceAssetReference {
            slot: DeviceAssetSlot::new(1).unwrap(),
            asset: DeviceAssetKey::new(asset.value()).unwrap(),
        }])
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument { track, state },
        ))
        .unwrap();
    let device = editor
        .project()
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    if host_output {
        use hex_project::{
            DeviceAutomationTarget, DeviceModulation, DeviceModulationRoute, ModulationAmount,
            ModulationDestination, ModulationOutputId, ModulationRange, ModulationRouteId,
            ModulationSourceId, Modulator,
        };
        let next = editor.project().next_identity();
        let source = ModulationSourceId::new(next).unwrap();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceModulation {
                    device,
                    modulation: DeviceModulation::new(
                        vec![Modulator {
                            input_track: None,
                            scale: Default::default(),
                            id: source,
                            enabled: true,
                            color: Default::default(),
                            state: hex_devices::modulation::macro_value::Settings { value: 1.0 }
                                .encode()
                                .unwrap(),
                        }],
                        vec![DeviceModulationRoute {
                            id: ModulationRouteId::new(next + 1).unwrap(),
                            source,
                            output: ModulationOutputId::MAIN,
                            destination: ModulationDestination::Device {
                                device_type: hex_devices::sampler::state::TYPE_ID,
                                target: DeviceAutomationTarget::HostOutputGain,
                                vst3_class: None,
                            },
                            amount: ModulationAmount::new(-6.0 / 84.0).unwrap(),
                            range: ModulationRange::default(),
                            enabled: true,
                        }],
                    )
                    .unwrap(),
                },
            ))
            .unwrap();
    }
    let Created::Track(unrelated) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "unrelated".into(),
        }))
        .unwrap()
    else {
        panic!("unrelated");
    };
    editor
        .execute(Command::from(hex_project::TrackCommand::Gain {
            track: unrelated,
            gain: 0.25,
        }))
        .unwrap();
    let Created::Clip(other_clip) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track: unrelated,
            start: BeatTime::ZERO,
            length: BeatTime::ONE,
        }))
        .unwrap()
    else {
        panic!("clip");
    };
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip: other_clip,
            start: BeatTime::ZERO,
            duration: BeatTime::ONE,
            pitch: 67,
            channel: 0,
            velocity: 100,
        }))
        .unwrap();
    let mut store = ResidentDeviceAssets::default();
    store
        .insert_on_control(
            (
                asset,
                hex_engine::OwnedAudioSource::try_resident(
                    8000,
                    vec![[0.125, -0.25], [0.5, 0.0], [-0.125, 0.25], [0.25, 0.125]],
                )
                .ok()
                .unwrap(),
            ),
            0,
            hex_engine::AudioStorageLedgerReservation {
                data_rows: 256,
                handle_rows: 64,
                root_rows: 32,
                max_retained_bytes: 20_000_000,
                max_construction_peak_bytes: 20_000_000,
            },
            4,
            &AtomicBool::new(false),
            || Ok::<_, ResourcePreparationError>(()),
        )
        .unwrap();
    let old = Arc::new(ComputerKeyboardInput::default());
    let fresh = Arc::new(ComputerKeyboardInput::default());
    let reference = Arc::new(ComputerKeyboardInput::default());
    for input in [&old, &reference] {
        input.set_key(0, Some((60, 127, 1))).unwrap();
    }
    let make = |project: &Project, input: Option<&Arc<ComputerKeyboardInput>>| {
        let (revision, resources) = prepare(project, &store);
        let mut playback =
            Playback::try_from_prepared_with_device_resources(revision, &resources).unwrap();
        if let Some(input) = input {
            playback
                .prepare_computer_keyboard(project, track, Arc::clone(input))
                .unwrap();
        }
        playback
    };
    let mut dry_editor = Editor::new(editor.project().clone(), 2).unwrap();
    dry_editor
        .execute(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
            device,
            bypassed: true,
        }))
        .unwrap();
    let mut dry = make(dry_editor.project(), None);
    dry.apply(PlaybackCommand::Play);
    let mut oracle = make(editor.project(), Some(&reference));
    oracle.apply(PlaybackCommand::Play);
    let (mut control, mut callback) = prepared::channel(8000).unwrap();
    control
        .configure_device_resource_publication_on_control(
            hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 256,
                root_rows: 128,
                max_retained_bytes: 20_000_000,
                max_construction_peak_bytes: 20_000_000,
            },
        )
        .unwrap();
    control
        .publish_with_policy_and_context_generation(
            make(editor.project(), Some(&old)),
            prepared::PublicationPolicy::InheritRuntime,
            19,
        )
        .unwrap();
    control.command(PlaybackCommand::Play).unwrap();
    let mut actual = [[0.0; 2]; 512];
    let mut expected = actual;
    let mut position = 0;
    render(
        &mut callback,
        &mut oracle,
        &mut actual[..129],
        &mut expected[..129],
    );
    assert_eq!(&actual[..129], &expected[..129]);
    position += 129;
    assert!(
        actual[..129]
            .iter()
            .flatten()
            .any(|sample| sample.abs() > 0.001)
    );
    if key_up == "before-disable" {
        old.set_key(0, None).unwrap();
        reference.set_key(0, None).unwrap();
        render(
            &mut callback,
            &mut oracle,
            &mut actual[..13],
            &mut expected[..13],
        );
        assert_eq!(&actual[..13], &expected[..13]);
        position += 13;
    }
    let mut dry_pcm = [[0.0; 2]; 512];
    dry.render(&mut dry_pcm[..position]).unwrap();

    const FADE: usize = 40;
    editor
        .execute(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
            device,
            bypassed: true,
        }))
        .unwrap();
    let off_revision = control
        .publish_with_policy_and_context_generation(
            make(editor.project(), None),
            prepared::PublicationPolicy::InheritRuntime,
            19,
        )
        .unwrap();
    for (chunk, offset) in (0..FADE + 24).step_by(block).enumerate() {
        let n = (FADE + 24 - offset).min(block);
        render(
            &mut callback,
            &mut oracle,
            &mut actual[..n],
            &mut expected[..n],
        );
        dry.render(&mut dry_pcm[..n]).unwrap();
        for i in 0..n {
            let gain = FADE.saturating_sub(offset + i) as f32 / FADE as f32;
            for channel in 0..2 {
                let dry = dry_pcm[i][channel];
                let target = dry + (expected[i][channel] - dry) * gain;
                assert!(
                    (actual[i][channel] - target).abs() < 0.000_001,
                    "{key_up} block={block} power-off frame={}",
                    offset + i
                );
            }
        }
        position += n;
        assert_eq!(control.status.recovery_position(), position as u64);
        assert_eq!(
            control
                .status
                .applied_revision
                .load(std::sync::atomic::Ordering::Acquire),
            off_revision
        );
        assert!(control.status.rejected_revision().is_none());
        if chunk == 0 {
            assert!(old.is_cancelled(), "power-off retires the old activation");
            if key_up == "while-disabled" {
                old.set_key(0, None).unwrap();
            }
            old.set_key(1, Some((67, 127, 2))).unwrap();
        }
    }
    control.reclaim();

    editor
        .execute(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
            device,
            bypassed: false,
        }))
        .unwrap();
    let reference = Arc::new(ComputerKeyboardInput::default());
    let mut oracle = make(editor.project(), Some(&reference));
    oracle.try_inherit_runtime_from(&mut dry).unwrap();
    let on_revision = control
        .publish_with_policy_and_context_generation(
            make(editor.project(), Some(&fresh)),
            prepared::PublicationPolicy::InheritRuntime,
            19,
        )
        .unwrap();
    render(
        &mut callback,
        &mut oracle,
        &mut actual[..13],
        &mut expected[..13],
    );
    assert_eq!(&actual[..13], &expected[..13], "old key stays silent");
    assert_eq!(
        control
            .status
            .applied_revision
            .load(std::sync::atomic::Ordering::Acquire),
        on_revision
    );
    assert!(control.status.rejected_revision().is_none());
    position += 13;
    control.reclaim();
    for input in [&fresh, &reference] {
        input.set_key(1, Some((67, 127, 1))).unwrap();
    }
    render(
        &mut callback,
        &mut oracle,
        &mut actual[..13],
        &mut expected[..13],
    );
    assert_eq!(&actual[..13], &expected[..13]);
    position += 13;
    old.set_key(0, None).unwrap();
    fresh.set_key(0, None).unwrap();
    render(
        &mut callback,
        &mut oracle,
        &mut actual[..13],
        &mut expected[..13],
    );
    assert_eq!(&actual[..13], &expected[..13]);
    position += 13;
    for input in [&fresh, &reference] {
        input.set_key(1, None).unwrap();
    }
    while position < 5000 {
        let n = (5000 - position).min(block);
        render(
            &mut callback,
            &mut oracle,
            &mut actual[..n],
            &mut expected[..n],
        );
        assert_eq!(
            &actual[..n],
            &expected[..n],
            "{key_up} block={block} frame={position}: release, future onset or unrelated source changed"
        );
        position += n;
    }
    assert_eq!(
        actual[0], [0.0; 2],
        "all notes end without a chased/stuck gate"
    );
    control.request_shutdown();
    zero(measure(|| {
        callback.begin_block();
        callback.render(&mut actual).unwrap();
    }));
    control.reclaim();
}

fn render(
    callback: &mut prepared::Callback,
    oracle: &mut Playback,
    actual: &mut [[f32; 2]],
    expected: &mut [[f32; 2]],
) {
    oracle.render(expected).unwrap();
    zero(measure(|| {
        callback.begin_block();
        callback.render(actual).unwrap();
    }));
}
fn zero(info: allocation_counter::AllocationInfo) {
    assert_eq!(
        (
            info.count_total,
            info.bytes_total,
            info.count_current,
            info.bytes_current
        ),
        (0, 0, 0, 0)
    );
}

#[test]
fn sampler_replacement_during_playback() {
    // The last swap happens inside a held gate, then exactly at the attack
    // of beat two. Both runs have already wrapped the transport once.
    for cut in [30_720, 37_007] {
        check_replacements(ReplacementCut::Wrapped(cut));
    }
}

#[test]
fn sampler_swaps_while_playing_and_paused_late_in_a_pattern() {
    check_replacements(ReplacementCut::Late);
}

enum ReplacementCut {
    Wrapped(u64),
    Late,
}

fn check_replacements(cut: ReplacementCut) {
    use hex_project::{DeviceCommand, MidiCommand, TrackCommand};
    use std::sync::atomic::Ordering::Acquire;
    const RATE: u32 = 44_100;
    // The short run compresses the four-note pattern and wraps once.
    // The late run uses actual sixteenths at 143 bpm on a one-beat repeat.
    let (steps_per_beat, beats, replacement_frames) = match cut {
        ReplacementCut::Wrapped(_) => (128, 4, 65_536),
        ReplacementCut::Late => (4, 287, 18_124),
    };
    let length = BeatTime::from_quarters(beats).unwrap();
    let budget = hex_engine::AudioStorageLedgerReservation {
        data_rows: 512,
        handle_rows: 256,
        root_rows: 128,
        max_retained_bytes: 20_000_000,
        max_construction_peak_bytes: 20_000_000,
    };
    let mut store = ResidentDeviceAssets::default();
    let (mut editor, track, _) = sampler_and_reference(143_000_000, length);
    let mut samples = Vec::new();
    for i in 0..7 {
        let frames = if i == 6 {
            replacement_frames
        } else {
            320 + i * 8
        };
        let Created::Asset(asset) = editor
            .execute(Command::from(DeviceCommand::ImportDeviceAsset {
                path: format!("memory/replace-{i}.wav").into(),
                sample_rate: RATE,
                frames: frames as u64,
            }))
            .unwrap()
        else {
            panic!("asset")
        };
        let value = if i == 6 { -0.25 } else { 0.125 };
        store
            .insert_on_control(
                (
                    asset,
                    hex_engine::OwnedAudioSource::try_resident(RATE, vec![[value, 0.0]; frames])
                        .ok()
                        .unwrap(),
                ),
                0,
                budget,
                frames as u64,
                &AtomicBool::new(false),
                || Ok::<_, ResourcePreparationError>(()),
            )
            .unwrap();
        samples.push((asset, frames));
    }
    let state = |i: usize, voices, pitch| {
        let (asset, frames) = samples[i];
        let mut sampler =
            hex_devices::sampler::state::SamplerState::for_first_load(frames).unwrap();
        sampler.voices = voices;
        sampler.transpose_semitones = pitch;
        sampler
            .to_native()
            .unwrap()
            .with_asset_references(vec![DeviceAssetReference {
                slot: DeviceAssetSlot::new(1).unwrap(),
                asset: DeviceAssetKey::new(asset.value()).unwrap(),
            }])
            .unwrap()
    };
    editor
        .execute(Command::from(DeviceCommand::InsertInstrument {
            track,
            state: state(0, 16, 0.0),
        }))
        .unwrap();
    let device = editor
        .project()
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let Created::Clip(clip) = editor
        .execute(Command::from(MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::from_ratio(4, steps_per_beat).unwrap(),
        }))
        .unwrap()
    else {
        panic!("clip")
    };
    // Over 192 possible release tails overlap, but only one gate is held.
    for i in 0..4 {
        editor
            .execute(Command::from(MidiCommand::AddMidiNote {
                clip,
                start: BeatTime::from_ratio(i, steps_per_beat).unwrap(),
                duration: BeatTime::from_ratio(1, steps_per_beat).unwrap(),
                pitch: 60,
                channel: 0,
                velocity: 100,
            }))
            .unwrap();
    }
    editor
        .execute(Command::from(MidiCommand::ResizeMidiClipView {
            clip,
            operation: hex_project::MidiViewResizeOperation::RepeatOuterEnd { beat: length },
        }))
        .unwrap();
    let input = Arc::new(ComputerKeyboardInput::default());
    let publish = |client: &mut prepared::Control, editor: &Editor| {
        let (revision, resources) = prepare(editor.project(), &store);
        let mut playback =
            Playback::try_from_prepared_with_device_resources(revision, &resources).unwrap();
        playback
            .prepare_computer_keyboard(editor.project(), track, Arc::clone(&input))
            .unwrap();
        client
            .publish_with_policy_and_context_generation(
                playback,
                prepared::PublicationPolicy::InheritRuntime,
                19,
            )
            .unwrap()
    };
    if let ReplacementCut::Wrapped(cut) = cut {
        editor
            .execute(Command::from(TrackCommand::SetLoopRegion {
                start: 0,
                end: 7 * 88 * 128 - cut,
                enabled: true,
            }))
            .unwrap();
    }
    let (mut client, mut callback) = prepared::channel(RATE).unwrap();
    client
        .configure_device_resource_publication_on_control(budget)
        .unwrap();
    let mut block = [[0.0; 2]; 128];
    for (n, (sample, voices)) in [
        (0, 16),
        (1, 16),
        (2, 16),
        (3, 16),
        (4, 16),
        (5, 16),
        (5, 1),
        (6, 1),
    ]
    .into_iter()
    .enumerate()
    {
        if n > 0 {
            editor
                .execute(Command::from(DeviceCommand::ReplaceDeviceState {
                    device,
                    state: state(sample, voices, 0.0),
                }))
                .unwrap();
        }
        let publication = publish(&mut client, &editor);
        if n == 0 {
            client
                .command(match cut {
                    ReplacementCut::Wrapped(_) => PlaybackCommand::Play,
                    ReplacementCut::Late => {
                        PlaybackCommand::PlayFrom(901_000 - (7 * 88 + 32) * 128)
                    }
                })
                .unwrap();
        }
        for j in 0..if n == 7 { 32 } else { 88 } {
            zero(measure(|| {
                callback.begin_block();
                callback
                    .render(&mut block)
                    .unwrap_or_else(|e| panic!("swap {n} block {j}: {e:?}"));
            }));
            if n == 7
                && let ReplacementCut::Wrapped(cut) = cut
            {
                let elapsed = (j + 1) * 128;
                assert_eq!(client.status.position.load(Acquire), cut + elapsed);
                assert_eq!(
                    client.status.performance_frame.load(Acquire),
                    7 * 88 * 128 + elapsed
                );
                assert!(client.status.playing.load(Acquire));
                assert!(
                    block.iter().any(|f| f[1].abs() > 0.001),
                    "unrelated track, block {j}"
                );
                assert!(
                    block.iter().any(|f| f[0] - f[1] < -0.01),
                    "replacement sample, cut {cut}, block {j}"
                );
            }
        }
        assert_eq!(client.status.applied_revision.load(Acquire), publication);
        assert_eq!(client.status.rejected_revision(), None, "swap {n}");
        client.reclaim();
    }
    if matches!(cut, ReplacementCut::Late) {
        assert_eq!(client.status.position.load(Acquire), 901_000);
        assert!(block.iter().any(|f| f[0] - f[1] < -0.01));
        assert!(block.iter().any(|f| f[1].abs() > 0.001));
    }

    // A late pitch edit during playback and then two swaps after pausing
    // must all install on the first callback without moving the paused cursor.
    client.set_audio_diagnostics(AudioDiagnosticsFlags::ALL);
    let mut render_block = || {
        zero(measure(|| {
            callback.begin_block();
            callback.render(&mut block).unwrap();
        }));
    };
    for (sample, pitch, playing) in [
        (6, -23.075, true),
        (6, -16.828125, false),
        (5, 0.0, false),
        (6, -23.075, false),
    ] {
        if !playing && client.status.playing.load(Acquire) {
            if matches!(cut, ReplacementCut::Late) {
                client
                    .command(PlaybackCommand::PlayFrom(1_603_318 - 128))
                    .unwrap();
                render_block();
            }
            client.command(PlaybackCommand::Pause).unwrap();
            render_block();
        }
        let position = client.status.position.load(Acquire);
        assert_eq!(client.status.playing.load(Acquire), playing);
        editor
            .execute(Command::from(DeviceCommand::ReplaceDeviceState {
                device,
                state: state(sample, 1, pitch),
            }))
            .unwrap();
        let publication = publish(&mut client, &editor);
        render_block();
        while let Some(event) = client.take_audio_diagnostic() {
            if let AudioDiagnosticKind::PublicationWaiting { reason } = event.kind {
                panic!("sample {sample} pitch {pitch} at {position}: {reason:?}");
            }
        }
        assert_eq!(
            client.status.applied_revision.load(Acquire),
            publication,
            "sample {sample} pitch {pitch} at {position}"
        );
        assert_eq!(client.status.playing.load(Acquire), playing);
        assert_eq!(
            client.status.position.load(Acquire),
            position + if playing { 128 } else { 0 }
        );
        if !playing && matches!(cut, ReplacementCut::Late) {
            assert_eq!(position, 1_603_318);
        }
        client.reclaim();
    }
    client.command(PlaybackCommand::Play).unwrap();
    for _ in 0..40 {
        render_block();
    }
    assert!(client.status.playing.load(Acquire));
    assert!(block.iter().any(|f| f[0] - f[1] < -0.01));
    client.request_shutdown();
    callback.begin_block();
    client.reclaim();
}

fn sampler_and_reference(
    tempo: u32,
    length: BeatTime,
) -> (Editor, hex_project::TrackId, hex_project::TrackId) {
    use hex_project::{DeviceCommand, MidiCommand, TrackCommand};
    let mut editor = Editor::new(Project::new(44_100).unwrap(), 32).unwrap();
    editor
        .execute(Command::from(TrackCommand::SetTempoPoint {
            beat: BeatTime::ZERO,
            tempo: hex_project::Tempo::new(tempo).unwrap(),
        }))
        .unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(MidiCommand::AddMidiTrack {
            name: "sampler".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    // A centred tone on the other track isolates the sampler as L - R.
    let Created::Track(other) = editor
        .execute(Command::from(MidiCommand::AddMidiTrack {
            name: "reference".into(),
        }))
        .unwrap()
    else {
        panic!("other track")
    };
    editor
        .execute(Command::from(DeviceCommand::InsertInstrument {
            track: other,
            state: hex_project::test_instrument_state().unwrap(),
        }))
        .unwrap();
    let Created::Clip(other_clip) = editor
        .execute(Command::from(MidiCommand::PlaceMidiClip {
            track: other,
            start: BeatTime::ZERO,
            length,
        }))
        .unwrap()
    else {
        panic!("other clip")
    };
    editor
        .execute(Command::from(MidiCommand::AddMidiNote {
            clip: other_clip,
            start: BeatTime::ZERO,
            duration: length,
            pitch: 67,
            channel: 0,
            velocity: 48,
        }))
        .unwrap();
    (editor, track, other)
}

const PATTERN_RATE: u32 = 44_100;
const PATTERN_FRAMES: usize = 75_601;

struct SamplerPattern {
    editor: Editor,
    track: hex_project::TrackId,
    device: hex_project::DeviceId,
    asset: hex_project::AssetId,
    budget: hex_engine::AudioStorageLedgerReservation,
}

mod clip_drag;

fn sampler_with_limiter(
    tempo: u32,
    length: BeatTime,
    sampler: hex_devices::sampler::state::SamplerState,
) -> SamplerPattern {
    use hex_project::DeviceCommand;
    let (mut editor, track, other) = sampler_and_reference(tempo, length);
    let budget = hex_engine::AudioStorageLedgerReservation {
        data_rows: 512,
        handle_rows: 256,
        root_rows: 128,
        max_retained_bytes: 20_000_000,
        max_construction_peak_bytes: 20_000_000,
    };
    let Created::Asset(asset) = editor
        .execute(Command::from(DeviceCommand::ImportDeviceAsset {
            path: "memory/trim.wav".into(),
            sample_rate: PATTERN_RATE,
            frames: PATTERN_FRAMES as u64,
        }))
        .unwrap()
    else {
        panic!("asset")
    };
    let state = sampler
        .to_native()
        .unwrap()
        .with_asset_references(vec![DeviceAssetReference {
            slot: DeviceAssetSlot::new(1).unwrap(),
            asset: DeviceAssetKey::new(asset.value()).unwrap(),
        }])
        .unwrap();
    editor
        .execute(Command::from(DeviceCommand::InsertInstrument {
            track,
            state,
        }))
        .unwrap();
    let device = editor
        .project()
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let limiter = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Effect,
        hex_lattice_contract::DeviceTypeId::from_static("hex.limiter"),
    )
    .unwrap();
    editor
        .execute(Command::from(DeviceCommand::InsertDevice {
            track: other,
            before: None,
            state: limiter,
        }))
        .unwrap();

    SamplerPattern {
        editor,
        track,
        device,
        asset,
        budget,
    }
}

fn sampler_pattern() -> SamplerPattern {
    use hex_project::MidiCommand;
    let length = BeatTime::from_quarters(208).unwrap();
    let mut pattern = sampler_with_limiter(
        140_000_000,
        length,
        hex_devices::sampler::state::SamplerState::for_source_frames(PATTERN_FRAMES).unwrap(),
    );
    let track = pattern.track;
    let editor = &mut pattern.editor;
    let Created::Clip(clip) = editor
        .execute(Command::from(MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::from_quarters(52).unwrap(),
            length: BeatTime::from_quarters(1).unwrap(),
        }))
        .unwrap()
    else {
        panic!("clip")
    };
    editor
        .execute(Command::from(MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::from_ratio(1, 2).unwrap(),
            duration: BeatTime::from_ratio(1, 4).unwrap(),
            pitch: 59,
            channel: 0,
            velocity: 100,
        }))
        .unwrap();
    editor
        .execute(Command::from(MidiCommand::ResizeMidiClipView {
            clip,
            operation: hex_project::MidiViewResizeOperation::RepeatOuterEnd { beat: length },
        }))
        .unwrap();
    pattern
}

impl SamplerPattern {
    fn original(&self, level: f32) -> ResidentDeviceAssets {
        let mut store = ResidentDeviceAssets::default();
        store
            .insert_on_control(
                (
                    self.asset,
                    hex_engine::OwnedAudioSource::try_resident(
                        PATTERN_RATE,
                        vec![[level, 0.0]; PATTERN_FRAMES],
                    )
                    .ok()
                    .unwrap(),
                ),
                0,
                self.budget,
                PATTERN_FRAMES as u64,
                &AtomicBool::new(false),
                || Ok::<_, ResourcePreparationError>(()),
            )
            .unwrap();

        store
    }
}

#[test]
fn sampler_end_drag_keeps_compensated_output_continuous_across_held_gates() {
    use hex_project::DeviceCommand;
    use std::sync::atomic::Ordering::Acquire;

    let pattern = sampler_pattern();
    let store = pattern.original(0.125);
    let SamplerPattern {
        mut editor,
        device,
        budget,
        ..
    } = pattern;
    let make = |project: &Project| {
        let (revision, resources) = prepare(project, &store);
        assert!(revision.arrangement().main_latency_frames() > 0);
        Playback::try_from_prepared_with_device_resources(revision, &resources).unwrap()
    };
    let (mut control, mut callback) = prepared::channel(PATTERN_RATE).unwrap();
    control
        .configure_device_resource_publication_on_control(budget)
        .unwrap();
    let publish = |control: &mut prepared::Control, editor: &Editor| {
        control
            .publish_with_policy_and_context_generation(
                make(editor.project()),
                prepared::PublicationPolicy::InheritRuntime,
                19,
            )
            .unwrap()
    };
    let mut oracle = make(editor.project());
    let mut revision = publish(&mut control, &editor);
    // At 140 BPM this starts eight blocks before the attack on beat 144.5.
    let start = 2_731_050 - 1024;
    oracle.apply(PlaybackCommand::PlayFrom(start));
    control.command(PlaybackCommand::PlayFrom(start)).unwrap();
    control.set_audio_diagnostics(AudioDiagnosticsFlags::ALL);
    let mut actual = [[0.; 2]; 128];
    let mut expected = actual;
    // The edits leave enough room for both full gates. Even a single lost
    // compensated block or a replayed attack differs from the unedited mix.
    for block in 0..208 {
        let end = match block {
            13 => Some(24_000),
            20 => Some(15_000),
            27 => Some(9_541),
            34 => Some(PATTERN_FRAMES),
            160 => Some(14_000),
            167 => Some(10_600),
            174 => Some(9_541),
            _ => None,
        };
        if let Some(end) = end {
            let state = hex_engine::patch_sampler_parameter_on_control(
                hex_engine::SamplerParameter::EndFrame,
                editor.project().device(device).unwrap().state(),
                end as f64,
            )
            .unwrap();
            editor
                .execute(Command::from(DeviceCommand::ReplaceDeviceState {
                    device,
                    state,
                }))
                .unwrap();
            revision = publish(&mut control, &editor);
        }
        render(&mut callback, &mut oracle, &mut actual, &mut expected);
        while let Some(event) = control.take_audio_diagnostic() {
            if let AudioDiagnosticKind::PublicationOutput {
                restart: Some(restart),
                ..
            } = event.kind
            {
                panic!("unexpected restart at block {block}: {restart:?}");
            }
        }
        assert_eq!(
            control.status.applied_revision.load(Acquire),
            revision,
            "block {block}"
        );
        assert_eq!(control.status.rejected_revision(), None);
        if end.is_some() {
            assert!(
                expected.iter().any(|f| f[1].abs() > 0.001),
                "reference at {block}"
            );
            assert!(
                expected.iter().any(|f| f[0] - f[1] > 0.01),
                "held sampler at {block}"
            );
        }
        assert!(actual == expected, "audio changed at block {block}");
        control.reclaim();
    }
}

#[test]
fn same_length_sampler_auditions_accept_new_originals_and_later_edits() {
    use hex_project::TrackCommand;
    use std::sync::atomic::Ordering::Acquire;
    // A clip audition can use the same prospective asset number for two
    // different files. Loading the selected file also decodes a fresh owner.
    for cut in [2_731_050 + 1024, 2_731_050 - 1024] {
        let mut pattern = sampler_pattern();
        let initial = pattern.original(0.125);
        let preview = pattern.original(-0.25);
        let loaded = pattern.original(-0.25);
        let (mut control, mut callback) = prepared::channel(PATTERN_RATE).unwrap();
        control
            .configure_device_resource_publication_on_control(pattern.budget)
            .unwrap();
        control.set_audio_diagnostics(AudioDiagnosticsFlags::ALL);
        let mut block = [[0.; 2]; 128];
        for (index, store) in [&initial, &preview, &loaded, &loaded]
            .into_iter()
            .enumerate()
        {
            if index == 3 {
                pattern
                    .editor
                    .execute(Command::from(TrackCommand::Gain {
                        track: pattern.track,
                        gain: 0.25,
                    }))
                    .unwrap();
            }
            let (revision, resources) = prepare(pattern.editor.project(), store);
            let playback =
                Playback::try_from_prepared_with_device_resources(revision, &resources).unwrap();
            let publication = control
                .publish_with_policy_and_context_generation(
                    playback,
                    prepared::PublicationPolicy::InheritRuntime,
                    19,
                )
                .unwrap();
            if index == 0 {
                control
                    .command(PlaybackCommand::PlayFrom(cut - 512))
                    .unwrap();
            }
            let start = if index == 0 {
                cut - 512
            } else {
                control.status.position.load(Acquire)
            };
            let blocks = if index == 0 { 4 } else { 24 };
            let mut minimum = 0.0_f32;
            let mut maximum = 0.0_f32;
            for _ in 0..blocks {
                zero(measure(|| {
                    callback.begin_block();
                    callback.render(&mut block).unwrap();
                }));
                while let Some(event) = control.take_audio_diagnostic() {
                    if let AudioDiagnosticKind::StreamPreflightFailed { handoff, .. } = event.kind {
                        panic!("cut {cut} at {index}: {handoff:?}");
                    }
                }
                assert_eq!(
                    control.status.rejected_revision(),
                    None,
                    "cut {cut}, publication {index}"
                );
                assert_eq!(control.status.applied_revision.load(Acquire), publication);
                assert!(control.status.playing.load(Acquire));
                for frame in block {
                    minimum = minimum.min(frame[0] - frame[1]);
                    maximum = maximum.max(frame[0] - frame[1]);
                }
                control.reclaim();
            }
            assert_eq!(control.status.position.load(Acquire), start + blocks * 128);
            if index == 0 && cut > 2_731_050 {
                assert!(maximum > 0.01, "original hit missing at {cut}");
            }
            if index == 1 {
                assert!(minimum < -0.01, "preview audio missing at {cut}");
            }
        }
        // Check the next complete attack after the gain change.
        let mut level = 0.0_f32;
        for _ in 0..120 {
            zero(measure(|| {
                callback.begin_block();
                callback.render(&mut block).unwrap();
            }));
            for frame in block {
                level = level.min(frame[0] - frame[1]);
            }
        }
        assert!(
            (-0.07..-0.01).contains(&level),
            "wrong committed level {level} at {cut}"
        );
        control.request_shutdown();
        callback.begin_block();
        control.reclaim();
    }
}
