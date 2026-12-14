//! Control-side construction of one atomic gain take from delivered sample stamps.
//! Wall-clock pointer events are deliberately not accepted as recording evidence.
use hex_project::{GainTouchContext, GainTouchSpan, GainTouchStep, Project, TrackId};

#[derive(Clone, Copy, Debug)]
pub struct AppliedGain {
    pub sequence: u64,
    pub performance_frame: u64,
    pub content_frame: u64,
    pub loop_pass: u64,
    pub gain: f32,
}
#[derive(Clone, Copy, Debug)]
pub struct GainTakeEnd {
    pub performance_frame: u64,
    pub content_frame: u64,
    pub loop_pass: u64,
}
/// Normalize successful sink receipts into disjoint, half-open loop-pass
/// proposals. The actor applies the entire ordered batch as one history edit.
pub fn finish_take(
    project: &Project,
    track: TrackId,
    expected_epoch: u64,
    context: GainTouchContext,
    events: &[AppliedGain],
    end: GainTakeEnd,
) -> Result<Vec<GainTouchSpan>, &'static str> {
    let owner = project
        .track(track)
        .ok_or("recorded track no longer exists")?;
    if owner.gain_lane().recording_epoch() != expected_epoch
        || context.recording_epoch
            != expected_epoch
                .checked_add(1)
                .ok_or("recording epoch exhausted")?
        || context.sample_rate != project.sample_rate()
    {
        return Err("gain take source or epoch changed");
    }
    if events.is_empty() {
        return Ok(Vec::new());
    }
    if events.len() > hex_project::MAX_GAIN_TOUCH_STEPS_PER_SPAN {
        return Err("gain take exceeds its event bound");
    }
    let first = events[0];
    let loop_region = project
        .loop_region()
        .filter(|region| region.enabled() && first.content_frame < region.end());
    let position = |delta: u64| -> Result<(u64, u64), &'static str> {
        advance(first.content_frame, first.loop_pass, delta, loop_region)
    };
    let mut previous = None;
    let mut explicit_seams = 0;
    for event in events {
        if event.sequence == 0
            || !event.gain.is_finite()
            || !(0.0..=2.0).contains(&event.gain)
            || event.performance_frame < first.performance_frame
            || event.performance_frame >= end.performance_frame
            || previous.is_some_and(|old: AppliedGain| {
                old.sequence >= event.sequence || old.performance_frame >= event.performance_frame
            })
        {
            return Err("gain take events are invalid or unordered");
        }
        if position(event.performance_frame - first.performance_frame)?
            != (event.content_frame, event.loop_pass)
        {
            return Err("gain take transport history is discontinuous");
        }
        if event.loop_pass > first.loop_pass
            && loop_region.is_some_and(|region| event.content_frame == region.start())
        {
            explicit_seams += 1;
        }
        previous = Some(*event);
    }
    if position(end.performance_frame - first.performance_frame)?
        != (end.content_frame, end.loop_pass)
    {
        return Err("gain take release history is discontinuous");
    }
    // Count loop pieces and weighted storage before constructing any span/step vectors.
    let duration = end.performance_frame - first.performance_frame;
    let pieces = if let Some(region) = loop_region {
        if first.content_frame >= region.end() {
            return Err("gain take loop origin is invalid");
        }
        let initial = region.end() - first.content_frame;
        if duration <= initial {
            1
        } else {
            let width = region.end() - region.start();
            1_u64
                .checked_add((duration - initial - 1) / width + 1)
                .ok_or("gain take loop count overflow")?
        }
    } else {
        1
    };
    let pieces = usize::try_from(pieces).map_err(|_| "gain take loop count overflow")?;
    if pieces > hex_project::MAX_GAIN_TOUCH_SPANS_PER_TRACK {
        return Err("gain take exceeds its bounded loop capacity");
    }
    // Strictly ordered, verified clocks admit at most one receipt per
    // later pass start. Every other seam needs a synthetic held value.
    let carry = pieces - 1 - explicit_seams;
    if events
        .len()
        .checked_add(carry)
        .and_then(|n| n.checked_add(pieces * 2))
        .is_none_or(|n| n > hex_project::MAX_GAIN_POINTS_PER_TRACK)
    {
        return Err("gain take exceeds its bounded point capacity");
    }
    let exact_beat = |frame| {
        let beat = project
            .tempo_map()
            .frame_to_beat(frame)
            .map_err(|error| error.0)?;
        if project
            .tempo_map()
            .beat_to_frame(beat)
            .map_err(|error| error.0)?
            != frame
        {
            return Err("gain take sample position cannot be represented exactly");
        }
        Ok(beat)
    };
    let mut spans = Vec::new();
    spans
        .try_reserve_exact(pieces)
        .map_err(|_| "could not reserve gain take spans")?;
    let mut cursor = first.performance_frame;
    let mut event_index = 0;
    let mut held = first.gain;
    for index in 0..pieces {
        let (start_frame, pass) = position(cursor - first.performance_frame)?;
        let until = loop_region.map_or(end.performance_frame - cursor, |region| {
            (region.end() - start_frame).min(end.performance_frame - cursor)
        });
        let finish = cursor
            .checked_add(until)
            .ok_or("gain take frame overflow")?;
        let end_frame = start_frame
            .checked_add(until)
            .ok_or("gain take frame overflow")?;
        while event_index < events.len() && events[event_index].performance_frame <= cursor {
            held = events[event_index].gain;
            event_index += 1;
        }
        let start = exact_beat(start_frame)?;
        let mut steps = Vec::new();
        let remaining =
            events[event_index..].partition_point(|event| event.performance_frame < finish);
        steps
            .try_reserve_exact(remaining + 1)
            .map_err(|_| "could not reserve gain take events")?;
        steps.push(GainTouchStep {
            beat: start,
            gain: held,
            origin_beat: start,
            source_sequence: cursor
                .checked_add(1)
                .ok_or("gain sample identity exhausted")?,
        });
        for event in &events[event_index..event_index + remaining] {
            let beat = exact_beat(start_frame + (event.performance_frame - cursor))?;
            steps.push(GainTouchStep {
                beat,
                gain: event.gain,
                origin_beat: beat,
                source_sequence: event
                    .performance_frame
                    .checked_add(1)
                    .ok_or("gain sample identity exhausted")?,
            });
            held = event.gain;
        }
        event_index += remaining;
        let span = GainTouchSpan {
            source_start: start,
            start,
            end: exact_beat(end_frame)?,
            steps,
            context: GainTouchContext {
                recording_epoch: context
                    .recording_epoch
                    .checked_add(index as u64)
                    .ok_or("recording epoch exhausted")?,
                loop_pass: pass,
                ..context
            },
        };
        span.validate().map_err(|error| error.0)?;
        spans.push(span);
        cursor = finish;
    }
    Ok(spans)
}

/// Normalize successful sink receipts for a Balance or Return Send live touch
/// into a validated, sorted breakpoint list spliced over the existing lane.
/// Existing points outside the recorded span(s) are preserved, and a rejoin
/// breakpoint restores the pre-take lane/static value at the release boundary.
pub fn finish_mixer_take(
    project: &Project,
    track: TrackId,
    target: hex_project::MixerLaneTarget,
    sample_rate: u32,
    events: &[AppliedGain],
    end: GainTakeEnd,
) -> Result<Vec<hex_project::MixerAutomationPoint>, &'static str> {
    use hex_project::{
        AutomationInterpolation, MAX_MIXER_AUTOMATION_POINTS_PER_LANE, MixerAutomationPoint,
        MixerLaneTarget,
    };
    let owner = project
        .track(track)
        .ok_or("recorded track no longer exists")?;
    if sample_rate != project.sample_rate() {
        return Err("mixer take sample rate changed");
    }
    let valid_range = match target {
        MixerLaneTarget::Balance => -1.0_f32..=1.0_f32,
        MixerLaneTarget::Send(return_id) => {
            if !project
                .return_tracks()
                .iter()
                .any(|bus| bus.id() == return_id)
            {
                return Err("recorded send return no longer exists");
            }
            0.0_f32..=2.0_f32
        }
        MixerLaneTarget::Mute => 0.0_f32..=1.0_f32,
    };
    let existing = match target {
        MixerLaneTarget::Balance => owner.balance_lane().points(),
        MixerLaneTarget::Send(return_id) => owner
            .send_lane(return_id)
            .map_or(&[][..], hex_project::MixerAutomationLane::points),
        MixerLaneTarget::Mute => owner.mute_lane().points(),
    };
    let is_mute = target == MixerLaneTarget::Mute;
    let outgoing = if is_mute {
        AutomationInterpolation::Step
    } else {
        AutomationInterpolation::Linear
    };
    let normalize_value = |value: f32| {
        if is_mute {
            if value >= 0.5 { 1.0 } else { 0.0 }
        } else {
            value
        }
    };
    if events.is_empty() {
        return Ok(existing.to_vec());
    }
    if events.len() > MAX_MIXER_AUTOMATION_POINTS_PER_LANE {
        return Err("mixer take exceeds its event bound");
    }
    let first = events[0];
    let loop_region = project
        .loop_region()
        .filter(|region| region.enabled() && first.content_frame < region.end());
    let position = |delta: u64| -> Result<(u64, u64), &'static str> {
        advance(first.content_frame, first.loop_pass, delta, loop_region)
    };
    let mut previous = None;
    for event in events {
        if event.sequence == 0
            || !event.gain.is_finite()
            || !valid_range.contains(&event.gain)
            || event.performance_frame < first.performance_frame
            || event.performance_frame >= end.performance_frame
            || previous.is_some_and(|old: AppliedGain| {
                old.sequence >= event.sequence || old.performance_frame >= event.performance_frame
            })
        {
            return Err("mixer take events are invalid or unordered");
        }
        if position(event.performance_frame - first.performance_frame)?
            != (event.content_frame, event.loop_pass)
        {
            return Err("mixer take transport history is discontinuous");
        }
        previous = Some(*event);
    }
    if position(end.performance_frame - first.performance_frame)?
        != (end.content_frame, end.loop_pass)
    {
        return Err("mixer take release history is discontinuous");
    }
    let duration = end.performance_frame - first.performance_frame;
    let pieces = if let Some(region) = loop_region {
        if first.content_frame >= region.end() {
            return Err("mixer take loop origin is invalid");
        }
        let initial = region.end() - first.content_frame;
        if duration <= initial {
            1
        } else {
            let width = region.end() - region.start();
            1_u64
                .checked_add((duration - initial - 1) / width + 1)
                .ok_or("mixer take loop count overflow")?
        }
    } else {
        1
    };
    let pieces = usize::try_from(pieces).map_err(|_| "mixer take loop count overflow")?;
    if pieces > hex_project::MAX_GAIN_TOUCH_SPANS_PER_TRACK {
        return Err("mixer take exceeds its bounded loop capacity");
    }
    let frame_to_beat = |frame| {
        project
            .tempo_map()
            .frame_to_beat(frame)
            .map_err(|error| error.0)
    };
    let static_base = match target {
        MixerLaneTarget::Balance => owner.balance(),
        MixerLaneTarget::Send(return_id) => owner
            .sends()
            .iter()
            .find(|send| send.return_track() == return_id)
            .map_or(0.0, hex_project::SendLevel::gain),
        MixerLaneTarget::Mute => {
            if owner.muted() {
                1.0
            } else {
                0.0
            }
        }
    };
    let eval_at = |points: &[MixerAutomationPoint], beat: hex_project::BeatTime| -> f32 {
        hex_project::MixerAutomationLane::new(target, points.to_vec())
            .ok()
            .and_then(|lane| lane.value_at(beat))
            .unwrap_or(static_base)
    };
    let mut current = existing.to_vec();
    let mut cursor = first.performance_frame;
    let mut event_index = 0;
    let mut held = first.gain;
    for _ in 0..pieces {
        let (start_frame, _) = position(cursor - first.performance_frame)?;
        let until = loop_region.map_or(end.performance_frame - cursor, |region| {
            (region.end() - start_frame).min(end.performance_frame - cursor)
        });
        let finish = cursor
            .checked_add(until)
            .ok_or("mixer take frame overflow")?;
        let end_frame = start_frame
            .checked_add(until)
            .ok_or("mixer take frame overflow")?;
        while event_index < events.len() && events[event_index].performance_frame <= cursor {
            held = events[event_index].gain;
            event_index += 1;
        }
        let start_beat = frame_to_beat(start_frame)?;
        let end_beat = frame_to_beat(end_frame)?;
        let rejoin_value = eval_at(&current, end_beat);
        let remaining =
            events[event_index..].partition_point(|event| event.performance_frame < finish);
        let mut next_points = Vec::with_capacity(current.len() + remaining + 2);
        for &pt in &current {
            if pt.beat < start_beat {
                next_points.push(pt);
            }
        }
        let mut push_dedup = |beat: hex_project::BeatTime, value: f32| {
            let value = normalize_value(value);
            if let Some(last) = next_points.last_mut()
                && last.beat == beat
            {
                last.value = value;
                last.outgoing = outgoing;
                return;
            }
            next_points.push(MixerAutomationPoint {
                beat,
                value,
                outgoing,
            });
        };
        push_dedup(start_beat, held);
        for event in &events[event_index..event_index + remaining] {
            let beat = frame_to_beat(start_frame + (event.performance_frame - cursor))?;
            push_dedup(beat, event.gain);
            held = event.gain;
        }
        event_index += remaining;
        if end_beat > start_beat {
            push_dedup(end_beat, rejoin_value);
        }
        for &pt in &current {
            if pt.beat > end_beat {
                next_points.push(pt);
            }
        }
        if next_points.len() > MAX_MIXER_AUTOMATION_POINTS_PER_LANE {
            return Err("mixer take exceeds its bounded lane point capacity");
        }
        current = next_points;
        cursor = finish;
    }
    hex_project::MixerAutomationLane::new(target, current.clone()).map_err(|error| error.0)?;
    Ok(current)
}

fn advance(
    frame: u64,
    pass: u64,
    delta: u64,
    region: Option<hex_project::LoopRegion>,
) -> Result<(u64, u64), &'static str> {
    let Some(region) = region else {
        return Ok((
            frame.checked_add(delta).ok_or("gain take frame overflow")?,
            pass,
        ));
    };
    if frame >= region.end() {
        return Err("gain take loop origin is invalid");
    }
    let initial = region.end() - frame;
    if delta < initial {
        return Ok((frame + delta, pass));
    }
    let remaining = delta - initial;
    let width = region.end() - region.start();
    let pass = pass
        .checked_add(1)
        .and_then(|n| n.checked_add(remaining / width))
        .ok_or("gain take loop pass exhausted")?;
    Ok((region.start() + remaining % width, pass))
}

#[cfg(test)]
mod mixer_take_tests {
    use super::*;
    use hex_project::{
        AutomationInterpolation, BeatTime, Command, Created, Editor, MixerAutomationPoint,
        MixerLaneTarget,
    };

    #[test]
    fn finish_mixer_take_splices_balance_and_send_with_rejoin_and_validation() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "mixer".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::ReturnTrack(ret) = editor
            .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                name: "rev".into(),
            }))
            .unwrap()
        else {
            panic!("return")
        };
        editor
            .execute(Command::from(hex_project::TrackCommand::Balance {
                track,
                balance: -0.25,
            }))
            .unwrap();
        let b0 = BeatTime::ZERO;
        let b4 = BeatTime::from_quarters(4).unwrap();
        editor
            .execute(Command::from(
                hex_project::AutomationCommand::SetTrackMixerAutomation {
                    track,
                    target: MixerLaneTarget::Balance,
                    points: vec![
                        MixerAutomationPoint {
                            beat: b0,
                            value: -0.25,
                            outgoing: AutomationInterpolation::Linear,
                        },
                        MixerAutomationPoint {
                            beat: b4,
                            value: 0.75,
                            outgoing: AutomationInterpolation::Linear,
                        },
                    ],
                },
            ))
            .unwrap();
        // Record Balance from 1 beat (24_000 frames at 120 BPM / 48 kHz) to 2 beats (48_000 frames).
        let events = [
            AppliedGain {
                sequence: 1,
                performance_frame: 24_000,
                content_frame: 24_000,
                loop_pass: 0,
                gain: -0.8,
            },
            AppliedGain {
                sequence: 2,
                performance_frame: 36_000,
                content_frame: 36_000,
                loop_pass: 0,
                gain: 0.9,
            },
        ];
        let end = GainTakeEnd {
            performance_frame: 48_000,
            content_frame: 48_000,
            loop_pass: 0,
        };
        let points = finish_mixer_take(
            editor.project(),
            track,
            MixerLaneTarget::Balance,
            48_000,
            &events,
            end,
        )
        .unwrap();
        assert_eq!(points.len(), 5);
        assert_eq!(points[0].beat, b0);
        assert_eq!(points[0].value, -0.25);
        assert_eq!(points[1].value, -0.8);
        assert_eq!(points[2].value, 0.9);
        // Rejoin point at beat 2 restores the pre-take interpolated balance (midpoint of -0.25 and 0.75 = 0.25).
        assert!((points[3].value - 0.25).abs() < 1e-5, "got {:?}", points[3]);
        assert_eq!(points[4].beat, b4);
        assert_eq!(points[4].value, 0.75);

        // Out-of-range Balance rejected.
        let bad = [AppliedGain {
            gain: 1.5,
            ..events[0]
        }];
        assert!(
            finish_mixer_take(
                editor.project(),
                track,
                MixerLaneTarget::Balance,
                48_000,
                &bad,
                end,
            )
            .is_err()
        );

        // Send take within 0..=2 succeeds and rejoins static 0.0 send level.
        let send_events = [AppliedGain {
            sequence: 1,
            performance_frame: 24_000,
            content_frame: 24_000,
            loop_pass: 0,
            gain: 1.25,
        }];
        let send_points = finish_mixer_take(
            editor.project(),
            track,
            MixerLaneTarget::Send(ret),
            48_000,
            &send_events,
            end,
        )
        .unwrap();
        assert_eq!(send_points.len(), 2);
        assert_eq!(send_points[0].value, 1.25);
        assert_eq!(send_points[1].value, 0.0);
    }

    #[test]
    fn finish_take_and_finish_mixer_take_accept_linear_takes_past_enabled_loop_end() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "track".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        editor
            .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
                start: 0,
                end: 48_000,
                enabled: true,
            }))
            .unwrap();

        let events = [
            AppliedGain {
                sequence: 1,
                performance_frame: 96_000,
                content_frame: 96_000,
                loop_pass: 0,
                gain: 0.6,
            },
            AppliedGain {
                sequence: 2,
                performance_frame: 108_000,
                content_frame: 108_000,
                loop_pass: 0,
                gain: 0.8,
            },
        ];
        let end = GainTakeEnd {
            performance_frame: 120_000,
            content_frame: 120_000,
            loop_pass: 0,
        };
        let context = GainTouchContext {
            recording_epoch: 1,
            project_generation: 0,
            canonical_revision: 1,
            audio_revision: 1,
            transport_epoch: 1,
            gesture_epoch: 1,
            gesture_serial: 1,
            sample_rate: 48_000,
            loop_pass: 0,
        };
        let spans = finish_take(editor.project(), track, 0, context, &events, end).unwrap();
        assert_eq!(spans.len(), 1);

        let mixer_events = [AppliedGain {
            gain: -0.4,
            ..events[0]
        }];
        let mixer_points = finish_mixer_take(
            editor.project(),
            track,
            MixerLaneTarget::Balance,
            48_000,
            &mixer_events,
            end,
        )
        .unwrap();
        assert!(!mixer_points.is_empty());
    }

    #[test]
    fn finish_mixer_take_supports_mute_with_step_breakpoints_and_rejoin() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "track".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let events = [
            AppliedGain {
                sequence: 1,
                performance_frame: 24_000,
                content_frame: 24_000,
                loop_pass: 0,
                gain: 1.0,
            },
            AppliedGain {
                sequence: 2,
                performance_frame: 48_000,
                content_frame: 48_000,
                loop_pass: 0,
                gain: 0.0,
            },
            AppliedGain {
                sequence: 3,
                performance_frame: 72_000,
                content_frame: 72_000,
                loop_pass: 0,
                gain: 0.8,
            },
        ];
        let end = GainTakeEnd {
            performance_frame: 96_000,
            content_frame: 96_000,
            loop_pass: 0,
        };
        let mute_points = finish_mixer_take(
            editor.project(),
            track,
            hex_project::MixerLaneTarget::Mute,
            48_000,
            &events,
            end,
        )
        .unwrap();
        assert_eq!(mute_points.len(), 4);
        assert!(
            mute_points
                .iter()
                .all(|pt| pt.outgoing == hex_project::AutomationInterpolation::Step)
        );
        assert_eq!(mute_points[0].value, 1.0);
        assert_eq!(mute_points[1].value, 0.0);
        assert_eq!(mute_points[2].value, 1.0);
        assert_eq!(mute_points[3].value, 0.0);
    }
}
