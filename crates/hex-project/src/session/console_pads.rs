//! MIDI pads that trigger console actions, kept with the scenes and clips they
//! start.
use super::SessionGrid;
use crate::{ClipId, Created, Invalid, Project, SceneId};

pub const MAX_CONSOLE_PADS: usize = 64;
/// Longest stored port name, in bytes.
pub const MAX_CONSOLE_PAD_PORT_BYTES: usize = 256;

/// What a pad sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ConsolePadControl {
    Note(u8),
    Controller(u8),
}

/// What a pad does. The targets are stable IDs, so moving a scene keeps them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsolePadAction<Scene = SceneId, Clip = ClipId> {
    LaunchScene(Scene),
    LaunchClip(Clip),
    LaunchSelected,
    RecordSelected,
    StopSelected,
    CancelSelected,
    StopAll,
    CancelQueued,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsolePad<Action = ConsolePadAction> {
    /// Identity of the MIDI port on the computer where the pad was mapped.
    pub port: u32,
    pub port_name: String,
    /// Zero-based channel.
    pub channel: u8,
    pub control: ConsolePadControl,
    pub action: Action,
}

pub type ConsolePadSnapshot = ConsolePad<ConsolePadAction<u64, u64>>;

impl<Action> ConsolePad<Action> {
    fn same_pad(&self, other: &Self) -> bool {
        (self.port, self.channel, self.control) == (other.port, other.channel, other.control)
    }

    fn validate(&self) -> Result<(), Invalid> {
        let (ConsolePadControl::Note(number) | ConsolePadControl::Controller(number)) =
            self.control;
        if number > 127 || self.channel > 15 || self.port_name.len() > MAX_CONSOLE_PAD_PORT_BYTES {
            return Err(Invalid("invalid midi pad"));
        }
        Ok(())
    }

    fn with_action<Other>(self, action: Other) -> ConsolePad<Other> {
        ConsolePad {
            port: self.port,
            port_name: self.port_name,
            channel: self.channel,
            control: self.control,
            action,
        }
    }
}

fn target_exists(project: &Project, action: ConsolePadAction) -> bool {
    match action {
        ConsolePadAction::LaunchScene(id) => {
            project.session.scenes.iter().any(|scene| scene.id == id)
        }
        ConsolePadAction::LaunchClip(id) => {
            let mut cells = project.session.cells.iter();
            cells.any(|cell| cell.content.clip_id() == Some(id))
        }
        _ => true,
    }
}

/// Map a pad. Its earlier action and the action's earlier pad are replaced.
pub(super) fn set(project: &mut Project, pad: ConsolePad) -> Result<Created, Invalid> {
    pad.validate()?;
    if !target_exists(project, pad.action) {
        return Err(Invalid("the scene or clip no longer exists"));
    }
    let pads = &mut project.session.pads;
    pads.retain(|other| !other.same_pad(&pad) && other.action != pad.action);
    if pads.len() >= MAX_CONSOLE_PADS {
        return Err(Invalid("midi pad limit reached"));
    }
    pads.push(pad);
    Ok(Created::None)
}

pub(super) fn remove(project: &mut Project, action: ConsolePadAction) -> Result<Created, Invalid> {
    let pads = &mut project.session.pads;
    let count = pads.len();
    pads.retain(|pad| pad.action != action);
    if pads.len() == count {
        return Err(Invalid("the midi pad is no longer mapped"));
    }
    Ok(Created::None)
}

pub(crate) fn capture(grid: &SessionGrid) -> Vec<ConsolePadSnapshot> {
    use ConsolePadAction as Action;
    grid.pads
        .iter()
        .map(|pad| {
            pad.clone().with_action(match pad.action {
                Action::LaunchScene(scene) => Action::LaunchScene(scene.value()),
                Action::LaunchClip(clip) => Action::LaunchClip(clip.value()),
                Action::LaunchSelected => Action::LaunchSelected,
                Action::RecordSelected => Action::RecordSelected,
                Action::StopSelected => Action::StopSelected,
                Action::CancelSelected => Action::CancelSelected,
                Action::StopAll => Action::StopAll,
                Action::CancelQueued => Action::CancelQueued,
            })
        })
        .collect()
}

pub(crate) fn restore(
    grid: &mut SessionGrid,
    pads: Vec<ConsolePadSnapshot>,
) -> Result<(), Invalid> {
    use ConsolePadAction as Action;
    if pads.len() > MAX_CONSOLE_PADS {
        return Err(Invalid("midi pad limit reached"));
    }
    for (index, pad) in pads.iter().enumerate() {
        pad.validate()?;
        let mut earlier = pads[..index].iter();
        if earlier.any(|other| other.same_pad(pad) || other.action == pad.action) {
            return Err(Invalid("midi pads must be unique"));
        }
    }
    // A missing target is kept: undoing its removal brings the pad back.
    grid.pads = pads
        .into_iter()
        .map(|pad| {
            let action = match pad.action {
                Action::LaunchScene(scene) => Action::LaunchScene(SceneId(scene)),
                Action::LaunchClip(clip) => Action::LaunchClip(ClipId(clip)),
                Action::LaunchSelected => Action::LaunchSelected,
                Action::RecordSelected => Action::RecordSelected,
                Action::StopSelected => Action::StopSelected,
                Action::CancelSelected => Action::CancelSelected,
                Action::StopAll => Action::StopAll,
                Action::CancelQueued => Action::CancelQueued,
            };
            pad.with_action(action)
        })
        .collect();
    Ok(())
}

impl Project {
    /// Every mapped pad, also while its scene or clip is missing.
    pub fn console_pads(&self) -> &[ConsolePad] {
        &self.session.pads
    }

    pub fn snapshot_console_pads(&self) -> Vec<ConsolePadSnapshot> {
        capture(&self.session)
    }

    /// Whether the scene or clip of `action` is in the project.
    pub fn console_pad_target_exists(&self, action: ConsolePadAction) -> bool {
        target_exists(self, action)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClipCommand, Command, Editor};

    fn pad(number: u8, action: ConsolePadAction) -> ConsolePad {
        ConsolePad {
            port: 7,
            port_name: "pads".into(),
            channel: 9,
            control: ConsolePadControl::Note(number),
            action,
        }
    }

    #[test]
    fn pads_follow_their_scene_and_rest_while_it_is_missing() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
        let [first, second] = ["a", "b"].map(|name| {
            let add = ClipCommand::AddScene { name: name.into() };
            let Created::Scene(scene) = editor.execute(Command::from(add)).unwrap() else {
                panic!("scene")
            };
            scene
        });
        let set = |editor: &mut Editor, pad| {
            editor.execute(Command::from(ClipCommand::SetConsolePad(pad)))
        };
        let launch = ConsolePadAction::LaunchScene(second);
        set(&mut editor, pad(36, launch)).unwrap();
        set(&mut editor, pad(37, ConsolePadAction::StopAll)).unwrap();
        assert_eq!(editor.project().console_pads().len(), 2);
        // One pad per action and one action per pad.
        set(&mut editor, pad(38, launch)).unwrap();
        set(&mut editor, pad(38, ConsolePadAction::CancelQueued)).unwrap();
        let actions: Vec<_> = editor
            .project()
            .console_pads()
            .iter()
            .map(|pad| pad.action)
            .collect();
        assert_eq!(
            actions,
            [ConsolePadAction::StopAll, ConsolePadAction::CancelQueued]
        );
        set(&mut editor, pad(36, launch)).unwrap();

        let move_scene = ClipCommand::MoveScene {
            scene: second,
            before: Some(first),
        };
        editor.execute(Command::from(move_scene)).unwrap();
        assert!(editor.project().console_pad_target_exists(launch));
        editor
            .execute(Command::from(ClipCommand::RemoveScene(second)))
            .unwrap();
        assert!(!editor.project().console_pad_target_exists(launch));
        assert_eq!(editor.project().console_pads().len(), 3);
        assert!(set(&mut editor, pad(40, launch)).is_err());
        let snapshot = editor.project().snapshot();
        assert_eq!(&Project::from_snapshot(snapshot).unwrap(), editor.project());
        assert!(editor.undo());
        assert!(editor.project().console_pad_target_exists(launch));
        let remove = || Command::from(ClipCommand::RemoveConsolePad(launch));
        editor.execute(remove()).unwrap();
        assert!(editor.execute(remove()).is_err());
        assert!(set(&mut editor, pad(128, launch)).is_err());
    }
}
