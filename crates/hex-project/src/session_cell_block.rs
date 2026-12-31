//! Edits over one connected block of Console cells.
//!
//! A block is a set of tracks across consecutive scenes. It is edited as one
//! unit, while each clip in it stays separate.
use crate::{
    ClipCommand, Command, Created, Invalid, Project, SceneId, SessionCellContent, TrackId,
};
use std::collections::BTreeSet;

type Cells = BTreeSet<(TrackId, SceneId)>;

/// Scene index of the block's first row.
fn first_row(
    project: &Project,
    tracks: &[TrackId],
    scenes: &[SceneId],
    only: Option<&Cells>,
) -> Result<usize, Invalid> {
    if tracks.iter().collect::<BTreeSet<_>>().len() != tracks.len()
        || tracks.iter().any(|id| project.track(*id).is_none())
    {
        return Err(Invalid("console selection contains an unknown track"));
    }
    let first = scenes
        .first()
        .and_then(|first| project.scenes().iter().position(|s| s.id() == *first))
        .ok_or(Invalid("scene no longer exists"))?;
    let rows = project.scenes()[first..].iter().map(|scene| scene.id());
    if tracks.is_empty() || !rows.take(scenes.len()).eq(scenes.iter().copied()) {
        return Err(Invalid("console selection must be one connected block"));
    }
    if let Some(selected) = only
        && (selected.is_empty()
            || selected
                .iter()
                .any(|(t, s)| !tracks.contains(t) || !scenes.contains(s)))
    {
        return Err(Invalid("console selection lies outside the cell block"));
    }
    Ok(first)
}

pub(crate) fn clear(
    project: &mut Project,
    tracks: &[TrackId],
    scenes: &[SceneId],
    only: Option<&Cells>,
) -> Result<Created, Invalid> {
    first_row(project, tracks, scenes, only)?;
    let tracks: BTreeSet<_> = tracks.iter().collect();
    let scenes: BTreeSet<_> = scenes.iter().collect();
    project.session.cells.retain(|cell| {
        !(tracks.contains(&cell.track)
            && scenes.contains(&cell.scene)
            && only.is_none_or(|set| set.contains(&(cell.track, cell.scene))))
    });
    Ok(Created::None)
}

pub(crate) fn duplicate(
    project: &mut Project,
    tracks: &[TrackId],
    scenes: &[SceneId],
    only: Option<&Cells>,
    alias: bool,
) -> Result<Created, Invalid> {
    let first = first_row(project, tracks, scenes, only)?;
    let includes = |track, scene| only.is_none_or(|set| set.contains(&(track, scene)));
    if !scenes.iter().any(|scene| {
        tracks.iter().any(|track| {
            includes(*track, *scene)
                && matches!(
                    project.session_cell(*track, *scene),
                    Some(SessionCellContent::Midi(_) | SessionCellContent::Audio(_))
                )
        })
    }) {
        return Err(Invalid("selected console cells contain no clips"));
    }
    let occupied: BTreeSet<_> = project
        .session
        .cells
        .iter()
        .filter(|cell| tracks.contains(&cell.track))
        .map(|cell| cell.scene)
        .collect();
    // Rows past the last scene are empty, so a fit always exists.
    let count = project.scenes().len();
    let start = (first + scenes.len()..count)
        .find(|start| {
            project.scenes()[*start..]
                .iter()
                .take(scenes.len())
                .all(|scene| !occupied.contains(&scene.id()))
        })
        .unwrap_or(count);
    for _ in count..start + scenes.len() {
        project.apply(Command::from(ClipCommand::AddScene {
            name: "scene".into(),
        }))?;
    }
    let targets: Vec<_> = project.scenes()[start..]
        .iter()
        .take(scenes.len())
        .map(|scene| scene.id())
        .collect();
    for (&scene, &target) in scenes.iter().zip(&targets) {
        for &track in tracks {
            if !includes(track, scene) {
                continue;
            }
            match project.session_cell(track, scene) {
                None => {}
                Some(SessionCellContent::Stop) => {
                    project.apply(Command::from(ClipCommand::SetSessionStopCell {
                        track,
                        scene: target,
                    }))?;
                }
                Some(_) => {
                    crate::clip_alias_commands::copy_console_clip(
                        project, track, scene, target, alias,
                    )?;
                }
            }
        }
    }
    targets
        .first()
        .map(|scene| Created::SessionCells { scene: *scene })
        .ok_or(Invalid("console selection is empty"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BeatTime, Editor};

    /// Two tracks and three scenes: a clip on the diagonal and one stop cell.
    fn fixture() -> (Editor, Vec<TrackId>, Vec<SceneId>) {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let tracks: Vec<_> = ["a", "b"]
            .into_iter()
            .map(|name| {
                let command = crate::MidiCommand::AddMidiTrack { name: name.into() };
                match editor.execute(Command::from(command)).unwrap() {
                    Created::Track(id) => id,
                    other => panic!("{other:?}"),
                }
            })
            .collect();
        let scenes: Vec<_> = (0..3)
            .map(|_| {
                let command = ClipCommand::AddScene { name: "s".into() };
                match editor.execute(Command::from(command)).unwrap() {
                    Created::Scene(id) => id,
                    other => panic!("{other:?}"),
                }
            })
            .collect();
        for index in 0..2 {
            editor
                .execute(Command::from(ClipCommand::CreateSessionMidiClip {
                    track: tracks[index],
                    scene: scenes[index],
                    name: "clip".into(),
                    source_length: BeatTime::ONE,
                }))
                .unwrap();
        }
        editor
            .execute(Command::from(ClipCommand::SetSessionStopCell {
                track: tracks[1],
                scene: scenes[0],
            }))
            .unwrap();
        (editor, tracks, scenes)
    }

    #[test]
    fn a_block_repeats_below_itself_as_separate_clips_in_one_undo() {
        for alias in [false, true] {
            let (mut editor, tracks, scenes) = fixture();
            let before = editor.project().clone();
            let created = editor
                .execute(Command::from(ClipCommand::DuplicateSessionCells {
                    only: None,
                    tracks: tracks.clone(),
                    scenes: scenes[..2].to_vec(),
                    alias,
                }))
                .unwrap();
            let project = editor.project();
            // One empty row was left, so the block needs one more scene.
            assert_eq!(project.scenes().len(), 4);
            assert_eq!(created, Created::SessionCells { scene: scenes[2] });
            let last = project.scenes()[3].id();
            assert!(matches!(
                project.session_cell(tracks[1], scenes[2]),
                Some(SessionCellContent::Stop)
            ));
            assert!(project.session_cell(tracks[0], last).is_none());
            for (track, from, to) in [
                (tracks[0], scenes[0], scenes[2]),
                (tracks[1], scenes[1], last),
            ] {
                let clip = |scene| match project.session_cell(track, scene) {
                    Some(SessionCellContent::Midi(clip)) => clip.id(),
                    other => panic!("{other:?}"),
                };
                assert_ne!(clip(from), clip(to));
                assert_eq!(project.clip_alias(clip(to)).is_some(), alias);
            }
            assert!(editor.undo());
            assert_eq!(editor.project().session_cells(), before.session_cells());
            assert_eq!(editor.project().scenes(), before.scenes());
        }
    }

    #[test]
    fn a_block_skips_rows_where_any_target_cell_is_taken() {
        let (mut editor, tracks, scenes) = fixture();
        let created = editor
            .execute(Command::from(ClipCommand::DuplicateSessionCells {
                only: None,
                tracks: tracks.clone(),
                scenes: scenes[..1].to_vec(),
                alias: false,
            }))
            .unwrap();
        // Track a is free in the second row, but track b is not.
        assert_eq!(created, Created::SessionCells { scene: scenes[2] });
    }

    #[test]
    fn clearing_a_block_leaves_other_cells_and_refuses_gaps() {
        let (mut editor, tracks, scenes) = fixture();
        let clear = |scenes: Vec<SceneId>| {
            Command::from(ClipCommand::ClearSessionCells {
                only: None,
                tracks: tracks.clone(),
                scenes,
            })
        };
        assert!(editor.execute(clear(vec![scenes[0], scenes[2]])).is_err());
        editor.execute(clear(vec![scenes[0]])).unwrap();
        assert_eq!(editor.project().session_cells().len(), 1);
        assert!(editor.undo());
        assert_eq!(editor.project().session_cells().len(), 3);
    }

    #[test]
    fn additive_edits_skip_unselected_stops_and_refuse_stale_cells_atomically() {
        let (mut editor, tracks, scenes) = fixture();
        let before = editor.project().clone();
        let selection = BTreeSet::from([(tracks[0], scenes[0]), (tracks[1], scenes[1])]);
        let clear = |only| {
            Command::from(ClipCommand::ClearSessionCells {
                tracks: tracks.clone(),
                scenes: scenes[..2].to_vec(),
                only: Some(only),
            })
        };
        assert!(
            editor
                .execute(clear(BTreeSet::from([(tracks[1], scenes[2])])))
                .is_err()
        );
        assert_eq!(editor.project(), &before);
        editor.execute(clear(selection.clone())).unwrap();
        assert_eq!(editor.project().session_cells().len(), 1);
        assert!(matches!(
            editor.project().session_cell(tracks[1], scenes[0]),
            Some(SessionCellContent::Stop)
        ));
        assert!(editor.undo());
        editor
            .execute(Command::from(ClipCommand::DuplicateSessionCells {
                tracks: tracks.clone(),
                scenes: scenes[..2].to_vec(),
                only: Some(selection),
                alias: true,
            }))
            .unwrap();
        assert_eq!(editor.project().session_cells().len(), 5);
        assert!(
            editor
                .project()
                .session_cell(tracks[1], scenes[2])
                .is_none()
        );
    }
}
