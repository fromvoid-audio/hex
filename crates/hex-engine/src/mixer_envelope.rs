//! Control-prepared track mixer automation envelopes (balance/pan, mute, and
//! return sends). Queries are pure binary searches with zero callback allocation.
use crate::Invalid;
use hex_project::{AutomationInterpolation, MixerAutomationLane, TempoMap};

#[derive(Clone, Copy, Debug)]
struct PreparedMixerKnot {
    frame: u64,
    value: f64,
    outgoing: AutomationInterpolation,
    seg_start_value: f64,
    seg_end_value: f64,
    t_start: f64,
    t_end: f64,
}

#[derive(Clone, Debug)]
pub(crate) struct PreparedMixerLane {
    knots: Vec<PreparedMixerKnot>,
}

impl PreparedMixerLane {
    pub(crate) fn prepare(
        lane: &MixerAutomationLane,
        tempo: &TempoMap,
    ) -> Result<Option<Self>, Invalid> {
        let points = lane.points();
        if points.is_empty() {
            return Ok(None);
        }
        let tempo_points = tempo.points();
        let mut capacity = points.len();
        for pair in points.windows(2) {
            if pair[0].outgoing != AutomationInterpolation::Step {
                let start = tempo_points.partition_point(|m| m.beat() <= pair[0].beat);
                let end = tempo_points.partition_point(|m| m.beat() < pair[1].beat);
                capacity = capacity
                    .checked_add(end.saturating_sub(start))
                    .ok_or(Invalid("prepared mixer knot count overflow"))?;
            }
        }
        let mut knots = Vec::<PreparedMixerKnot>::new();
        knots
            .try_reserve_exact(capacity)
            .map_err(|_| Invalid("could not reserve prepared mixer lane"))?;
        let mut push = |beat,
                        value,
                        outgoing,
                        seg_start_value,
                        seg_end_value,
                        t_start,
                        t_end|
         -> Result<(), Invalid> {
            let frame = tempo.beat_to_frame(beat).map_err(|e| Invalid(e.0))?;
            let knot = PreparedMixerKnot {
                frame,
                value,
                outgoing,
                seg_start_value,
                seg_end_value,
                t_start,
                t_end,
            };
            if let Some(last) = knots.last_mut().filter(|k| k.frame == frame) {
                *last = knot;
            } else {
                knots.push(knot);
            }
            Ok(())
        };
        for (index, point) in points.iter().enumerate() {
            let next = points.get(index + 1);
            let start_value = f64::from(point.value);
            let end_value = next.map_or(start_value, |n| f64::from(n.value));
            let markers = if point.outgoing != AutomationInterpolation::Step
                && let Some(next) = next
            {
                let start = tempo_points.partition_point(|m| m.beat() <= point.beat);
                let end = tempo_points.partition_point(|m| m.beat() < next.beat);
                &tempo_points[start..end]
            } else {
                &[]
            };
            if let Some(next) = next
                && !markers.is_empty()
            {
                let span_beats = (next.beat.raw() - point.beat.raw()) as f64;
                let first_fraction =
                    (markers[0].beat().raw() - point.beat.raw()) as f64 / span_beats;
                push(
                    point.beat,
                    start_value,
                    point.outgoing,
                    start_value,
                    end_value,
                    0.0,
                    first_fraction,
                )?;
                for (m_idx, marker) in markers.iter().enumerate() {
                    let t_start = (marker.beat().raw() - point.beat.raw()) as f64 / span_beats;
                    let t_end = markers.get(m_idx + 1).map_or(1.0, |next_marker| {
                        (next_marker.beat().raw() - point.beat.raw()) as f64 / span_beats
                    });
                    let value = point.outgoing.interpolate(start_value, end_value, t_start);
                    push(
                        marker.beat(),
                        value,
                        point.outgoing,
                        start_value,
                        end_value,
                        t_start,
                        t_end,
                    )?;
                }
            } else {
                push(
                    point.beat,
                    start_value,
                    point.outgoing,
                    start_value,
                    end_value,
                    0.0,
                    1.0,
                )?;
            }
        }
        Ok(Some(Self { knots }))
    }

    #[inline]
    pub(crate) fn value_at(&self, frame: u64) -> f32 {
        let Some(first) = self.knots.first() else {
            return 0.0;
        };
        let next = self.knots.partition_point(|knot| knot.frame <= frame);
        if next == 0 {
            return first.value as f32;
        }
        let left = self.knots[next - 1];
        if frame == left.frame || left.outgoing == AutomationInterpolation::Step {
            return left.value as f32;
        }
        let Some(right) = self.knots.get(next) else {
            return left.value as f32;
        };
        let span = right.frame.saturating_sub(left.frame);
        if span == 0 {
            return left.value as f32;
        }
        let local = (frame - left.frame) as f64 / span as f64;
        let fraction = left.t_start + (left.t_end - left.t_start) * local;
        left.outgoing
            .interpolate(left.seg_start_value, left.seg_end_value, fraction) as f32
    }
}

/// Frame-indexed discrete bypass envelope for analytic native instruments (such
/// as Sine) with an analytical 5 ms de-click crossfade at every transition.
/// Constructed on control; queries are pure O(log N) binary searches with zero
/// callback allocation.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PreparedBypassLane {
    knots: Vec<BypassKnot>,
    fade_frames: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct BypassKnot {
    frame: u64,
    from: f32,
    target: f32,
}

impl BypassKnot {
    fn gain_after(self, frames: u64, fade_frames: u64) -> f32 {
        if frames >= fade_frames {
            return self.target;
        }
        let fraction = frames as f32 / fade_frames as f32;
        self.from + (self.target - self.from) * fraction
    }
}

impl PreparedBypassLane {
    pub(crate) fn prepare(
        device: &hex_project::Device,
        tempo: &TempoMap,
        sample_rate: u32,
    ) -> Result<Option<Self>, Invalid> {
        let Some(lane) = device
            .playback_automation_target(hex_lattice_contract::DeviceAutomationTarget::HostBypass)
            .filter(|lane| lane.is_reading())
        else {
            return Ok(None);
        };
        let mut beats = Vec::new();
        for point in &lane.points {
            beats.push(point.beat);
        }
        for span in &lane.touch {
            beats.push(span.start);
            beats.push(span.end);
            for step in &span.steps {
                beats.push(step.beat);
            }
        }
        if beats.is_empty() {
            return Ok(None);
        }
        beats.push(hex_project::BeatTime::ZERO);
        beats.sort_unstable();
        beats.dedup();
        let fade_frames = u64::from(sample_rate.div_ceil(200).max(1));
        let mut knots: Vec<BypassKnot> = Vec::new();
        knots
            .try_reserve_exact(beats.len())
            .map_err(|_| Invalid("could not reserve prepared bypass lane"))?;
        for beat in beats {
            let bypassed = lane
                .value_at(beat)
                .map_or(device.bypassed(), |v| v.get() >= 0.5);
            let frame = tempo.beat_to_frame(beat).map_err(|e| Invalid(e.0))?;
            // Only the final change within a sample is audible.
            if knots.last().is_some_and(|last| last.frame == frame) {
                knots.pop();
            }
            let target = if bypassed { 0.0 } else { 1.0 };
            let from = if let Some(last) = knots.last() {
                if last.target == target {
                    continue;
                }
                // A reversal starts at the gain heard on the preceding sample.
                last.gain_after(frame - last.frame, fade_frames)
            } else {
                target
            };
            knots.push(BypassKnot {
                frame,
                from,
                target,
            });
        }
        Ok(Some(Self { knots, fade_frames }))
    }

    #[inline]
    pub(crate) fn gain_at(&self, frame: u64) -> f32 {
        let next = self.knots.partition_point(|knot| knot.frame <= frame);
        let Some(knot) = self.knots[..next].last() else {
            return 1.0;
        };
        knot.gain_after((frame - knot.frame).saturating_add(1), self.fade_frames)
    }
}

#[cfg(test)]
mod tests {
    use crate::{Audio, Renderer, compile};
    use hex_devices::utility::UTILITY_DEFINITION;
    use hex_lattice_contract::{DeviceAutomationTarget, NativeDeviceMetadata};
    use hex_project::{
        AutomationInterpolation, AutomationPoint, AutomationValue, BeatTime, Command, Created,
        CurveTension, Editor, MixerAutomationPoint, MixerLaneTarget, Project,
    };
    use std::collections::BTreeMap;

    fn q(beats: u64) -> BeatTime {
        BeatTime::from_quarters(beats).unwrap()
    }

    #[test]
    fn mixer_pan_mute_and_send_lanes_render_deterministically() {
        let sr = 48_000;
        let mut editor = Editor::new(Project::new(sr).unwrap(), 32).unwrap();
        // 120 BPM => 1 quarter = 24_000 frames.
        let Created::Imported { track, asset, .. } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "tone".into(),
                path: "tone.wav".into(),
                sample_rate: sr,
                frames: 96_000,
            }))
            .unwrap()
        else {
            panic!("expected imported track");
        };
        let Created::ReturnTrack(ret) = editor
            .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                name: "bus".into(),
            }))
            .unwrap()
        else {
            panic!("expected return");
        };

        // Pan sweeps from hard left (-1) at beat 0 to hard right (+1) at beat 2.
        editor
            .execute(Command::from(
                hex_project::AutomationCommand::SetTrackMixerAutomation {
                    track,
                    target: MixerLaneTarget::Balance,
                    points: vec![
                        MixerAutomationPoint {
                            beat: q(0),
                            value: -1.0,
                            outgoing: AutomationInterpolation::Linear,
                        },
                        MixerAutomationPoint {
                            beat: q(2),
                            value: 1.0,
                            outgoing: AutomationInterpolation::Step,
                        },
                    ],
                },
            ))
            .unwrap();
        // Mute turns ON at beat 3.
        editor
            .execute(Command::from(
                hex_project::AutomationCommand::SetTrackMixerAutomation {
                    track,
                    target: MixerLaneTarget::Mute,
                    points: vec![
                        MixerAutomationPoint {
                            beat: q(0),
                            value: 0.0,
                            outgoing: AutomationInterpolation::Step,
                        },
                        MixerAutomationPoint {
                            beat: q(3),
                            value: 1.0,
                            outgoing: AutomationInterpolation::Step,
                        },
                    ],
                },
            ))
            .unwrap();
        // Return send ramps from 0.0 at beat 0 to 1.0 at beat 2 (no static send set!).
        editor
            .execute(Command::from(
                hex_project::AutomationCommand::SetTrackMixerAutomation {
                    track,
                    target: MixerLaneTarget::Send(ret),
                    points: vec![
                        MixerAutomationPoint {
                            beat: q(0),
                            value: 0.0,
                            outgoing: AutomationInterpolation::Linear,
                        },
                        MixerAutomationPoint {
                            beat: q(2),
                            value: 1.0,
                            outgoing: AutomationInterpolation::Step,
                        },
                    ],
                },
            ))
            .unwrap();

        let dc = Audio::new(sr, vec![[0.5, 0.5]; 96_000]).unwrap();
        let media = BTreeMap::from([(asset, dc)]);
        let compiled = compile::project(editor.project(), &media).unwrap();
        let mut renderer = Renderer::new(&compiled);
        renderer.play();
        let inspection = crate::MixInspection::new(editor.project());
        let boundary = editor.project().tempo_map().beat_to_frame(q(3)).unwrap();
        assert_eq!(
            inspection.at(track, boundary - 1).unwrap().automated_mute,
            Some(false)
        );
        assert_eq!(
            inspection.at(track, boundary).unwrap().automated_mute,
            Some(true)
        );
        let mut out = vec![[0.0_f32; 2]; 96_000];
        renderer.render(&mut out).unwrap();

        // At frame 0 (beat 0): balance = -1 (L=0.5, R=0.0), send = 0 => dry only [0.5, 0.0].
        assert!((out[0][0] - 0.5).abs() < 1e-4, "frame 0: {:?}", out[0]);
        assert!(out[0][1].abs() < 1e-4, "frame 0: {:?}", out[0]);

        // At frame 24_000 (beat 1): balance = 0 (L=0.5, R=0.5), send = 0.5 => dry + send = 0.75.
        assert!(
            (out[24_000][0] - 0.75).abs() < 1e-3,
            "beat 1: {:?}",
            out[24_000]
        );
        assert!(
            (out[24_000][1] - 0.75).abs() < 1e-3,
            "beat 1: {:?}",
            out[24_000]
        );

        // At frame 48_000 (beat 2): balance = +1 (L=0.0, R=0.5), send = 1.0 => dry + send = [0.0, 1.0].
        assert!(out[48_000][0].abs() < 1e-4, "beat 2: {:?}", out[48_000]);
        assert!(
            (out[48_000][1] - 1.0).abs() < 1e-3,
            "beat 2: {:?}",
            out[48_000]
        );

        // At frame 72_000 (beat 3): mute lane = 1.0 => silence [0.0, 0.0]!
        assert_eq!(out[72_000], [0.0, 0.0]);
        assert_eq!(out[80_000], [0.0, 0.0]);
    }

    #[test]
    fn curved_device_automation_diverges_from_linear_and_matches_oracle() {
        let sr = 48_000;
        let render_with = |interp: AutomationInterpolation| {
            let mut editor = Editor::new(Project::new(sr).unwrap(), 16).unwrap();
            let Created::Imported { track, asset, .. } = editor
                .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                    name: "src".into(),
                    path: "src.wav".into(),
                    sample_rate: sr,
                    frames: 50_000,
                }))
                .unwrap()
            else {
                panic!("expected track");
            };
            let state = UTILITY_DEFINITION.default_state().unwrap();
            let Created::Device(device) = editor
                .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state,
                }))
                .unwrap()
            else {
                panic!("expected device");
            };
            editor
                .execute(Command::from(
                    hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                        device,
                        target: DeviceAutomationTarget::HostOutputGain,
                        points: vec![
                            AutomationPoint {
                                beat: q(0),
                                value: AutomationValue::new(0.0).unwrap(),
                                outgoing: interp,
                            },
                            AutomationPoint {
                                beat: q(2),
                                value: AutomationValue::new(1.0).unwrap(),
                                outgoing: AutomationInterpolation::Step,
                            },
                        ],
                    },
                ))
                .unwrap();
            let dc = Audio::new(sr, vec![[0.25, 0.25]; 50_000]).unwrap();
            let media = BTreeMap::from([(asset, dc)]);
            let compiled = compile::project(editor.project(), &media).unwrap();
            let mut renderer = Renderer::new(&compiled);
            renderer.play();
            let mut out = vec![[0.0_f32; 2]; 50_000];
            renderer.render(&mut out).unwrap();
            out
        };

        let linear = render_with(AutomationInterpolation::Linear);
        let convex = render_with(AutomationInterpolation::Curve(
            CurveTension::from_millis(700).unwrap(),
        ));
        let concave = render_with(AutomationInterpolation::Curve(
            CurveTension::from_millis(-700).unwrap(),
        ));

        // Midpoint at frame 24_000 (beat 1): convex < linear < concave.
        assert!(convex[24_000][0] < linear[24_000][0] - 0.01);
        assert!(concave[24_000][0] > linear[24_000][0] + 0.01);
        // Endpoints at beat 0 (frame 0) and beat 2 (frame 48_000) agree!
        assert!((convex[0][0] - linear[0][0]).abs() < 1e-4);
        assert!((convex[48_000][0] - linear[48_000][0]).abs() < 1e-4);
        assert!((concave[48_000][0] - linear[48_000][0]).abs() < 1e-4);
        // Project and lattice C-curve shaping agree identically across tensions.
        for millis in [-1_000_i16, -700, -300, 0, 300, 700, 1_000] {
            let tension = CurveTension::from_millis(millis).unwrap();
            for step in 0..=16 {
                let t = step as f64 / 16.0;
                assert_eq!(tension.shape(t), hex_lattice::curve_shape(t, millis));
            }
        }
    }

    #[test]
    fn frozen_track_plays_frozen_audio_bypasses_live_chain_and_unfreezes_cleanly() {
        let sr = 48_000;
        let mut editor = Editor::new(Project::new(sr).unwrap(), 16).unwrap();
        let Created::Imported {
            track,
            asset: live_asset,
            ..
        } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "synth".into(),
                path: "live.wav".into(),
                sample_rate: sr,
                frames: 4_096,
            }))
            .unwrap()
        else {
            panic!("expected track");
        };
        // Set track gain to 0.5 — must remain LIVE when frozen!
        editor
            .execute(Command::from(hex_project::TrackCommand::Gain {
                track,
                gain: 0.5,
            }))
            .unwrap();

        let live_audio = Audio::new(sr, vec![[0.2, 0.2]; 4_096]).unwrap();
        let frozen_audio = Audio::new(sr, vec![[0.8, 0.4]; 4_096]).unwrap();

        // Freeze the track with the verified rendered asset.
        let Created::Asset(frozen_asset) = editor
            .execute(Command::from(hex_project::TrackCommand::FreezeTrack {
                track,
                path: "frozen/synth.wav".into(),
                start: 0,
                duration: 4_096,
                frames: 4_096,
            }))
            .unwrap()
        else {
            panic!("expected frozen asset");
        };

        let media = BTreeMap::from([
            (live_asset, live_audio.clone()),
            (frozen_asset, frozen_audio),
        ]);
        let compiled_frozen = compile::project(editor.project(), &media).unwrap();
        let mut r_frozen = Renderer::new(&compiled_frozen);
        r_frozen.play();
        let mut out_frozen = vec![[0.0_f32; 2]; 4_096];
        r_frozen.render(&mut out_frozen).unwrap();
        // Frozen audio [0.8, 0.4] * live track gain 0.5 == [0.4, 0.2]!
        assert!((out_frozen[100][0] - 0.4).abs() < 1e-5);
        assert!((out_frozen[100][1] - 0.2).abs() < 1e-5);

        // Unfreeze restores live audio [0.2, 0.2] * 0.5 == [0.1, 0.1]!
        editor
            .execute(Command::from(hex_project::TrackCommand::UnfreezeTrack {
                track,
            }))
            .unwrap();
        let compiled_live = compile::project(editor.project(), &media).unwrap();
        let mut r_live = Renderer::new(&compiled_live);
        r_live.play();
        let mut out_live = vec![[0.0_f32; 2]; 4_096];
        r_live.render(&mut out_live).unwrap();
        assert!((out_live[100][0] - 0.1).abs() < 1e-5);
        assert!((out_live[100][1] - 0.1).abs() < 1e-5);
    }

    #[test]
    fn prepared_bypass_lane_anchors_touch_only_bypass_and_reverses_smoothly() {
        let sr = 48_000;
        let tempo =
            hex_project::TempoMap::constant(sr, hex_project::Tempo::new(120_000_000).unwrap())
                .unwrap();
        let beat4 = hex_project::BeatTime::from_quarters(4).unwrap();
        let beat8 = hex_project::BeatTime::from_quarters(8).unwrap();
        let frame4 = tempo.beat_to_frame(beat4).unwrap();
        let frame6 = tempo
            .beat_to_frame(hex_project::BeatTime::from_quarters(6).unwrap())
            .unwrap();
        let frame9 = tempo
            .beat_to_frame(hex_project::BeatTime::from_quarters(9).unwrap())
            .unwrap();

        let mut editor = Editor::new(Project::new(sr).unwrap(), 8).unwrap();
        let Created::Imported { track, .. } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "synth".into(),
                path: "synth.wav".into(),
                sample_rate: sr,
                frames: 4_096,
            }))
            .unwrap()
        else {
            panic!("expected track");
        };
        let state = UTILITY_DEFINITION.default_state().unwrap();
        let Created::Device(dev_id) = editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state,
            }))
            .unwrap()
        else {
            panic!("expected device");
        };
        editor
            .execute(Command::from(
                hex_project::AutomationCommand::SpliceDeviceAutomationTouch {
                    device: dev_id,
                    target: hex_lattice_contract::DeviceAutomationTarget::HostBypass,
                    vst3_class: None,
                    spans: vec![hex_project::DeviceAutomationTouchSpan {
                        start: beat4,
                        end: beat8,
                        steps: [(0, 1.0), (12, 0.0), (24, 1.0)]
                            .into_iter()
                            .map(|(offset, value)| hex_project::DeviceAutomationTouchStep {
                                beat: tempo.frame_to_beat(frame4 + offset).unwrap(),
                                value: hex_project::AutomationValue::new(value).unwrap(),
                            })
                            .collect(),
                    }],
                },
            ))
            .unwrap();
        let device = editor.project().device(dev_id).unwrap();
        let lane = super::PreparedBypassLane::prepare(device, &tempo, sr)
            .unwrap()
            .unwrap();
        assert_eq!(lane.gain_at(0), 1.0);
        assert_eq!(lane.gain_at(frame4 - 1), 1.0);
        assert!(lane.gain_at(frame4) < 1.0 && lane.gain_at(frame4) > 0.0);
        // Seek backwards across two reversals inside a 240-frame fade.
        for (offset, direction) in [(24, -1.0), (12, 1.0)] {
            let frame = frame4 + offset;
            let delta = lane.gain_at(frame) - lane.gain_at(frame - 1);
            assert!(
                delta * direction > 0.0 && delta.abs() <= 1.0 / 240.0,
                "{delta}"
            );
        }
        assert_eq!(lane.gain_at(frame4 + 24 + 239), 0.0);
        assert_eq!(lane.gain_at(frame6), 0.0);
        assert_eq!(lane.gain_at(frame9), 1.0);
    }

    #[test]
    fn prepared_mixer_lane_preserves_curve_interpolation_across_tempo_markers() {
        use hex_project::{
            AutomationInterpolation, BeatTime, CurveTension, MixerAutomationLane,
            MixerAutomationPoint, MixerLaneTarget, Tempo, TempoMap, TempoPoint,
        };

        let sr = 48_000_u32;
        let b0 = BeatTime::from_quarters(0).unwrap();
        let b2 = BeatTime::from_quarters(2).unwrap();
        let b4 = BeatTime::from_quarters(4).unwrap();
        let b8 = BeatTime::from_quarters(8).unwrap();
        let tempo = TempoMap::new(
            sr,
            vec![
                TempoPoint::new(b0, Tempo::new(120_000_000).unwrap()),
                TempoPoint::new(b2, Tempo::new(180_000_000).unwrap()),
                TempoPoint::new(b4, Tempo::new(90_000_000).unwrap()),
            ],
        )
        .unwrap();
        let tension = CurveTension::from_f32(0.75).unwrap();
        let lane = MixerAutomationLane::new(
            MixerLaneTarget::Balance,
            vec![
                MixerAutomationPoint {
                    beat: b0,
                    value: -1.0,
                    outgoing: AutomationInterpolation::Curve(tension),
                },
                MixerAutomationPoint {
                    beat: b8,
                    value: 1.0,
                    outgoing: AutomationInterpolation::Linear,
                },
            ],
        )
        .unwrap();

        let prepared = super::PreparedMixerLane::prepare(&lane, &tempo)
            .unwrap()
            .unwrap();
        for quarter in [1_u64, 3, 5, 6, 7] {
            let beat = BeatTime::from_quarters(quarter).unwrap();
            let frame = tempo.beat_to_frame(beat).unwrap();
            let expected = lane.value_at(beat).unwrap();
            let actual = prepared.value_at(frame);
            assert!(
                (actual - expected).abs() < 1e-4,
                "quarter {quarter}: expected curved value {expected}, got {actual}"
            );
        }
        // Verify the midpoint at quarter 1 is genuinely curved (not linearly flattened to -0.75).
        let q1_frame = tempo
            .beat_to_frame(BeatTime::from_quarters(1).unwrap())
            .unwrap();
        let q1_val = prepared.value_at(q1_frame);
        let linear_between_b0_and_b2 = -1.0
            + 0.5 * (AutomationInterpolation::Curve(tension).interpolate(-1.0, 1.0, 0.25) - (-1.0));
        assert!(
            (f64::from(q1_val) - linear_between_b0_and_b2).abs() > 0.005,
            "tempo-split segment must preserve curve shape rather than linearizing ({q1_val} vs {linear_between_b0_and_b2})"
        );
        let q6_frame = tempo
            .beat_to_frame(BeatTime::from_quarters(6).unwrap())
            .unwrap();
        let q6_val = prepared.value_at(q6_frame);
        let at_b4 = AutomationInterpolation::Curve(tension).interpolate(-1.0, 1.0, 0.5);
        let linear_between_b4_and_b8 = at_b4 + 0.5 * (1.0 - at_b4);
        assert!(
            (f64::from(q6_val) - linear_between_b4_and_b8).abs() > 0.05,
            "steep tempo-split sub-segment must preserve curve shape ({q6_val} vs {linear_between_b4_and_b8})"
        );
    }
}
