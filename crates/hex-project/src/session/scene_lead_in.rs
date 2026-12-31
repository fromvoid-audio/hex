//! The clip a console scene plays right before it starts. It ends where the
//! scene begins.
use super::{Scene, SessionCell, SessionCellContent, SessionGrid};
use crate::{ClipId, Created, Invalid, Project, SceneId, TrackId};

/// Sparse persisted form of one scene's lead-in clip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SceneLeadInSnapshot {
    pub scene: u64,
    pub clip: u64,
}

impl Scene {
    /// The chosen clip, also while it cannot play. See
    /// [`Project::playable_lead_in`].
    pub fn lead_in(&self) -> Option<ClipId> {
        self.lead_in
    }
}

impl SessionCellContent {
    /// Whether a playable clip ends by itself.
    fn plays_once(&self) -> bool {
        match self {
            Self::Midi(clip) => clip.active && !clip.source.looping(),
            Self::Audio(clip) => clip.active() && clip.loop_range.is_none(),
            Self::Stop => false,
        }
    }
}

fn can_lead(project: &Project, scene: SceneId, cell: &SessionCell) -> bool {
    cell.content.plays_once() && project.session_cell(cell.track, scene).is_none()
}

pub(super) fn set(
    project: &mut Project,
    scene: SceneId,
    clip: Option<ClipId>,
) -> Result<Created, Invalid> {
    if let Some(clip) = clip {
        let mut cells = project.session.cells.iter();
        let cell = cells
            .find(|cell| cell.content.clip_id() == Some(clip))
            .ok_or(Invalid("console clip no longer exists"))?;
        if !cell.content.plays_once() {
            return Err(Invalid("a lead-in clip must play once"));
        }
        if !can_lead(project, scene, cell) {
            return Err(Invalid(
                "a lead-in clip needs a track the scene leaves alone",
            ));
        }
    }
    let mut scenes = project.session.scenes.iter_mut();
    let target = scenes
        .find(|item| item.id == scene)
        .ok_or(Invalid("scene no longer exists"))?;
    target.lead_in = clip;
    Ok(Created::None)
}

pub(crate) fn capture(grid: &SessionGrid) -> Vec<SceneLeadInSnapshot> {
    let mut entries: Vec<_> = grid
        .scenes
        .iter()
        .filter_map(|scene| {
            Some(SceneLeadInSnapshot {
                scene: scene.id.value(),
                clip: scene.lead_in?.value(),
            })
        })
        .collect();
    entries.sort_by_key(|entry| entry.scene);
    entries
}

pub(crate) fn restore(
    grid: &mut SessionGrid,
    entries: &[SceneLeadInSnapshot],
) -> Result<(), Invalid> {
    if entries
        .windows(2)
        .any(|pair| pair[0].scene >= pair[1].scene)
    {
        return Err(Invalid(
            "scene lead-ins must have unique ascending scene ids",
        ));
    }
    for entry in entries {
        let mut scenes = grid.scenes.iter_mut();
        // A missing clip is kept: undoing its removal brings the lead-in back.
        scenes
            .find(|scene| scene.id.value() == entry.scene)
            .ok_or(Invalid("scene lead-in references an unknown scene"))?
            .lead_in = Some(ClipId(entry.clip));
    }
    Ok(())
}

impl Project {
    /// Every scene's lead-in clip, in ascending scene order.
    pub fn scene_lead_ins(&self) -> Vec<SceneLeadInSnapshot> {
        capture(&self.session)
    }

    /// The clips that can lead into `scene`: they play once, on a track where
    /// the scene has no cell.
    pub fn lead_in_choices(
        &self,
        scene: SceneId,
    ) -> impl Iterator<Item = (TrackId, ClipId, &SessionCellContent)> {
        self.session
            .cells
            .iter()
            .filter(move |cell| can_lead(self, scene, cell))
            .filter_map(|cell| Some((cell.track, cell.content.clip_id()?, &cell.content)))
    }

    /// The lead-in of `scene` with its track, unless it cannot play now.
    pub fn playable_lead_in(
        &self,
        scene: SceneId,
    ) -> Option<(TrackId, ClipId, &SessionCellContent)> {
        let mut scenes = self.session.scenes.iter();
        let clip = scenes.find(|item| item.id == scene)?.lead_in?;
        let mut cells = self.session.cells.iter();
        let cell = cells.find(|cell| cell.content.clip_id() == Some(clip))?;
        can_lead(self, scene, cell).then_some((cell.track, clip, &cell.content))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClipCommand, Command, Editor, SessionAudioLoop, TrackCommand};

    struct Fixture {
        editor: Editor,
        scenes: [SceneId; 2],
        /// On its own track, in the first scene.
        riser: ClipId,
        /// In the second scene, on the other track.
        busy: ClipId,
    }

    fn fixture() -> Fixture {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
        let mut run = |command: Command| editor.execute(command).unwrap();
        let [lead, fx] = ["lead", "fx"].map(|name| {
            let add = TrackCommand::AddTrack { name: name.into() };
            let Created::Track(track) = run(Command::from(add)) else {
                panic!("track")
            };
            track
        });
        let scenes = ["a", "b"].map(|name| {
            let add = ClipCommand::AddScene { name: name.into() };
            let Created::Scene(scene) = run(Command::from(add)) else {
                panic!("scene")
            };
            scene
        });
        let add_asset = ClipCommand::AddAsset {
            path: "riser.wav".into(),
            sample_rate: 48_000,
            frames: 480,
        };
        let Created::Asset(asset) = run(Command::from(add_asset)) else {
            panic!("asset")
        };
        let [riser, busy] = [(fx, scenes[0]), (lead, scenes[1])].map(|(track, scene)| {
            let create = ClipCommand::CreateSessionAudioClip {
                track,
                scene,
                name: "clip".into(),
                asset,
                source_start: 0,
                source_end: 480,
            };
            let Created::SessionClip(clip) = run(Command::from(create)) else {
                panic!("clip")
            };
            run(Command::from(ClipCommand::SetSessionAudioClipLoop {
                clip,
                loop_range: None,
            }));
            clip
        });
        Fixture {
            editor,
            scenes,
            riser,
            busy,
        }
    }

    impl Fixture {
        fn loop_riser(&mut self) {
            let command = ClipCommand::SetSessionAudioClipLoop {
                clip: self.riser,
                loop_range: Some(SessionAudioLoop::new(0, 480).unwrap()),
            };
            self.editor.execute(Command::from(command)).unwrap();
        }

        fn set(&mut self, scene: SceneId, clip: Option<ClipId>) -> Result<Created, Invalid> {
            let command = ClipCommand::SetSceneLeadIn { scene, clip };
            self.editor.execute(Command::from(command))
        }

        fn playable(&self) -> Option<ClipId> {
            let project = self.editor.project();
            project
                .playable_lead_in(self.scenes[1])
                .map(|(_, clip, _)| clip)
        }
    }

    #[test]
    fn a_lead_in_rests_while_it_cannot_play_and_survives_undo_and_snapshots() {
        let mut fixture = fixture();
        let [first, second] = fixture.scenes;
        fixture.set(second, Some(fixture.riser)).unwrap();
        assert_eq!(fixture.playable(), Some(fixture.riser));
        fixture.loop_riser();
        assert_eq!(fixture.playable(), None);
        assert!(fixture.editor.undo());
        let track = fixture.editor.project().tracks()[1].id();
        let clear = ClipCommand::ClearSessionCell {
            track,
            scene: first,
        };
        fixture.editor.execute(Command::from(clear)).unwrap();
        assert_eq!(fixture.playable(), None);
        let project = fixture.editor.project();
        let restored = Project::from_snapshot(project.snapshot()).unwrap();
        assert_eq!(&restored, project);
        assert!(fixture.editor.undo());
        assert_eq!(fixture.playable(), Some(fixture.riser));
        fixture.set(second, None).unwrap();
        assert_eq!(fixture.playable(), None);
        assert!(fixture.editor.project().scene_lead_ins().is_empty());
        assert!(fixture.editor.undo());
        assert_eq!(fixture.playable(), Some(fixture.riser));
    }

    #[test]
    fn clips_that_cannot_lead_in_are_refused() {
        let mut fixture = fixture();
        let [first, second] = fixture.scenes;
        assert!(fixture.set(second, Some(fixture.busy)).is_err());
        assert!(fixture.set(second, Some(ClipId(u64::MAX))).is_err());
        // The first scene already uses the riser's track.
        assert!(fixture.set(first, Some(fixture.riser)).is_err());
        fixture.loop_riser();
        assert!(fixture.set(second, Some(fixture.riser)).is_err());
        assert!(fixture.editor.project().scene_lead_ins().is_empty());
        let mut snapshot = fixture.editor.project().snapshot();
        snapshot.scene_lead_ins = vec![SceneLeadInSnapshot {
            scene: u64::MAX,
            clip: 1,
        }];
        assert!(Project::from_snapshot(snapshot).is_err());
    }
}
