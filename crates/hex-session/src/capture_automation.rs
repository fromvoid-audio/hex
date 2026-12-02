//! Retrospective Capture Automation buffer and canonical command planner.
//!
//! Continuously retains recent live parameter movements (track gain, balance,
//! mute, return sends, native device parameters, host input/output trims, and
//! VST3 plugin parameters) in a bounded control-side ring buffer while
//! automation recording is off. When the user invokes Capture Automation:
//! - Isolates the most recent jamming phrase (either playing on the Arrangement
//!   timeline, or stopped using a 4-second idle gap mapped onto the Arrangement
//!   cursor at the current project tempo).
//! - Resolves loop-wrap passes on each lane so later passes overwrite earlier
//!   passes on overlapping beat ranges while keeping non-overlapping material.
//! - Thins redundant collinear samples within `hex-project` lane point budgets
//!   (`<= 1,024` points per lane) while preserving endpoints and extrema.
//! - Splices each captured lane cleanly into existing automation (preserving
//!   authored curves outside the jammed range) and re-enables overridden `Base`
//!   device automation lanes so captured curves play back immediately.

use crate::capture_midi::CaptureTransportClock;
use hex_engine::NativeDeviceClass;
use hex_lattice_contract::{DeviceAutomationTarget, HostGain, ParameterKind, ParameterValue};
use hex_project::{
    AutomationInterpolation, AutomationPoint, AutomationReadSelection, AutomationValue, BeatTime,
    Command, DeviceAutomationTouchSpan, DeviceAutomationTouchStep, DeviceId, DeviceUnitClass,
    GainInterpolation, GainPoint, MAX_DEVICE_AUTOMATION_POINTS_PER_LANE,
    MAX_DEVICE_AUTOMATION_TOUCH_STEPS_PER_LANE, MAX_GAIN_POINTS_PER_TRACK,
    MAX_MIXER_AUTOMATION_POINTS_PER_LANE, MixerAutomationPoint, MixerLaneTarget, Project, TrackId,
};
use std::collections::{BTreeMap, VecDeque};

/// Maximum retained raw automation events in the retrospective ring buffer.
pub const MAX_CAPTURE_AUTOMATION_EVENTS: usize = 16_384;

/// Idle gap between consecutive stopped parameter moves that starts a new phrase (4 s).
pub const AUTOMATION_PHRASE_GAP_NS: u64 = 4_000_000_000;

/// Idle gap while playing that separates distinct jamming sessions (12 s).
const PLAYING_PHRASE_GAP_NS: u64 = 12_000_000_000;

/// Default collinear thinning tolerance for continuous automation curves.
const DEFAULT_THIN_EPSILON: f32 = 0.0005;

/// Value-equality tolerance used for boundary guards and discrete deduplication.
const VALUE_EPSILON: f32 = 1e-4;

/// Canonical automation parameter target retained in the retrospective buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CaptureAutomationTarget {
    TrackGain {
        track: TrackId,
    },
    TrackMixer {
        track: TrackId,
        target: MixerLaneTarget,
    },
    Device {
        device: DeviceId,
        target: DeviceAutomationTarget,
    },
}

/// One timestamped live parameter change captured on the control/UI side.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CaptureAutomationEvent {
    pub generation: u64,
    pub target: CaptureAutomationTarget,
    pub timestamp_ns: u64,
    pub transport: CaptureTransportClock,
    /// Value in the target's canonical domain:
    /// - `TrackGain`: linear gain in `0.0..=2.0`
    /// - `TrackMixer(Balance)`: `-1.0..=1.0`
    /// - `TrackMixer(Mute)`: `0.0..=1.0`
    /// - `TrackMixer(Send(_))`: `0.0..=2.0`
    /// - `Device`: normalized `0.0..=1.0`
    pub value: f32,
    /// True for discrete parameters (bool, choice, stepped VST3, mute) so
    /// outgoing segments use `Step` interpolation instead of `Linear`.
    pub discrete: bool,
}

/// Bounded retrospective automation ring buffer owned on the control/UI side.
/// Never accessed by the real-time audio callback.
#[derive(Default)]
pub struct CaptureAutomationBuffer {
    events: VecDeque<CaptureAutomationEvent>,
    consumed_through_ns: Option<u64>,
}

impl CaptureAutomationBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Push one live parameter event, evicting the oldest entry at capacity.
    pub fn push(&mut self, event: CaptureAutomationEvent) {
        if !value_valid(event.target, event.value) || !self.is_unconsumed(&event) {
            return;
        }
        if self.events.len() >= MAX_CAPTURE_AUTOMATION_EVENTS {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }

    pub fn clear(&mut self) {
        self.events.clear();
        self.consumed_through_ns = None;
    }

    pub fn clear_for_generation(&mut self, generation: u64) {
        self.events.retain(|event| event.generation != generation);
        if self.events.is_empty() {
            self.consumed_through_ns = None;
        }
    }

    /// Mark events up to `timestamp_ns` as consumed after a successful capture
    /// so the Capture Automation indicator dims until new movements occur.
    pub fn mark_consumed_through(&mut self, timestamp_ns: u64) {
        let cutoff = self
            .consumed_through_ns
            .map_or(timestamp_ns, |prev| prev.max(timestamp_ns));
        self.consumed_through_ns = Some(cutoff);
        self.events.retain(|e| e.timestamp_ns > cutoff);
    }

    fn is_unconsumed(&self, event: &CaptureAutomationEvent) -> bool {
        self.consumed_through_ns
            .is_none_or(|cutoff| event.timestamp_ns > cutoff)
    }

    /// True when at least one unconsumed, still-valid automation event exists
    /// for `generation`.
    pub fn has_capturable_automation(&self, generation: u64, project: &Project) -> bool {
        self.events
            .iter()
            .rev()
            .any(|event| event.generation == generation && target_eligible(project, event.target))
    }

    /// Extract the latest continuous jamming phrase for `generation`, grouping
    /// all eligible parameter lanes moved within that phrase.
    pub fn extract_latest_phrase(
        &self,
        generation: u64,
        project: &Project,
    ) -> Option<CapturedAutomationPhrase> {
        let mut eligibility = BTreeMap::new();
        let mut eligible = self.events.iter().rev().filter(|event| {
            event.generation == generation
                && *eligibility
                    .entry(event.target)
                    .or_insert_with(|| target_eligible(project, event.target))
        });
        let last = eligible.next()?;
        let playing = last.transport.playing;
        let gap_limit = if playing {
            PLAYING_PHRASE_GAP_NS
        } else {
            AUTOMATION_PHRASE_GAP_NS
        };

        let latest_event_ns = last.timestamp_ns;
        let mut earliest_event_ns = latest_event_ns;
        let mut grouped: BTreeMap<CaptureAutomationTarget, (bool, Vec<CaptureAutomationEvent>)> =
            BTreeMap::new();
        for &event in std::iter::once(last).chain(eligible) {
            if event.transport.playing != playing
                || earliest_event_ns.saturating_sub(event.timestamp_ns) > gap_limit
            {
                break;
            }
            earliest_event_ns = event.timestamp_ns;
            let entry = grouped
                .entry(event.target)
                .or_insert_with(|| (event.discrete, Vec::new()));
            entry.0 |= event.discrete;
            entry.1.push(event);
        }

        let lanes = grouped
            .into_iter()
            .map(|(target, (discrete, mut events))| {
                events.reverse();
                CapturedAutomationLane {
                    target,
                    discrete,
                    events,
                }
            })
            .collect();

        Some(CapturedAutomationPhrase {
            playing,
            earliest_event_ns,
            latest_event_ns,
            lanes,
        })
    }
}

/// Extracted phrase of one or more parameter lanes ready to map onto beats.
#[derive(Clone, Debug, PartialEq)]
pub struct CapturedAutomationPhrase {
    pub playing: bool,
    pub earliest_event_ns: u64,
    pub latest_event_ns: u64,
    pub lanes: Vec<CapturedAutomationLane>,
}

/// Raw chronological events for one automation lane within a captured phrase.
#[derive(Clone, Debug, PartialEq)]
pub struct CapturedAutomationLane {
    pub target: CaptureAutomationTarget,
    pub discrete: bool,
    pub events: Vec<CaptureAutomationEvent>,
}

/// Canonical command plan produced by [`build_capture_automation`].
#[derive(Clone, Debug)]
pub struct CaptureAutomationPlan {
    pub commands: Vec<Command>,
    pub captured_targets: Vec<CaptureAutomationTarget>,
    pub lane_count: usize,
    pub point_count: usize,
    pub start_beat: BeatTime,
    pub end_beat: BeatTime,
}

/// Convert a native or host device `ParameterValue` into canonical normalized
/// `0.0..=1.0` automation space alongside whether the parameter is discrete.
pub fn normalize_device_parameter_value(
    project: &Project,
    device: DeviceId,
    target: DeviceAutomationTarget,
    value: ParameterValue,
) -> Option<(f32, bool)> {
    if !hex_engine::project_device_automation_target_supported(project, device, target) {
        return None;
    }
    let location = project.device_location(device)?;
    match target {
        DeviceAutomationTarget::Vst3 { .. } => None,
        DeviceAutomationTarget::HostInputGain | DeviceAutomationTarget::HostOutputGain => {
            let ParameterValue::Float(db) = value else {
                return None;
            };
            let normalized = HostGain::from_db(db).ok()?.normalized();
            Some((normalized, false))
        }
        DeviceAutomationTarget::Parameter(parameter) => {
            let class = match location.class {
                DeviceUnitClass::MidiProcessor => NativeDeviceClass::MidiProcessor,
                DeviceUnitClass::Instrument => NativeDeviceClass::Instrument,
                DeviceUnitClass::Effect => NativeDeviceClass::Effect,
            };
            let view =
                hex_engine::native_device_view_for_class(class, location.device.state()).ok()?;
            let entry = view
                .parameters
                .iter()
                .find(|entry| entry.descriptor.id == parameter)?;
            let semantics = entry.semantics?;
            let normalized = semantics
                .normalization
                .normalize(entry.descriptor, value)
                .ok()?;
            let discrete = matches!(
                entry.descriptor.kind,
                ParameterKind::Bool | ParameterKind::Choice { .. }
            );
            Some((normalized, discrete))
        }
    }
}

/// Build canonical Arrangement automation commands for a captured phrase.
pub fn build_capture_automation(
    project: &Project,
    phrase: &CapturedAutomationPhrase,
    cursor_frame: u64,
) -> Result<CaptureAutomationPlan, &'static str> {
    if phrase.lanes.is_empty() {
        return Err("no automation movements to capture");
    }

    let anchor_beat = if phrase.playing {
        BeatTime::ZERO
    } else {
        project
            .tempo_map()
            .frame_to_beat(cursor_frame)
            .map_err(|_| CAPTURE_TIME_ERROR)?
    };
    let stopped_bpm = project.tempo_map().tempo_at(anchor_beat).micro_bpm() as f64 / 1_000_000.0;

    let mut commands = Vec::new();
    let mut captured_targets = Vec::new();
    let mut total_points = 0usize;
    let mut min_beat: Option<BeatTime> = None;
    let mut max_beat: Option<BeatTime> = None;

    for lane in &phrase.lanes {
        if !target_eligible(project, lane.target) {
            continue;
        }
        let samples = map_lane_events_to_samples(
            project,
            phrase.playing,
            phrase.earliest_event_ns,
            anchor_beat,
            stopped_bpm,
            &lane.events,
        )?;
        if samples.is_empty() {
            continue;
        }
        let lane_start = samples[0].0;
        let lane_end = samples[samples.len() - 1].0;
        min_beat = Some(min_beat.map_or(lane_start, |b| b.min(lane_start)));
        max_beat = Some(max_beat.map_or(lane_end, |b| b.max(lane_end)));

        match lane.target {
            CaptureAutomationTarget::TrackGain { track } => {
                let Some(owner) = project.track(track) else {
                    continue;
                };
                if !owner.gain_lane().spans().is_empty() {
                    return Err(
                        "clear recorded gain touch spans before capturing track gain automation",
                    );
                }
                let points =
                    build_spliced_gain_envelope(owner.gain_envelope(), &samples, lane.discrete)?;
                total_points += captured_count(&points, lane_start, lane_end, |p| p.beat);
                commands.push(Command::ReplaceTrackGainEnvelope { track, points });
                captured_targets.push(lane.target);
            }
            CaptureAutomationTarget::TrackMixer { track, target } => {
                let Some(owner) = project.track(track) else {
                    continue;
                };
                let existing = match target {
                    MixerLaneTarget::Balance => owner.balance_lane().points(),
                    MixerLaneTarget::Mute => owner.mute_lane().points(),
                    MixerLaneTarget::Send(return_id) => owner
                        .send_lane(return_id)
                        .map_or(&[][..], |lane| lane.points()),
                };
                let discrete = lane.discrete || matches!(target, MixerLaneTarget::Mute);
                let points = build_spliced_mixer_envelope(existing, &samples, discrete)?;
                total_points += captured_count(&points, lane_start, lane_end, |p| p.beat);
                commands.push(Command::SetTrackMixerAutomation {
                    track,
                    target,
                    points,
                });
                captured_targets.push(lane.target);
            }
            CaptureAutomationTarget::Device { device, target } => {
                let Some(owner) = project.device(device) else {
                    continue;
                };
                let existing_lane = owner.automation_target(target);
                if let Some(existing) = existing_lane
                    && !existing.touch.is_empty()
                {
                    let vst3_class = owner
                        .automation_target_class(target)
                        .map_err(|error| error.0)?;
                    let span = build_device_touch_span(&samples)?;
                    total_points = total_points.saturating_add(span.steps.len());
                    commands.push(Command::SpliceDeviceAutomationTouch {
                        device,
                        target,
                        vst3_class,
                        spans: vec![span],
                    });
                    captured_targets.push(lane.target);
                } else {
                    let existing_points = existing_lane.map_or(&[][..], |l| l.points.as_slice());
                    let points =
                        build_spliced_device_envelope(existing_points, &samples, lane.discrete)?;
                    total_points += captured_count(&points, lane_start, lane_end, |p| p.beat);
                    commands.push(Command::ReplaceDeviceAutomationTarget {
                        device,
                        target,
                        points,
                    });
                    if existing_lane.is_some_and(|l| !l.is_reading()) {
                        commands.push(Command::SetDeviceAutomationReadSelection {
                            device,
                            target,
                            selection: AutomationReadSelection::Authored,
                        });
                    }
                    captured_targets.push(lane.target);
                }
            }
        }
    }

    if commands.is_empty() {
        return Err("no eligible automation movements to capture");
    }

    Ok(CaptureAutomationPlan {
        lane_count: captured_targets.len(),
        commands,
        captured_targets,
        point_count: total_points,
        start_beat: min_beat.unwrap_or(anchor_beat),
        end_beat: max_beat.unwrap_or(anchor_beat),
    })
}

const CAPTURE_TIME_ERROR: &str = "automation capture exceeds the project timeline";

fn captured_count<T>(
    points: &[T],
    start: BeatTime,
    end: BeatTime,
    beat: impl Fn(&T) -> BeatTime,
) -> usize {
    points.partition_point(|p| beat(p) <= end) - points.partition_point(|p| beat(p) < start)
}

fn value_valid(target: CaptureAutomationTarget, value: f32) -> bool {
    if !value.is_finite() {
        return false;
    }
    match target {
        CaptureAutomationTarget::TrackGain { .. }
        | CaptureAutomationTarget::TrackMixer {
            target: MixerLaneTarget::Send(_),
            ..
        } => (0.0..=2.0).contains(&value),
        CaptureAutomationTarget::TrackMixer {
            target: MixerLaneTarget::Balance,
            ..
        } => (-1.0..=1.0).contains(&value),
        CaptureAutomationTarget::TrackMixer {
            target: MixerLaneTarget::Mute,
            ..
        }
        | CaptureAutomationTarget::Device { .. } => (0.0..=1.0).contains(&value),
    }
}

fn target_eligible(project: &Project, target: CaptureAutomationTarget) -> bool {
    match target {
        CaptureAutomationTarget::TrackGain { track } => project.track(track).is_some(),
        CaptureAutomationTarget::TrackMixer { track, target } => {
            if project.track(track).is_none() {
                return false;
            }
            match target {
                MixerLaneTarget::Balance | MixerLaneTarget::Mute => true,
                MixerLaneTarget::Send(return_id) => project
                    .return_tracks()
                    .iter()
                    .any(|bus| bus.id() == return_id),
            }
        }
        CaptureAutomationTarget::Device { device, target } => match target {
            DeviceAutomationTarget::Vst3 { .. } => project.device(device).is_some_and(|entry| {
                entry
                    .automation_target_class(target)
                    .ok()
                    .flatten()
                    .is_some()
            }),
            DeviceAutomationTarget::HostInputGain
            | DeviceAutomationTarget::HostOutputGain
            | DeviceAutomationTarget::Parameter(_) => {
                hex_engine::project_device_automation_target_supported(project, device, target)
            }
        },
    }
}

/// Convert chronological lane events into a strictly beat-ordered `(BeatTime, f32)`
/// curve, splitting on loop wraps so later passes cleanly overwrite earlier passes
/// over overlapping beat spans.
fn map_lane_events_to_samples(
    project: &Project,
    playing: bool,
    phrase_start_ns: u64,
    anchor_beat: BeatTime,
    stopped_bpm: f64,
    events: &[CaptureAutomationEvent],
) -> Result<Vec<(BeatTime, f32)>, &'static str> {
    let mut passes: Vec<Vec<(BeatTime, f32)>> = Vec::new();
    let mut current: Vec<(BeatTime, f32)> = Vec::new();

    for &event in events {
        let beat = if playing {
            project
                .tempo_map()
                .frame_to_beat(event.transport.arrangement_frame)
                .map_err(|_| CAPTURE_TIME_ERROR)?
        } else {
            let delta_sec = event.timestamp_ns.saturating_sub(phrase_start_ns) as f64 / 1e9;
            let delta_quarters = delta_sec * (stopped_bpm / 60.0);
            let delta_raw = (delta_quarters * BeatTime::ONE.raw() as f64).round();
            if delta_raw >= u64::MAX as f64 {
                return Err(CAPTURE_TIME_ERROR);
            }
            let raw = anchor_beat
                .raw()
                .checked_add(delta_raw as u64)
                .ok_or(CAPTURE_TIME_ERROR)?;
            BeatTime::from_raw(raw)
        };

        if let Some(&(prev_beat, _)) = current.last() {
            if beat < prev_beat {
                // Loop wrap: finalize previous pass and start a new pass.
                passes.push(std::mem::take(&mut current));
            } else if beat == prev_beat {
                // Same exact beat tick: keep the latest value.
                if let Some(last) = current.last_mut() {
                    last.1 = event.value;
                }
                continue;
            }
        }
        current.push((beat, event.value));
    }
    if !current.is_empty() {
        passes.push(current);
    }

    Ok(merge_passes(passes))
}

fn merge_passes(passes: Vec<Vec<(BeatTime, f32)>>) -> Vec<(BeatTime, f32)> {
    let mut passes = passes.into_iter();
    let first = passes.next().unwrap_or_default();
    if passes.len() == 0 {
        return first;
    }
    // Only erase the ticks covered by a later pass. Each inserted tick
    // can be erased at most once, bounding total work to O(n log n).
    let mut merged: BTreeMap<_, _> = first.into_iter().collect();
    for pass in passes {
        let start = pass[0].0;
        let end = pass[pass.len() - 1].0;
        while let Some((&beat, _)) = merged.range(start..=end).next() {
            merged.remove(&beat);
        }
        merged.extend(pass);
    }
    merged.into_iter().collect()
}

/// Thin a strictly beat-ordered curve using collinear Ramer-Douglas-Peucker
/// reduction (or transition-only deduplication for discrete lanes) so it stays
/// well within `max_points` while preserving endpoints and local extrema.
fn thin_samples(
    samples: &[(BeatTime, f32)],
    discrete: bool,
    max_points: usize,
) -> Vec<(BeatTime, f32)> {
    if samples.len() <= 2 || max_points <= 2 {
        if samples.len() <= max_points {
            return samples.to_vec();
        }
        return vec![samples[0], samples[samples.len() - 1]];
    }

    if discrete {
        let mut collapsed = Vec::with_capacity(samples.len());
        collapsed.push(samples[0]);
        for &(beat, value) in &samples[1..samples.len() - 1] {
            if collapsed
                .last()
                .is_none_or(|&(_, prev)| (prev - value).abs() > VALUE_EPSILON)
            {
                collapsed.push((beat, value));
            }
        }
        let last = samples[samples.len() - 1];
        collapsed.push(last);
        if collapsed.len() <= max_points {
            return collapsed;
        }
        return uniform_downsample(&collapsed, max_points);
    }

    if let Some(reduced) = rdp_thin(samples, max_points) {
        return reduced;
    }
    if samples.len() <= max_points {
        return samples.to_vec();
    }
    // Preserve the range of each consecutive bucket in chronological order.
    // Repeatedly relaxing RDP tolerance can flatten oscillation to a single ramp.
    let interior = &samples[1..samples.len() - 1];
    let buckets = (max_points - 2) / 2;
    let mut out = Vec::with_capacity(max_points);
    out.push(samples[0]);
    if buckets == 0 {
        // One interior point: retain the largest deviation from the endpoint line.
        let (start, first) = samples[0];
        let (end, last) = samples[samples.len() - 1];
        let deviation = |p: &(BeatTime, f32)| {
            let t = (p.0.raw() - start.raw()) as f64 / (end.raw() - start.raw()) as f64;
            (f64::from(p.1 - first) - t * f64::from(last - first)).abs()
        };
        if let Some(point) = interior
            .iter()
            .max_by(|a, b| deviation(a).total_cmp(&deviation(b)))
        {
            out.push(*point);
        }
    } else {
        for bucket in interior.chunks(interior.len().div_ceil(buckets)) {
            let (mut low, mut high) = (0, 0);
            for (i, &(_, v)) in bucket.iter().enumerate() {
                if v < bucket[low].1 {
                    low = i;
                }
                if v > bucket[high].1 {
                    high = i;
                }
            }
            out.push(bucket[low.min(high)]);
            if low != high {
                out.push(bucket[low.max(high)]);
            }
        }
    }
    out.push(samples[samples.len() - 1]);
    out
}

fn rdp_thin(points: &[(BeatTime, f32)], max_points: usize) -> Option<Vec<(BeatTime, f32)>> {
    // A balanced subdivision takes about log2(n) passes. Cap skewed splits.
    let mut visits = points.len() * 16;
    let mut remaining = max_points - 2;
    let mut keep = vec![false; points.len()];
    keep[0] = true;
    keep[points.len() - 1] = true;
    let mut stack = vec![(0_usize, points.len() - 1)];

    while let Some((start, end)) = stack.pop() {
        if end <= start + 1 {
            continue;
        }
        visits = visits.checked_sub(end - start - 1)?;
        let (b0, v0) = points[start];
        let (b1, v1) = points[end];
        let span = b1.raw().saturating_sub(b0.raw()) as f64;
        let mut best_idx = None;
        let mut best_err = 0.0_f64;

        for (idx, &(b, v)) in points.iter().enumerate().take(end).skip(start + 1) {
            let expected = if span == 0.0 {
                f64::from(v0)
            } else {
                let t = b.raw().saturating_sub(b0.raw()) as f64 / span;
                f64::from(v0) + (f64::from(v1) - f64::from(v0)) * t
            };
            let err = (f64::from(v) - expected).abs();
            if err > best_err {
                best_err = err;
                best_idx = Some(idx);
            }
        }
        if best_err > f64::from(DEFAULT_THIN_EPSILON)
            && let Some(split) = best_idx
        {
            remaining = remaining.checked_sub(1)?;
            keep[split] = true;
            stack.push((start, split));
            stack.push((split, end));
        }
    }

    Some(
        points
            .iter()
            .enumerate()
            .filter_map(|(idx, &pt)| keep[idx].then_some(pt))
            .collect(),
    )
}

fn uniform_downsample(points: &[(BeatTime, f32)], max_points: usize) -> Vec<(BeatTime, f32)> {
    if points.len() <= max_points {
        return points.to_vec();
    }
    if max_points <= 2 {
        return vec![points[0], points[points.len() - 1]];
    }
    let mut out = Vec::with_capacity(max_points);
    let last_idx = points.len() - 1;
    let interior = max_points - 1;
    out.push(points[0]);
    for step in 1..interior {
        let idx = (step * last_idx) / interior;
        if out.last().is_none_or(|&(b, _)| b < points[idx].0) {
            out.push(points[idx]);
        }
    }
    if out.last().is_none_or(|&(b, _)| b < points[last_idx].0) {
        out.push(points[last_idx]);
    }
    out
}

fn eval_gain_envelope(points: &[GainPoint], beat: BeatTime) -> Option<f32> {
    let first = points.first()?;
    let next = points.partition_point(|point| point.beat <= beat);
    if next == 0 {
        return Some(first.incoming_gain.unwrap_or(first.gain));
    }
    let left = &points[next - 1];
    if beat == left.beat {
        return Some(left.gain);
    }
    let Some(right) = points.get(next) else {
        return Some(left.gain);
    };
    if left.outgoing == GainInterpolation::Step {
        return Some(left.gain);
    }
    let span = right.beat.raw().checked_sub(left.beat.raw())?;
    if span == 0 {
        return Some(left.gain);
    }
    let elapsed = beat.raw().checked_sub(left.beat.raw())?;
    let t = elapsed as f64 / span as f64;
    let end_gain = right.incoming_gain.unwrap_or(right.gain);
    Some((f64::from(left.gain) + (f64::from(end_gain) - f64::from(left.gain)) * t) as f32)
}

fn eval_mixer_envelope(points: &[MixerAutomationPoint], beat: BeatTime) -> Option<f32> {
    let first = points.first()?;
    let next = points.partition_point(|point| point.beat <= beat);
    if next == 0 {
        return Some(first.value);
    }
    let left = &points[next - 1];
    if beat == left.beat {
        return Some(left.value);
    }
    let Some(right) = points.get(next) else {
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
    let t = elapsed as f64 / span as f64;
    Some(
        left.outgoing
            .interpolate(f64::from(left.value), f64::from(right.value), t) as f32,
    )
}

fn eval_device_envelope(points: &[AutomationPoint], beat: BeatTime) -> Option<f32> {
    let first = points.first()?;
    let next = points.partition_point(|point| point.beat <= beat);
    if next == 0 {
        return Some(first.value.get());
    }
    let left = &points[next - 1];
    if beat == left.beat {
        return Some(left.value.get());
    }
    let Some(right) = points.get(next) else {
        return Some(left.value.get());
    };
    if left.outgoing == AutomationInterpolation::Step {
        return Some(left.value.get());
    }
    let span = right.beat.raw().checked_sub(left.beat.raw())?;
    if span == 0 {
        return Some(left.value.get());
    }
    let elapsed = beat.raw().checked_sub(left.beat.raw())?;
    let t = elapsed as f64 / span as f64;
    Some(
        left.outgoing
            .interpolate(f64::from(left.value.get()), f64::from(right.value.get()), t)
            as f32,
    )
}

fn build_spliced_gain_envelope(
    existing: &[GainPoint],
    samples: &[(BeatTime, f32)],
    discrete: bool,
) -> Result<Vec<GainPoint>, &'static str> {
    let span_start = samples[0].0;
    let span_end = samples[samples.len() - 1].0;
    let prefix: Vec<GainPoint> = existing
        .iter()
        .copied()
        .filter(|p| p.beat < span_start)
        .collect();
    let suffix: Vec<GainPoint> = existing
        .iter()
        .copied()
        .filter(|p| p.beat > span_end)
        .collect();

    let right_guard = span_end
        .raw()
        .checked_add(1)
        .map(BeatTime::from_raw)
        .filter(|beat| suffix.first().is_none_or(|next| next.beat > *beat))
        .and_then(|beat| {
            Some(GainPoint {
                beat,
                gain: eval_gain_envelope(existing, beat)?,
                incoming_gain: None,
                outgoing: existing
                    .iter()
                    .rev()
                    .find(|p| p.beat <= span_end)
                    .map_or(GainInterpolation::Step, |p| p.outgoing),
            })
        });
    let reserved = prefix.len() + suffix.len() + usize::from(right_guard.is_some());
    if reserved + samples.len().min(2) > MAX_GAIN_POINTS_PER_TRACK {
        return Err("track gain automation point limit reached");
    }
    let budget = MAX_GAIN_POINTS_PER_TRACK - reserved;
    let thinned = thin_samples(samples, discrete, budget);

    let incoming_at_start = existing
        .get(prefix.len())
        .filter(|p| p.beat == span_start)
        .and_then(|p| p.incoming_gain)
        .or_else(|| eval_gain_envelope(existing, span_start))
        .filter(|&prev| prev != thinned[0].1);

    let interp = if discrete {
        GainInterpolation::Step
    } else {
        GainInterpolation::Linear
    };

    let mut out = Vec::with_capacity(prefix.len() + thinned.len() + suffix.len() + 1);
    out.extend(prefix);
    for (idx, &(beat, gain)) in thinned.iter().enumerate() {
        out.push(GainPoint {
            incoming_gain: if idx == 0 { incoming_at_start } else { None },
            beat,
            gain: gain.clamp(0.0, 2.0),
            outgoing: interp,
        });
    }
    out.extend(right_guard);
    out.extend(suffix);
    Ok(out)
}

fn build_spliced_mixer_envelope(
    existing: &[MixerAutomationPoint],
    samples: &[(BeatTime, f32)],
    discrete: bool,
) -> Result<Vec<MixerAutomationPoint>, &'static str> {
    let span_start = samples[0].0;
    let span_end = samples[samples.len() - 1].0;
    let prefix: Vec<MixerAutomationPoint> = existing
        .iter()
        .copied()
        .filter(|p| p.beat < span_start)
        .collect();
    let suffix: Vec<MixerAutomationPoint> = existing
        .iter()
        .copied()
        .filter(|p| p.beat > span_end)
        .collect();

    let guard = |beat, outgoing| {
        let value = eval_mixer_envelope(existing, beat)?;
        Some(MixerAutomationPoint {
            beat,
            value,
            outgoing,
        })
    };
    let left_guard = span_start
        .raw()
        .checked_sub(1)
        .map(BeatTime::from_raw)
        .filter(|beat| prefix.last().is_none_or(|prev| prev.beat < *beat))
        .and_then(|beat| guard(beat, AutomationInterpolation::Step));
    let previous = existing.iter().rev().find(|p| p.beat <= span_end);
    let outgoing = previous.map_or(AutomationInterpolation::Step, |p| p.outgoing);
    // A truncated power curve cannot be represented by reusing its tension.
    if outgoing.curve_tension_millis() != 0
        && !suffix.is_empty()
        && previous.is_some_and(|p| p.beat < span_end && p.value != suffix[0].value)
    {
        return Err("end capture at a curve breakpoint to preserve the existing automation");
    }
    let right_guard = span_end
        .raw()
        .checked_add(1)
        .map(BeatTime::from_raw)
        .filter(|beat| suffix.first().is_none_or(|next| next.beat > *beat))
        .and_then(|beat| guard(beat, outgoing));

    let reserved = prefix.len()
        + suffix.len()
        + usize::from(left_guard.is_some())
        + usize::from(right_guard.is_some());
    if reserved + samples.len().min(2) > MAX_MIXER_AUTOMATION_POINTS_PER_LANE {
        return Err("mixer automation lane point limit reached");
    }
    let budget = MAX_MIXER_AUTOMATION_POINTS_PER_LANE - reserved;
    let thinned = thin_samples(samples, discrete, budget);
    let interp = if discrete {
        AutomationInterpolation::Step
    } else {
        AutomationInterpolation::Linear
    };

    let mut out = Vec::with_capacity(reserved + thinned.len());
    out.extend(prefix);
    if let Some(guard) = left_guard {
        out.push(guard);
    }
    for &(beat, value) in &thinned {
        out.push(MixerAutomationPoint {
            beat,
            value,
            outgoing: interp,
        });
    }
    if let Some(guard) = right_guard {
        out.push(guard);
    }
    out.extend(suffix);
    Ok(out)
}

fn build_spliced_device_envelope(
    existing: &[AutomationPoint],
    samples: &[(BeatTime, f32)],
    discrete: bool,
) -> Result<Vec<AutomationPoint>, &'static str> {
    let span_start = samples[0].0;
    let span_end = samples[samples.len() - 1].0;
    let prefix: Vec<AutomationPoint> = existing
        .iter()
        .copied()
        .filter(|p| p.beat < span_start)
        .collect();
    let suffix: Vec<AutomationPoint> = existing
        .iter()
        .copied()
        .filter(|p| p.beat > span_end)
        .collect();

    let guard = |beat, outgoing| {
        let value = eval_device_envelope(existing, beat)?;
        Some(AutomationPoint {
            beat,
            value: AutomationValue::new(value).ok()?,
            outgoing,
        })
    };
    let left_guard = span_start
        .raw()
        .checked_sub(1)
        .map(BeatTime::from_raw)
        .filter(|beat| prefix.last().is_none_or(|prev| prev.beat < *beat))
        .and_then(|beat| guard(beat, AutomationInterpolation::Step));
    let previous = existing.iter().rev().find(|p| p.beat <= span_end);
    let outgoing = previous.map_or(AutomationInterpolation::Step, |p| p.outgoing);
    // A truncated power curve cannot be represented by reusing its tension.
    if outgoing.curve_tension_millis() != 0
        && !suffix.is_empty()
        && previous.is_some_and(|p| p.beat < span_end && p.value != suffix[0].value)
    {
        return Err("end capture at a curve breakpoint to preserve the existing automation");
    }
    let right_guard = span_end
        .raw()
        .checked_add(1)
        .map(BeatTime::from_raw)
        .filter(|beat| suffix.first().is_none_or(|next| next.beat > *beat))
        .and_then(|beat| guard(beat, outgoing));

    let reserved = prefix.len()
        + suffix.len()
        + usize::from(left_guard.is_some())
        + usize::from(right_guard.is_some());
    if reserved + samples.len().min(2) > MAX_DEVICE_AUTOMATION_POINTS_PER_LANE {
        return Err("device automation lane point limit reached");
    }
    let budget = MAX_DEVICE_AUTOMATION_POINTS_PER_LANE - reserved;
    let thinned = thin_samples(samples, discrete, budget);
    let interp = if discrete {
        AutomationInterpolation::Step
    } else {
        AutomationInterpolation::Linear
    };

    let mut out = Vec::with_capacity(reserved + thinned.len());
    out.extend(prefix);
    if let Some(guard) = left_guard {
        out.push(guard);
    }
    for &(beat, raw_value) in &thinned {
        let value = AutomationValue::new(raw_value.clamp(0.0, 1.0)).map_err(|error| error.0)?;
        out.push(AutomationPoint {
            beat,
            value,
            outgoing: interp,
        });
    }
    if let Some(guard) = right_guard {
        out.push(guard);
    }
    out.extend(suffix);
    Ok(out)
}

fn build_device_touch_span(
    samples: &[(BeatTime, f32)],
) -> Result<DeviceAutomationTouchSpan, &'static str> {
    let thinned = thin_samples(
        samples,
        false,
        MAX_DEVICE_AUTOMATION_TOUCH_STEPS_PER_LANE.min(MAX_DEVICE_AUTOMATION_POINTS_PER_LANE),
    );
    let start = thinned[0].0;
    let last_beat = thinned[thinned.len() - 1].0;
    let end_raw = last_beat
        .raw()
        .checked_add(1)
        .ok_or("automation beat overflow")?;
    let end = BeatTime::from_raw(end_raw);
    let mut steps = Vec::with_capacity(thinned.len());
    for &(beat, raw_value) in &thinned {
        let value = AutomationValue::new(raw_value.clamp(0.0, 1.0)).map_err(|error| error.0)?;
        steps.push(DeviceAutomationTouchStep { beat, value });
    }
    Ok(DeviceAutomationTouchSpan { start, end, steps })
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_lattice_contract::{DeviceTypeId, ParameterId};
    use hex_project::{Created, Editor};

    fn make_project_with_utility_and_return() -> (Editor, TrackId, DeviceId, hex_project::ReturnId)
    {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 64).unwrap();
        let Created::Track(track) = editor
            .execute(Command::AddTrack {
                name: "lead".into(),
            })
            .unwrap()
        else {
            panic!("expected track");
        };
        let Created::ReturnTrack(ret) = editor
            .execute(Command::AddReturnTrack {
                name: "reverb".into(),
            })
            .unwrap()
        else {
            panic!("expected return track");
        };
        let utility = hex_engine::default_native_device_state_for_class(
            NativeDeviceClass::Effect,
            DeviceTypeId::from_static("hex.utility"),
        )
        .unwrap();
        let Created::Device(device) = editor
            .execute(Command::InsertDevice {
                track,
                before: None,
                state: utility,
            })
            .unwrap()
        else {
            panic!("expected utility device");
        };
        (editor, track, device, ret)
    }

    fn playing_clock(frame: u64) -> CaptureTransportClock {
        CaptureTransportClock {
            playing: true,
            arrangement_frame: frame,
            sample_rate: 48_000,
        }
    }

    fn stopped_clock(frame: u64) -> CaptureTransportClock {
        CaptureTransportClock {
            playing: false,
            arrangement_frame: frame,
            sample_rate: 48_000,
        }
    }

    #[test]
    fn late_events_cannot_evict_movements_received_during_capture() {
        let (editor, track, _, _) = make_project_with_utility_and_return();
        let mut buf = CaptureAutomationBuffer::new();
        let event = |timestamp_ns| CaptureAutomationEvent {
            generation: 1,
            target: CaptureAutomationTarget::TrackGain { track },
            timestamp_ns,
            transport: playing_clock(0),
            value: 0.5,
            discrete: false,
        };
        buf.push(event(10));
        buf.push(event(20));
        buf.mark_consumed_through(10);
        for _ in 0..MAX_CAPTURE_AUTOMATION_EVENTS {
            buf.push(event(10));
        }
        let phrase = buf.extract_latest_phrase(1, editor.project()).unwrap();
        assert_eq!(phrase.lanes[0].events, vec![event(20)]);
        buf.mark_consumed_through(20);
        assert!(buf.events.is_empty());
        buf.clear();
        buf.push(event(10));
        assert!(buf.has_capturable_automation(1, editor.project()));
    }

    #[test]
    fn mixed_capture_rejects_blocked_gain_and_invalid_timing_without_losing_the_phrase() {
        let (mut editor, track, _, _) = make_project_with_utility_and_return();
        let mut buf = CaptureAutomationBuffer::new();
        for target in [
            CaptureAutomationTarget::TrackGain { track },
            CaptureAutomationTarget::TrackMixer {
                track,
                target: MixerLaneTarget::Balance,
            },
        ] {
            buf.push(CaptureAutomationEvent {
                generation: 1,
                target,
                timestamp_ns: 100,
                transport: playing_clock(0),
                value: 0.25,
                discrete: false,
            });
        }
        let phrase = buf.extract_latest_phrase(1, editor.project()).unwrap();
        let mut invalid = phrase.clone();
        invalid.lanes[1].events[0].transport.arrangement_frame = u64::MAX;
        assert_eq!(
            build_capture_automation(editor.project(), &invalid, 0).err(),
            Some(CAPTURE_TIME_ERROR)
        );
        invalid.playing = false;
        assert_eq!(
            build_capture_automation(editor.project(), &invalid, u64::MAX).err(),
            Some(CAPTURE_TIME_ERROR)
        );
        editor
            .execute(Command::SpliceGainTouch {
                track,
                expected_epoch: 0,
                span: hex_project::GainTouchSpan {
                    source_start: BeatTime::ZERO,
                    start: BeatTime::ZERO,
                    end: BeatTime::ONE,
                    context: hex_project::GainTouchContext {
                        recording_epoch: 1,
                        project_generation: 0,
                        canonical_revision: 1,
                        audio_revision: 1,
                        transport_epoch: 1,
                        gesture_epoch: 1,
                        gesture_serial: 1,
                        sample_rate: 48_000,
                        loop_pass: 0,
                    },
                    steps: vec![hex_project::GainTouchStep {
                        beat: BeatTime::ZERO,
                        gain: 0.75,
                        origin_beat: BeatTime::ZERO,
                        source_sequence: 1,
                    }],
                },
            })
            .unwrap();
        assert!(build_capture_automation(editor.project(), &phrase, 0).is_err());
        assert!(editor.undo());
        assert_eq!(
            build_capture_automation(editor.project(), &phrase, 0)
                .unwrap()
                .lane_count,
            2
        );
    }

    #[test]
    fn repeated_backwards_jumps_keep_every_uncovered_tick() {
        let sample = |n: usize| (BeatTime::from_raw(n as u64), n as f32);
        let count = MAX_CAPTURE_AUTOMATION_EVENTS;
        let passes = (0..count).rev().map(|i| vec![sample(i)]).collect();
        assert_eq!(
            merge_passes(passes),
            (0..count).map(sample).collect::<Vec<_>>()
        );
        let replacement = (sample(1).0, 0.75);
        assert_eq!(
            merge_passes(vec![
                (0..5).map(sample).collect(),
                vec![replacement, sample(3)]
            ]),
            vec![sample(0), replacement, sample(3), sample(4)]
        );
    }

    #[test]
    fn playing_multi_lane_capture_writes_track_mixer_and_device_automation_and_consumes() {
        let (mut editor, track, device, ret) = make_project_with_utility_and_return();
        let param = ParameterId::new(1).unwrap();
        let (norm_lo, discrete) = normalize_device_parameter_value(
            editor.project(),
            device,
            DeviceAutomationTarget::Parameter(param),
            ParameterValue::Float(0.5),
        )
        .unwrap();
        assert!(!discrete);
        let (norm_hi, _) = normalize_device_parameter_value(
            editor.project(),
            device,
            DeviceAutomationTarget::Parameter(param),
            ParameterValue::Float(1.5),
        )
        .unwrap();

        let mut buf = CaptureAutomationBuffer::new();
        assert!(!buf.has_capturable_automation(1, editor.project()));

        // At 120 BPM, 48 kHz: 1 beat = 24,000 frames.
        let targets_and_values = [
            (
                CaptureAutomationTarget::TrackGain { track },
                [(0, 1.0_f32), (24_000, 0.5), (48_000, 1.25)],
                false,
            ),
            (
                CaptureAutomationTarget::TrackMixer {
                    track,
                    target: MixerLaneTarget::Balance,
                },
                [(0, -0.5), (24_000, 0.0), (48_000, 0.75)],
                false,
            ),
            (
                CaptureAutomationTarget::TrackMixer {
                    track,
                    target: MixerLaneTarget::Send(ret),
                },
                [(0, 0.0), (24_000, 0.4), (48_000, 0.8)],
                false,
            ),
            (
                CaptureAutomationTarget::TrackMixer {
                    track,
                    target: MixerLaneTarget::Mute,
                },
                [(0, 0.0), (24_000, 1.0), (48_000, 0.0)],
                true,
            ),
            (
                CaptureAutomationTarget::Device {
                    device,
                    target: DeviceAutomationTarget::Parameter(param),
                },
                [(0, norm_lo), (24_000, norm_hi), (48_000, norm_lo)],
                false,
            ),
        ];

        let mut ts = 1_000_000_000_u64;
        for (target, pts, disc) in targets_and_values {
            for (frame, value) in pts {
                buf.push(CaptureAutomationEvent {
                    generation: 1,
                    target,
                    timestamp_ns: ts,
                    transport: playing_clock(frame),
                    value,
                    discrete: disc,
                });
                ts += 50_000_000;
            }
        }

        assert!(buf.has_capturable_automation(1, editor.project()));
        let phrase = buf.extract_latest_phrase(1, editor.project()).unwrap();
        assert!(phrase.playing);
        assert_eq!(phrase.lanes.len(), 5);

        let plan = build_capture_automation(editor.project(), &phrase, 0).unwrap();
        assert_eq!(plan.lane_count, 5);
        assert_eq!(plan.point_count, 14);
        assert_eq!(plan.start_beat, BeatTime::ZERO);
        assert_eq!(plan.end_beat, BeatTime::from_quarters(2).unwrap());

        for cmd in plan.commands {
            editor.execute(cmd).unwrap();
        }

        let t = editor.project().track(track).unwrap();
        assert_eq!(t.gain_envelope().len(), 3);
        assert_eq!(t.balance_lane().points().len(), 3);
        assert_eq!(t.send_lane(ret).unwrap().points().len(), 2); // linear 0 -> 0.4 -> 0.8 thins middle point
        assert_eq!(t.mute_lane().points().len(), 3);
        assert_eq!(
            t.mute_lane().points()[0].outgoing,
            AutomationInterpolation::Step
        );
        let d = editor.project().device(device).unwrap();
        let lane = d
            .automation_target(DeviceAutomationTarget::Parameter(param))
            .unwrap();
        assert_eq!(lane.points.len(), 3);
        assert!(lane.is_reading());

        buf.mark_consumed_through(phrase.latest_event_ns);
        assert!(!buf.has_capturable_automation(1, editor.project()));
    }

    #[test]
    fn stopped_phrase_isolates_after_idle_gap_and_maps_to_cursor_beat() {
        let (mut editor, track, _, _) = make_project_with_utility_and_return();
        let mut buf = CaptureAutomationBuffer::new();
        let target = CaptureAutomationTarget::TrackMixer {
            track,
            target: MixerLaneTarget::Balance,
        };

        // Old phrase at t = 1s..1.5s.
        buf.push(CaptureAutomationEvent {
            generation: 1,
            target,
            timestamp_ns: 1_000_000_000,
            transport: stopped_clock(0),
            value: -1.0,
            discrete: false,
        });
        buf.push(CaptureAutomationEvent {
            generation: 1,
            target,
            timestamp_ns: 1_500_000_000,
            transport: stopped_clock(0),
            value: -0.5,
            discrete: false,
        });

        // New phrase after 5s gap (> 4s threshold): 0.5s apart at 120 BPM = 1 beat apart.
        buf.push(CaptureAutomationEvent {
            generation: 1,
            target,
            timestamp_ns: 7_000_000_000,
            transport: stopped_clock(48_000),
            value: 0.0,
            discrete: false,
        });
        buf.push(CaptureAutomationEvent {
            generation: 1,
            target,
            timestamp_ns: 7_500_000_000,
            transport: stopped_clock(48_000),
            value: 1.0,
            discrete: false,
        });

        let phrase = buf.extract_latest_phrase(1, editor.project()).unwrap();
        assert!(!phrase.playing);
        assert_eq!(phrase.lanes.len(), 1);
        assert_eq!(phrase.lanes[0].events.len(), 2);

        // Cursor at frame 48,000 = beat 2 at 120 BPM.
        let plan = build_capture_automation(editor.project(), &phrase, 48_000).unwrap();
        assert_eq!(plan.start_beat, BeatTime::from_quarters(2).unwrap());
        assert_eq!(plan.end_beat, BeatTime::from_quarters(3).unwrap());
        for cmd in plan.commands {
            editor.execute(cmd).unwrap();
        }
        let pts = editor
            .project()
            .track(track)
            .unwrap()
            .balance_lane()
            .points();
        assert_eq!(pts.len(), 2);
        assert_eq!(pts[0].beat, BeatTime::from_quarters(2).unwrap());
        assert_eq!(pts[0].value, 0.0);
        assert_eq!(pts[1].beat, BeatTime::from_quarters(3).unwrap());
        assert_eq!(pts[1].value, 1.0);
    }

    #[test]
    fn loop_wrap_overwrites_earlier_pass_while_preserving_non_overlapping_beats() {
        let (mut editor, track, _, _) = make_project_with_utility_and_return();
        let mut buf = CaptureAutomationBuffer::new();
        let target = CaptureAutomationTarget::TrackGain { track };

        // Pass 1 across beats 0..4 (frames 0, 24_000, 48_000, 72_000).
        for (i, (frame, value)) in [
            (0_u64, 0.2_f32),
            (24_000, 0.4),
            (48_000, 0.6),
            (72_000, 0.8),
        ]
        .into_iter()
        .enumerate()
        {
            buf.push(CaptureAutomationEvent {
                generation: 1,
                target,
                timestamp_ns: (i as u64 + 1) * 100_000_000,
                transport: playing_clock(frame),
                value,
                discrete: false,
            });
        }
        // Pass 2 wraps back to beat 0..1 (frames 0, 24_000) with new values 1.5, 1.0.
        buf.push(CaptureAutomationEvent {
            generation: 1,
            target,
            timestamp_ns: 600_000_000,
            transport: playing_clock(0),
            value: 1.5,
            discrete: false,
        });
        buf.push(CaptureAutomationEvent {
            generation: 1,
            target,
            timestamp_ns: 700_000_000,
            transport: playing_clock(24_000),
            value: 1.0,
            discrete: false,
        });

        let phrase = buf.extract_latest_phrase(1, editor.project()).unwrap();
        let plan = build_capture_automation(editor.project(), &phrase, 0).unwrap();
        for cmd in plan.commands {
            editor.execute(cmd).unwrap();
        }
        let env = editor.project().track(track).unwrap().gain_envelope();
        assert_eq!(env[0].beat, BeatTime::ZERO);
        assert_eq!(env[0].gain, 1.5);
        assert_eq!(env[1].beat, BeatTime::from_quarters(1).unwrap());
        assert_eq!(env[1].gain, 1.0);
        // Beat 2 and 3 from pass 1 preserved!
        assert!(
            env.iter()
                .any(|p| p.beat == BeatTime::from_quarters(3).unwrap()
                    && (p.gain - 0.8).abs() < 1e-5)
        );
    }

    #[test]
    fn splice_preserves_existing_automation_outside_captured_range_and_reenables_base_lane() {
        let (mut editor, _, device, _) = make_project_with_utility_and_return();
        let param = ParameterId::new(1).unwrap();
        let target_kind = DeviceAutomationTarget::Parameter(param);
        let q = |n| BeatTime::from_quarters(n).unwrap();

        // Pre-existing flat lane 0.2 across beats 0..8, currently overridden to Base.
        editor
            .execute(Command::ReplaceDeviceAutomationTarget {
                device,
                target: target_kind,
                points: vec![
                    AutomationPoint {
                        beat: q(0),
                        value: AutomationValue::new(0.2).unwrap(),
                        outgoing: AutomationInterpolation::Linear,
                    },
                    AutomationPoint {
                        beat: q(8),
                        value: AutomationValue::new(0.2).unwrap(),
                        outgoing: AutomationInterpolation::Linear,
                    },
                ],
            })
            .unwrap();
        editor
            .execute(Command::SetDeviceAutomationReadSelection {
                device,
                target: target_kind,
                selection: AutomationReadSelection::Base,
            })
            .unwrap();
        assert!(
            !editor
                .project()
                .device(device)
                .unwrap()
                .automation_target(target_kind)
                .unwrap()
                .is_reading()
        );

        // Jam across beats 2..4 (frames 48_000..96_000) with peak 0.9.
        let mut buf = CaptureAutomationBuffer::new();
        for (idx, (frame, val)) in [(48_000_u64, 0.8_f32), (72_000, 0.9), (96_000, 0.7)]
            .into_iter()
            .enumerate()
        {
            buf.push(CaptureAutomationEvent {
                generation: 1,
                target: CaptureAutomationTarget::Device {
                    device,
                    target: target_kind,
                },
                timestamp_ns: (idx as u64 + 1) * 100_000_000,
                transport: playing_clock(frame),
                value: val,
                discrete: false,
            });
        }

        let phrase = buf.extract_latest_phrase(1, editor.project()).unwrap();
        let plan = build_capture_automation(editor.project(), &phrase, 0).unwrap();
        assert_eq!(plan.commands.len(), 2); // ReplaceDeviceAutomationTarget + SetDeviceAutomationReadSelection
        for cmd in plan.commands {
            editor.execute(cmd).unwrap();
        }
        let lane = editor
            .project()
            .device(device)
            .unwrap()
            .automation_target(target_kind)
            .unwrap();
        assert!(lane.is_reading(), "captured lane must resume Authored read");
        assert!((lane.value_at(q(1)).unwrap().get() - 0.2).abs() < 1e-4);
        assert!((lane.value_at(q(3)).unwrap().get() - 0.9).abs() < 1e-4);
        assert!((lane.value_at(q(6)).unwrap().get() - 0.2).abs() < 1e-4);
    }

    #[test]
    fn splicing_preserves_exterior_steps_and_refuses_one_slot_for_two_endpoints() {
        let b = |n| BeatTime::from_raw(n);
        let p = |n, gain| GainPoint {
            beat: b(n),
            gain,
            incoming_gain: None,
            outgoing: GainInterpolation::Step,
        };
        let samples = [(b(20), 0.5), (b(40), 0.75)];
        let existing = [p(0, 0.25), p(80, 1.25)];
        let out = build_spliced_gain_envelope(&existing, &samples, false).unwrap();
        for tick in [0, 19, 41, 60, 80, 90] {
            assert_eq!(
                eval_gain_envelope(&out, b(tick)),
                eval_gain_envelope(&existing, b(tick))
            );
        }
        let many: Vec<_> = (0..MAX_GAIN_POINTS_PER_TRACK - 2)
            .map(|i| p(100 + i as u64, 0.25))
            .collect();
        assert!(build_spliced_gain_envelope(&many, &samples, false).is_err());
        let mixer = [MixerAutomationPoint {
            beat: b(80),
            value: 0.25,
            outgoing: AutomationInterpolation::Step,
        }];
        let out = build_spliced_mixer_envelope(&mixer, &samples, false).unwrap();
        assert_eq!(eval_mixer_envelope(&out, b(19)), Some(0.25));
        assert_eq!(eval_mixer_envelope(&out, b(41)), Some(0.25));
    }

    #[test]
    fn alternating_capture_preserves_extrema_across_the_phrase() {
        let samples: Vec<_> = (0..MAX_CAPTURE_AUTOMATION_EVENTS)
            .map(|i| (BeatTime::from_raw(i as u64 * 10000), (i % 2) as f32))
            .collect();
        let reduced = thin_samples(&samples, false, 1024);
        assert_eq!(reduced.first(), samples.first());
        assert_eq!(reduced.last(), samples.last());
        assert!(reduced.len() <= 1024);
        assert!(reduced.windows(2).all(|p| p[0].0 < p[1].0));
        assert!(reduced.windows(2).filter(|p| p[0].1 != p[1].1).count() >= 490);
    }

    #[test]
    fn dense_capture_thins_within_lane_budget_and_ignores_invalid_values() {
        let (mut editor, track, _, _) = make_project_with_utility_and_return();
        let mut buf = CaptureAutomationBuffer::new();
        let target = CaptureAutomationTarget::TrackGain { track };

        // Invalid values rejected silently.
        buf.push(CaptureAutomationEvent {
            generation: 1,
            target,
            timestamp_ns: 1,
            transport: playing_clock(0),
            value: f32::NAN,
            discrete: false,
        });
        buf.push(CaptureAutomationEvent {
            generation: 1,
            target,
            timestamp_ns: 2,
            transport: playing_clock(0),
            value: 3.0,
            discrete: false,
        });
        assert!(!buf.has_capturable_automation(1, editor.project()));

        // Push 2,500 densely oscillating points (> MAX_GAIN_POINTS_PER_TRACK = 1,024).
        for i in 0..2_500_u64 {
            let phase = (i as f32) * 0.25;
            let value = 1.0 + 0.5 * phase.sin();
            buf.push(CaptureAutomationEvent {
                generation: 1,
                target,
                timestamp_ns: 1_000_000 + i * 1_000_000,
                transport: playing_clock(i * 120),
                value,
                discrete: false,
            });
        }
        let phrase = buf.extract_latest_phrase(1, editor.project()).unwrap();
        let plan = build_capture_automation(editor.project(), &phrase, 0).unwrap();
        for cmd in plan.commands {
            editor.execute(cmd).unwrap();
        }
        let env = editor.project().track(track).unwrap().gain_envelope();
        assert!(env.len() <= MAX_GAIN_POINTS_PER_TRACK);
        assert!(env.len() >= 10);
    }
}
