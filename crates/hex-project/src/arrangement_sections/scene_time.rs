//! Clip-style edits of a span of Main: scenes are cut, copied, moved and split
//! like clips, while tracks, tempo and song length stay where they are.
use super::{ArrangementSection, MAX_ARRANGEMENT_SECTIONS, validate};
use crate::{BeatTime, Created, Invalid, Project, SectionId};
use std::sync::Arc;

/// Scenes and gaps copied from a span of Main.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneTimeClipboard {
    length: BeatTime,
    /// Covered parts, placed from the start of the span.
    scenes: Vec<ArrangementSection>,
}

impl SceneTimeClipboard {
    pub fn length(&self) -> BeatTime {
        self.length
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SceneTimeEdit {
    /// Remove the covered parts and leave a gap.
    Clear { start: BeatTime, end: BeatTime },
    /// Cut the scenes that cross either edge.
    Split { start: BeatTime, end: BeatTime },
    /// Move the covered parts. Scenes at the destination are trimmed.
    Move {
        start: BeatTime,
        end: BeatTime,
        to: BeatTime,
    },
    /// Place a copy. Scenes at the destination are trimmed.
    Paste {
        copied: Arc<SceneTimeClipboard>,
        at: BeatTime,
    },
}

/// Only commit assigns identities, as for the other scene previews.
const UNASSIGNED: SectionId = SectionId(0);

impl Project {
    /// The scenes covered by `start..end`, trimmed to it.
    pub fn copy_scene_time(
        &self,
        start: BeatTime,
        end: BeatTime,
    ) -> Result<SceneTimeClipboard, Invalid> {
        let scenes = captured(self, start, end)?;
        if scenes.is_empty() {
            return Err(Invalid("the selection has no scenes"));
        }
        Ok(SceneTimeClipboard {
            length: BeatTime::from_raw(end.raw() - start.raw()),
            scenes,
        })
    }
}

/// The covered parts without identities, placed from the start of the span.
pub(super) fn captured(
    project: &Project,
    start: BeatTime,
    end: BeatTime,
) -> Result<Vec<ArrangementSection>, Invalid> {
    let scenes = covered(&project.arrangement_sections, start, end)?;
    Ok(scenes
        .into_iter()
        .map(|scene| ArrangementSection {
            id: UNASSIGNED,
            start: BeatTime::from_raw(scene.start.raw() - start.raw()),
            end: BeatTime::from_raw(scene.end.raw() - start.raw()),
            ..scene
        })
        .collect())
}

/// The parts inside the span. A part keeps its identity only when it is whole.
fn covered(
    scenes: &[ArrangementSection],
    start: BeatTime,
    end: BeatTime,
) -> Result<Vec<ArrangementSection>, Invalid> {
    if start >= end {
        return Err(Invalid("scene selection must have a positive length"));
    }
    Ok(scenes
        .iter()
        .filter(|scene| scene.start < end && scene.end > start)
        .map(|scene| {
            let whole = scene.start >= start && scene.end <= end;
            ArrangementSection {
                id: if whole { scene.id } else { UNASSIGNED },
                start: scene.start.max(start),
                end: scene.end.min(end),
                ..scene.clone()
            }
        })
        .collect())
}

/// Remove `start..end`. The left remainder of a scene keeps its identity.
fn clear(scenes: &mut Vec<ArrangementSection>, start: BeatTime, end: BeatTime) {
    let mut kept = Vec::with_capacity(scenes.len() + 1);
    for scene in scenes.drain(..) {
        let left = scene.start < start;
        if scene.end <= start || scene.start >= end {
            kept.push(scene);
            continue;
        }
        if scene.end > end {
            kept.push(ArrangementSection {
                id: if left { UNASSIGNED } else { scene.id },
                start: end,
                ..scene.clone()
            });
        }
        if left {
            kept.push(ArrangementSection {
                end: start,
                ..scene
            });
        }
    }
    *scenes = kept;
}

fn split(scenes: &mut Vec<ArrangementSection>, at: BeatTime) {
    let crossing = scenes
        .iter_mut()
        .find(|scene| scene.start < at && scene.end > at);
    if let Some(scene) = crossing {
        let right = ArrangementSection {
            id: UNASSIGNED,
            start: at,
            ..scene.clone()
        };
        scene.end = at;
        scenes.push(right);
    }
}

fn place(
    scenes: &mut Vec<ArrangementSection>,
    copied: impl IntoIterator<Item = ArrangementSection>,
    length: BeatTime,
    at: BeatTime,
) -> Result<(), Invalid> {
    let shift = |beat: BeatTime| {
        let shifted = beat.raw().checked_add(at.raw());
        shifted
            .map(BeatTime::from_raw)
            .ok_or(Invalid("scene end overflow"))
    };
    clear(scenes, at, shift(length)?);
    for scene in copied {
        scenes.push(ArrangementSection {
            start: shift(scene.start)?,
            end: shift(scene.end)?,
            ..scene
        });
    }
    Ok(())
}

pub(super) fn preview(
    project: &Project,
    edit: &SceneTimeEdit,
) -> Result<Vec<ArrangementSection>, Invalid> {
    let mut scenes = project.arrangement_sections.to_vec();
    match edit {
        SceneTimeEdit::Clear { start, end } => {
            if covered(&scenes, *start, *end)?.is_empty() {
                return Err(Invalid("the selection has no scenes"));
            }
            clear(&mut scenes, *start, *end);
        }
        SceneTimeEdit::Split { start, end } => {
            split(&mut scenes, *start);
            split(&mut scenes, *end);
            if scenes.len() == project.arrangement_sections.len() {
                return Err(Invalid("no scene crosses the selection edges"));
            }
        }
        SceneTimeEdit::Move { start, end, to } => {
            let mut moved = covered(&scenes, *start, *end)?;
            if moved.is_empty() {
                return Err(Invalid("the selection has no scenes"));
            }
            for scene in &mut moved {
                scene.start = BeatTime::from_raw(scene.start.raw() - start.raw());
                scene.end = BeatTime::from_raw(scene.end.raw() - start.raw());
            }
            clear(&mut scenes, *start, *end);
            let length = BeatTime::from_raw(end.raw() - start.raw());
            place(&mut scenes, moved, length, *to)?;
        }
        SceneTimeEdit::Paste { copied, at } => {
            place(
                &mut scenes,
                copied.scenes.iter().cloned(),
                copied.length,
                *at,
            )?;
        }
    }
    if scenes.len() > MAX_ARRANGEMENT_SECTIONS {
        return Err(Invalid("arrangement section limit reached"));
    }
    scenes.sort_by_key(|scene| scene.start);
    validate(&scenes, project.tempo_map())?;
    Ok(scenes)
}

pub(super) fn apply(project: &mut Project, edit: &SceneTimeEdit) -> Result<Created, Invalid> {
    let mut scenes = preview(project, edit)?;
    for scene in &mut scenes {
        if scene.id == UNASSIGNED {
            scene.id = SectionId(project.allocate_id()?);
        }
    }
    project.arrangement_sections = scenes.into();
    Ok(Created::None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Command, Editor, ElementColor, SectionCommand};

    fn beat(value: u64) -> BeatTime {
        BeatTime::from_quarters(value).unwrap()
    }

    /// "a" on beats 0..4, "b" on 4..8 and a gap before "c" on 12..16.
    fn editor() -> Editor {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        for (name, start) in [("a", 0), ("b", 4), ("c", 12)] {
            let command = SectionCommand::AddArrangementSection {
                name: name.into(),
                color: ElementColor::TRACK_CHOICES[0],
                start: beat(start),
                end: beat(start + 4),
            };
            editor.execute(Command::from(command)).unwrap();
        }
        editor
    }

    fn layout(editor: &Editor) -> Vec<(String, u64, u64)> {
        let quarter = beat(1).raw();
        let scenes = editor.project().arrangement_sections().iter();
        scenes
            .map(|scene| {
                let (start, end) = (scene.start().raw(), scene.end().raw());
                (scene.name().into(), start / quarter, end / quarter)
            })
            .collect()
    }

    fn check(edit: SceneTimeEdit, expected: &[(&str, u64, u64)]) -> Editor {
        let mut editor = editor();
        let before = editor.project().clone();
        editor
            .execute(Command::from(SectionCommand::EditSceneTime(edit)))
            .unwrap();
        let expected: Vec<_> = expected
            .iter()
            .map(|&(name, start, end)| (name.to_owned(), start, end))
            .collect();
        assert_eq!(layout(&editor), expected);
        let after = editor.project().clone();
        let mut ids: Vec<_> = after
            .arrangement_sections()
            .iter()
            .map(|s| s.id())
            .collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), expected.len(), "every scene has its own id");
        assert!(editor.undo());
        assert_eq!(
            editor.project().arrangement_sections(),
            before.arrangement_sections()
        );
        assert!(editor.redo());
        assert_eq!(
            editor.project().arrangement_sections(),
            after.arrangement_sections()
        );
        editor
    }

    #[test]
    fn clearing_removes_only_the_covered_scene_time() {
        let (start, end) = (beat(2), beat(8));
        check(
            SceneTimeEdit::Clear { start, end },
            &[("a", 0, 2), ("c", 12, 16)],
        );
        let (start, end) = (beat(5), beat(6));
        check(
            SceneTimeEdit::Clear { start, end },
            &[("a", 0, 4), ("b", 4, 5), ("b", 6, 8), ("c", 12, 16)],
        );
    }

    #[test]
    fn splitting_cuts_the_scenes_at_both_edges() {
        let (start, end) = (beat(2), beat(6));
        check(
            SceneTimeEdit::Split { start, end },
            &[
                ("a", 0, 2),
                ("a", 2, 4),
                ("b", 4, 6),
                ("b", 6, 8),
                ("c", 12, 16),
            ],
        );
    }

    #[test]
    fn a_pasted_span_keeps_its_gaps_and_trims_what_it_lands_on() {
        let source = editor();
        let copied = Arc::new(source.project().copy_scene_time(beat(6), beat(14)).unwrap());
        assert_eq!(copied.length(), beat(8));
        // Directly after its source, as Duplicate places it.
        check(
            SceneTimeEdit::Paste {
                copied: Arc::clone(&copied),
                at: beat(14),
            },
            &[
                ("a", 0, 4),
                ("b", 4, 8),
                ("c", 12, 14),
                ("b", 14, 16),
                ("c", 20, 22),
            ],
        );
        check(
            SceneTimeEdit::Paste {
                copied,
                at: beat(1),
            },
            &[("a", 0, 1), ("b", 1, 3), ("c", 7, 9), ("c", 12, 16)],
        );
    }

    #[test]
    fn a_moved_scene_keeps_its_identity_even_over_its_old_place() {
        let b = editor().project().arrangement_sections()[1].id();
        let moved = check(
            SceneTimeEdit::Move {
                start: beat(4),
                end: beat(8),
                to: beat(2),
            },
            &[("a", 0, 2), ("b", 2, 6), ("c", 12, 16)],
        );
        assert_eq!(moved.project().arrangement_sections()[1].id(), b);
    }

    #[test]
    fn an_empty_selection_changes_nothing() {
        let mut editor = editor();
        assert!(editor.project().copy_scene_time(beat(8), beat(12)).is_err());
        for edit in [
            SceneTimeEdit::Clear {
                start: beat(8),
                end: beat(12),
            },
            SceneTimeEdit::Move {
                start: beat(4),
                end: beat(4),
                to: beat(0),
            },
        ] {
            let before = layout(&editor);
            let command = Command::from(SectionCommand::EditSceneTime(edit));
            assert!(editor.execute(command).is_err());
            assert_eq!(layout(&editor), before);
        }
    }
}
