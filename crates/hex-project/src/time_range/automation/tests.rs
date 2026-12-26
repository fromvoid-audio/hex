use super::*;
use crate::arrangement_sections::gain_base_value;
use crate::device_automation::{AutomationInterpolation, AutomationPoint, AutomationValue};
use crate::{
    Command, Created, Editor, GainInterpolation, GainPoint, GainTouchContext, GainTouchSpan,
    GainTouchStep, MixerAutomationPoint, TimeRange,
};
use hex_lattice_contract::{DeviceTypeId, NativeDeviceState, ParameterId};
use std::sync::Arc;

// 48 kHz at default 120 BPM -> 1 quarter beat = 24_000 frames.
const BEAT_FRAMES: u64 = 24_000;

fn beat(quarters: u64) -> BeatTime {
    BeatTime::from_quarters(quarters).unwrap()
}

fn half_beat(halves: u64) -> BeatTime {
    BeatTime::from_raw(halves * (BeatTime::from_quarters(1).unwrap().raw() / 2))
}

fn gain_pt(b: BeatTime, gain: f32, outgoing: GainInterpolation) -> GainPoint {
    GainPoint {
        incoming_gain: None,
        beat: b,
        gain,
        outgoing,
    }
}

fn mix_pt(b: BeatTime, value: f32, outgoing: AutomationInterpolation) -> MixerAutomationPoint {
    MixerAutomationPoint {
        beat: b,
        value,
        outgoing,
    }
}

fn dev_pt(b: BeatTime, value: f32, outgoing: AutomationInterpolation) -> AutomationPoint {
    AutomationPoint {
        beat: b,
        value: AutomationValue::new(value).unwrap(),
        outgoing,
    }
}

fn touch_context(epoch: u64, gesture_serial: u64) -> GainTouchContext {
    GainTouchContext {
        recording_epoch: epoch,
        project_generation: 1,
        canonical_revision: 1,
        audio_revision: 1,
        transport_epoch: 1,
        gesture_epoch: 1,
        gesture_serial,
        sample_rate: 48_000,
        loop_pass: 1,
    }
}

fn touch_span(start: BeatTime, end: BeatTime, gain: f32, epoch: u64, serial: u64) -> GainTouchSpan {
    GainTouchSpan {
        source_start: start,
        start,
        end,
        context: touch_context(epoch, serial),
        steps: vec![GainTouchStep {
            beat: start,
            gain,
            origin_beat: start,
            source_sequence: 1,
        }],
    }
}

fn synth_state() -> NativeDeviceState {
    NativeDeviceState::new(DeviceTypeId::from_static("hex.synth.basic"), 1, vec![1]).unwrap()
}

fn fx_state() -> NativeDeviceState {
    NativeDeviceState::new(DeviceTypeId::from_static("hex.fx.gain"), 1, vec![1]).unwrap()
}

fn automated_fixture() -> (Editor, TrackId, TrackId, ReturnId, DeviceId, DeviceId) {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
    let Created::Track(track_a) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "lead".into(),
        }))
        .unwrap()
    else {
        panic!("expected track a");
    };
    let Created::Track(track_b) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "pad".into(),
        }))
        .unwrap()
    else {
        panic!("expected track b");
    };
    let Created::ReturnTrack(ret) = editor
        .execute(Command::from(crate::TrackCommand::AddReturnTrack {
            name: "reverb".into(),
        }))
        .unwrap()
    else {
        panic!("expected return track");
    };
    editor
        .execute(Command::from(crate::TrackCommand::SetReturnSend {
            track: track_a,
            return_track: ret,
            gain: 0.4,
        }))
        .unwrap();
    // Add an owned audio effect on track_a.
    let Created::Device(fx) = editor
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track: track_a,
            before: None,
            state: fx_state(),
        }))
        .unwrap()
    else {
        panic!("expected fx device");
    };
    // Add a NativeSource instrument and bind it to track_a.
    let Created::NativeSource(source_id) = editor
        .execute(Command::from(crate::LinkedSourceEdit::CreateNativeSource {
            name: "synth".into(),
            devices: vec![synth_state()],
            instrument_index: 0,
        }))
        .unwrap()
    else {
        panic!("expected native source");
    };
    editor
        .execute(Command::from(crate::LinkedSourceEdit::BindTrackSource {
            track: track_a,
            source: Some(source_id),
        }))
        .unwrap();
    let instrument = editor
        .project()
        .native_source(source_id)
        .unwrap()
        .instrument()
        .id();
    // Place a MIDI clip on beats [0, 2) so clip edits are observable too.
    editor
        .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
            track: track_a,
            start: beat(0),
            length: beat(2),
        }))
        .unwrap();
    // Author gain envelope, balance, mute, send, owned FX, and instrument automation.
    editor
        .execute(Command::from(
            crate::AutomationCommand::ReplaceTrackGainEnvelope {
                track: track_a,
                points: vec![
                    gain_pt(beat(0), 0.2, GainInterpolation::Linear),
                    gain_pt(beat(2), 0.8, GainInterpolation::Step),
                ],
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(crate::AutomationCommand::SpliceGainTouch {
            track: track_a,
            expected_epoch: 0,
            span: touch_span(beat(0), beat(1), 1.25, 1, 1),
        }))
        .unwrap();
    editor
        .execute(Command::from(
            crate::AutomationCommand::SetTrackMixerAutomation {
                track: track_a,
                target: MixerLaneTarget::Balance,
                points: vec![
                    mix_pt(beat(0), -0.5, AutomationInterpolation::Linear),
                    mix_pt(beat(2), 0.5, AutomationInterpolation::Step),
                ],
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(
            crate::AutomationCommand::SetTrackMixerAutomation {
                track: track_a,
                target: MixerLaneTarget::Mute,
                points: vec![
                    mix_pt(beat(0), 0.0, AutomationInterpolation::Step),
                    mix_pt(beat(1), 1.0, AutomationInterpolation::Step),
                ],
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(
            crate::AutomationCommand::SetTrackMixerAutomation {
                track: track_a,
                target: MixerLaneTarget::Send(ret),
                points: vec![
                    mix_pt(beat(0), 0.1, AutomationInterpolation::Linear),
                    mix_pt(beat(2), 0.9, AutomationInterpolation::Step),
                ],
            },
        ))
        .unwrap();
    for device in [fx, instrument] {
        editor
            .execute(Command::from(
                crate::AutomationCommand::ReplaceDeviceAutomation {
                    device,
                    parameter: ParameterId::from_static(1),
                    points: vec![
                        dev_pt(beat(0), 0.2, AutomationInterpolation::Linear),
                        dev_pt(beat(2), 0.8, AutomationInterpolation::Step),
                    ],
                },
            ))
            .unwrap();
    }
    (editor, track_a, track_b, ret, fx, instrument)
}

fn eval_gain(project: &Project, track: TrackId, at: BeatTime) -> f32 {
    let track = project.track(track).unwrap();
    track
        .gain_lane
        .touch_gain_at(at)
        .unwrap_or_else(|| gain_base_value(track.gain_lane.base(), track.gain(), at, false).0)
}

fn eval_device(project: &Project, device: DeviceId, at: BeatTime) -> f32 {
    project.device(device).unwrap().automation()[0]
        .value_at(at)
        .unwrap()
        .get()
}

#[test]
fn copy_time_range_to_duplicates_all_four_automation_families_and_undoes_cleanly() {
    let (mut editor, track_a, _, ret, fx, instrument) = automated_fixture();
    let before = editor.project().clone();
    let range = TimeRange::new(vec![track_a], 0, 2 * BEAT_FRAMES).unwrap();

    editor
        .execute(Command::from(crate::ClipCommand::CopyTimeRangeTo {
            range,
            track: track_a,
            frame: 2 * BEAT_FRAMES,
        }))
        .unwrap();

    let p = editor.project();
    // Clip duplicated onto [2, 4).
    assert_eq!(p.track(track_a).unwrap().midi_clips().len(), 2);
    // Gain touch span duplicated into [2, 3), base ramp duplicated into [2, 4).
    assert!((eval_gain(p, track_a, half_beat(1)) - 1.25).abs() < 1e-4);
    assert!((eval_gain(p, track_a, half_beat(5)) - 1.25).abs() < 1e-4);
    assert!((eval_gain(p, track_a, half_beat(7)) - 0.65).abs() < 1e-3);
    // Balance ramp [-0.5 -> 0.5] duplicated at [2, 4): midpoint at beat 3 is 0.0.
    let bal = p
        .track(track_a)
        .unwrap()
        .balance_lane
        .value_at(beat(3))
        .unwrap();
    assert!(bal.abs() < 1e-3, "expected ~0.0, got {bal}");
    // Mute step duplicated: 0.0 at beat 2, 1.0 at beat 3.
    assert_eq!(
        p.track(track_a).unwrap().mute_lane.value_at(beat(2)),
        Some(0.0)
    );
    assert_eq!(
        p.track(track_a).unwrap().mute_lane.value_at(beat(3)),
        Some(1.0)
    );
    // Send ramp [0.1 -> 0.9] duplicated: midpoint at beat 3 is 0.5.
    let send = p
        .track(track_a)
        .unwrap()
        .send_lane(ret)
        .unwrap()
        .value_at(beat(3))
        .unwrap();
    assert!((send - 0.5).abs() < 1e-3, "expected ~0.5, got {send}");
    // Owned FX and bound NativeSource instrument automation duplicated: midpoint at beat 3 is 0.5.
    assert!((eval_device(p, fx, beat(3)) - 0.5).abs() < 1e-3);
    assert!((eval_device(p, instrument, beat(3)) - 0.5).abs() < 1e-3);

    // Undo & Redo round-trip (history retains monotonic `next_id`).
    let after = p.clone();
    assert!(editor.undo());
    assert_eq!(editor.project().tracks(), before.tracks());
    assert_eq!(editor.project().native_sources(), before.native_sources());
    assert!(editor.redo());
    assert_eq!(editor.project().tracks(), after.tracks());
    assert_eq!(editor.project().native_sources(), after.native_sources());
}

#[test]
fn delete_time_range_clears_interior_while_preserving_outside_curves_and_clears_full_lane() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "t".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    let Created::Device(fx) = editor
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: fx_state(),
        }))
        .unwrap()
    else {
        panic!("fx");
    };
    editor
        .execute(Command::from(
            crate::AutomationCommand::ReplaceTrackGainEnvelope {
                track,
                points: vec![
                    gain_pt(beat(0), 0.0, GainInterpolation::Linear),
                    gain_pt(beat(4), 1.0, GainInterpolation::Step),
                ],
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(
            crate::AutomationCommand::SetTrackMixerAutomation {
                track,
                target: MixerLaneTarget::Balance,
                points: vec![
                    mix_pt(beat(0), -1.0, AutomationInterpolation::Linear),
                    mix_pt(beat(4), 1.0, AutomationInterpolation::Step),
                ],
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(
            crate::AutomationCommand::ReplaceDeviceAutomation {
                device: fx,
                parameter: ParameterId::from_static(1),
                points: vec![
                    dev_pt(beat(0), 0.0, AutomationInterpolation::Linear),
                    dev_pt(beat(4), 1.0, AutomationInterpolation::Step),
                ],
            },
        ))
        .unwrap();

    // Delete middle [1, 3): prefix [0, 1) and suffix [3, 4) stay intact, interior holds left limit.
    editor
        .execute(Command::from(crate::ClipCommand::DeleteTimeRange {
            range: TimeRange::new(vec![track], BEAT_FRAMES, 3 * BEAT_FRAMES).unwrap(),
        }))
        .unwrap();
    let p = editor.project();
    assert!((eval_gain(p, track, half_beat(1)) - 0.125).abs() < 1e-3);
    assert!((eval_gain(p, track, beat(2)) - 0.25).abs() < 1e-3);
    assert!((eval_gain(p, track, half_beat(7)) - 0.875).abs() < 1e-3);
    assert!(
        (p.track(track)
            .unwrap()
            .balance_lane
            .value_at(half_beat(1))
            .unwrap()
            - (-0.75))
            .abs()
            < 1e-3
    );
    assert!(
        (p.track(track)
            .unwrap()
            .balance_lane
            .value_at(half_beat(7))
            .unwrap()
            - 0.75)
            .abs()
            < 1e-3
    );
    assert!((eval_device(p, fx, half_beat(1)) - 0.125).abs() < 1e-3);
    assert!((eval_device(p, fx, beat(2)) - 0.25).abs() < 1e-3);
    assert!((eval_device(p, fx, half_beat(7)) - 0.875).abs() < 1e-3);

    // Delete full covering range [0, 5): clears every lane completely.
    editor
        .execute(Command::from(crate::ClipCommand::DeleteTimeRange {
            range: TimeRange::new(vec![track], 0, 5 * BEAT_FRAMES).unwrap(),
        }))
        .unwrap();
    let p = editor.project();
    assert!(p.track(track).unwrap().gain_envelope().is_empty());
    assert!(p.track(track).unwrap().balance_lane.is_empty());
    assert!(p.device(fx).unwrap().automation().is_empty());
}

#[test]
fn with_locked_automation_preserves_automation_across_all_time_range_commands() {
    let (mut editor, track_a, _, _, fx, instrument) = automated_fixture();
    let gain_before = editor.project().track(track_a).unwrap().gain_lane.clone();
    let bal_before = editor
        .project()
        .track(track_a)
        .unwrap()
        .balance_lane
        .clone();
    let mute_before = editor.project().track(track_a).unwrap().mute_lane.clone();
    let sends_before = editor.project().track(track_a).unwrap().send_lanes.clone();
    let fx_before = editor.project().device(fx).unwrap().automation().to_vec();
    let inst_before = editor
        .project()
        .device(instrument)
        .unwrap()
        .automation()
        .to_vec();

    let assert_automation_unchanged = |p: &Project| {
        assert_eq!(p.track(track_a).unwrap().gain_lane, gain_before);
        assert_eq!(p.track(track_a).unwrap().balance_lane, bal_before);
        assert_eq!(p.track(track_a).unwrap().mute_lane, mute_before);
        assert_eq!(p.track(track_a).unwrap().send_lanes, sends_before);
        assert_eq!(p.device(fx).unwrap().automation(), fx_before.as_slice());
        assert_eq!(
            p.device(instrument).unwrap().automation(),
            inst_before.as_slice()
        );
    };

    let range = TimeRange::new(vec![track_a], 0, 2 * BEAT_FRAMES).unwrap();
    let clipboard = Arc::new(editor.project().capture_time_range(&range).unwrap());

    // 1. Locked duplicate (`CopyTimeRangeTo`)
    editor
        .execute(
            Command::from(crate::ClipCommand::CopyTimeRangeTo {
                range: range.clone(),
                track: track_a,
                frame: 2 * BEAT_FRAMES,
            })
            .with_locked_automation(true),
        )
        .unwrap();
    assert_eq!(
        editor.project().track(track_a).unwrap().midi_clips().len(),
        2
    );
    assert_automation_unchanged(editor.project());

    // 2. Locked delete (`DeleteTimeRange`)
    editor
        .execute(
            Command::from(crate::ClipCommand::DeleteTimeRange {
                range: TimeRange::new(vec![track_a], 2 * BEAT_FRAMES, 4 * BEAT_FRAMES).unwrap(),
            })
            .with_locked_automation(true),
        )
        .unwrap();
    assert_eq!(
        editor.project().track(track_a).unwrap().midi_clips().len(),
        1
    );
    assert_automation_unchanged(editor.project());

    // 3. Locked move (`MoveTimeRange`)
    editor
        .execute(
            Command::from(crate::ClipCommand::MoveTimeRange {
                range: range.clone(),
                track: track_a,
                frame: 2 * BEAT_FRAMES,
            })
            .with_locked_automation(true),
        )
        .unwrap();
    assert_eq!(
        editor.project().track(track_a).unwrap().midi_clips()[0].start(),
        beat(2)
    );
    assert_automation_unchanged(editor.project());

    // 4. Locked insert (`InsertTimeRange`)
    editor
        .execute(
            Command::from(crate::ClipCommand::InsertTimeRange {
                clipboard: Arc::clone(&clipboard),
                track: track_a,
                frame: 0,
            })
            .with_locked_automation(true),
        )
        .unwrap();
    assert_eq!(
        editor.project().track(track_a).unwrap().midi_clips().len(),
        2
    );
    assert_automation_unchanged(editor.project());

    // 5. Locked tiled fill (`PasteTimeRangeInto`)
    editor
        .execute(
            Command::from(crate::ClipCommand::PasteTimeRangeInto {
                clipboard,
                target: TimeRange::new(vec![track_a], 4 * BEAT_FRAMES, 9 * BEAT_FRAMES).unwrap(),
            })
            .with_locked_automation(true),
        )
        .unwrap();
    assert_automation_unchanged(editor.project());

    // Undo works cleanly on locked commands.
    assert!(editor.undo());
    assert_automation_unchanged(editor.project());
}

#[test]
fn overlapping_move_and_cross_track_touch_paste_preserve_invariants() {
    let (mut editor, track_a, track_b, _, _, _) = automated_fixture();
    // Give track_b its own GainTouchSpan with the SAME recording_epoch=1 but a DIFFERENT context.
    editor
        .execute(Command::from(crate::AutomationCommand::SpliceGainTouch {
            track: track_b,
            expected_epoch: 0,
            span: touch_span(beat(4), beat(5), 0.5, 1, 99),
        }))
        .unwrap();

    // Cross-track paste from track_a into track_b at beat 0 must remap the conflicting epoch cleanly.
    let src_range = TimeRange::new(vec![track_a], 0, 2 * BEAT_FRAMES).unwrap();
    let clipboard = Arc::new(editor.project().capture_time_range(&src_range).unwrap());
    editor
        .execute(Command::from(crate::ClipCommand::PasteTimeRange {
            clipboard,
            track: track_b,
            frame: 0,
        }))
        .unwrap();
    let lane_b = &editor.project().track(track_b).unwrap().gain_lane;
    assert_eq!(lane_b.spans().len(), 2);
    assert_ne!(
        lane_b.spans()[0].context.recording_epoch,
        lane_b.spans()[1].context.recording_epoch
    );
    assert!((eval_gain(editor.project(), track_b, half_beat(1)) - 1.25).abs() < 1e-4);
    assert!((eval_gain(editor.project(), track_b, half_beat(9)) - 0.5).abs() < 1e-4);

    // Overlapping same-track MoveTimeRange: move [0, 2) -> [1, 3) on track_a.
    editor
        .execute(Command::from(crate::ClipCommand::MoveTimeRange {
            range: src_range,
            track: track_a,
            frame: BEAT_FRAMES,
        }))
        .unwrap();
    // Original touch span [0, 1) moved to [1, 2); [0, 1) no longer has the touch span.
    assert_eq!(
        editor
            .project()
            .track(track_a)
            .unwrap()
            .gain_lane
            .touch_gain_at(half_beat(1)),
        None
    );
    assert_eq!(
        editor
            .project()
            .track(track_a)
            .unwrap()
            .gain_lane
            .touch_gain_at(half_beat(3)),
        Some(1.25)
    );
}

#[test]
fn insert_time_range_shifts_suffix_and_paste_into_tiles_including_partial_tail() {
    let (mut editor, track_a, _, _, fx, _) = automated_fixture();
    // Capture [0, 2) (ramp 0.2 -> 0.8 on fx and gain base).
    let range = TimeRange::new(vec![track_a], 0, 2 * BEAT_FRAMES).unwrap();
    let clipboard = Arc::new(editor.project().capture_time_range(&range).unwrap());

    // Insert [0, 2) at beat 1 -> suffix [1, 2) shifts to [3, 4), gap [1, 3) gets captured ramp!
    editor
        .execute(Command::from(crate::ClipCommand::InsertTimeRange {
            clipboard: Arc::clone(&clipboard),
            track: track_a,
            frame: BEAT_FRAMES,
        }))
        .unwrap();
    let p = editor.project();
    // At beat 2 (midpoint of inserted [1, 3)), fx ramp 0.2 -> 0.8 evaluates to 0.5.
    assert!((eval_device(p, fx, beat(2)) - 0.5).abs() < 1e-3);
    // At beat 3.5 (shifted original beat 1.5), fx ramp 0.2 -> 0.8 evaluates to 0.65.
    assert!((eval_device(p, fx, half_beat(7)) - 0.65).abs() < 1e-3);

    // Tile [0, 2) into [4, 9) (2.5 tiles: [4,6), [6,8), partial [8,9)).
    editor
        .execute(Command::from(crate::ClipCommand::PasteTimeRangeInto {
            clipboard,
            target: TimeRange::new(vec![track_a], 4 * BEAT_FRAMES, 9 * BEAT_FRAMES).unwrap(),
        }))
        .unwrap();
    let p = editor.project();
    assert!((eval_device(p, fx, beat(5)) - 0.5).abs() < 1e-3);
    assert!((eval_device(p, fx, beat(7)) - 0.5).abs() < 1e-3);
    // Partial tail [8, 9) carries the first half [0, 1) of 0.2 -> 0.8 (value at 8.5 is 0.35).
    assert!((eval_device(p, fx, half_beat(17)) - 0.35).abs() < 1e-3);
}

#[test]
fn paste_clips_into_succeeds_on_automated_track_without_disturbing_automation() {
    let (mut editor, track_a, _, _, fx, _) = automated_fixture();
    let clip_id = editor.project().track(track_a).unwrap().midi_clips()[0].id();
    let clip_cb = Arc::new(editor.project().capture_clips(&[clip_id]).unwrap());
    let gain_before = editor.project().track(track_a).unwrap().gain_lane.clone();
    let fx_before = editor.project().device(fx).unwrap().automation().to_vec();

    editor
        .execute(Command::from(crate::ClipCommand::PasteClipsInto {
            clipboard: clip_cb,
            target: TimeRange::new(vec![track_a], 2 * BEAT_FRAMES, 6 * BEAT_FRAMES).unwrap(),
        }))
        .unwrap();
    assert_eq!(
        editor.project().track(track_a).unwrap().gain_lane,
        gain_before
    );
    assert_eq!(
        editor.project().device(fx).unwrap().automation(),
        fx_before.as_slice()
    );
    assert_eq!(
        editor.project().track(track_a).unwrap().midi_clips().len(),
        3
    );
}

#[test]
fn overwrite_and_clear_preserve_backward_held_prefix_when_first_point_is_late() {
    use super::gain::{CapturedGainBase, CapturedGainLane, clear_gain_lane, overwrite_gain_lane};
    use super::mixer::{CapturedMixerLane, clear_mixer_lane, overwrite_mixer_lane};
    use super::track_devices::{
        CapturedDevicePoints, clear_device_automation, overwrite_device_automation,
    };

    // 1. Mixer lane with first point at beat 4 (holding 0.25 backward across [0, 4))
    //    and suffix point at beat 8 (holding 0.8).
    let mixer = crate::MixerAutomationLane::new(
        crate::MixerLaneTarget::Balance,
        vec![
            MixerAutomationPoint {
                beat: beat(4),
                value: 0.25,
                outgoing: AutomationInterpolation::Step,
            },
            MixerAutomationPoint {
                beat: beat(8),
                value: 0.8,
                outgoing: AutomationInterpolation::Step,
            },
        ],
    )
    .unwrap();
    let captured_mixer = CapturedMixerLane {
        start_value: -0.5,
        start_outgoing: AutomationInterpolation::Step,
        end_incoming: -0.5,
        interior: Vec::new(),
    };
    // H9: overwrite [2, 6) -> 0 < dst_start <= existing[0].beat must keep [0, 2) at 0.25.
    let overwritten_mixer = overwrite_mixer_lane(
        &mixer,
        crate::MixerLaneTarget::Balance,
        0.0,
        Some(&captured_mixer),
        beat(4).raw(),
        beat(2),
        beat(6),
    )
    .unwrap();
    assert!((overwritten_mixer.value_at(beat(0)).unwrap() - 0.25).abs() < 1e-6);
    assert!((overwritten_mixer.value_at(beat(1)).unwrap() - 0.25).abs() < 1e-6);
    assert!((overwritten_mixer.value_at(beat(2)).unwrap() - (-0.5)).abs() < 1e-6);
    assert!((overwritten_mixer.value_at(beat(8)).unwrap() - 0.8).abs() < 1e-6);

    // M8: clear [2, 8) -> suffix remains at 8 (0.8), untouched [0, 2) must stay 0.25.
    let cleared_mixer =
        clear_mixer_lane(&mixer, crate::MixerLaneTarget::Balance, beat(2), beat(8)).unwrap();
    assert!((cleared_mixer.value_at(beat(0)).unwrap() - 0.25).abs() < 1e-6);
    assert!((cleared_mixer.value_at(beat(1)).unwrap() - 0.25).abs() < 1e-6);
    assert!((cleared_mixer.value_at(beat(8)).unwrap() - 0.8).abs() < 1e-6);

    // 2. Gain lane with first point at beat 4 (0.4) and suffix at beat 8 (0.9).
    let gain = crate::GainLane::new(
        vec![
            GainPoint {
                incoming_gain: None,
                beat: beat(4),
                gain: 0.4,
                outgoing: GainInterpolation::Step,
            },
            GainPoint {
                incoming_gain: None,
                beat: beat(8),
                gain: 0.9,
                outgoing: GainInterpolation::Step,
            },
        ],
        Vec::new(),
        0,
    )
    .unwrap();
    let captured_gain = CapturedGainLane {
        base: Some(CapturedGainBase {
            start_gain: 1.5,
            start_outgoing: GainInterpolation::Step,
            end_incoming: 1.5,
            interior: Vec::new(),
        }),
        spans: Vec::new(),
    };
    let overwritten_gain =
        overwrite_gain_lane(&gain, 1.0, &captured_gain, beat(4).raw(), beat(2), beat(6)).unwrap();
    assert!((gain_base_value(overwritten_gain.base(), 1.0, beat(1), false).0 - 0.4).abs() < 1e-6);
    assert!((gain_base_value(overwritten_gain.base(), 1.0, beat(2), false).0 - 1.5).abs() < 1e-6);
    let cleared_gain = clear_gain_lane(&gain, 1.0, beat(2), beat(8)).unwrap();
    assert!((gain_base_value(cleared_gain.base(), 1.0, beat(1), false).0 - 0.4).abs() < 1e-6);
    assert!((gain_base_value(cleared_gain.base(), 1.0, beat(8), false).0 - 0.9).abs() < 1e-6);

    // 3. Device lane with first point at beat 4 (0.3) and suffix at beat 8 (0.9).
    let (editor, _, _, _, fx, _) = automated_fixture();
    let mut device = editor.project().device(fx).unwrap().clone();
    let mut lane = device.automation()[0].clone();
    let target = lane.target;
    let vst3_class = lane.vst3_class;
    let read_selection = lane.read_selection;
    lane.points = vec![
        AutomationPoint {
            beat: beat(4),
            value: AutomationValue::new(0.3).unwrap(),
            outgoing: AutomationInterpolation::Step,
        },
        AutomationPoint {
            beat: beat(8),
            value: AutomationValue::new(0.9).unwrap(),
            outgoing: AutomationInterpolation::Step,
        },
    ];
    device.automation = vec![lane];
    let mut overwritten_device = device.clone();
    let captured_dev = vec![super::track_devices::CapturedDeviceLane {
        target,
        vst3_class,
        read_selection,
        points: Some(CapturedDevicePoints {
            start_value: AutomationValue::new(0.7).unwrap(),
            start_outgoing: AutomationInterpolation::Step,
            end_incoming: AutomationValue::new(0.7).unwrap(),
            interior: Vec::new(),
        }),
        touch: Vec::new(),
    }];
    overwrite_device_automation(
        &mut overwritten_device.automation,
        Some(&captured_dev),
        true,
        beat(4).raw(),
        beat(2),
        beat(6),
    )
    .unwrap();
    assert!(
        (overwritten_device.automation()[0]
            .value_at(beat(1))
            .unwrap()
            .get()
            - 0.3)
            .abs()
            < 1e-6
    );
    assert!(
        (overwritten_device.automation()[0]
            .value_at(beat(2))
            .unwrap()
            .get()
            - 0.7)
            .abs()
            < 1e-6
    );

    let mut cleared_device = device;
    clear_device_automation(&mut cleared_device.automation, beat(2), beat(8)).unwrap();
    assert!(
        (cleared_device.automation()[0]
            .value_at(beat(1))
            .unwrap()
            .get()
            - 0.3)
            .abs()
            < 1e-6
    );
    assert!(
        (cleared_device.automation()[0]
            .value_at(beat(8))
            .unwrap()
            .get()
            - 0.9)
            .abs()
            < 1e-6
    );
}

#[test]
fn paste_time_range_into_empty_clipboard_is_o1_and_caps_huge_non_empty_tiling() {
    let (mut editor, track_a, _, _, _, _) = automated_fixture();
    // 1. Capture a 1-frame empty range (zero automation in [100_000, 100_001)) on a fresh track
    //    and paste into a huge 10-minute target range (28_800_000 frames) -> must complete instantly.
    let Created::Track(empty_track) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "empty".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let tiny_empty = Arc::new(
        editor
            .project()
            .capture_time_range(&TimeRange::new(vec![empty_track], 0, 1).unwrap())
            .unwrap(),
    );
    let huge_target = TimeRange::new(vec![track_a], 0, 28_800_000).unwrap();
    editor
        .execute(Command::from(crate::ClipCommand::PasteTimeRangeInto {
            clipboard: tiny_empty,
            target: huge_target,
        }))
        .unwrap();

    // 2. Capture a 1-frame automation-only range (no clips, so clip `tile_capacity` is bypassed)
    //    and attempt to tile it > MAX_TILED_AUTOMATION_REPEATS times -> must fail explicitly
    //    rather than freezing the worker.
    assert!(editor.undo());
    let clip_id = editor.project().track(track_a).unwrap().midi_clips()[0].id();
    editor
        .execute(Command::from(crate::ClipCommand::EditClips {
            clips: vec![clip_id],
            edit: crate::ClipEdit::Delete,
        }))
        .unwrap();
    let tiny_automated = Arc::new(
        editor
            .project()
            .capture_time_range(&TimeRange::new(vec![track_a], 0, 1).unwrap())
            .unwrap(),
    );
    let err = editor
        .execute(Command::from(crate::ClipCommand::PasteTimeRangeInto {
            clipboard: tiny_automated,
            target: TimeRange::new(vec![track_a], 0, 100_000).unwrap(),
        }))
        .unwrap_err();
    assert_eq!(err, Invalid("tiled automation repeat limit reached"));
}

#[test]
fn time_edits_preserve_partial_automation_curves() {
    let (mut editor, track, _, ret, fx, _) = automated_fixture();
    let curve = AutomationInterpolation::Curve(crate::CurveTension::from_millis(650).unwrap());
    editor
        .execute(Command::from(
            crate::AutomationCommand::ReplaceDeviceAutomation {
                device: fx,
                parameter: ParameterId::from_static(1),
                points: vec![
                    dev_pt(beat(0), 0.0, curve),
                    dev_pt(beat(8), 1.0, AutomationInterpolation::Step),
                ],
            },
        ))
        .unwrap();
    let bend = AutomationInterpolation::Curve(crate::CurveTension::from_millis(-500).unwrap());
    for target in [MixerLaneTarget::Balance, MixerLaneTarget::Send(ret)] {
        editor
            .execute(Command::from(
                crate::AutomationCommand::SetTrackMixerAutomation {
                    track,
                    target,
                    points: vec![
                        mix_pt(beat(0), 0.0, curve),
                        mix_pt(half_beat(3), 0.75, bend),
                        mix_pt(beat(8), 0.1, AutomationInterpolation::Step),
                    ],
                },
            ))
            .unwrap();
    }
    let bypass = hex_lattice_contract::DeviceAutomationTarget::HostBypass;
    editor
        .execute(Command::from(
            crate::AutomationCommand::ReplaceDeviceAutomationTarget {
                device: fx,
                target: bypass,
                points: vec![
                    dev_pt(beat(0), 0.0, AutomationInterpolation::Linear),
                    dev_pt(beat(2), 1.0, AutomationInterpolation::Linear),
                    dev_pt(beat(4), 0.0, AutomationInterpolation::Step),
                ],
            },
        ))
        .unwrap();
    let trim = hex_lattice_contract::DeviceAutomationTarget::HostOutputGain;
    editor
        .execute(Command::from(
            crate::AutomationCommand::ReplaceDeviceAutomationTarget {
                device: fx,
                target: trim,
                points: vec![
                    dev_pt(beat(0), 0.0, curve),
                    dev_pt(beat(3), 1.0, AutomationInterpolation::Step),
                ],
            },
        ))
        .unwrap();
    let sample = |project: &Project, at| {
        let owner = project.track(track).unwrap();
        [
            eval_device(project, fx, at),
            project
                .device(fx)
                .unwrap()
                .automation_target(bypass)
                .unwrap()
                .value_at(at)
                .unwrap()
                .get(),
            project
                .device(fx)
                .unwrap()
                .automation_target(trim)
                .unwrap()
                .value_at(at)
                .unwrap()
                .get(),
            owner.balance_lane().value_at(at).unwrap(),
            owner.send_lane(ret).unwrap().value_at(at).unwrap(),
        ]
    };
    let before = editor.project().clone();
    let range = |a, b| TimeRange::new(vec![track], a * BEAT_FRAMES, b * BEAT_FRAMES).unwrap();
    let clipboard = Arc::new(before.capture_time_range(&range(1, 3)).unwrap());
    // Each pair maps a half-beat position in the result to the original.
    for (command, samples) in [
        (
            crate::ClipCommand::PasteTimeRangeInto {
                clipboard: clipboard.clone(),
                target: range(4, 7),
            },
            &[(9, 3), (10, 4), (13, 3), (4, 4), (15, 15)][..],
        ),
        (
            crate::ClipCommand::InsertTimeRange {
                clipboard,
                track,
                frame: 4 * BEAT_FRAMES,
            },
            &[(10, 4), (4, 4), (16, 12)][..],
        ),
        (
            crate::ClipCommand::DeleteTimeRange { range: range(1, 3) },
            &[(1, 1), (10, 10)][..],
        ),
    ] {
        editor.execute(Command::from(command)).unwrap();
        for &(dst, src) in samples {
            let actual = sample(editor.project(), half_beat(dst));
            let expected = sample(&before, half_beat(src));
            // Tension is quantized to thousandths at each cut.
            assert!(
                actual
                    .iter()
                    .zip(expected)
                    .all(|(a, b)| (a - b).abs() < 0.001),
                "at {dst}/2: {actual:?} instead of {expected:?}"
            );
        }
        assert!(editor.undo());
        assert_eq!(editor.project().tracks(), before.tracks());
        assert_eq!(editor.project().native_sources(), before.native_sources());
    }
}
