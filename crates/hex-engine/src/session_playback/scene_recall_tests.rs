//! Scene values: when they apply, what gives them back, and what they leave
//! alone.
use super::clip_follow_tests::{Fixture, advance, fixture, level, playing_clip, run};
use super::*;
use crate::{Frame, PreparedRevision, SineTable};
use hex_devices::utility::{UTILITY_DEFINITION, parameter};
use hex_lattice_contract::NativeDeviceMetadata;
use hex_project::{
    ClipCommand, Command, Created, DeviceAutomationTarget, DeviceCommand, DeviceId,
    SceneRecallTarget as Target, SceneRecallValue,
};

const QUEUED_AT: u64 = 1_000;
const BOUNDARY: u64 = 24_000;
/// Far enough behind a change for every ramp to end.
const SETTLED: u64 = 2_000;

fn set(fixture: &mut Fixture, scene: usize, values: &[(Target, f32)]) {
    let values = values
        .iter()
        .map(|&(target, value)| SceneRecallValue { target, value })
        .collect();
    let scene = fixture.scenes[scene];
    run(
        &mut fixture.editor,
        ClipCommand::SetSceneRecall { scene, values },
    );
}

fn tracks(fixture: &Fixture) -> [TrackId; 2] {
    let tracks = fixture.editor.project().tracks();
    [tracks[0].id(), tracks[1].id()]
}

fn revision(fixture: &Fixture) -> Arc<PreparedRevision> {
    Arc::new(
        PreparedRevision::prepare_with_armed_automation_tracks(
            fixture.editor.project(),
            &fixture.media,
            Arc::new(SineTable::new()),
            None,
            &Default::default(),
            &tracks(fixture),
        )
        .unwrap(),
    )
}

fn launch(
    fixture: &Fixture,
    scene: usize,
    quantization: LaunchQuantization,
) -> SessionPlaybackCommand {
    SessionPlaybackCommand::LaunchScene {
        scene: fixture.scenes[scene],
        quantization,
    }
}

fn playing(fixture: &Fixture) -> SessionPlayback {
    let mut playback = SessionPlayback::new(revision(fixture)).unwrap();
    playback
        .apply(launch(fixture, 0, LaunchQuantization::Immediate))
        .unwrap();
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    playback
}

fn sample(playback: &mut SessionPlayback) -> f32 {
    let mut frame = [[0.0; 2]; 1];
    playback.render(&mut frame).unwrap();
    frame[0][0]
}

fn near(actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() < 1e-3,
        "{actual} is not {expected}"
    );
}

fn utility(fixture: &mut Fixture, track: TrackId) -> DeviceId {
    let insert = DeviceCommand::InsertDevice {
        track,
        before: None,
        state: UTILITY_DEFINITION.default_state().unwrap(),
    };
    let Created::Device(device) = fixture.editor.execute(Command::from(insert)).unwrap() else {
        panic!("device")
    };
    device
}

#[test]
fn mixer_values_start_with_their_scene_in_every_block_size_and_end_with_the_next() {
    let mut fixture = fixture();
    let [one, two] = tracks(&fixture);
    set(&mut fixture, 1, &[(Target::Gain(two), 0.5)]);
    let render = |size: usize| -> Vec<Frame> {
        let mut playback = playing(&fixture);
        advance(&mut playback, QUEUED_AT);
        playback
            .apply(launch(&fixture, 1, LaunchQuantization::Quarter))
            .unwrap();
        assert_eq!(playback.recalled_scene(), None);
        let mut output = vec![[0.0; 2]; (BOUNDARY - QUEUED_AT + SETTLED) as usize];
        for block in output.chunks_mut(size) {
            playback.render(block).unwrap();
        }
        assert_eq!(playback.recalled_scene(), Some((fixture.scenes[1], 1)));
        output
    };
    let whole = render(4_096);
    let at = |frame: u64| whole[(frame - QUEUED_AT) as usize][0];
    near(at(BOUNDARY - 1), level(0) + level(3));
    // The other scene leaves the second track's clip playing.
    near(at(BOUNDARY + SETTLED - 1), level(1) + level(3) * 0.5);
    for size in [1, 113, 509] {
        assert!(render(size) == whole, "blocks of {size}");
    }

    let mut playback = playing(&fixture);
    playback
        .apply(launch(&fixture, 1, LaunchQuantization::Immediate))
        .unwrap();
    advance(&mut playback, SETTLED);
    near(sample(&mut playback), level(1) + level(3) * 0.5);
    assert_eq!(playing_clip(&playback, 1), Some(fixture.other));
    playback
        .apply(launch(&fixture, 2, LaunchQuantization::Immediate))
        .unwrap();
    advance(&mut playback, SETTLED);
    near(sample(&mut playback), level(2) + level(3));
    assert_eq!(playback.recalled_scene(), None);

    // A canceled launch changes nothing.
    playback
        .apply(launch(&fixture, 1, LaunchQuantization::OneBar))
        .unwrap();
    playback
        .apply(SessionPlaybackCommand::CancelPending { track: Some(one) })
        .unwrap();
    advance(&mut playback, 5 * BOUNDARY);
    near(sample(&mut playback), level(2) + level(3));
}

#[test]
fn effect_values_follow_their_device_and_yield_to_an_edit() {
    let mut fixture = fixture();
    let [one, _] = tracks(&fixture);
    let first = utility(&mut fixture, one);
    let second = utility(&mut fixture, one);
    let gain = |device| {
        let id = DeviceAutomationTarget::Parameter(parameter::GAIN);
        Target::Device(device, id)
    };
    let unity = crate::scene_recall_current_value(fixture.editor.project(), gain(first)).unwrap();
    set(&mut fixture, 1, &[(gain(first), 0.0)]);
    set(&mut fixture, 2, &[(gain(first), unity)]);

    let mut playback = playing(&fixture);
    advance(&mut playback, SETTLED);
    near(sample(&mut playback), level(0) + level(3));
    let start = |playback: &mut SessionPlayback, fixture: &Fixture, scene| {
        let launch = launch(fixture, scene, LaunchQuantization::Immediate);
        playback.apply(launch).unwrap();
        advance(playback, 10 * SETTLED);
        sample(playback)
    };
    near(start(&mut playback, &fixture, 1), level(3));
    near(start(&mut playback, &fixture, 2), level(2) + level(3));
    near(start(&mut playback, &fixture, 1), level(3));

    let hand_off = |playback: &mut SessionPlayback, fixture: &Fixture| {
        let mut next = SessionPlayback::new(revision(fixture)).unwrap();
        next.try_inherit_state_live_from(playback).unwrap();
        *playback = next;
        advance(playback, 10 * SETTLED);
        sample(playback)
    };
    // The values stay with their device when it moves.
    let reorder = DeviceCommand::MoveDevice {
        device: first,
        track: one,
        before: None,
    };
    fixture.editor.execute(Command::from(reorder)).unwrap();
    near(hand_off(&mut playback, &fixture), level(3));

    // An edit of the control takes it back, until the scene starts again.
    let state = crate::patch_native_device_parameter(
        &UTILITY_DEFINITION.default_state().unwrap(),
        parameter::GAIN,
        hex_lattice_contract::ParameterValue::Float(0.5),
    )
    .unwrap();
    let edit = DeviceCommand::ReplaceDeviceState {
        device: first,
        state,
    };
    fixture.editor.execute(Command::from(edit)).unwrap();
    let edited = hand_off(&mut playback, &fixture);
    assert!(edited > level(3) + 0.1, "{edited}");
    assert_eq!(playback.recalled_scene(), None);
    near(start(&mut playback, &fixture, 1), level(3));

    // Without its device the value rests. It never moves to another one.
    let remove = DeviceCommand::RemoveDevice(first);
    fixture.editor.execute(Command::from(remove)).unwrap();
    assert!(crate::scene_recall_unavailable(fixture.editor.project(), gain(first)).is_some());
    assert!(crate::scene_recall_unavailable(fixture.editor.project(), gain(second)).is_none());
    near(hand_off(&mut playback, &fixture), level(1) + level(3));
}

#[test]
fn a_scene_sets_every_kind_of_control_on_one_device() {
    use DeviceAutomationTarget as Control;
    let mut fixture = fixture();
    let [one, _] = tracks(&fixture);
    let device = utility(&mut fixture, one);
    let gain = Target::Device(device, Control::Parameter(parameter::GAIN));
    let [input, output, bypass] = [
        Control::HostInputGain,
        Control::HostOutputGain,
        Control::HostBypass,
    ]
    .map(|control| Target::Device(device, control));
    let unity = crate::scene_recall_current_value(fixture.editor.project(), gain).unwrap();
    set(&mut fixture, 1, &[(gain, unity), (output, 0.0)]);
    // The bypassed device passes the clip through, whatever its other values.
    let off = [(gain, 0.0), (input, 0.0), (output, 0.0), (bypass, 1.0)];
    set(&mut fixture, 2, &off);
    let mut playback = playing(&fixture);
    advance(&mut playback, SETTLED);
    for (scene, expected) in [
        (1, level(3)),
        (2, level(2) + level(3)),
        (1, level(3)),
        (0, level(0) + level(3)),
    ] {
        let launch = launch(&fixture, scene, LaunchQuantization::Immediate);
        playback.apply(launch).unwrap();
        advance(&mut playback, 10 * SETTLED);
        near(sample(&mut playback), expected);
    }
}

#[test]
fn stop_keeps_the_values_and_the_arrangement_takes_them_back() {
    let mut fixture = fixture();
    let [_, two] = tracks(&fixture);
    set(&mut fixture, 0, &[(Target::Mute(two), 1.0)]);
    let mut playback = playing(&fixture);
    advance(&mut playback, SETTLED);
    near(sample(&mut playback), level(0));
    playback.apply(SessionPlaybackCommand::Pause).unwrap();
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    advance(&mut playback, SETTLED);
    near(sample(&mut playback), level(0));
    let back = SessionPlaybackCommand::BackToArrangement {
        quantization: LaunchQuantization::Immediate,
    };
    playback.apply(back).unwrap();
    assert_eq!(playback.recalled_scene(), None);
}
