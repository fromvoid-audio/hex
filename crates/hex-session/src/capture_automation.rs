//! Retrospective Capture Automation buffer and canonical command planner.
//!
//! Continuously retains recent live parameter movements (track gain, balance,
//! mute, return sends, native device parameters, host input/output trims, and
//! VST3 plugin parameters) in a bounded control-side ring buffer while
//! automation recording is off. When the user invokes Capture Automation:
//! - Isolates the most recent jamming phrase (either playing on the Arrangement
//!   timeline, or stopped using a 4-second idle gap mapped onto the Arrangement
//!   cursor through the project tempo map).
//! - Resolves loop-wrap passes on each lane so later passes overwrite earlier
//!   passes on overlapping beat ranges while keeping non-overlapping material.
//! - Thins redundant collinear samples within `hex-project` lane point budgets
//!   (`<= 1,024` points per lane) while preserving endpoints and extrema.
//! - Splices each captured lane cleanly into existing automation (preserving
//!   authored curves outside the jammed range) and re-enables overridden `Base`
//!   device automation lanes so captured curves play back immediately.

use crate::capture_midi::CaptureTransportClock;
use hex_lattice_contract::DeviceAutomationTarget;
use hex_project::{
    AutomationInterpolation, AutomationPoint, AutomationReadSelection, AutomationValue, BeatTime,
    Command, DeviceAutomationTouchSpan, DeviceAutomationTouchStep, DeviceId, GainInterpolation,
    GainPoint, MAX_DEVICE_AUTOMATION_POINTS_PER_LANE, MAX_DEVICE_AUTOMATION_TOUCH_STEPS_PER_LANE,
    MAX_GAIN_POINTS_PER_TRACK, MAX_MIXER_AUTOMATION_POINTS_PER_LANE, MixerAutomationPoint,
    MixerLaneTarget, Project, TrackId,
};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Weak},
};

mod normalization;
pub use normalization::{DeviceCaptureNormalizer, normalize_device_parameter_value};

/// Maximum retained raw automation events in the retrospective ring buffer.
pub const MAX_CAPTURE_AUTOMATION_EVENTS: usize = 16_384;

/// Idle gap between consecutive stopped parameter moves that starts a new phrase (4 s).
pub const AUTOMATION_PHRASE_GAP_NS: u64 = 4_000_000_000;

/// Idle gap while playing that separates distinct jamming sessions (12 s).
const PLAYING_PHRASE_GAP_NS: u64 = 12_000_000_000;

/// Default collinear thinning tolerance for continuous automation curves.
const DEFAULT_THIN_EPSILON: f32 = 0.0005;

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

/// Native parameter IDs and VST3 parameter numbers belong to a provider.
/// Presets may change without changing that identity.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
enum Provider {
    Native(hex_lattice_contract::DeviceTypeId),
    Plugin([u8; 16]),
}

impl Provider {
    fn current(project: &Project, device: DeviceId) -> Option<Self> {
        let state = project.device(device)?.state();
        if state.type_id() == hex_plugin_state::TYPE_ID {
            Some(Self::Plugin(
                hex_plugin_state::decode(state).ok()?.identity.class.bytes(),
            ))
        } else {
            Some(Self::Native(state.type_id()))
        }
    }

    fn matches(&self, project: &Project, target: CaptureAutomationTarget) -> bool {
        matches!(target, CaptureAutomationTarget::Device {device,..} if Self::current(project,device).as_ref()==Some(self))
    }
}

/// Bounded retrospective automation ring buffer owned on the control/UI side.
/// Never accessed by the real-time audio callback.
#[derive(Default)]
pub struct CaptureAutomationBuffer {
    events: VecDeque<(
        CaptureAutomationEvent,
        Option<crate::device_gesture::GestureKey>,
        Option<Arc<Provider>>,
    )>,
    recent_provider: Option<(Weak<Project>, DeviceId, Arc<Provider>)>,
    consumed_through_ns: Option<u64>,
}

impl CaptureAutomationBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert an event from caller-owned history. Device identity is resolved
    /// at extraction. Live editor inputs use push_in_project instead.
    pub fn push(&mut self, event: CaptureAutomationEvent) {
        self.insert(event, None, None);
    }

    pub fn cancel_gesture(&mut self, key: crate::device_gesture::GestureKey) {
        self.events.retain(|(_, gesture, _)| *gesture != Some(key));
    }

    /// Bind live movements to the submission snapshot. Store only a shared
    /// provider identity, never historical plug-in blobs or whole projects.
    pub fn push_in_project(
        &mut self,
        project: &Arc<Project>,
        event: CaptureAutomationEvent,
        gesture: Option<crate::device_gesture::GestureKey>,
    ) {
        let provider = if let CaptureAutomationTarget::Device { device, .. } = event.target {
            let Some(provider) = self.provider(project, device) else {
                return;
            };
            Some(provider)
        } else {
            None
        };
        self.insert(event, gesture, provider);
    }

    fn provider(&mut self, project: &Arc<Project>, device: DeviceId) -> Option<Arc<Provider>> {
        if let Some((snapshot, id, provider)) = &self.recent_provider
            && *id == device
            && snapshot.as_ptr() == Arc::as_ptr(project)
        {
            return Some(Arc::clone(provider));
        }
        let provider = Provider::current(project, device)?;
        if let Some((snapshot, id, prior)) = &mut self.recent_provider
            && **prior == provider
        {
            *snapshot = Arc::downgrade(project);
            *id = device;
            return Some(Arc::clone(prior));
        }
        let provider = Arc::new(provider);
        self.recent_provider = Some((Arc::downgrade(project), device, Arc::clone(&provider)));
        Some(provider)
    }

    fn insert(
        &mut self,
        event: CaptureAutomationEvent,
        gesture: Option<crate::device_gesture::GestureKey>,
        provider: Option<Arc<Provider>>,
    ) {
        if !value_valid(event.target, event.value) || !self.is_unconsumed(&event) {
            return;
        }
        crate::capture_history::insert(
            &mut self.events,
            (event, gesture, provider),
            MAX_CAPTURE_AUTOMATION_EVENTS,
            |(e, _, _)| e.timestamp_ns,
        );
    }

    pub fn clear(&mut self) {
        self.events.clear();
        self.recent_provider = None;
        self.consumed_through_ns = None;
    }

    pub fn clear_for_generation(&mut self, generation: u64) {
        self.events
            .retain(|(event, _, _)| event.generation != generation);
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
        self.events.retain(|(e, _, _)| e.timestamp_ns > cutoff);
    }

    fn is_unconsumed(&self, event: &CaptureAutomationEvent) -> bool {
        self.consumed_through_ns
            .is_none_or(|cutoff| event.timestamp_ns > cutoff)
    }

    /// True when at least one unconsumed, still-valid automation event exists
    /// for `generation`.
    pub fn has_capturable_automation(&self, generation: u64, project: &Project) -> bool {
        let targets = self.events.iter().rev().filter_map(|(event, _, provider)| {
            (event.generation == generation).then_some((event.target, provider.as_deref()))
        });
        crate::capture_history::first_eligible(targets, |(target, provider)| {
            provider.is_none_or(|p| p.matches(project, target)) && target_eligible(project, target)
        })
        .is_some()
    }

    /// Extract the latest continuous jamming phrase for `generation`, grouping
    /// all eligible parameter lanes moved within that phrase.
    pub fn extract_latest_phrase(
        &self,
        generation: u64,
        project: &Project,
    ) -> Option<CapturedAutomationPhrase> {
        let mut grouped = BTreeMap::new();
        let mut last: Option<&CaptureAutomationEvent> = None;
        let mut earliest_event_ns = 0u64;
        let mut gap_limit = 0;
        for (event, _, origin) in self.events.iter().rev() {
            // All generations share chronological storage. Even a deleted
            // target beyond the gap proves that the phrase is complete.
            if earliest_event_ns.saturating_sub(event.timestamp_ns) > gap_limit {
                break;
            }
            if event.generation != generation {
                continue;
            }
            let Some((discrete, events, provider)) =
                grouped.entry(event.target).or_insert_with(|| {
                    if !target_eligible(project, event.target) {
                        return None;
                    }
                    let provider =
                        if let CaptureAutomationTarget::Device { device, .. } = event.target {
                            let current = Provider::current(project, device)?;
                            Some(
                                origin
                                    .as_ref()
                                    .filter(|saved| saved.as_ref() == &current)
                                    .cloned()
                                    .unwrap_or_else(|| Arc::new(current)),
                            )
                        } else {
                            None
                        };
                    Some((false, Vec::new(), provider))
                })
            else {
                continue;
            };
            if origin.is_some() && origin != provider {
                continue;
            }
            if let Some(latest) = last {
                if event.transport.playing != latest.transport.playing {
                    break;
                }
            } else {
                last = Some(event);
                gap_limit = if event.transport.playing {
                    PLAYING_PHRASE_GAP_NS
                } else {
                    AUTOMATION_PHRASE_GAP_NS
                };
            }
            earliest_event_ns = event.timestamp_ns;
            *discrete |= event.discrete;
            events.push(*event);
        }
        let last = last?;
        let lanes = grouped
            .into_iter()
            .filter_map(|(target, lane)| {
                let (discrete, mut events, provider) = lane?;
                if events.is_empty() {
                    return None;
                }
                events.reverse();
                Some(CapturedAutomationLane {
                    provider,
                    target,
                    discrete,
                    events,
                })
            })
            .collect();
        Some(CapturedAutomationPhrase {
            playing: last.transport.playing,
            earliest_event_ns,
            latest_event_ns: last.timestamp_ns,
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

fn mixer_points(owner: &hex_project::Track, target: MixerLaneTarget) -> &[MixerAutomationPoint] {
    match target {
        MixerLaneTarget::Balance => owner.balance_lane().points(),
        MixerLaneTarget::Mute => owner.mute_lane().points(),
        MixerLaneTarget::Send(return_id) => owner
            .send_lane(return_id)
            .map_or(&[][..], |lane| lane.points()),
    }
}

impl CapturedAutomationPhrase {
    /// An extracted phrase is an atomic set of destinations and an exact
    /// history cutoff. Check public planner inputs before allocating commands.
    fn validate(&self, project: &Project) -> Result<(), &'static str> {
        const INVALID: &str = "automation capture history is inconsistent";
        let first = self
            .lanes
            .first()
            .and_then(|lane| lane.events.first())
            .ok_or(INVALID)?;
        if self.lanes.len() > MAX_CAPTURE_AUTOMATION_EVENTS {
            return Err(INVALID);
        }
        let mut remaining = MAX_CAPTURE_AUTOMATION_EVENTS;
        let ordered = self.lanes.is_sorted_by(|a, b| a.target < b.target);
        let mut targets = std::collections::BTreeSet::new();
        let mut earliest = u64::MAX;
        let mut latest = 0;
        for lane in &self.lanes {
            remaining = remaining.checked_sub(lane.events.len()).ok_or(INVALID)?;
            if lane.events.is_empty() || (!ordered && !targets.insert(lane.target)) {
                return Err(INVALID);
            }
            if !target_eligible(project, lane.target)
                || lane
                    .provider
                    .as_ref()
                    .is_some_and(|p| !p.matches(project, lane.target))
            {
                return Err("automation capture target changed");
            }
            let mut previous = 0;
            for event in &lane.events {
                if event.target != lane.target
                    || event.generation != first.generation
                    || event.transport.playing != self.playing
                    || (self.playing && event.transport.sample_rate != project.sample_rate())
                    || event.timestamp_ns < previous
                    || (event.discrete && !lane.discrete)
                    || !value_valid(lane.target, event.value)
                {
                    return Err(INVALID);
                }
                previous = event.timestamp_ns;
                earliest = earliest.min(previous);
                latest = latest.max(previous);
            }
        }
        if earliest != self.earliest_event_ns || latest != self.latest_event_ns {
            return Err(INVALID);
        }
        Ok(())
    }

    /// Include the authored points the planner may copy to preserve the
    /// exterior of each splice. Touch lanes plan only the incoming span.
    pub fn exceeds_inline_budget(&self, project: &Project, budget: usize) -> bool {
        let mut count = 0usize;
        for lane in &self.lanes {
            count = count.saturating_add(lane.events.len());
            if count > budget {
                return true;
            }
            let existing = match lane.target {
                CaptureAutomationTarget::TrackGain { track } => {
                    project.track(track).map_or(0, |t| t.gain_envelope().len())
                }
                CaptureAutomationTarget::TrackMixer { track, target } => project
                    .track(track)
                    .map_or(0, |t| mixer_points(t, target).len()),
                CaptureAutomationTarget::Device { device, target } => project
                    .device(device)
                    .and_then(|d| d.automation_target(target))
                    .filter(|l| l.touch.is_empty())
                    .map_or(0, |l| l.points.len()),
            };
            count = count.saturating_add(existing);
            if count > budget {
                return true;
            }
        }
        false
    }
}

/// Raw chronological events for one automation lane within a captured phrase.
#[derive(Clone, Debug, PartialEq)]
pub struct CapturedAutomationLane {
    provider: Option<Arc<Provider>>,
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

    phrase.validate(project)?;
    let mut commands = Vec::with_capacity(phrase.lanes.len());
    let mut captured_targets = Vec::with_capacity(phrase.lanes.len());
    let mut total_points = 0usize;
    let mut min_beat: Option<BeatTime> = None;
    let mut max_beat: Option<BeatTime> = None;

    for lane in &phrase.lanes {
        let samples = map_lane_events_to_samples(
            project,
            phrase.playing,
            phrase.earliest_event_ns,
            cursor_frame,
            &lane.events,
        )?;
        if samples.is_empty() {
            return Err("automation capture lane has no samples");
        }
        let lane_start = samples[0].0;
        let lane_end = samples[samples.len() - 1].0;
        min_beat = Some(min_beat.map_or(lane_start, |b| b.min(lane_start)));
        max_beat = Some(max_beat.map_or(lane_end, |b| b.max(lane_end)));

        match lane.target {
            CaptureAutomationTarget::TrackGain { track } => {
                let owner = project
                    .track(track)
                    .ok_or("automation capture target changed")?;
                if !owner.gain_lane().spans().is_empty() {
                    return Err(
                        "clear recorded gain touch spans before capturing track gain automation",
                    );
                }
                let points = build_spliced_gain_envelope(
                    project.tempo_map(),
                    owner.gain_envelope(),
                    &samples,
                    lane.discrete,
                )?;
                total_points += captured_count(&points, lane_start, lane_end, |p| p.beat);
                commands.push(Command::ReplaceTrackGainEnvelope { track, points });
                captured_targets.push(lane.target);
            }
            CaptureAutomationTarget::TrackMixer { track, target } => {
                let owner = project
                    .track(track)
                    .ok_or("automation capture target changed")?;
                let existing = mixer_points(owner, target);
                let discrete = lane.discrete || matches!(target, MixerLaneTarget::Mute);
                let points =
                    build_spliced_envelope(project.tempo_map(), existing, &samples, discrete)?;
                total_points += captured_count(&points, lane_start, lane_end, |p| p.beat);
                commands.push(Command::SetTrackMixerAutomation {
                    track,
                    target,
                    points,
                });
                captured_targets.push(lane.target);
            }
            CaptureAutomationTarget::Device { device, target } => {
                let owner = project
                    .device(device)
                    .ok_or("automation capture target changed")?;
                let existing_lane = owner.automation_target(target);
                if let Some(existing) = existing_lane
                    && !existing.touch.is_empty()
                {
                    let vst3_class = owner
                        .automation_target_class(target)
                        .map_err(|error| error.0)?;
                    let span = build_device_touch_span(project.tempo_map(), &samples)?;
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
                    let points = build_spliced_envelope(
                        project.tempo_map(),
                        existing_points,
                        &samples,
                        lane.discrete,
                    )?;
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
    cursor_frame: u64,
    events: &[CaptureAutomationEvent],
) -> Result<Vec<(BeatTime, f32)>, &'static str> {
    let mut samples: Vec<(BeatTime, f32)> = Vec::with_capacity(events.len());

    for &event in events {
        let frame = if playing {
            event.transport.arrangement_frame
        } else {
            let ns = event.timestamp_ns.saturating_sub(phrase_start_ns);
            let elapsed = crate::capture_history::elapsed_frames(ns, project.sample_rate());
            let elapsed = u64::try_from(elapsed).map_err(|_| CAPTURE_TIME_ERROR)?;
            cursor_frame
                .checked_add(elapsed)
                .ok_or(CAPTURE_TIME_ERROR)?
        };
        let beat = project
            .tempo_map()
            .frame_to_beat(frame)
            .map_err(|_| CAPTURE_TIME_ERROR)?;

        if let Some(last) = samples.last_mut()
            && last.0 == beat
        {
            last.1 = event.value;
        } else {
            samples.push((beat, event.value));
        }
    }
    Ok(merge_passes(samples))
}

fn merge_passes(mut samples: Vec<(BeatTime, f32)>) -> Vec<(BeatTime, f32)> {
    let mut passes = samples.chunk_by(|a, b| a.0 < b.0);
    let Some(first) = passes.next() else {
        return samples;
    };
    if first.len() == samples.len() {
        return samples;
    }
    if first.len() == 1 && samples.is_sorted_by(|a, b| a.0 > b.0) {
        samples.reverse();
        return samples;
    }
    // A single loop wrap is two increasing runs. Remove the covered
    // portion of the first run and move the second ahead of its tail.
    let Some(second) = passes.next() else {
        return samples;
    };
    if first.len() + second.len() == samples.len() {
        let from = first.partition_point(|p| p.0 < second[0].0);
        let through = first.partition_point(|p| p.0 <= second[second.len() - 1].0);
        let incoming = second.len();
        samples.drain(from..through);
        samples[from..].rotate_right(incoming);
        return samples;
    }
    // Only erase the ticks covered by a later pass. Each inserted tick
    // can be erased at most once, bounding total work to O(n log n).
    let mut merged: BTreeMap<_, _> = first.iter().copied().collect();
    for pass in std::iter::once(second).chain(passes) {
        if let &[(beat, value)] = pass {
            merged.insert(beat, value);
            continue;
        }
        let start = pass[0].0;
        let end = pass[pass.len() - 1].0;
        while let Some((&beat, _)) = merged.range(start..=end).next() {
            merged.remove(&beat);
        }
        merged.extend(pass.iter().copied());
    }
    samples.clear();
    samples.extend(merged);
    samples
}

/// Held values cannot be approximated by a line between their neighbors.
/// Preserve every transition or refuse the phrase before it can be consumed.
fn thin_samples(
    samples: &[(BeatTime, f32)],
    discrete: bool,
    max_points: usize,
) -> Result<Vec<(BeatTime, f32)>, &'static str> {
    if samples.len().min(2) > max_points {
        return Err("automation endpoints exceed the lane point limit");
    }
    if !discrete {
        if samples.len() <= 2 {
            return Ok(samples.to_vec());
        }
        if let Some(reduced) = rdp_thin(samples, max_points) {
            return Ok(reduced);
        }
        // RDP could not represent this motion with a line. Consuming the
        // phrase here would silently discard all interior peaks and troughs.
        if max_points == 2 {
            return Err("free more automation points to preserve the captured motion");
        }
        return Ok(thin_by_range(samples, max_points));
    }
    let mut steps = Vec::with_capacity(samples.len().min(max_points));
    for (i, &(beat, value)) in samples.iter().enumerate() {
        if i + 1 != samples.len() && steps.last().is_some_and(|&(_, prev)| prev == value) {
            continue;
        }
        if steps.len() == max_points {
            return Err("automation transitions exceed the lane point limit");
        }
        steps.push((beat, value));
    }
    Ok(steps)
}

fn thin_by_range(samples: &[(BeatTime, f32)], max_points: usize) -> Vec<(BeatTime, f32)> {
    debug_assert!(max_points >= 3 && samples.len() >= 3);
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

fn eval_gain_envelope(points: &[GainPoint], beat: BeatTime) -> Option<f32> {
    let first = points.first()?;
    let next = points.partition_point(|point| point.beat <= beat);
    if next == 0 {
        return Some(first.gain);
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

// Mixer values use their native range. Device values must remain normalized.
// Both point types have identical interpolation and splice semantics.
trait CapturePoint: Copy {
    const LIMIT: usize;
    const LIMIT_ERROR: &'static str;
    fn raw_point(self) -> MixerAutomationPoint;
    fn from_point(point: MixerAutomationPoint) -> Result<Self, &'static str>;
}

impl CapturePoint for MixerAutomationPoint {
    const LIMIT: usize = MAX_MIXER_AUTOMATION_POINTS_PER_LANE;
    const LIMIT_ERROR: &'static str = "mixer automation lane point limit reached";
    fn raw_point(self) -> MixerAutomationPoint {
        self
    }
    fn from_point(point: MixerAutomationPoint) -> Result<Self, &'static str> {
        Ok(point)
    }
}

impl CapturePoint for AutomationPoint {
    const LIMIT: usize = MAX_DEVICE_AUTOMATION_POINTS_PER_LANE;
    const LIMIT_ERROR: &'static str = "device automation lane point limit reached";
    fn raw_point(self) -> MixerAutomationPoint {
        MixerAutomationPoint {
            beat: self.beat,
            value: self.value.get(),
            outgoing: self.outgoing,
        }
    }
    fn from_point(point: MixerAutomationPoint) -> Result<Self, &'static str> {
        Ok(Self {
            beat: point.beat,
            value: AutomationValue::new(point.value.clamp(0.0, 1.0)).map_err(|error| error.0)?,
            outgoing: point.outgoing,
        })
    }
}

fn eval_envelope<P: CapturePoint>(points: &[P], beat: BeatTime) -> Option<f32> {
    let next = points.partition_point(|p| p.raw_point().beat <= beat);
    if next == 0 {
        return Some(points.first()?.raw_point().value);
    }
    let left = points[next - 1].raw_point();
    let Some(right) = points.get(next) else {
        return Some(left.value);
    };
    if beat == left.beat || left.outgoing == AutomationInterpolation::Step {
        return Some(left.value);
    }
    let right = right.raw_point();
    let t = (beat.raw() - left.beat.raw()) as f64 / (right.beat.raw() - left.beat.raw()) as f64;
    Some(
        left.outgoing
            .interpolate(f64::from(left.value), f64::from(right.value), t) as f32,
    )
}

// Several beat ticks can quantize to one audio frame. Keep splice
// boundaries distinct from the endpoints and reuse adjacent authored points.
fn boundary_frames(
    tempo: &hex_project::TempoMap,
    endpoint: BeatTime,
    neighbor: Option<BeatTime>,
) -> Result<(u64, Option<u64>), &'static str> {
    let frame = tempo
        .beat_to_frame(endpoint)
        .map_err(|_| CAPTURE_TIME_ERROR)?;
    let neighbor = neighbor
        .map(|beat| tempo.beat_to_frame(beat))
        .transpose()
        .map_err(|_| CAPTURE_TIME_ERROR)?;
    if neighbor == Some(frame) {
        return Err("capture boundary shares an audio frame with existing automation");
    }
    Ok((frame, neighbor))
}

fn guard_beat(
    tempo: &hex_project::TempoMap,
    endpoint: BeatTime,
    neighbor: Option<BeatTime>,
    before: bool,
) -> Result<Option<BeatTime>, &'static str> {
    let (frame, neighbor) = boundary_frames(tempo, endpoint, neighbor)?;
    let adjacent = if before {
        frame.checked_sub(1)
    } else if endpoint.raw() == u64::MAX {
        None
    } else {
        frame.checked_add(1)
    };
    adjacent
        .filter(|&frame| Some(frame) != neighbor)
        .map(|frame| tempo.frame_to_beat(frame))
        .transpose()
        .map_err(|_| CAPTURE_TIME_ERROR)
}

fn build_spliced_gain_envelope(
    tempo: &hex_project::TempoMap,
    existing: &[GainPoint],
    samples: &[(BeatTime, f32)],
    discrete: bool,
) -> Result<Vec<GainPoint>, &'static str> {
    let span_start = samples[0].0;
    let span_end = samples[samples.len() - 1].0;
    let prefix = &existing[..existing.partition_point(|p| p.beat < span_start)];
    let (before, suffix) = existing.split_at(existing.partition_point(|p| p.beat <= span_end));

    // The engine keeps the final knot on each audio frame. A new start
    // could otherwise replace the previous knot's distinct incoming value.
    if let Some(previous) = prefix.last()
        && existing
            .get(prefix.len())
            .is_none_or(|p| p.beat != span_start)
    {
        boundary_frames(tempo, span_start, Some(previous.beat))?;
    }

    // Playback holds the first point's gain before its frame. Its incoming
    // value only affects a preceding linear segment.
    let left_guard = existing
        .first()
        .filter(|p| prefix.is_empty() && span_start != BeatTime::ZERO && p.gain != samples[0].1)
        .map(|p| GainPoint {
            beat: BeatTime::ZERO,
            gain: p.gain,
            incoming_gain: None,
            outgoing: GainInterpolation::Step,
        });

    let matching_end = before
        .last()
        .filter(|p| p.beat == span_end && p.gain == samples[samples.len() - 1].1);
    let right_guard = if existing.is_empty() || matching_end.is_some() {
        None
    } else {
        guard_beat(tempo, span_end, suffix.first().map(|p| p.beat), false)?.and_then(|beat| {
            Some(GainPoint {
                beat,
                gain: eval_gain_envelope(existing, beat)?,
                incoming_gain: None,
                outgoing: before
                    .last()
                    .map_or(GainInterpolation::Step, |p| p.outgoing),
            })
        })
    };
    let reserved = prefix.len()
        + suffix.len()
        + usize::from(left_guard.is_some())
        + usize::from(right_guard.is_some());
    if reserved + samples.len().min(2) > MAX_GAIN_POINTS_PER_TRACK {
        return Err("track gain automation point limit reached");
    }
    let budget = MAX_GAIN_POINTS_PER_TRACK - reserved;
    let thinned = thin_samples(samples, discrete, budget)?;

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

    let mut out = Vec::with_capacity(reserved + thinned.len());
    out.extend(left_guard);
    out.extend_from_slice(prefix);
    for (idx, &(beat, gain)) in thinned.iter().enumerate() {
        out.push(GainPoint {
            incoming_gain: if idx == 0 { incoming_at_start } else { None },
            beat,
            gain: gain.clamp(0.0, 2.0),
            outgoing: if beat == span_end && !existing.is_empty() {
                matching_end.map_or(GainInterpolation::Step, |p| p.outgoing)
            } else {
                interp
            },
        });
    }
    out.extend(right_guard);
    out.extend_from_slice(suffix);
    Ok(out)
}

fn build_spliced_envelope<P: CapturePoint>(
    tempo: &hex_project::TempoMap,
    existing: &[P],
    samples: &[(BeatTime, f32)],
    discrete: bool,
) -> Result<Vec<P>, &'static str> {
    let span_start = samples[0].0;
    let span_end = samples[samples.len() - 1].0;
    let prefix = &existing[..existing.partition_point(|p| p.raw_point().beat < span_start)];
    let (before, suffix) =
        existing.split_at(existing.partition_point(|p| p.raw_point().beat <= span_end));

    let guard = |beat, outgoing| {
        let value = eval_envelope(existing, beat)?;
        Some(MixerAutomationPoint {
            beat,
            value,
            outgoing,
        })
    };
    let matches_start = existing.get(prefix.len()).is_some_and(|p| {
        let p = p.raw_point();
        p.beat == span_start && p.value == samples[0].1
    });
    let left_guard = if existing.is_empty() || matches_start {
        None
    } else {
        guard_beat(
            tempo,
            span_start,
            prefix.last().map(|p| p.raw_point().beat),
            true,
        )?
        .and_then(|beat| guard(beat, AutomationInterpolation::Step))
    };
    let previous = before.last().map(|p| p.raw_point());
    let outgoing = previous.map_or(AutomationInterpolation::Step, |p| p.outgoing);
    // Restarting a power curve even one frame later changes its shape.
    // A matching breakpoint can carry the original segment directly.
    let matches_end =
        previous.is_some_and(|p| p.beat == span_end && p.value == samples[samples.len() - 1].1);
    let right_guard = if existing.is_empty() || matches_end {
        None
    } else {
        guard_beat(
            tempo,
            span_end,
            suffix.first().map(|p| p.raw_point().beat),
            false,
        )?
        .and_then(|beat| guard(beat, outgoing))
    };
    if right_guard.is_some()
        && outgoing.curve_tension_millis() != 0
        && previous
            .zip(suffix.first())
            .is_some_and(|(left, right)| left.value != right.raw_point().value)
    {
        return Err(
            "end capture at the original curve breakpoint and value to preserve the following automation",
        );
    }
    let reserved = prefix.len()
        + suffix.len()
        + usize::from(left_guard.is_some())
        + usize::from(right_guard.is_some());
    if reserved + samples.len().min(2) > P::LIMIT {
        return Err(P::LIMIT_ERROR);
    }
    let budget = P::LIMIT - reserved;
    let thinned = thin_samples(samples, discrete, budget)?;
    let interp = if discrete {
        AutomationInterpolation::Step
    } else {
        AutomationInterpolation::Linear
    };

    let mut out = Vec::with_capacity(reserved + thinned.len());
    out.extend_from_slice(prefix);
    if let Some(guard) = left_guard {
        out.push(P::from_point(guard)?);
    }
    for &(beat, value) in &thinned {
        out.push(P::from_point(MixerAutomationPoint {
            beat,
            value,
            outgoing: if beat == span_end && matches_end {
                outgoing
            } else if beat == span_end && !existing.is_empty() {
                AutomationInterpolation::Step
            } else {
                interp
            },
        })?);
    }
    if let Some(guard) = right_guard {
        out.push(P::from_point(guard)?);
    }
    out.extend_from_slice(suffix);
    Ok(out)
}

fn build_device_touch_span(
    tempo: &hex_project::TempoMap,
    samples: &[(BeatTime, f32)],
) -> Result<DeviceAutomationTouchSpan, &'static str> {
    let start = samples[0].0;
    // The exclusive end must remain later even after conversion to frames.
    let end =
        guard_beat(tempo, samples[samples.len() - 1].0, None, false)?.ok_or(CAPTURE_TIME_ERROR)?;
    let mut steps: Vec<DeviceAutomationTouchStep> = Vec::new();
    let mut previous = None;
    for &(beat, raw_value) in samples {
        let value = AutomationValue::new(raw_value.clamp(0.0, 1.0)).map_err(|error| error.0)?;
        if steps.last().is_some_and(|s| s.value == value) {
            continue;
        }
        if steps.len() == MAX_DEVICE_AUTOMATION_TOUCH_STEPS_PER_LANE {
            return Err("automation transitions exceed the touch step limit");
        }
        let frame = tempo.beat_to_frame(beat).map_err(|_| CAPTURE_TIME_ERROR)?;
        if previous.is_some_and(|prev| frame <= prev) {
            return Err("captured touch changes must advance by at least one audio frame");
        }
        previous = Some(frame);
        steps.push(DeviceAutomationTouchStep { beat, value });
    }
    Ok(DeviceAutomationTouchSpan { start, end, steps })
}

#[cfg(test)]
mod tests;
