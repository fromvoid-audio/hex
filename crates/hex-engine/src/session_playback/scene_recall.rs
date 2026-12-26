//! Setting a console scene's mixer and effect values on its boundary, as live
//! overrides. Processors, clips and every other control keep running.
//!
//! The latest launched scene owns the values: another scene, or going back to
//! the arrangement, returns them to the project. A control moved by hand is
//! given up until its scene starts again.
//!
//! A scene that morphs moves its continuous values there from where they are.
//! It arrives on the same place of the bar, counted in beats, so a tempo
//! change moves the arrival with the music. Stop and seek arrive at once.
use super::gain_recording::{MixerRecordingControl, MorphStep};
use super::*;
use crate::{
    MidiTiming,
    scene_recall::{PreparedRecall, PreparedSceneRecall},
};

/// Morphs take steps on this grid of performance frames, whatever the block
/// size is.
const MORPH_STEP_FRAMES: u64 = 64;

/// Normalized effect values, by their index in a scene.
type EffectValues = [f32; hex_project::MAX_SCENE_RECALL_VALUES];

/// What a scene had set when the next one started.
#[derive(Clone, Copy, Debug, PartialEq)]
struct HeldScene {
    scene: SceneId,
    dropped: u32,
    values: EffectValues,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Morph {
    start: BeatTime,
    end: BeatTime,
}

impl Morph {
    fn progress(self, beat: BeatTime) -> f32 {
        let past = beat.raw().saturating_sub(self.start.raw()) as f64;
        let length = self.end.raw().saturating_sub(self.start.raw()).max(1);
        (past / length as f64).min(1.0) as f32
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct SceneRecallState {
    current: Option<SceneId>,
    /// Waits for the scene's queued clips.
    queued: Option<SceneId>,
    /// Controls given up, by their index in the current scene.
    dropped: u32,
    /// The current scene started and its first frame is not rendered yet.
    begins: bool,
    /// None starts where the transport is.
    start: Option<BeatTime>,
    before: Option<HeldScene>,
    morph: Option<Morph>,
    /// Where the running step ends.
    step_end: Option<u64>,
    /// Where the effect values started and where they are.
    from: EffectValues,
    values: EffectValues,
}

const _: () = assert!(hex_project::MAX_SCENE_RECALL_VALUES <= u32::BITS as usize);

impl SceneRecallState {
    pub(super) fn start(&mut self, scene: Option<SceneId>, beat: Option<BeatTime>) {
        let before = if self.begins {
            self.before
        } else {
            self.current.map(|scene| HeldScene {
                scene,
                dropped: self.dropped,
                values: self.values,
            })
        };
        *self = Self {
            current: scene,
            begins: true,
            start: beat,
            before,
            ..Self::default()
        };
    }

    pub(super) fn cancel_queued(&mut self) {
        self.queued = None;
    }

    /// The transport moved: a running morph arrives, one that has not begun
    /// starts at the new place.
    pub(super) fn relocated(&mut self) {
        self.start = None;
        self.morph = None;
        self.step_end = None;
    }

    pub(super) fn next_step(&self) -> Option<u64> {
        self.step_end
    }

    /// A queued launch took effect.
    pub(super) fn route_applied(&mut self, pending: &PendingRoute) {
        if pending.leads_into.is_some() {
            return;
        }
        if matches!(pending.target, RouteTarget::Arrangement) {
            self.start(None, None);
        } else if self.queued.is_some() && self.queued == pending.scene {
            self.start(self.queued, Some(pending.beat));
        }
    }

    pub(super) fn planned(
        &mut self,
        command: SessionPlaybackCommand,
        immediate: bool,
        beat: BeatTime,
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
            self.start(scene, immediate.then_some(beat));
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
        let mut next = self;
        if let Some(scene) = self.current {
            next.dropped = 0;
            let values = new.scene_recall(scene).map_or(&[][..], |new| &new.values);
            for (index, value) in values.iter().enumerate() {
                if let PreparedRecall::Effect {
                    travel: Some(travel),
                    ..
                } = value
                {
                    next.from[index] = travel.to;
                    next.values[index] = travel.to;
                }
            }
            carry(old, new, scene, |before, index, authored| {
                if self.dropped & 1 << before != 0 || !authored {
                    next.dropped |= 1 << index;
                }
                next.from[index] = self.from[before];
                next.values[index] = self.values[before];
            });
        }
        if let (Some(held), Some(next)) = (self.before, &mut next.before) {
            next.dropped = 0;
            carry(old, new, held.scene, |before, index, authored| {
                if held.dropped & 1 << before != 0 || !authored {
                    next.dropped |= 1 << index;
                }
                next.values[index] = held.values[before];
            });
        }
        next
    }

    /// The values in force and their index.
    fn values(self, revision: &PreparedRevision) -> impl Iterator<Item = (usize, &PreparedRecall)> {
        let recall = self.current.and_then(|id| revision.scene_recall(id));
        let values = recall.map_or(&[][..], |recall| &recall.values);
        let kept = values.iter().enumerate();
        kept.filter(move |(index, _)| self.dropped & 1 << index == 0)
    }

    /// The normalized value the earlier scene had given to the same control.
    fn held(&self, revision: &PreparedRevision, value: &PreparedRecall) -> Option<f32> {
        let held = self.before?;
        let values = &revision.scene_recall(held.scene)?.values;
        let index = values.iter().position(|other| other.same_control(value))?;
        (held.dropped & 1 << index == 0).then_some(held.values[index])
    }
}

/// Visit the controls `scene` sets in both revisions: the index before and
/// after, and whether the project's own value stayed. A new control is where
/// its scene puts it.
fn carry(
    old: &PreparedRevision,
    new: &PreparedRevision,
    scene: SceneId,
    mut visit: impl FnMut(usize, usize, bool),
) {
    let values = |revision: &PreparedRevision| revision.scene_recall(scene);
    let (Some(old), Some(new)) = (values(old), values(new)) else {
        return;
    };
    for (index, value) in new.values.iter().enumerate() {
        let mut old = old.values.iter();
        if let Some(before) = old.clone().position(|other| other.same_control(value)) {
            let stayed = old.nth(before).is_some_and(|old| old.same_authored(value));
            visit(before, index, stayed);
        }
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

    /// The scene that is morphing and how far it is, from `0.0` to `1.0`.
    pub fn scene_morph(&self) -> Option<(SceneId, f32)> {
        let state = self.route_state.recall;
        let morph = state.morph?;
        state.values(&self.revision).next()?;
        let beat = self.timing_view().frame_to_beat(self.performance_frame());
        Some((state.current?, morph.progress(beat.ok()?)))
    }

    /// The first rendered frame of a scene: where its values come from, and
    /// when they arrive.
    fn begin_scene_recall(
        &self,
        state: &mut SceneRecallState,
        recall: &PreparedSceneRecall,
        frame: u64,
        arrangement_frame: u64,
    ) {
        let timing = self.timing_view();
        let start = state
            .start
            .or_else(|| timing.frame_to_beat(frame).ok())
            .filter(|_| recall.morph_bars > 0);
        state.morph = start.and_then(|start| {
            let end = self.beat_after_bars(start, recall.morph_bars)?;
            Some(Morph { start, end })
        });
        let arrangement_beat = self
            .revision
            .session()
            .timing()
            .frame_to_beat(arrangement_frame);
        for (index, value) in recall.values.iter().enumerate() {
            if let PreparedRecall::Effect {
                travel: Some(travel),
                ..
            } = value
            {
                let automated =
                    || recall.automated(index, arrangement_beat.as_ref().copied().ok()?);
                state.from[index] = state
                    .held(&self.revision, value)
                    .or_else(automated)
                    .unwrap_or(travel.from);
                state.values[index] = travel.to;
            }
        }
    }

    /// The step of a running morph at `frame`.
    fn scene_morph_step(&self, state: &mut SceneRecallState, frame: u64) -> Option<MorphStep> {
        state.step_end = None;
        let morph = state.morph?;
        let timing = self.timing_view();
        let end = timing.beat_to_frame(morph.end).ok();
        let Some(end) = end.filter(|end| *end > frame) else {
            state.morph = None;
            return None;
        };
        let next = (frame / MORPH_STEP_FRAMES + 1) * MORPH_STEP_FRAMES;
        let next = next.min(end);
        state.step_end = Some(next);
        let progress = if next == end {
            1.0
        } else {
            morph.progress(timing.frame_to_beat(next).ok()?)
        };
        Some(MorphStep {
            progress,
            frames: (next - frame) as u32,
        })
    }

    /// Bring the live overrides in line with the scene in force at `frame`. A
    /// gesture on the same control wins. Repeatable, so an abandoned block
    /// changes nothing.
    pub(super) fn sync_scene_recall(&mut self, frame: u64, arrangement_frame: u64) {
        let mut state = self.scratch.recall;
        let begins = std::mem::take(&mut state.begins);
        let recall = state.current.and_then(|id| self.revision.scene_recall(id));
        if begins {
            if let Some(recall) = recall {
                self.begin_scene_recall(&mut state, recall, frame, arrangement_frame);
            }
            state.before = None;
        }
        let step = self.scene_morph_step(&mut state, frame);
        for (index, value) in recall
            .iter()
            .flat_map(|recall| recall.values.iter().enumerate())
        {
            if let PreparedRecall::Effect {
                travel: Some(travel),
                ..
            } = value
            {
                state.values[index] =
                    step.map_or(travel.to, |step| step.between(state.from[index], travel.to));
            }
        }
        self.scratch.recall = state;
        let armed = self.revision.gain_recording_track().filter(|_| {
            self.capture_gain.gain_recording_override.is_some()
                || self.scratch.live_gain.audible().is_some()
        });
        self.scratch.mixer_recording.sync_recall(step, begins, || {
            state
                .values(&self.revision)
                .filter_map(move |(_, value)| match *value {
                    PreparedRecall::Mixer {
                        track,
                        control,
                        value,
                        ..
                    } => (armed != Some(track) || control != MixerRecordingControl::Gain)
                        .then_some((track, control, value)),
                    PreparedRecall::Effect { .. } => None,
                })
        });
        let effects = || {
            state
                .values(&self.revision)
                .filter_map(|(index, value)| match *value {
                    PreparedRecall::Effect {
                        target,
                        operation,
                        travel,
                        ..
                    } => {
                        let between = travel
                            .filter(|_| step.is_some_and(|step| step.progress < 1.0))
                            .and_then(|travel| {
                                travel.operation(target.target(), state.values[index])
                            });
                        Some((target, between.unwrap_or(operation)))
                    }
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
