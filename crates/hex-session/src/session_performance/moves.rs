//! Turn control moves made during a take into one phrase of held values.

use super::capture::SessionPerformanceCapture;
use crate::capture_automation::{
    CaptureAutomationBuffer, CaptureAutomationEvent, CaptureAutomationTarget as Target,
    CapturedAutomationPhrase, MAX_PHRASE_EVENTS, mixer_points, set_value,
};
use crate::capture_history::elapsed_frames;
use hex_lattice_contract::DeviceAutomationTarget;
use hex_project::{MixerLaneTarget, Project};
use std::ops::RangeInclusive;

/// Moves closer together than this are one movement, drawn as a line.
const HOLD_GAP_NS: u64 = 200_000_000;

const INVALID: &str = "the recorded control timing is not valid";

/// What `target` is set to, when it has no automation that would play instead.
fn resting_value(project: &Project, target: Target) -> Option<f32> {
    match target {
        Target::TrackGain { track } => {
            let track = project.track(track)?;
            track.gain_envelope().is_empty().then(|| track.gain())
        }
        Target::TrackMixer { track, target } => {
            let track = project.track(track)?;
            if !mixer_points(track, target).is_empty() {
                return None;
            }
            Some(match target {
                MixerLaneTarget::Balance => track.balance(),
                MixerLaneTarget::Mute => f32::from(u8::from(track.muted())),
                MixerLaneTarget::Send(bus) => track
                    .sends()
                    .iter()
                    .find(|send| send.return_track() == bus)
                    .map_or(0.0, |send| send.gain()),
            })
        }
        // A plug-in reports where each of its gestures starts.
        Target::Device {
            target: DeviceAutomationTarget::Vst3 { .. },
            ..
        } => None,
        Target::Device { device, target } => {
            let lane = project.device(device)?.automation_target(target);
            if lane.is_some_and(|lane| !lane.points.is_empty() || !lane.touch.is_empty()) {
                return None;
            }
            set_value(project, device, target)
                .ok()
                .map(|(value, _)| value)
        }
    }
}

/// A take that ends inside a loop pass replaces only the start of the pass
/// before it. Pin the value heard there, so that the rest does not ramp.
fn keep_earlier_pass(events: &mut Vec<CaptureAutomationEvent>) {
    let frame = |event: &CaptureAutomationEvent| event.transport.arrangement_frame;
    let wraps = |events: &[CaptureAutomationEvent]| {
        let mut pairs = events.windows(2);
        pairs.rposition(|pair| frame(&pair[1]) < frame(&pair[0]))
    };
    let (Some(last), Some(tail)) = (events.last(), wraps(events)) else {
        return;
    };
    let Some(seam) = frame(last).checked_add(1) else {
        return;
    };
    let earlier = wraps(&events[..=tail]).map_or(0, |index| index + 1);
    let pass = &events[earlier..=tail];
    let next = pass.partition_point(|event| frame(event) < seam);
    let (Some(left), Some(right)) = (next.checked_sub(1).map(|i| pass[i]), pass.get(next)) else {
        return;
    };
    let mut pinned = left;
    if !left.discrete {
        let part = (seam - frame(&left)) as f64 / (frame(right) - frame(&left)) as f64;
        let change = f64::from(right.value - left.value);
        pinned.value = (f64::from(left.value) + change * part) as f32;
    }
    pinned.transport.arrangement_frame = seam;
    events.insert(earlier + next, pinned);
}

impl SessionPerformanceCapture {
    /// The Arrangement loop, if this take runs into its end.
    fn active_loop(&self) -> Option<(u64, u64)> {
        self.start
            .loop_region
            .filter(|(start, end)| start < end && self.start.content_frame < *end)
    }

    /// Hold the value of `from` up to `until`, which was reached at `time`.
    fn hold(
        &self,
        events: &mut Vec<CaptureAutomationEvent>,
        from: CaptureAutomationEvent,
        until: u64,
        time: u64,
    ) {
        let mut push = |frame| {
            let mut event = from;
            event.timestamp_ns = time;
            event.transport.arrangement_frame = frame;
            events.push(event);
        };
        let start = from.transport.arrangement_frame;
        if let Some((first, end)) = self.active_loop()
            && start < end
        {
            let elapsed = elapsed_frames(
                time.saturating_sub(from.timestamp_ns),
                from.transport.sample_rate,
            );
            let length = i128::from(end - first);
            let extra = i128::try_from(elapsed).unwrap_or(i128::MAX / 2)
                - (i128::from(until) - i128::from(start));
            let mut passes = (extra + length / 2).div_euclid(length);
            if until < start {
                passes = passes.max(1);
            }
            if passes > 0 {
                push(end - 1);
                push(first);
                if passes > 1 {
                    push(end - 1);
                    push(first);
                }
                if until > first {
                    push(until - 1);
                }
                return;
            }
        }
        if until > start + 1 {
            push(until - 1);
        }
    }

    /// The control moves in `window`, times on the clock of `history`, as they
    /// were heard. `before` is the project when the take started. `None` if
    /// nothing moved.
    pub fn moves(
        &self,
        history: &CaptureAutomationBuffer,
        generation: u64,
        window: RangeInclusive<u64>,
        before: &Project,
        project: &Project,
    ) -> Result<Option<CapturedAutomationPhrase>, &'static str> {
        let (start_ns, end_ns) = (*window.start(), *window.end());
        let mut lanes = history.performance_lanes(generation, project, window)?;
        let end = self
            .content_at(self.end.saturating_sub(1))
            .and_then(|frame| frame.checked_add(1))
            .ok_or(INVALID)?;
        let mut total = 0;
        for lane in &mut lanes {
            let moves = std::mem::take(&mut lane.events);
            let mut events = Vec::with_capacity(moves.len() + 8);
            if let Some(&first) = moves.first()
                && let Some(value) = resting_value(before, lane.target)
                && resting_value(project, lane.target).is_some()
            {
                let mut rest = CaptureAutomationEvent {
                    value,
                    timestamp_ns: start_ns,
                    ..first
                };
                rest.transport.arrangement_frame = self.start.content_frame;
                let until = first.transport.arrangement_frame;
                if until > self.start.content_frame || self.active_loop().is_some() {
                    events.push(rest);
                    self.hold(&mut events, rest, until, first.timestamp_ns);
                }
            }
            for (index, &event) in moves.iter().enumerate() {
                events.push(event);
                let (until, time) = match moves.get(index + 1) {
                    Some(next) => (next.transport.arrangement_frame, next.timestamp_ns),
                    None => (end, end_ns),
                };
                let still_moving = until > event.transport.arrangement_frame
                    && time - event.timestamp_ns < HOLD_GAP_NS;
                if index + 1 == moves.len() || !still_moving {
                    self.hold(&mut events, event, until, time);
                }
            }
            keep_earlier_pass(&mut events);
            total += events.len();
            if total > MAX_PHRASE_EVENTS {
                return Err("too many control moves to record");
            }
            lane.events = events;
        }
        let times = || lanes.iter().flat_map(|lane| &lane.events);
        let (Some(earliest), Some(latest)) = (
            times().map(|event| event.timestamp_ns).min(),
            times().map(|event| event.timestamp_ns).max(),
        ) else {
            return Ok(None);
        };
        Ok(Some(CapturedAutomationPhrase {
            playing: true,
            earliest_event_ns: earliest,
            latest_event_ns: latest,
            lanes,
        }))
    }
}
