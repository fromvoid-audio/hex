//! Clip follow actions while playing. The next start is worked out from the
//! clip that plays, when it was launched and the current rule, so an edit,
//! a stop or another launch never leaves a stale start behind.
use super::*;
use crate::MidiTiming;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ClipFollowStart {
    pub(super) frame: u64,
    pub(super) beat: BeatTime,
    pub(super) target: ClipId,
}

impl ClipFollowStart {
    pub(super) fn route(self) -> (RouteTarget, BeatTime, crate::NoteChase) {
        let target = RouteTarget::Session(self.target);
        (target, self.beat, crate::NoteChase::On)
    }
}

/// Spreads neighboring numbers over the whole range.
fn mix(value: u64) -> u64 {
    let value = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

impl SessionPlayback {
    /// When and what `owner` starts next, at or after `from`. A random choice
    /// depends only on the clip, its launch and the playback run, so looking
    /// ahead for streaming finds the clip that will start.
    pub(super) fn clip_follow_start(
        &self,
        owner: RouteOwner,
        from: u64,
        anchor: Option<SessionClockAnchor>,
    ) -> Option<ClipFollowStart> {
        let session = self.revision.session();
        if !session.has_clip_follows() {
            return None;
        }
        let random = |clip: ClipId, launch: u64| {
            let state = clip.value() ^ self.clocks.run.rotate_left(32);
            mix(mix(state) ^ launch)
        };
        let timing = timing_view_for(session, self.periodic_tempo(), anchor);
        match owner {
            RouteOwner::Session { clip, origin, .. } => {
                let follow = session.clip_follow(clip)?;
                let now = timing.frame_to_beat(from).ok()?;
                let floor = origin.elapsed_at_anchor.raw();
                let elapsed = origin.elapsed_at(now).map_or(floor, BeatTime::raw);
                // Moving the anchor along the same playback keeps this launch.
                let launch = origin.performance_anchor.raw().wrapping_sub(floor);
                let target = follow.target(random(clip, launch))?;
                follow.candidates(elapsed).find_map(|elapsed| {
                    let since_anchor = elapsed.checked_sub(floor)?;
                    let beat = origin.performance_anchor.raw().checked_add(since_anchor)?;
                    let beat = BeatTime::from_raw(beat);
                    let frame = timing.beat_to_frame(beat).ok()?;
                    (frame >= from).then_some(ClipFollowStart {
                        frame,
                        beat,
                        target,
                    })
                })
            }
            RouteOwner::SessionAudio { clip, launch_frame } => {
                let follow = session.clip_follow(clip)?;
                let target = follow.target(random(clip, launch_frame))?;
                let elapsed = from.saturating_sub(launch_frame);
                let frame = follow
                    .candidates(elapsed)
                    .filter_map(|elapsed| launch_frame.checked_add(elapsed))
                    .find(|frame| *frame >= from)?;
                Some(ClipFollowStart {
                    frame,
                    beat: timing.frame_to_beat(frame).ok()?,
                    target,
                })
            }
            RouteOwner::Arrangement | RouteOwner::Silence => None,
        }
    }

    /// The next start on one track. A queued launch or stop replaces it. A
    /// track fades one clip at a time, so an audio clip shorter than the fade
    /// before it plays on and starts the next one at a later pass.
    pub(super) fn track_clip_follow(
        &self,
        route: &TrackRoute,
        from: u64,
        anchor: Option<SessionClockAnchor>,
    ) -> Option<ClipFollowStart> {
        if route.pending.is_some() {
            return None;
        }
        let from = match (route.owner, route.audio_release) {
            (RouteOwner::SessionAudio { .. }, Some(release)) => from.max(release.end_frame()),
            _ => from,
        };
        self.clip_follow_start(route.owner, from, anchor)
    }

    /// First frame at or after `from` where any track follows on.
    pub(super) fn next_clip_follow(
        &self,
        routes: &[TrackRoute],
        from: u64,
        anchor: Option<SessionClockAnchor>,
    ) -> Option<u64> {
        if !self.revision.session().has_clip_follows() {
            return None;
        }
        routes
            .iter()
            .filter_map(|route| self.track_clip_follow(route, from, anchor))
            .map(|start| start.frame)
            .min()
    }

    /// Where a chunk starting at `frame` must end so that no track follows on
    /// inside it. A clip that starts at `frame` may itself follow on soon.
    pub(super) fn clip_follow_window_end(
        &self,
        routes: &[TrackRoute],
        frame: u64,
        anchor: Option<SessionClockAnchor>,
    ) -> Option<u64> {
        if !self.revision.session().has_clip_follows() {
            return None;
        }
        routes
            .iter()
            .filter_map(|route| {
                let start = self.track_clip_follow(route, frame, anchor)?;
                if start.frame > frame {
                    return Some(start.frame);
                }
                let (target, beat, note_chase) = start.route();
                let owner = self
                    .owner_for_target(target, beat, frame, note_chase)
                    .ok()?;
                let following = self.clip_follow_start(owner, frame, anchor)?;
                Some(following.frame).filter(|next| *next > frame)
            })
            .min()
    }

    /// Queue every start due at `frame` right before due routes apply.
    pub(super) fn stage_due_clip_follows(
        &mut self,
        frame: u64,
        anchor: Option<SessionClockAnchor>,
    ) {
        if !self.revision.session().has_clip_follows() {
            return;
        }
        for index in 0..self.scratch.routes.len() {
            let route = &self.scratch.routes[index];
            let Some(start) = self
                .track_clip_follow(route, frame, anchor)
                .filter(|start| start.frame == frame)
            else {
                continue;
            };
            let (target, beat, note_chase) = start.route();
            self.scratch.routes[index].pending = Some(PendingRoute {
                reset_scene_recall: false,
                note_chase,
                frame,
                beat,
                target,
                scene: self.revision.session().clip_scene(start.target),
                current_reservation: None,
                leads_into: None,
            });
        }
    }
}
