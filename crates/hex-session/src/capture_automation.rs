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
//! - Fits editable arcs to continuous samples within `hex-project` lane point budgets
//!   (`<= 1,024` points per lane) while preserving endpoints and extrema.
//! - Splices each captured lane cleanly into existing automation (preserving
//!   authored curves outside the jammed range) and re-enables overridden `Base`
//!   device automation lanes so captured curves play back immediately.

use crate::capture_midi::CaptureTransportClock;
use hex_lattice_contract::DeviceAutomationTarget;
use hex_project::{
    AutomationReadSelection, BeatTime, Command, DeviceId, MixerAutomationPoint, MixerLaneTarget,
    Project, TrackId,
};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Weak},
};

pub(crate) mod curves;
pub use curves::{can_simplify, simplify};
mod envelopes;
pub(crate) use envelopes::{recorded_curve, recorded_points};
pub(crate) use normalization::{continuous_base, set_value};
mod normalization;
mod samples;
use envelopes::{build_device_touch_span, build_spliced_envelope, build_spliced_gain_envelope};
pub use normalization::{DeviceCaptureNormalizer, normalize_device_parameter_value};
use samples::map_lane_events_to_samples;

/// Maximum retained raw automation events in the retrospective ring buffer.
pub const MAX_CAPTURE_AUTOMATION_EVENTS: usize = 16_384;

/// Maximum retained events while a console performance is recorded: more than
/// eight minutes of one control moving without a break.
pub const MAX_PERFORMANCE_AUTOMATION_EVENTS: usize = 65_536;

/// Maximum events of one phrase, with the held values of a performance.
pub(crate) const MAX_PHRASE_EVENTS: usize = 2 * MAX_PERFORMANCE_AUTOMATION_EVENTS;

/// Idle gap between consecutive stopped parameter moves that starts a new phrase (4 s).
pub const AUTOMATION_PHRASE_GAP_NS: u64 = 4_000_000_000;

/// Idle gap while playing that separates distinct jamming sessions (12 s).
const PLAYING_PHRASE_GAP_NS: u64 = 12_000_000_000;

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

struct RecordedEvent {
    event: CaptureAutomationEvent,
    gesture: Option<crate::device_gesture::GestureKey>,
    provider: Option<Arc<Provider>>,
}

/// Bounded retrospective automation ring buffer owned on the control/UI side.
/// Never accessed by the real-time audio callback.
#[derive(Default)]
pub struct CaptureAutomationBuffer {
    events: VecDeque<RecordedEvent>,
    recent_provider: Option<(Weak<Project>, DeviceId, Arc<Provider>)>,
    consumed_through_ns: Option<u64>,
    /// Set while a performance is recorded, which needs its whole history.
    performance: bool,
    /// The newest event dropped for lack of room.
    evicted_through_ns: Option<u64>,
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
        self.events.retain(|record| record.gesture != Some(key));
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
        let evicted = crate::capture_history::insert(
            &mut self.events,
            RecordedEvent {
                event,
                gesture,
                provider,
            },
            if self.performance {
                MAX_PERFORMANCE_AUTOMATION_EVENTS
            } else {
                MAX_CAPTURE_AUTOMATION_EVENTS
            },
            |record| record.event.timestamp_ns,
        );
        if let Some(record) = evicted {
            self.evicted_through_ns = Some(record.event.timestamp_ns);
        }
    }

    /// Keep a longer history while a performance is recorded.
    pub fn set_performance(&mut self, recording: bool) {
        self.performance = recording;
        if !recording {
            let extra = self
                .events
                .len()
                .saturating_sub(MAX_CAPTURE_AUTOMATION_EVENTS);
            if let Some(record) = self.events.drain(..extra).next_back() {
                self.evicted_through_ns = Some(record.event.timestamp_ns);
            }
            self.events.shrink_to(MAX_CAPTURE_AUTOMATION_EVENTS);
        }
    }

    /// Every movement heard while playing in `window`, one lane per control.
    /// A lost event or a control that has gone refuses all of them.
    pub(crate) fn performance_lanes(
        &self,
        generation: u64,
        project: &Project,
        window: std::ops::RangeInclusive<u64>,
    ) -> Result<Vec<CapturedAutomationLane>, &'static str> {
        if self
            .evicted_through_ns
            .is_some_and(|time| time >= *window.start())
        {
            return Err("too many control moves to record");
        }
        let mut lanes = BTreeMap::<_, CapturedAutomationLane>::new();
        for RecordedEvent {
            event, provider, ..
        } in &self.events
        {
            if event.generation != generation
                || !event.transport.playing
                || !window.contains(&event.timestamp_ns)
            {
                continue;
            }
            if !target_eligible(project, event.target)
                || provider
                    .as_ref()
                    .is_some_and(|provider| !provider.matches(project, event.target))
            {
                return Err("a moved control was removed");
            }
            let lane = lanes
                .entry(event.target)
                .or_insert_with(|| CapturedAutomationLane {
                    provider: provider.clone(),
                    target: event.target,
                    discrete: false,
                    events: Vec::new(),
                });
            lane.discrete |= event.discrete;
            lane.events.push(*event);
        }
        Ok(lanes.into_values().collect())
    }

    pub fn clear(&mut self) {
        self.events.clear();
        self.recent_provider = None;
        self.consumed_through_ns = None;
        self.evicted_through_ns = None;
    }

    pub fn clear_for_generation(&mut self, generation: u64) {
        self.events
            .retain(|record| record.event.generation != generation);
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
        let consumed = self
            .events
            .partition_point(|record| record.event.timestamp_ns <= cutoff);
        self.events.drain(..consumed);
    }

    fn is_unconsumed(&self, event: &CaptureAutomationEvent) -> bool {
        self.consumed_through_ns
            .is_none_or(|cutoff| event.timestamp_ns > cutoff)
    }

    /// True when at least one unconsumed, still-valid automation event exists
    /// for `generation`.
    pub fn has_capturable_automation(&self, generation: u64, project: &Project) -> bool {
        let targets = self.events.iter().rev().filter_map(
            |RecordedEvent {
                 event, provider, ..
             }| {
                (event.generation == generation).then_some((event.target, provider.as_deref()))
            },
        );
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
        for RecordedEvent {
            event,
            provider: origin,
            ..
        } in self.events.iter().rev()
        {
            // All generations share chronological storage. Even a deleted
            // target beyond the gap proves that the phrase is complete.
            if earliest_event_ns.saturating_sub(event.timestamp_ns) > gap_limit {
                break;
            }
            if event.generation != generation {
                continue;
            }
            let Some(lane) = grouped.entry(event.target).or_insert_with(|| {
                if !target_eligible(project, event.target) {
                    return None;
                }
                let provider = if let CaptureAutomationTarget::Device { device, .. } = event.target
                {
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
                Some(CapturedAutomationLane {
                    target: event.target,
                    provider,
                    discrete: false,
                    events: Vec::new(),
                })
            }) else {
                continue;
            };
            if origin.is_some() && origin != &lane.provider {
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
            lane.discrete |= event.discrete;
            lane.events.push(*event);
        }
        let last = last?;
        let lanes = grouped
            .into_values()
            .flatten()
            .filter(|lane| !lane.events.is_empty())
            .map(|mut lane| {
                lane.events.reverse();
                lane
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

pub(crate) fn mixer_points(
    owner: &hex_project::Track,
    target: MixerLaneTarget,
) -> &[MixerAutomationPoint] {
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
        if self.lanes.len() > MAX_PHRASE_EVENTS {
            return Err(INVALID);
        }
        let mut remaining = MAX_PHRASE_EVENTS;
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
                commands.push(Command::from(
                    hex_project::AutomationCommand::ReplaceTrackGainEnvelope { track, points },
                ));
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
                commands.push(Command::from(
                    hex_project::AutomationCommand::SetTrackMixerAutomation {
                        track,
                        target,
                        points,
                    },
                ));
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
                    commands.push(Command::from(
                        hex_project::AutomationCommand::SpliceDeviceAutomationTouch {
                            device,
                            target,
                            vst3_class,
                            spans: vec![span],
                        },
                    ));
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
                    commands.push(Command::from(
                        hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                            device,
                            target,
                            points,
                        },
                    ));
                    if existing_lane.is_some_and(|l| !l.is_reading()) {
                        commands.push(Command::from(
                            hex_project::AutomationCommand::SetDeviceAutomationReadSelection {
                                device,
                                target,
                                selection: AutomationReadSelection::Authored,
                            },
                        ));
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
            | DeviceAutomationTarget::HostBypass
            | DeviceAutomationTarget::Parameter(_) => {
                hex_engine::project_device_automation_target_supported(project, device, target)
            }
        },
    }
}

#[cfg(test)]
mod tests;
