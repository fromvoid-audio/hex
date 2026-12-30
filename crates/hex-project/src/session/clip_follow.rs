//! What a console clip does after a number of passes: nothing, or start another
//! clip on its track. The rule belongs to the clip that is playing.
use super::{SessionCellContent, SessionGrid};
use crate::{ClipId, Created, Invalid, TrackId};
use std::collections::BTreeMap;

/// Most passes a clip can play before its follow action.
pub const MAX_CLIP_FOLLOW_PASSES: u16 = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipFollowTarget {
    /// The next clip below on the same track. The last one follows nothing.
    Next,
    /// One clip. The rule rests while that clip is missing or on another track.
    Clip(ClipId),
    /// A random clip from the track's pool: the clips with this kind of rule.
    /// `repeat` lets the same clip play again.
    Pool { repeat: bool },
}

/// Start `target` after `passes` passes, or once a clip that plays once ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClipFollowAction {
    passes: u16,
    target: ClipFollowTarget,
}

impl ClipFollowAction {
    pub fn new(passes: u16, target: ClipFollowTarget) -> Result<Self, Invalid> {
        if passes == 0 || passes > MAX_CLIP_FOLLOW_PASSES {
            return Err(Invalid("clip follow action passes must be in 1..=64"));
        }
        Ok(Self { passes, target })
    }
    pub fn passes(self) -> u16 {
        self.passes
    }
    pub fn target(self) -> ClipFollowTarget {
        self.target
    }
}

/// Sparse persisted form of one clip's follow action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClipFollowActionSnapshot {
    pub clip: u64,
    pub passes: u16,
    pub target: ClipFollowTargetSnapshot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipFollowTargetSnapshot {
    Next,
    Clip(u64),
    Pool { repeat: bool },
}

impl SessionCellContent {
    /// The clip in this cell, or `None` for a stop cell.
    pub fn clip_id(&self) -> Option<ClipId> {
        match self {
            Self::Midi(clip) => Some(clip.id),
            Self::Audio(clip) => Some(clip.id()),
            Self::Stop => None,
        }
    }
    pub fn follow_action(&self) -> Option<ClipFollowAction> {
        match self {
            Self::Midi(clip) => clip.follow,
            Self::Audio(clip) => clip.follow,
            Self::Stop => None,
        }
    }
    /// Whether this clip is in its track's random pool.
    fn pooled(&self) -> bool {
        let target = self.follow_action().map(ClipFollowAction::target);
        matches!(target, Some(ClipFollowTarget::Pool { .. }))
    }
    fn active(&self) -> bool {
        match self {
            Self::Midi(clip) => clip.active,
            Self::Audio(clip) => clip.active(),
            Self::Stop => false,
        }
    }
    fn follow_mut(&mut self) -> Option<&mut Option<ClipFollowAction>> {
        match self {
            Self::Midi(clip) => Some(&mut clip.follow),
            Self::Audio(clip) => Some(&mut clip.follow),
            Self::Stop => None,
        }
    }
}

pub(super) fn set(
    project: &mut crate::Project,
    clip: ClipId,
    action: Option<ClipFollowAction>,
) -> Result<Created, Invalid> {
    let track_of = |id| {
        let cells = &project.session.cells;
        let cell = cells.iter().find(|cell| cell.content.clip_id() == Some(id));
        cell.map(|cell| cell.track)
    };
    let track = track_of(clip).ok_or(Invalid("console clip no longer exists"))?;
    if let Some(ClipFollowTarget::Clip(target)) = action.map(ClipFollowAction::target)
        && (target == clip || track_of(target) != Some(track))
    {
        return Err(Invalid(
            "a clip can only be followed by another clip on its track",
        ));
    }
    let cells = &mut project.session.cells;
    let follow = cells
        .iter_mut()
        .find(|cell| cell.content.clip_id() == Some(clip))
        .and_then(|cell| cell.content.follow_mut())
        .ok_or(Invalid("console clip no longer exists"))?;
    *follow = action;
    Ok(Created::None)
}

/// Point pasted rules at the pasted clips. A target left behind clears the rule.
pub(crate) fn remap(content: &mut SessionCellContent, copies: &BTreeMap<ClipId, ClipId>) {
    let Some(follow) = content.follow_mut() else {
        return;
    };
    if let Some(action) = follow
        && let ClipFollowTarget::Clip(target) = action.target
    {
        *follow = copies.get(&target).map(|&copy| ClipFollowAction {
            target: ClipFollowTarget::Clip(copy),
            ..*action
        });
    }
}

pub(crate) fn capture(grid: &SessionGrid) -> Vec<ClipFollowActionSnapshot> {
    let mut entries: Vec<_> = grid
        .cells
        .iter()
        .filter_map(|cell| {
            let action = cell.content.follow_action()?;
            Some(ClipFollowActionSnapshot {
                clip: cell.content.clip_id()?.value(),
                passes: action.passes,
                target: match action.target {
                    ClipFollowTarget::Next => ClipFollowTargetSnapshot::Next,
                    ClipFollowTarget::Clip(clip) => ClipFollowTargetSnapshot::Clip(clip.value()),
                    ClipFollowTarget::Pool { repeat } => ClipFollowTargetSnapshot::Pool { repeat },
                },
            })
        })
        .collect();
    entries.sort_by_key(|entry| entry.clip);
    entries
}

pub(crate) fn restore(
    grid: &mut SessionGrid,
    entries: &[ClipFollowActionSnapshot],
) -> Result<(), Invalid> {
    if entries.is_empty() {
        return Ok(());
    }
    if entries.windows(2).any(|pair| pair[0].clip >= pair[1].clip) {
        return Err(Invalid(
            "clip follow actions must have unique ascending clip ids",
        ));
    }
    let mut restored = 0;
    for cell in &mut grid.cells {
        let Some(clip) = cell.content.clip_id() else {
            continue;
        };
        let Ok(index) = entries.binary_search_by_key(&clip.value(), |entry| entry.clip) else {
            continue;
        };
        let entry = entries[index];
        // A missing target is kept: undoing its removal brings the rule back.
        let target = match entry.target {
            ClipFollowTargetSnapshot::Next => ClipFollowTarget::Next,
            ClipFollowTargetSnapshot::Clip(target) if target == entry.clip => {
                return Err(Invalid("a clip cannot follow itself"));
            }
            ClipFollowTargetSnapshot::Clip(target) => ClipFollowTarget::Clip(ClipId(target)),
            ClipFollowTargetSnapshot::Pool { repeat } => ClipFollowTarget::Pool { repeat },
        };
        if let Some(follow) = cell.content.follow_mut() {
            *follow = Some(ClipFollowAction::new(entry.passes, target)?);
            restored += 1;
        }
    }
    if restored != entries.len() {
        return Err(Invalid("clip follow action references an unknown clip"));
    }
    Ok(())
}

/// The clips on `track` in scene order, for finding what follows what.
pub struct TrackFollowOrder(Vec<FollowRow>);

struct FollowRow {
    clip: ClipId,
    active: bool,
    pooled: bool,
}

impl TrackFollowOrder {
    /// The clip `action` starts when `clip` is playing, if there is one now.
    /// A pool has no single one: see [`Self::pool`].
    pub fn target(&self, clip: ClipId, action: ClipFollowAction) -> Option<ClipId> {
        match action.target {
            ClipFollowTarget::Clip(target) => (target != clip
                && self.0.iter().any(|row| row.clip == target && row.active))
            .then_some(target),
            ClipFollowTarget::Next => {
                let position = self.0.iter().position(|row| row.clip == clip)?;
                let below = self.0.get(position + 1..)?;
                below.iter().find(|row| row.active).map(|row| row.clip)
            }
            ClipFollowTarget::Pool { .. } => None,
        }
    }

    /// The clips in the track's random pool that can play now, in scene order.
    pub fn pool(&self) -> impl Iterator<Item = ClipId> {
        let members = self.0.iter().filter(|row| row.pooled && row.active);
        members.map(|row| row.clip)
    }
}

impl crate::Project {
    pub fn has_clip_follow_actions(&self) -> bool {
        let mut cells = self.session.cells.iter();
        cells.any(|cell| cell.content.follow_action().is_some())
    }

    pub fn has_clip_follow_pools(&self) -> bool {
        self.session.cells.iter().any(|cell| cell.content.pooled())
    }

    /// Every clip follow rule, in ascending clip order.
    pub fn clip_follow_actions(&self) -> Vec<ClipFollowActionSnapshot> {
        capture(&self.session)
    }

    pub fn track_follow_order(&self, track: TrackId) -> TrackFollowOrder {
        let scenes: BTreeMap<_, _> = self
            .session
            .scenes
            .iter()
            .enumerate()
            .map(|(index, scene)| (scene.id, index))
            .collect();
        let mut rows: Vec<_> = self
            .session
            .cells
            .iter()
            .filter(|cell| cell.track == track)
            .filter_map(|cell| {
                let clip = cell.content.clip_id()?;
                let row = FollowRow {
                    clip,
                    active: cell.content.active(),
                    pooled: cell.content.pooled(),
                };
                Some((scenes.get(&cell.scene)?, row))
            })
            .collect();
        rows.sort_unstable_by_key(|&(scene, _)| scene);
        TrackFollowOrder(rows.into_iter().map(|(_, row)| row).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BeatTime, ClipCommand, Command, Editor, MidiCommand, Project, SceneId};

    fn clip(editor: &mut Editor, track: TrackId, scene: SceneId) -> ClipId {
        let create = ClipCommand::CreateSessionMidiClip {
            track,
            scene,
            name: "clip".into(),
            source_length: BeatTime::from_quarters(4).unwrap(),
        };
        let Created::SessionClip(clip) = editor.execute(Command::from(create)).unwrap() else {
            panic!("clip")
        };
        clip
    }

    fn three_clips() -> (Editor, TrackId, [ClipId; 3], [SceneId; 3]) {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
        let add_track = MidiCommand::AddMidiTrack { name: "one".into() };
        let Created::Track(track) = editor.execute(Command::from(add_track)).unwrap() else {
            panic!("track")
        };
        let scenes = ["a", "b", "c"].map(|name| {
            let add = ClipCommand::AddScene { name: name.into() };
            let Created::Scene(scene) = editor.execute(Command::from(add)).unwrap() else {
                panic!("scene")
            };
            scene
        });
        let clips = scenes.map(|scene| clip(&mut editor, track, scene));
        (editor, track, clips, scenes)
    }

    fn follow(clip: ClipId, passes: u16, target: ClipFollowTarget) -> Command {
        Command::from(ClipCommand::SetClipFollowAction {
            clip,
            action: Some(ClipFollowAction::new(passes, target).unwrap()),
        })
    }

    fn target(editor: &Editor, track: TrackId, clip: ClipId) -> Option<ClipId> {
        let project = editor.project();
        let cell = project
            .session_cells()
            .iter()
            .find(|cell| cell.content().clip_id() == Some(clip))?;
        let action = cell.content().follow_action()?;
        project.track_follow_order(track).target(clip, action)
    }

    #[test]
    fn next_skips_muted_clips_and_ends_with_the_track() {
        let (mut editor, track, [a, b, c], _) = three_clips();
        assert!(!editor.project().has_clip_follow_actions());
        for clip in [a, c] {
            let command = follow(clip, 2, ClipFollowTarget::Next);
            editor.execute(command).unwrap();
        }
        assert_eq!(target(&editor, track, a), Some(b));
        assert_eq!(target(&editor, track, c), None);
        let mute = ClipCommand::SetClipActive {
            clip: b,
            active: false,
        };
        editor.execute(Command::from(mute)).unwrap();
        assert_eq!(target(&editor, track, a), Some(c));
    }

    #[test]
    fn a_rule_rests_while_its_target_is_gone_and_returns_with_undo() {
        let (mut editor, track, [a, _, c], scenes) = three_clips();
        editor
            .execute(follow(a, 1, ClipFollowTarget::Clip(c)))
            .unwrap();
        assert_eq!(target(&editor, track, a), Some(c));
        let clear = ClipCommand::ClearSessionCell {
            track,
            scene: scenes[2],
        };
        editor.execute(Command::from(clear)).unwrap();
        assert_eq!(target(&editor, track, a), None);
        let project = editor.project();
        assert_eq!(
            &Project::from_snapshot(project.snapshot()).unwrap(),
            project
        );
        assert!(editor.undo());
        assert_eq!(target(&editor, track, a), Some(c));
        assert!(editor.undo());
        assert!(!editor.project().has_clip_follow_actions());
        assert!(editor.redo());
        assert_eq!(target(&editor, track, a), Some(c));
    }

    #[test]
    fn the_pool_holds_the_playable_clips_with_a_random_rule() {
        let (mut editor, track, [a, b, c], _) = three_clips();
        let pool = |editor: &Editor| -> Vec<_> {
            editor.project().track_follow_order(track).pool().collect()
        };
        assert!(!editor.project().has_clip_follow_pools());
        for (clip, repeat) in [(c, false), (a, true)] {
            let command = follow(clip, 2, ClipFollowTarget::Pool { repeat });
            editor.execute(command).unwrap();
        }
        editor
            .execute(follow(b, 2, ClipFollowTarget::Next))
            .unwrap();
        assert!(editor.project().has_clip_follow_pools());
        assert_eq!(pool(&editor), [a, c]);
        let project = editor.project();
        assert_eq!(
            &Project::from_snapshot(project.snapshot()).unwrap(),
            project
        );
        let mute = ClipCommand::SetClipActive {
            clip: a,
            active: false,
        };
        editor.execute(Command::from(mute)).unwrap();
        assert_eq!(pool(&editor), [c]);
        assert!(editor.undo());
        assert_eq!(pool(&editor), [a, c]);
    }

    #[test]
    fn invalid_rules_are_refused() {
        let (mut editor, _, [a, _, _], scenes) = three_clips();
        assert!(ClipFollowAction::new(0, ClipFollowTarget::Next).is_err());
        assert!(ClipFollowAction::new(65, ClipFollowTarget::Next).is_err());
        let add_track = MidiCommand::AddMidiTrack { name: "two".into() };
        let Created::Track(other) = editor.execute(Command::from(add_track)).unwrap() else {
            panic!("track")
        };
        let elsewhere = clip(&mut editor, other, scenes[0]);
        for target in [a, elsewhere] {
            let command = follow(a, 1, ClipFollowTarget::Clip(target));
            assert!(editor.execute(command).is_err());
        }
        let mut snapshot = editor.project().snapshot();
        snapshot.clip_follow_actions = vec![ClipFollowActionSnapshot {
            clip: u64::MAX,
            passes: 1,
            target: ClipFollowTargetSnapshot::Next,
        }];
        assert!(Project::from_snapshot(snapshot).is_err());
    }
}
