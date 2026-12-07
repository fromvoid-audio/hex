//! Canonical Arrangement mixer automation lanes for track balance/pan, mute,
//! and return send levels, following the bounded `GainLane` ownership contract.
use crate::{AutomationInterpolation, BeatTime, Created, Invalid, Project, ReturnId, TrackId};

pub const MAX_MIXER_AUTOMATION_POINTS_PER_LANE: usize = 1_024;
pub const MAX_MIXER_AUTOMATION_POINTS: usize = 65_536;

/// Canonical mixer parameter targeted by a track-owned automation lane.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MixerLaneTarget {
    /// Track stereo balance in `-1.0..=1.0`.
    Balance,
    /// Track mute automation in `0.0..=1.0` (`>= 0.5` mutes output).
    Mute,
    /// Track post-fader return send level in `0.0..=2.0`.
    Send(ReturnId),
}

/// One validated breakpoint in a track mixer automation lane.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MixerAutomationPoint {
    pub beat: BeatTime,
    pub value: f32,
    pub outgoing: AutomationInterpolation,
}

/// Canonical ordered breakpoint lane for a single track mixer parameter.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MixerAutomationLane {
    pub(crate) points: Vec<MixerAutomationPoint>,
}

impl MixerAutomationLane {
    pub fn new(
        target: MixerLaneTarget,
        points: Vec<MixerAutomationPoint>,
    ) -> Result<Self, Invalid> {
        validate_mixer_points(target, &points)?;
        Ok(Self { points })
    }

    pub fn points(&self) -> &[MixerAutomationPoint] {
        &self.points
    }

    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    pub fn validate(&self, target: MixerLaneTarget) -> Result<(), Invalid> {
        validate_mixer_points(target, &self.points)
    }

    /// Evaluate a validated mixer lane at canonical Arrangement beat time.
    /// Returns `None` when empty (the static track control owns playback).
    pub fn value_at(&self, beat: BeatTime) -> Option<f32> {
        let first = self.points.first()?;
        let next = self.points.partition_point(|point| point.beat <= beat);
        if next == 0 {
            return Some(first.value);
        }
        let left = &self.points[next - 1];
        if beat == left.beat {
            return Some(left.value);
        }
        let Some(right) = self.points.get(next) else {
            return Some(left.value);
        };
        if left.outgoing == AutomationInterpolation::Step {
            return Some(left.value);
        }
        let span = right.beat.raw().checked_sub(left.beat.raw())?;
        if span == 0 {
            return Some(left.value);
        }
        let elapsed = beat.raw().checked_sub(left.beat.raw())?;
        let fraction = elapsed as f64 / span as f64;
        Some(
            left.outgoing
                .interpolate(f64::from(left.value), f64::from(right.value), fraction)
                as f32,
        )
    }
}

/// Snapshot transport for one track's return-send automation lane.
#[derive(Clone, Debug, PartialEq)]
pub struct SendAutomationSnapshot {
    pub return_track: u64,
    pub points: Vec<MixerAutomationPoint>,
}

/// Snapshot transport for one track's balance, mute, and send automation lanes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TrackMixerAutomationSnapshot {
    pub track: u64,
    pub balance: Vec<MixerAutomationPoint>,
    pub mute: Vec<MixerAutomationPoint>,
    pub sends: Vec<SendAutomationSnapshot>,
}

pub fn validate_mixer_points(
    target: MixerLaneTarget,
    points: &[MixerAutomationPoint],
) -> Result<(), Invalid> {
    if points.len() > MAX_MIXER_AUTOMATION_POINTS_PER_LANE {
        return Err(Invalid("mixer automation lane point limit reached"));
    }
    let (min, max, err) = match target {
        MixerLaneTarget::Balance => (
            -1.0_f32,
            1.0_f32,
            "balance automation value must be finite and within -1..1",
        ),
        MixerLaneTarget::Mute => (
            0.0_f32,
            1.0_f32,
            "mute automation value must be finite and within 0..1",
        ),
        MixerLaneTarget::Send(_) => (
            0.0_f32,
            2.0_f32,
            "send automation value must be finite and within 0..2",
        ),
    };
    for (index, point) in points.iter().enumerate() {
        if !point.value.is_finite() || !(min..=max).contains(&point.value) {
            return Err(Invalid(err));
        }
        if index > 0 && points[index - 1].beat >= point.beat {
            return Err(Invalid("mixer automation beats must strictly increase"));
        }
    }
    Ok(())
}

impl Project {
    pub fn has_mixer_automation(&self) -> bool {
        self.tracks.iter().any(|track| track.has_mixer_automation())
    }

    pub(crate) fn mixer_automation_point_count(&self) -> Result<usize, Invalid> {
        let mut total = 0_usize;
        for track in &self.tracks {
            total = total
                .checked_add(track.balance_lane.points.len())
                .and_then(|n| n.checked_add(track.mute_lane.points.len()))
                .ok_or(Invalid("mixer automation point count overflow"))?;
            for (_, lane) in &track.send_lanes {
                total = total
                    .checked_add(lane.points.len())
                    .ok_or(Invalid("mixer automation point count overflow"))?;
            }
        }
        Ok(total)
    }

    pub(crate) fn set_track_mixer_automation(
        &mut self,
        track: TrackId,
        target: MixerLaneTarget,
        points: Vec<MixerAutomationPoint>,
    ) -> Result<Created, Invalid> {
        validate_mixer_points(target, &points)?;
        if let MixerLaneTarget::Send(return_id) = target
            && !self.returns.iter().any(|bus| bus.id == return_id)
        {
            return Err(Invalid("return track no longer exists"));
        }
        let owner = self.track(track).ok_or(Invalid("track no longer exists"))?;
        let old_len = match target {
            MixerLaneTarget::Balance => owner.balance_lane.points.len(),
            MixerLaneTarget::Mute => owner.mute_lane.points.len(),
            MixerLaneTarget::Send(return_id) => owner
                .send_lane(return_id)
                .map_or(0, |lane| lane.points.len()),
        };
        let total = self
            .mixer_automation_point_count()?
            .saturating_sub(old_len)
            .checked_add(points.len())
            .ok_or(Invalid("mixer automation point count overflow"))?;
        if total > MAX_MIXER_AUTOMATION_POINTS {
            return Err(Invalid("project mixer automation point limit reached"));
        }
        let lane = MixerAutomationLane { points };
        let owner = self.track_mut(track)?;
        match target {
            MixerLaneTarget::Balance => owner.balance_lane = lane,
            MixerLaneTarget::Mute => owner.mute_lane = lane,
            MixerLaneTarget::Send(return_id) => {
                match owner
                    .send_lanes
                    .binary_search_by_key(&return_id, |(id, _)| *id)
                {
                    Ok(index) => {
                        if lane.is_empty() {
                            owner.send_lanes.remove(index);
                        } else {
                            owner.send_lanes[index].1 = lane;
                        }
                    }
                    Err(index) => {
                        if !lane.is_empty() {
                            owner.send_lanes.insert(index, (return_id, lane));
                            if let Err(err) = self.validate_playable_routes() {
                                if let Ok(owner) = self.track_mut(track) {
                                    owner.send_lanes.remove(index);
                                }
                                return Err(err);
                            }
                        }
                    }
                }
            }
        }
        Ok(Created::None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Command, Created, CurveTension, Editor};

    fn q(beats: u64) -> BeatTime {
        BeatTime::from_quarters(beats).unwrap()
    }

    #[test]
    fn curve_tension_validation_and_monotonic_shaping() {
        assert!(CurveTension::from_millis(-1001).is_err());
        assert!(CurveTension::from_millis(1001).is_err());
        assert!(CurveTension::from_f32(f32::NAN).is_err());
        assert!(CurveTension::from_f32(1.5).is_err());

        let linear = CurveTension::LINEAR;
        let convex = CurveTension::from_millis(600).unwrap();
        let concave = CurveTension::from_millis(-600).unwrap();

        assert!((linear.shape(0.5) - 0.5).abs() < 1e-12);
        assert!(convex.shape(0.5) < 0.5);
        assert!(concave.shape(0.5) > 0.5);
        assert_eq!(convex.shape(0.0), 0.0);
        assert_eq!(convex.shape(1.0), 1.0);
        assert_eq!(concave.shape(0.0), 0.0);
        assert_eq!(concave.shape(1.0), 1.0);
        assert_eq!(convex.shape(f64::NAN), 0.0);
        assert_eq!(convex.shape(f64::NEG_INFINITY), 0.0);
        assert_eq!(convex.shape(f64::INFINITY), 1.0);

        // Pure symmetric C-curve invariants across the full tension range:
        // 1. Exact opposite-sign reflection: f(t; -u) == 1 - f(1 - t; u).
        // 2. Exact anti-diagonal self-symmetry: f(1 - f(t; u); u) == 1 - t.
        // 3. Linear midpoint response: f(0.5; u) == 0.5 * (1 - u * MAX_BOW).
        // 4. Strictly monotonic and inflection-free (no S-curves): second
        //    differences keep a single strict sign across the entire interval.
        // 5. Finite endpoint slopes (no vertical cliff at extreme tension).
        for millis in [100_i16, 400, 600, 900, 1_000] {
            let pos = CurveTension::from_millis(millis).unwrap();
            let neg = CurveTension::from_millis(-millis).unwrap();
            let expected_mid = 0.5 * (1.0 - (f64::from(millis) / 1_000.0) * CurveTension::MAX_BOW);
            assert!((pos.shape(0.5) - expected_mid).abs() < 1e-12);
            assert!((neg.shape(0.5) - (1.0 - expected_mid)).abs() < 1e-12);

            let steps = 64;
            let pos_samples: Vec<f64> = (0..=steps)
                .map(|i| pos.shape(i as f64 / steps as f64))
                .collect();
            let neg_samples: Vec<f64> = (0..=steps)
                .map(|i| neg.shape(i as f64 / steps as f64))
                .collect();
            for i in 0..=steps {
                let t = i as f64 / steps as f64;
                let mirror = 1.0 - pos_samples[steps - i];
                assert!(
                    (neg_samples[i] - mirror).abs() < 1e-12,
                    "opposite tension must mirror exactly at t={t}, millis={millis}"
                );
                let anti = pos.shape(1.0 - pos_samples[i]);
                assert!(
                    (anti - (1.0 - t)).abs() < 1e-11,
                    "C-curve must be self-symmetric across anti-diagonal at t={t}, millis={millis}"
                );
            }
            for w in pos_samples.windows(2) {
                assert!(w[1] > w[0], "convex C-curve must be strictly increasing");
            }
            for w in neg_samples.windows(2) {
                assert!(w[1] > w[0], "concave C-curve must be strictly increasing");
            }
            // Constant-sign curvature (zero inflection points -> never an S-curve).
            for w in pos_samples.windows(3) {
                let second_diff = w[2] - 2.0 * w[1] + w[0];
                assert!(
                    second_diff > 0.0,
                    "positive tension must be strictly convex everywhere (no S-curve)"
                );
            }
            for w in neg_samples.windows(3) {
                let second_diff = w[2] - 2.0 * w[1] + w[0];
                assert!(
                    second_diff < 0.0,
                    "negative tension must be strictly concave everywhere (no S-curve)"
                );
            }
            // No vertical cliff at t=0 for extreme concave tension.
            let tiny = neg.shape(0.001);
            assert!(
                tiny < 0.03,
                "concave C-curve must have finite slope at t=0 (got {tiny} at t=0.001)"
            );
        }
    }

    #[test]
    fn mixer_lanes_validate_evaluate_and_undo_redo() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "synth".into(),
            }))
            .unwrap()
        else {
            panic!("expected track");
        };
        let Created::ReturnTrack(ret) = editor
            .execute(Command::from(crate::TrackCommand::AddReturnTrack {
                name: "reverb".into(),
            }))
            .unwrap()
        else {
            panic!("expected return");
        };

        // Invalid values rejected cleanly without mutating state.
        assert!(
            editor
                .execute(Command::from(
                    crate::AutomationCommand::SetTrackMixerAutomation {
                        track,
                        target: MixerLaneTarget::Balance,
                        points: vec![MixerAutomationPoint {
                            beat: q(0),
                            value: 1.5,
                            outgoing: AutomationInterpolation::Linear,
                        }],
                    }
                ))
                .is_err()
        );
        assert!(
            editor
                .execute(Command::from(
                    crate::AutomationCommand::SetTrackMixerAutomation {
                        track,
                        target: MixerLaneTarget::Mute,
                        points: vec![MixerAutomationPoint {
                            beat: q(0),
                            value: -0.1,
                            outgoing: AutomationInterpolation::Step,
                        }],
                    }
                ))
                .is_err()
        );

        let curve = AutomationInterpolation::Curve(CurveTension::from_millis(500).unwrap());
        editor
            .execute(Command::from(
                crate::AutomationCommand::SetTrackMixerAutomation {
                    track,
                    target: MixerLaneTarget::Balance,
                    points: vec![
                        MixerAutomationPoint {
                            beat: q(0),
                            value: -1.0,
                            outgoing: curve,
                        },
                        MixerAutomationPoint {
                            beat: q(4),
                            value: 1.0,
                            outgoing: AutomationInterpolation::Linear,
                        },
                    ],
                },
            ))
            .unwrap();
        editor
            .execute(Command::from(
                crate::AutomationCommand::SetTrackMixerAutomation {
                    track,
                    target: MixerLaneTarget::Mute,
                    points: vec![
                        MixerAutomationPoint {
                            beat: q(0),
                            value: 0.0,
                            outgoing: AutomationInterpolation::Step,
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
        editor
            .execute(Command::from(
                crate::AutomationCommand::SetTrackMixerAutomation {
                    track,
                    target: MixerLaneTarget::Send(ret),
                    points: vec![
                        MixerAutomationPoint {
                            beat: q(0),
                            value: 0.0,
                            outgoing: AutomationInterpolation::Linear,
                        },
                        MixerAutomationPoint {
                            beat: q(4),
                            value: 1.0,
                            outgoing: AutomationInterpolation::Step,
                        },
                    ],
                },
            ))
            .unwrap();

        let t = editor.project().track(track).unwrap();
        // Convex curve from -1 to +1 at midpoint 0.5 must be < 0.0.
        let mid_pan = t.balance_lane().value_at(q(2)).unwrap();
        assert!(mid_pan < 0.0 && mid_pan > -1.0, "mid_pan={mid_pan}");
        assert_eq!(t.mute_lane().value_at(q(1)), Some(0.0));
        assert_eq!(t.mute_lane().value_at(q(2)), Some(1.0));
        assert!((t.send_lane(ret).unwrap().value_at(q(2)).unwrap() - 0.5).abs() < 1e-6);

        // Snapshot round-trip preserves all mixer lanes.
        let restored = Project::from_snapshot(editor.project().snapshot()).unwrap();
        assert_eq!(&restored, editor.project());

        // Undo & Redo preserve send lane cleanly.
        assert!(editor.undo());
        assert!(
            editor
                .project()
                .track(track)
                .unwrap()
                .send_lane(ret)
                .is_none()
        );
        assert!(editor.redo());
        assert!(
            editor
                .project()
                .track(track)
                .unwrap()
                .send_lane(ret)
                .is_some()
        );

        // Removing the return track prunes its send lane.
        editor
            .execute(Command::from(crate::TrackCommand::RemoveReturnTrack(ret)))
            .unwrap();
        assert!(
            editor
                .project()
                .track(track)
                .unwrap()
                .send_lanes()
                .is_empty()
        );
    }

    #[test]
    fn automated_send_lanes_participate_in_routing_cycle_validation() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "t1".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        let Created::ReturnTrack(ret) = editor
            .execute(Command::from(crate::TrackCommand::AddReturnTrack {
                name: "r1".into(),
            }))
            .unwrap()
        else {
            panic!("return");
        };

        let send_points = vec![MixerAutomationPoint {
            beat: q(0),
            value: 0.5,
            outgoing: AutomationInterpolation::Linear,
        }];

        // 1. Return R -> Track T audio feed already exists: adding an automated
        //    Send(R) lane on T must be refused as a routing cycle.
        editor
            .execute(Command::from(crate::RoutingCommand::SetAudioFeed {
                source: crate::RoutingOwner::Return(ret),
                destination: track,
                gain: 1.0,
            }))
            .unwrap();
        let cycle = editor.execute(Command::from(
            crate::AutomationCommand::SetTrackMixerAutomation {
                track,
                target: MixerLaneTarget::Send(ret),
                points: send_points.clone(),
            },
        ));
        assert!(
            cycle.is_err(),
            "adding a Send(R) automation lane when Return R -> Track T exists must fail"
        );
        assert!(
            editor
                .project()
                .track(track)
                .unwrap()
                .send_lane(ret)
                .is_none()
        );

        // 2. Undo Return R -> Track T, add Send(R) automation lane (with static send 0.0),
        //    then attempting Return R -> Track T must also be refused as a routing cycle.
        assert!(editor.undo());
        editor
            .execute(Command::from(
                crate::AutomationCommand::SetTrackMixerAutomation {
                    track,
                    target: MixerLaneTarget::Send(ret),
                    points: send_points,
                },
            ))
            .unwrap();
        assert!(
            editor
                .execute(Command::from(crate::RoutingCommand::SetAudioFeed {
                    source: crate::RoutingOwner::Return(ret),
                    destination: track,
                    gain: 1.0,
                }))
                .is_err(),
            "routing Return R -> Track T when Send(R) automation lane exists must fail"
        );
        // `validate_routing_proposal` must also see the automated send edge.
        let Created::ReturnTrack(ret_b) = editor
            .execute(Command::from(crate::TrackCommand::AddReturnTrack {
                name: "r2".into(),
            }))
            .unwrap()
        else {
            panic!("return b");
        };
        editor
            .execute(Command::from(crate::RoutingCommand::SetAudioFeed {
                source: crate::RoutingOwner::Return(ret_b),
                destination: track,
                gain: 1.0,
            }))
            .unwrap();
        assert!(
            editor
                .project()
                .validate_routing_proposal(&[crate::RoutingEdge {
                    source: crate::RoutingOwner::Return(ret),
                    target: crate::RoutingOwner::Return(ret_b),
                    signal: crate::RoutingSignal::Audio { channels: 2 },
                }])
                .is_err(),
            "validate_routing_proposal must reject Return R -> Return B -> Track T -> Send(R) cycle"
        );
    }
}
