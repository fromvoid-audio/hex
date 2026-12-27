//! Setting a console scene's mixer and effect values on its boundary, as live
//! overrides. Processors, clips and every other control keep running.
//!
//! The latest launched scene owns the values: another scene, or going back to
//! the arrangement, returns them to the project. A control moved by hand is
//! given up until its scene starts again.
use super::*;
use crate::scene_recall::PreparedRecall;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct SceneRecallState {
    current: Option<SceneId>,
    /// Waits for the scene's queued clips.
    queued: Option<SceneId>,
    /// Controls given up, by their index in the current scene.
    dropped: u32,
}

const _: () = assert!(hex_project::MAX_SCENE_RECALL_VALUES <= u32::BITS as usize);

impl SceneRecallState {
    pub(super) fn start(&mut self, scene: Option<SceneId>) {
        *self = Self {
            current: scene,
            ..Self::default()
        };
    }

    pub(super) fn cancel_queued(&mut self) {
        self.queued = None;
    }

    /// A queued launch took effect.
    pub(super) fn route_applied(&mut self, pending: &PendingRoute) {
        if pending.leads_into.is_some() {
            return;
        }
        if matches!(pending.target, RouteTarget::Arrangement) {
            self.start(None);
        } else if self.queued.is_some() && self.queued == pending.scene {
            self.start(self.queued);
        }
    }

    pub(super) fn planned(
        &mut self,
        command: SessionPlaybackCommand,
        immediate: bool,
        routes: &[TrackRoute],
    ) {
        let scene = match command {
            SessionPlaybackCommand::LaunchScene { scene, .. }
            | SessionPlaybackCommand::LaunchSceneWithNoteChase { scene, .. } => Some(scene),
            SessionPlaybackCommand::BackToArrangement { .. } => None,
            _ => return self.drop_orphan(routes),
        };
        self.queued = scene;
        if immediate || !queued(routes, scene) && scene.is_some() {
            self.start(scene);
        }
    }

    /// Forget a queued scene none of whose clips is queued any more.
    pub(super) fn drop_orphan(&mut self, routes: &[TrackRoute]) {
        if self.queued.is_some() && !queued(routes, self.queued) {
            self.queued = None;
        }
    }

    /// Carry the values into a new revision, except those whose control was
    /// moved in the project.
    pub(super) fn continued(self, old: &PreparedRevision, new: &PreparedRevision) -> Self {
        let Some(scene) = self.current else {
            return self;
        };
        let old = old.scene_recall(scene);
        let mut dropped = 0;
        for (index, value) in new.scene_recall(scene).iter().enumerate() {
            let before = old.iter().position(|other| other.same_control(value));
            if before.is_some_and(|before| {
                self.dropped & 1 << before != 0 || !old[before].same_authored(value)
            }) {
                dropped |= 1 << index;
            }
        }
        Self { dropped, ..self }
    }

    /// The values in force.
    fn values(self, revision: &PreparedRevision) -> impl Iterator<Item = PreparedRecall> + '_ {
        let values = self.current.map_or(&[][..], |id| revision.scene_recall(id));
        let kept = values.iter().enumerate();
        kept.filter(move |(index, _)| self.dropped & 1 << index == 0)
            .map(|(_, value)| *value)
    }
}

fn queued(routes: &[TrackRoute], scene: Option<SceneId>) -> bool {
    routes.iter().any(|route| {
        route
            .pending
            .is_some_and(|pending| pending.leads_into.is_none() && pending.scene == scene)
    })
}

impl SessionPlayback {
    /// The scene whose values are in force, and how many.
    pub fn recalled_scene(&self) -> Option<(SceneId, usize)> {
        let state = self.route_state.recall;
        let count = state.values(&self.revision).count();
        state
            .current
            .filter(|_| count > 0)
            .map(|scene| (scene, count))
    }

    /// Bring the live overrides in line with the scene in force. A gesture on
    /// the same control wins. Repeatable, so an abandoned block changes nothing.
    pub(super) fn sync_scene_recall(&mut self) {
        let state = self.scratch.recall;
        let armed = self.revision.gain_recording_track().filter(|_| {
            self.capture_gain.gain_recording_override.is_some()
                || self.scratch.live_gain.audible().is_some()
        });
        self.scratch.mixer_recording.sync_recall(|| {
            state
                .values(&self.revision)
                .filter_map(move |value| match value {
                    PreparedRecall::Mixer {
                        track,
                        control,
                        value,
                        ..
                    } => (armed != Some(track)
                        || control != gain_recording::MixerRecordingControl::Gain)
                        .then_some((track, control, value)),
                    PreparedRecall::Effect { .. } => None,
                })
        });
        let effects = || {
            state
                .values(&self.revision)
                .filter_map(|value| match value {
                    PreparedRecall::Effect {
                        target, operation, ..
                    } => Some((target, operation)),
                    PreparedRecall::Mixer { .. } => None,
                })
        };
        self.native_input.live_native_input.sync_recall(
            effects,
            self.clocks.performance_frame,
            self.revision.arrangement().main_latency_frames(),
        );
    }
}
