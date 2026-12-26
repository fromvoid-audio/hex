//! Scheduling the clip that leads into a queued scene. It is an ordinary queued
//! launch that ends on the scene's boundary, dropped when the scene is.
use super::*;
use crate::MidiTiming;
use crate::session_inventory::scene_lead_in::{LeadInLength, PreparedLeadIn};

/// Fraction of a second a lead-in waits at least, for its media to load.
const NOTICE: u64 = 20;

#[derive(Clone, Copy)]
pub(super) struct LeadInStart {
    pub(super) prepared: PreparedLeadIn,
    pub(super) frame: u64,
    pub(super) beat: BeatTime,
}

/// The first boundary that leaves room for the lead-in, and where it starts.
#[derive(Clone, Copy)]
pub(super) struct LeadInPlan {
    pub(super) boundary: (u64, BeatTime),
    pub(super) start: LeadInStart,
}

impl SessionPlayback {
    /// `None` when the scene has no lead-in that can play, or while stopped: a
    /// scene then starts at once.
    pub(super) fn plan_lead_in(
        &self,
        scene: SceneId,
        quantization: LaunchQuantization,
    ) -> Result<Option<LeadInPlan>, SessionPlaybackError> {
        let Some(prepared) = self
            .revision
            .session()
            .scene_lead_in(scene)
            .filter(|_| self.clocks.playing)
        else {
            return Ok(None);
        };
        let overflow = SessionPlaybackError::ArithmeticOverflow;
        let timing = self.timing_view();
        let beat_at = |frame| {
            let beat = timing.frame_to_beat(frame);
            beat.map_err(|_| SessionPlaybackError::TempoConversion)
        };
        let frame_at = |beat| {
            let frame = timing.beat_to_frame(beat);
            frame.map_err(|_| SessionPlaybackError::TempoConversion)
        };
        let notice = u64::from(self.revision.arrangement().sample_rate()) / NOTICE;
        let earliest = self
            .clocks
            .performance_frame
            .checked_add(notice)
            .ok_or(overflow)?;
        let end = match prepared.length {
            LeadInLength::Frames(frames) => earliest.checked_add(frames),
            LeadInLength::Beats(beats) => {
                let end = beat_at(earliest)?.raw().checked_add(beats);
                Some(frame_at(BeatTime::from_raw(end.ok_or(overflow)?))?)
            }
        };
        let boundary = self.scheduled_from(quantization, end.ok_or(overflow)?)?;
        let (frame, beat) = match prepared.length {
            LeadInLength::Frames(frames) => {
                let frame = boundary.0.checked_sub(frames).ok_or(overflow)?;
                (frame, beat_at(frame)?)
            }
            LeadInLength::Beats(beats) => {
                let beat = boundary.1.raw().checked_sub(beats).ok_or(overflow)?;
                let beat = BeatTime::from_raw(beat);
                (frame_at(beat)?, beat)
            }
        };
        let start = LeadInStart {
            prepared,
            frame,
            beat,
        };
        Ok(Some(LeadInPlan { boundary, start }))
    }

    /// Queue the lead-in in the scratch routes, for a scene queued there.
    pub(super) fn queue_lead_in(
        &mut self,
        scene: SceneId,
        start: LeadInStart,
        moment: TransitionMoment,
        note_chase: crate::NoteChase,
    ) -> Result<(), SessionPlaybackError> {
        let clip = start.prepared.clip;
        let index = self.route_index(start.prepared.track)?;
        let moment = TransitionMoment {
            target_frame: start.frame,
            target_beat: start.beat,
            ..moment
        };
        let from = self.revision.session().clip_scene(clip);
        let target = RouteTarget::Session(clip);
        self.set_route(index, target, from, moment, None, note_chase)?;
        if let Some(pending) = &mut self.scratch.routes[index].pending {
            pending.leads_into = Some(scene);
        }
        Ok(())
    }
}

/// Drop queued lead-ins whose scene is no longer queued. True if one was.
pub(super) fn drop_orphans(routes: &mut [TrackRoute]) -> bool {
    let mut dropped = false;
    for index in 0..routes.len() {
        let Some(scene) = routes[index].pending.and_then(|pending| pending.leads_into) else {
            continue;
        };
        let queued = routes.iter().any(|route| {
            route
                .pending
                .is_some_and(|other| other.leads_into.is_none() && other.scene == Some(scene))
        });
        if !queued {
            routes[index].pending = None;
            dropped = true;
        }
    }
    dropped
}

/// Drop every queued lead-in: another scene takes over.
pub(super) fn drop_all(routes: &mut [TrackRoute]) {
    for route in routes {
        if route
            .pending
            .is_some_and(|pending| pending.leads_into.is_some())
        {
            route.pending = None;
        }
    }
}
