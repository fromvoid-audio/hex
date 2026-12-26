//! Mixer and device values a console scene sets when it starts. Everything it
//! does not name keeps playing as it is.
use super::{Scene, SessionGrid};
use crate::{
    Created, DeviceAutomationTarget, DeviceId, Invalid, Project, ReturnId, SceneId, TrackId,
};
use std::sync::Arc;

/// Values one scene can set. The audio callback holds this many overrides.
pub const MAX_SCENE_RECALL_VALUES: usize = 32;

/// One control, by stable IDs: moving a device or track keeps its values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SceneRecallTarget<Track = TrackId, Device = DeviceId, Return = ReturnId> {
    /// Linear gain in `0.0..=2.0`.
    Gain(Track),
    /// In `-1.0..=1.0`.
    Balance(Track),
    /// Muted from `0.5`.
    Mute(Track),
    /// Linear gain in `0.0..=2.0`.
    Send(Track, Return),
    /// Normalized to `0.0..=1.0`, like device automation.
    Device(Device, DeviceAutomationTarget),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SceneRecallValue<Target = SceneRecallTarget> {
    pub target: Target,
    pub value: f32,
}

pub type SceneRecallValueSnapshot = SceneRecallValue<SceneRecallTarget<u64, u64, u64>>;

/// Sparse persisted form of one scene's values.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneRecallSnapshot {
    pub scene: u64,
    pub values: Vec<SceneRecallValueSnapshot>,
}

impl<Track, Device, Return> SceneRecallTarget<Track, Device, Return> {
    fn map<T, D, R>(
        self,
        track: impl Fn(Track) -> T,
        device: impl Fn(Device) -> D,
        send: impl Fn(Return) -> R,
    ) -> SceneRecallTarget<T, D, R> {
        use SceneRecallTarget as Target;
        match self {
            Self::Gain(id) => Target::Gain(track(id)),
            Self::Balance(id) => Target::Balance(track(id)),
            Self::Mute(id) => Target::Mute(track(id)),
            Self::Send(id, bus) => Target::Send(track(id), send(bus)),
            Self::Device(id, target) => Target::Device(device(id), target),
        }
    }
}

impl Scene {
    /// In ascending target order, including targets that no longer exist.
    pub fn recall(&self) -> &[SceneRecallValue] {
        &self.recall
    }
}

impl SceneRecallValue {
    fn validate(&self) -> Result<(), Invalid> {
        let range = match self.target {
            SceneRecallTarget::Gain(_) | SceneRecallTarget::Send(..) => 0.0..=2.0,
            SceneRecallTarget::Balance(_) => -1.0..=1.0,
            SceneRecallTarget::Mute(_) => 0.0..=1.0,
            SceneRecallTarget::Device(_, target) => {
                if matches!(target, DeviceAutomationTarget::Vst3 { .. }) {
                    return Err(Invalid("scenes cannot set plug-in parameters"));
                }
                target
                    .validate()
                    .map_err(|_| Invalid("invalid scene value target"))?;
                0.0..=1.0
            }
        };
        if !range.contains(&self.value) {
            return Err(Invalid("scene value is out of range"));
        }
        Ok(())
    }
}

fn ordered(values: &[SceneRecallValue]) -> Result<(), Invalid> {
    if values.len() > MAX_SCENE_RECALL_VALUES {
        return Err(Invalid("scene value limit reached"));
    }
    if values
        .windows(2)
        .any(|pair| pair[0].target >= pair[1].target)
    {
        return Err(Invalid("a scene sets each control once"));
    }
    values.iter().try_for_each(SceneRecallValue::validate)
}

/// Replace the values of `scene`. A target that no longer exists may stay, but
/// not be added.
pub(super) fn set(
    project: &mut Project,
    scene: SceneId,
    mut values: Vec<SceneRecallValue>,
) -> Result<Created, Invalid> {
    values.sort_by_key(|value| value.target);
    ordered(&values)?;
    let scenes = &project.session.scenes;
    let index = scenes
        .iter()
        .position(|item| item.id == scene)
        .ok_or(Invalid("scene no longer exists"))?;
    let known = |target| {
        let mut old = scenes[index].recall.iter();
        old.any(|value| value.target == target)
    };
    if values
        .iter()
        .any(|value| !project.has_recall_target(value.target) && !known(value.target))
    {
        return Err(Invalid("the control no longer exists"));
    }
    project.session.scenes[index].recall = values.into();
    Ok(Created::None)
}

pub(crate) fn capture(grid: &SessionGrid) -> Vec<SceneRecallSnapshot> {
    let mut entries: Vec<_> = grid
        .scenes
        .iter()
        .filter(|scene| !scene.recall.is_empty())
        .map(|scene| SceneRecallSnapshot {
            scene: scene.id.value(),
            values: scene
                .recall
                .iter()
                .map(|value| SceneRecallValue {
                    target: value
                        .target
                        .map(TrackId::value, DeviceId::value, ReturnId::value),
                    value: value.value,
                })
                .collect(),
        })
        .collect();
    entries.sort_by_key(|entry| entry.scene);
    entries
}

pub(crate) fn restore(
    grid: &mut SessionGrid,
    entries: Vec<SceneRecallSnapshot>,
) -> Result<(), Invalid> {
    if entries
        .windows(2)
        .any(|pair| pair[0].scene >= pair[1].scene)
    {
        return Err(Invalid("scene values must have unique ascending scene ids"));
    }
    for entry in entries {
        let values: Arc<[_]> = entry
            .values
            .into_iter()
            .map(|value| SceneRecallValue {
                target: value.target.map(TrackId, DeviceId, ReturnId),
                value: value.value,
            })
            .collect();
        ordered(&values)?;
        if values.is_empty() {
            return Err(Invalid("scene values must not be empty"));
        }
        let mut scenes = grid.scenes.iter_mut();
        // A missing target is kept: undoing its removal brings the value back.
        scenes
            .find(|scene| scene.id.value() == entry.scene)
            .ok_or(Invalid("scene values reference an unknown scene"))?
            .recall = values;
    }
    Ok(())
}

pub(crate) fn none() -> Arc<[SceneRecallValue]> {
    Arc::from([])
}

impl Project {
    /// Every scene that sets values, in ascending scene order.
    pub fn scene_recalls(&self) -> Vec<SceneRecallSnapshot> {
        capture(&self.session)
    }

    /// Whether the control's owner still exists.
    pub fn has_recall_target(&self, target: SceneRecallTarget) -> bool {
        match target {
            SceneRecallTarget::Gain(track)
            | SceneRecallTarget::Balance(track)
            | SceneRecallTarget::Mute(track) => self.track(track).is_some(),
            SceneRecallTarget::Send(track, id) => {
                self.track(track).is_some() && self.return_tracks().iter().any(|bus| bus.id() == id)
            }
            SceneRecallTarget::Device(device, _) => self.device(device).is_some(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClipCommand, Command, Editor, TrackCommand};

    fn set(scene: SceneId, values: Vec<SceneRecallValue>) -> Command {
        Command::from(ClipCommand::SetSceneRecall { scene, values })
    }

    #[test]
    fn a_scene_keeps_validated_values_through_undo_copy_and_a_removed_track() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
        let mut run = |command: Command| editor.execute(command).unwrap();
        let add = TrackCommand::AddTrack {
            name: "lead".into(),
        };
        let Created::Track(track) = run(Command::from(add)) else {
            panic!("track")
        };
        let add = ClipCommand::AddScene {
            name: "drop".into(),
        };
        let Created::Scene(scene) = run(Command::from(add)) else {
            panic!("scene")
        };
        let gain = |value| SceneRecallValue {
            target: SceneRecallTarget::Gain(track),
            value,
        };
        let balance = SceneRecallValue {
            target: SceneRecallTarget::Balance(track),
            value: -0.5,
        };
        for refused in [
            vec![gain(2.5)],
            vec![gain(f32::NAN)],
            vec![gain(1.0), gain(0.5)],
            vec![SceneRecallValue {
                target: SceneRecallTarget::Device(DeviceId(99), DeviceAutomationTarget::HostBypass),
                value: 1.0,
            }],
        ] {
            assert!(editor.execute(set(scene, refused)).is_err());
        }
        editor
            .execute(set(scene, vec![balance, gain(0.5)]))
            .unwrap();
        let recall = |editor: &Editor, scene: SceneId| {
            let mut scenes = editor.project().session().scenes().iter();
            scenes
                .find(|item| item.id() == scene)
                .unwrap()
                .recall()
                .to_vec()
        };
        assert_eq!(recall(&editor, scene), [gain(0.5), balance]);

        editor.undo().unwrap();
        assert!(recall(&editor, scene).is_empty());
        editor.redo().unwrap();

        let copy = ClipCommand::DuplicateScene { scene };
        let Created::Scene(copy) = editor.execute(Command::from(copy)).unwrap() else {
            panic!("scene copy")
        };
        assert_eq!(recall(&editor, copy), [gain(0.5), balance]);

        let remove = TrackCommand::RemoveTrack { track };
        editor.execute(Command::from(remove)).unwrap();
        assert!(!editor.project().has_recall_target(gain(0.5).target));
        assert_eq!(recall(&editor, scene).len(), 2);
        // A missing control can be dropped or kept, but not added.
        editor.execute(set(scene, vec![balance])).unwrap();
        assert!(editor.execute(set(scene, vec![gain(0.5)])).is_err());

        let restored = Project::from_snapshot(editor.project().snapshot()).unwrap();
        assert_eq!(&restored, editor.project());
    }
}
