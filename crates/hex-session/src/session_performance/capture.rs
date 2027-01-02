//! Bounded accumulator for confirmed Console route transitions.

use super::timeline::{SessionPerformanceTake, resolve};
use hex_engine::{AppliedSessionRouteTarget, AppliedSessionRouteTransition};
use hex_project::{BeatTime, Project, TempoMap, TrackId};
use std::collections::{BTreeMap, BTreeSet};

/// Limit the control-side event log to one project clip budget. Playback
/// continues when this fills. The next unconfirmed section is never written.
pub const MAX_SESSION_PERFORMANCE_EVENTS: usize = hex_project::MAX_CLIPS;

/// An applied route transition with the output and transport run it belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeliveredRouteTransition {
    pub output_identity: u64,
    pub transport_epoch: u64,
    pub transition: AppliedSessionRouteTransition,
}

/// Where a playing transport is. Both frames belong to one callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionPerformanceClock {
    pub output_identity: u64,
    pub transport_epoch: u64,
    pub performance_frame: u64,
    pub content_frame: u64,
    /// Active half-open Arrangement loop, if the transport loops.
    pub loop_region: Option<(u64, u64)>,
}

/// The clock and the applied owner of every recorded track at the start.
#[derive(Clone, Debug)]
pub struct SessionPerformanceStart {
    pub clock: SessionPerformanceClock,
    /// Console beat at the start, on the clock that clip launches use.
    pub performance_beat: BeatTime,
    pub routes: Vec<(TrackId, AppliedSessionRouteTarget)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionPerformanceError {
    /// The callback or this take ran out of room, so a launch is missing.
    Overflow,
    /// The tempo or sample rate no longer matches the recorded frames.
    TempoChanged,
    ClipRemoved,
    TrackRemoved,
    InvalidTiming,
}

impl std::fmt::Display for SessionPerformanceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Overflow => "too many launches to record",
            Self::TempoChanged => "the tempo changed while recording",
            Self::ClipRemoved => "a recorded clip was removed",
            Self::TrackRemoved => "a recorded track was removed",
            Self::InvalidTiming => "the recorded timing is not valid",
        })
    }
}

impl std::error::Error for SessionPerformanceError {}

/// One recording, from its start to the last frame the callback confirmed.
#[derive(Clone, Debug)]
pub struct SessionPerformanceCapture {
    pub(super) start: SessionPerformanceClock,
    pub(super) start_beat: BeatTime,
    pub(super) end: u64,
    // The transport snapshot precedes the queue drain. A later callback
    // can publish another transition between those two observations.
    last_clock: u64,
    pub(super) tempo: TempoMap,
    pub(super) routes: BTreeMap<TrackId, AppliedSessionRouteTarget>,
    pub(super) events: Vec<AppliedSessionRouteTransition>,
    changed: BTreeSet<TrackId>,
    ended: bool,
    overflowed: bool,
}

impl SessionPerformanceCapture {
    pub fn new(project: &Project, start: SessionPerformanceStart) -> Self {
        Self {
            start: start.clock,
            start_beat: start.performance_beat,
            end: start.clock.performance_frame,
            last_clock: start.clock.performance_frame,
            tempo: project.tempo_map().clone(),
            routes: start.routes.into_iter().collect(),
            events: Vec::new(),
            changed: BTreeSet::new(),
            ended: false,
            overflowed: false,
        }
    }

    /// Arrangement frame for a performance frame at or after the start.
    pub(super) fn content_at(&self, performance: u64) -> Option<u64> {
        let content = performance
            .checked_sub(self.start.performance_frame)?
            .checked_add(self.start.content_frame)?;
        Some(match self.start.loop_region {
            Some((start, end)) if start < end && self.start.content_frame < end => {
                if content < end {
                    content
                } else {
                    start + (content - end) % (end - start)
                }
            }
            _ => content,
        })
    }

    /// Follow the transport. Returns `false` once the take has ended.
    pub fn observe(&mut self, clock: SessionPerformanceClock) -> bool {
        let same_run = clock.output_identity == self.start.output_identity
            && clock.transport_epoch == self.start.transport_epoch
            && clock.loop_region == self.start.loop_region
            && clock.performance_frame >= self.last_clock
            && self.content_at(clock.performance_frame) == Some(clock.content_frame);
        if same_run && !self.ended {
            self.last_clock = clock.performance_frame;
            self.end = self.end.max(clock.performance_frame);
        } else {
            self.ended = true;
        }
        !self.ended
    }

    /// Add transitions in delivery order. Those of another output or transport
    /// run are not part of this take.
    pub fn record(&mut self, delivered: &[DeliveredRouteTransition], overflowed: bool) {
        if self.ended {
            return;
        }
        // A drain can straddle a gap. It has no proof of which scene was
        // complete, so keep the previous confirmed half-open window intact.
        if overflowed {
            self.overflowed = true;
            self.ended = true;
            return;
        }
        for item in delivered {
            let event = item.transition;
            if item.output_identity != self.start.output_identity
                || item.transport_epoch != self.start.transport_epoch
            {
                continue;
            }
            if event.performance_frame <= self.start.performance_frame
                && !self.changed.contains(&event.track)
                && let Some(owner) = self.routes.get_mut(&event.track)
            {
                *owner = event.target;
                continue;
            }
            if event.performance_frame < self.start.performance_frame {
                continue;
            }
            if self.content_at(event.performance_frame) != Some(event.content_frame) {
                self.ended = true;
                return;
            } else if self.events.len() == MAX_SESSION_PERFORMANCE_EVENTS {
                // Earlier changes at the same sample have zero duration.
                self.overflowed = true;
                self.ended = true;
                return;
            } else {
                if self.changed.insert(event.track) {
                    // An initial snapshot may already show the new owner.
                    // A track added later has no confirmed owner before its
                    // first transition. Leave that part of the timeline alone.
                    self.routes
                        .entry(event.track)
                        .and_modify(|owner| *owner = event.previous)
                        .or_insert(AppliedSessionRouteTarget::Arrangement);
                }
                self.end = self.end.max(event.performance_frame);
                self.events.push(event);
            }
        }
    }

    /// Keep a track subset for explicit recovery. Preserve the same clock,
    /// launch order and any known gaps in both parts of a split.
    pub fn retain_tracks(&mut self, keep: impl Fn(TrackId) -> bool) {
        self.routes.retain(|track, _| keep(*track));
        self.changed.retain(|track| keep(*track));
        self.events.retain(|event| keep(event.track));
    }

    /// Place the take on the timeline of the current project.
    pub fn resolve(
        &self,
        project: &Project,
    ) -> Result<SessionPerformanceTake, SessionPerformanceError> {
        if self.overflowed {
            return Err(SessionPerformanceError::Overflow);
        }
        self.resolve_confirmed(project)
    }

    /// Exclusive end of the last known performance window.
    pub fn confirmed_end(&self) -> u64 {
        self.end
    }

    /// The first performance frame outside the reliable prefix, if a launch
    /// might be missing. Only an explicit recovery may write such a prefix.
    pub fn first_unconfirmed_frame(&self) -> Option<u64> {
        self.overflowed.then_some(self.end)
    }

    /// Resolve only the retained section. Still require the original tempo
    /// and every referenced source, including after a later Undo.
    pub fn resolve_confirmed(
        &self,
        project: &Project,
    ) -> Result<SessionPerformanceTake, SessionPerformanceError> {
        if project.tempo_map() != &self.tempo {
            return Err(SessionPerformanceError::TempoChanged);
        }
        resolve(self, project)
    }
}
