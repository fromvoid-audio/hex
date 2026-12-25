//! Canonical per-owner console automation modes (`Off`, `Read`, `Touch`,
//! `Latch`, `Write`) for tracks, return buses, and Main.
//!
//! Automation mode is strictly orthogonal to authored envelopes: switching to
//! [`AutomationMode::Off`] bypasses playback evaluation without deleting or
//! modifying any authored gain, mixer, or device automation lanes.

use crate::{Created, Invalid, MAX_RETURN_TRACKS, MAX_TRACKS, Project, ReturnId, TrackId};
use std::collections::BTreeSet;

/// Upper bound on sparse non-`Read` automation mode entries across one project.
pub const MAX_AUTOMATION_MODE_ENTRIES: usize = MAX_TRACKS + MAX_RETURN_TRACKS + 1;

/// Classic console automation mode for a track, return bus, or Main.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum AutomationMode {
    /// Bypass authored automation envelopes during playback; render static base values.
    Off,
    /// Play back authored automation envelopes without recording live control moves.
    #[default]
    Read,
    /// Record live moves while a control is held; rejoin the existing curve on release.
    Touch,
    /// Start recording on touch and keep writing the held value until stop or mode change.
    Latch,
    /// Overwrite automation continuously from playback start across eligible controls.
    Write,
}

/// How a recorded control move ends: the project's transport automation style.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum AutomationWriteStyle {
    /// Write until release, then rejoin the existing curve.
    #[default]
    Touch,
    /// Hold the released value until Stop.
    Latch,
}

impl AutomationWriteStyle {
    /// Lowercase UI label and persistence key.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Touch => "touch",
            Self::Latch => "latch",
        }
    }

    /// The other style, as chosen by the transport toggle.
    pub const fn toggled(self) -> Self {
        match self {
            Self::Touch => Self::Latch,
            Self::Latch => Self::Touch,
        }
    }
}

impl From<AutomationWriteStyle> for AutomationMode {
    fn from(style: AutomationWriteStyle) -> Self {
        match style {
            AutomationWriteStyle::Touch => Self::Touch,
            AutomationWriteStyle::Latch => Self::Latch,
        }
    }
}

impl AutomationMode {
    /// All console automation modes in canonical display order.
    pub const ALL: [Self; 5] = [Self::Off, Self::Read, Self::Touch, Self::Latch, Self::Write];

    /// Canonical lowercase UI label and persistence key.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Read => "read",
            Self::Touch => "touch",
            Self::Latch => "latch",
            Self::Write => "write",
        }
    }

    /// Parse a persisted lowercase key.
    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "off" => Some(Self::Off),
            "read" => Some(Self::Read),
            "touch" => Some(Self::Touch),
            "latch" => Some(Self::Latch),
            "write" => Some(Self::Write),
            _ => None,
        }
    }

    /// True when authored automation lanes should be evaluated during playback.
    pub const fn reads_automation(self) -> bool {
        !matches!(self, Self::Off)
    }

    /// True when this mode records live automation authoring during playback.
    pub const fn is_writing(self) -> bool {
        matches!(self, Self::Touch | Self::Latch | Self::Write)
    }

    /// True when releasing a touched control keeps holding and writing its value.
    pub const fn holds_after_release(self) -> bool {
        matches!(self, Self::Latch | Self::Write)
    }

    /// True when starting playback immediately punches in eligible controls.
    pub const fn punches_in_on_play(self) -> bool {
        matches!(self, Self::Write)
    }
}

/// Canonical owner of a console automation mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AutomationModeOwner {
    Main,
    Return(ReturnId),
    Track(TrackId),
}

impl AutomationModeOwner {
    pub fn snapshot_key(self) -> AutomationModeOwnerSnapshot {
        match self {
            Self::Main => AutomationModeOwnerSnapshot::Main,
            Self::Return(id) => AutomationModeOwnerSnapshot::Return(id.value()),
            Self::Track(id) => AutomationModeOwnerSnapshot::Track(id.value()),
        }
    }
}

/// Raw snapshot key for persisted non-`Read` automation modes.
///
/// Ordered `Main < Return(id) < Track(id)` so snapshots serialize deterministically.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AutomationModeOwnerSnapshot {
    Main,
    Return(u64),
    Track(u64),
}

/// Sparse persisted entry in [`crate::Snapshot::automation_modes`].
///
/// Default [`AutomationMode::Read`] entries are omitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutomationModeSnapshot {
    pub owner: AutomationModeOwnerSnapshot,
    pub mode: AutomationMode,
}

impl Project {
    /// Current console automation mode of the Main bus.
    pub fn main_automation_mode(&self) -> AutomationMode {
        self.main_automation_mode
    }

    /// Current console automation mode of `owner`, if that owner exists.
    pub fn automation_mode(&self, owner: AutomationModeOwner) -> Option<AutomationMode> {
        match owner {
            AutomationModeOwner::Main => Some(self.main_automation_mode),
            AutomationModeOwner::Return(id) => self
                .returns
                .iter()
                .find(|bus| bus.id == id)
                .map(|bus| bus.automation_mode),
            AutomationModeOwner::Track(id) => self.track(id).map(|track| track.automation_mode),
        }
    }

    /// True when any Track, Return, or Main carries a non-default (`!= Read`) mode.
    pub fn has_non_default_automation_modes(&self) -> bool {
        self.main_automation_mode != AutomationMode::Read
            || self
                .returns
                .iter()
                .any(|bus| bus.automation_mode != AutomationMode::Read)
            || self
                .tracks
                .iter()
                .any(|track| track.automation_mode != AutomationMode::Read)
    }

    /// True when any Track, Return, or Main is in a write-capable mode (`Touch`, `Latch`, `Write`).
    pub fn has_writing_automation_modes(&self) -> bool {
        self.main_automation_mode.is_writing()
            || self
                .returns
                .iter()
                .any(|bus| bus.automation_mode.is_writing())
            || self
                .tracks
                .iter()
                .any(|track| track.automation_mode.is_writing())
    }

    /// Collect all non-`Read` automation modes in strictly ascending owner order.
    pub fn automation_mode_snapshot_entries(&self) -> Vec<AutomationModeSnapshot> {
        let mut entries = Vec::new();
        if self.main_automation_mode != AutomationMode::Read {
            entries.push(AutomationModeSnapshot {
                owner: AutomationModeOwnerSnapshot::Main,
                mode: self.main_automation_mode,
            });
        }
        for bus in &*self.returns {
            if bus.automation_mode != AutomationMode::Read {
                entries.push(AutomationModeSnapshot {
                    owner: AutomationModeOwnerSnapshot::Return(bus.id.value()),
                    mode: bus.automation_mode,
                });
            }
        }
        for track in &*self.tracks {
            if track.automation_mode != AutomationMode::Read {
                entries.push(AutomationModeSnapshot {
                    owner: AutomationModeOwnerSnapshot::Track(track.id.value()),
                    mode: track.automation_mode,
                });
            }
        }
        entries.sort_by_key(|entry| entry.owner);
        entries
    }

    pub(crate) fn set_automation_mode(
        &mut self,
        owner: AutomationModeOwner,
        mode: AutomationMode,
    ) -> Result<Created, Invalid> {
        match owner {
            AutomationModeOwner::Main => {
                self.main_automation_mode = mode;
            }
            AutomationModeOwner::Return(id) => {
                let bus = self
                    .returns
                    .iter_mut()
                    .find(|bus| bus.id == id)
                    .ok_or(Invalid("return track no longer exists"))?;
                bus.automation_mode = mode;
            }
            AutomationModeOwner::Track(id) => {
                self.track_mut(id)?.automation_mode = mode;
            }
        }
        Ok(Created::None)
    }

    pub(crate) fn set_automation_modes(
        &mut self,
        changes: &[(AutomationModeOwner, AutomationMode)],
    ) -> Result<Created, Invalid> {
        if changes.is_empty() || changes.len() > MAX_AUTOMATION_MODE_ENTRIES {
            return Err(Invalid("automation mode batch count is out of bounds"));
        }
        let mut seen = BTreeSet::new();
        for &(owner, _) in changes {
            if !seen.insert(owner) {
                return Err(Invalid("automation mode batch contains duplicate owner"));
            }
            if self.automation_mode(owner).is_none() {
                return Err(match owner {
                    AutomationModeOwner::Return(_) => Invalid("return track no longer exists"),
                    AutomationModeOwner::Track(_) => Invalid("track no longer exists"),
                    AutomationModeOwner::Main => Invalid("automation mode owner is missing"),
                });
            }
        }
        for &(owner, mode) in changes {
            self.set_automation_mode(owner, mode)?;
        }
        Ok(Created::None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AutomationCommand, BeatTime, Command, Editor, GainInterpolation, GainPoint, MidiCommand,
        TrackCommand, TrackSelectionIds,
    };

    #[test]
    fn default_modes_are_read_and_helpers_classify_correctly() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(MidiCommand::AddMidiTrack {
                name: "lead".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        let Created::ReturnTrack(ret) = editor
            .execute(Command::from(TrackCommand::AddReturnTrack {
                name: "verb".into(),
            }))
            .unwrap()
        else {
            panic!("return");
        };

        assert_eq!(
            editor.project().main_automation_mode(),
            AutomationMode::Read
        );
        assert_eq!(
            editor.project().track(track).unwrap().automation_mode(),
            AutomationMode::Read
        );
        assert_eq!(
            editor
                .project()
                .return_tracks()
                .iter()
                .find(|r| r.id() == ret)
                .unwrap()
                .automation_mode(),
            AutomationMode::Read
        );
        assert!(!editor.project().has_non_default_automation_modes());
        assert!(!editor.project().has_writing_automation_modes());
        assert!(
            editor
                .project()
                .automation_mode_snapshot_entries()
                .is_empty()
        );

        for mode in AutomationMode::ALL {
            assert_eq!(AutomationMode::from_key(mode.label()), Some(mode));
        }
        assert_eq!(AutomationMode::from_key("unknown"), None);
        assert!(!AutomationMode::Off.reads_automation());
        assert!(AutomationMode::Read.reads_automation());
        assert!(!AutomationMode::Read.is_writing());
        assert!(AutomationMode::Touch.is_writing());
        assert!(!AutomationMode::Touch.holds_after_release());
        assert!(AutomationMode::Latch.holds_after_release());
        assert!(AutomationMode::Write.holds_after_release());
        assert!(AutomationMode::Write.punches_in_on_play());
        assert!(!AutomationMode::Latch.punches_in_on_play());
    }

    #[test]
    fn single_and_batch_commands_preserve_envelopes_and_roundtrip_undo_redo_and_snapshots() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(MidiCommand::AddMidiTrack {
                name: "synth".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        let Created::ReturnTrack(ret) = editor
            .execute(Command::from(TrackCommand::AddReturnTrack {
                name: "delay".into(),
            }))
            .unwrap()
        else {
            panic!("return");
        };
        editor
            .execute(Command::from(AutomationCommand::ReplaceTrackGainEnvelope {
                track,
                points: vec![
                    GainPoint {
                        incoming_gain: None,
                        beat: BeatTime::ZERO,
                        gain: 0.8,
                        outgoing: GainInterpolation::Linear,
                    },
                    GainPoint {
                        incoming_gain: None,
                        beat: BeatTime::from_quarters(2).unwrap(),
                        gain: 0.4,
                        outgoing: GainInterpolation::Linear,
                    },
                ],
            }))
            .unwrap();

        // Switch track to Off: authored gain envelope stays intact.
        editor
            .execute(Command::from(AutomationCommand::SetAutomationMode {
                owner: AutomationModeOwner::Track(track),
                mode: AutomationMode::Off,
            }))
            .unwrap();
        assert_eq!(
            editor.project().track(track).unwrap().automation_mode(),
            AutomationMode::Off
        );
        assert_eq!(
            editor.project().track(track).unwrap().gain_envelope().len(),
            2
        );

        // No-op setting same mode does not create a duplicate history step.
        editor
            .execute(Command::from(AutomationCommand::SetAutomationMode {
                owner: AutomationModeOwner::Track(track),
                mode: AutomationMode::Off,
            }))
            .unwrap();
        assert!(editor.undo());
        assert_eq!(
            editor.project().track(track).unwrap().automation_mode(),
            AutomationMode::Read
        );
        assert!(editor.redo());
        assert_eq!(
            editor.project().track(track).unwrap().automation_mode(),
            AutomationMode::Off
        );

        // Atomic batch sets Track=Latch, Return=Touch, Main=Write in one undo step.
        editor
            .execute(Command::from(AutomationCommand::SetAutomationModes {
                changes: vec![
                    (AutomationModeOwner::Track(track), AutomationMode::Latch),
                    (AutomationModeOwner::Return(ret), AutomationMode::Touch),
                    (AutomationModeOwner::Main, AutomationMode::Write),
                ],
            }))
            .unwrap();
        assert_eq!(
            editor
                .project()
                .automation_mode(AutomationModeOwner::Track(track)),
            Some(AutomationMode::Latch)
        );
        assert_eq!(
            editor
                .project()
                .automation_mode(AutomationModeOwner::Return(ret)),
            Some(AutomationMode::Touch)
        );
        assert_eq!(
            editor.project().main_automation_mode(),
            AutomationMode::Write
        );
        assert!(editor.project().has_non_default_automation_modes());
        assert!(editor.project().has_writing_automation_modes());

        // Snapshot round-trip preserves all three owners faithfully.
        let snap = editor.project().snapshot();
        assert_eq!(snap.automation_modes.len(), 3);
        let restored = Project::from_snapshot(snap.clone()).unwrap();
        assert_eq!(
            restored.automation_mode(AutomationModeOwner::Track(track)),
            Some(AutomationMode::Latch)
        );
        assert_eq!(
            restored.automation_mode(AutomationModeOwner::Return(ret)),
            Some(AutomationMode::Touch)
        );
        assert_eq!(restored.main_automation_mode(), AutomationMode::Write);

        // Reject malformed snapshots: Read entry, duplicate owner, unknown owner.
        let mut with_read = snap.clone();
        with_read.automation_modes[0].mode = AutomationMode::Read;
        assert!(Project::from_snapshot(with_read).is_err());

        let mut dup = snap.clone();
        dup.automation_modes.push(dup.automation_modes[0]);
        assert!(Project::from_snapshot(dup).is_err());

        let mut missing = snap;
        missing.automation_modes.push(AutomationModeSnapshot {
            owner: AutomationModeOwnerSnapshot::Track(999_999),
            mode: AutomationMode::Touch,
        });
        assert!(Project::from_snapshot(missing).is_err());

        // Track duplication preserves automation_mode.
        let Created::Tracks {
            first: cloned_track,
            ..
        } = editor
            .execute(Command::from(TrackCommand::DuplicateTracks {
                tracks: TrackSelectionIds::new(&[track]).unwrap(),
                without_clips: false,
            }))
            .unwrap()
        else {
            panic!("duplicated track");
        };
        assert_eq!(
            editor
                .project()
                .track(cloned_track)
                .unwrap()
                .automation_mode(),
            AutomationMode::Latch
        );

        // Undo duplicate, then undo batch -> back to Off / Read / Read.
        assert!(editor.undo());
        assert!(editor.undo());
        assert_eq!(
            editor
                .project()
                .automation_mode(AutomationModeOwner::Track(track)),
            Some(AutomationMode::Off)
        );
        assert_eq!(
            editor
                .project()
                .automation_mode(AutomationModeOwner::Return(ret)),
            Some(AutomationMode::Read)
        );
        assert_eq!(
            editor.project().main_automation_mode(),
            AutomationMode::Read
        );

        // Redo batch restores all three modes.
        assert!(editor.redo());
        assert_eq!(
            editor
                .project()
                .automation_mode(AutomationModeOwner::Track(track)),
            Some(AutomationMode::Latch)
        );
        assert_eq!(
            editor
                .project()
                .automation_mode(AutomationModeOwner::Return(ret)),
            Some(AutomationMode::Touch)
        );
        assert_eq!(
            editor.project().main_automation_mode(),
            AutomationMode::Write
        );
    }

    #[test]
    fn batch_command_rejects_empty_duplicate_and_unknown_owners_atomically() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(MidiCommand::AddMidiTrack {
                name: "bass".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        let before = editor.project().clone();

        assert!(
            editor
                .execute(Command::from(AutomationCommand::SetAutomationModes {
                    changes: vec![],
                }))
                .is_err()
        );
        assert!(
            editor
                .execute(Command::from(AutomationCommand::SetAutomationModes {
                    changes: vec![
                        (AutomationModeOwner::Track(track), AutomationMode::Touch),
                        (AutomationModeOwner::Track(track), AutomationMode::Latch),
                    ],
                }))
                .is_err()
        );
        assert!(
            editor
                .execute(Command::from(AutomationCommand::SetAutomationModes {
                    changes: vec![
                        (AutomationModeOwner::Track(track), AutomationMode::Write),
                        (
                            AutomationModeOwner::Track(TrackId(999_999)),
                            AutomationMode::Latch,
                        ),
                    ],
                }))
                .is_err()
        );
        assert_eq!(editor.project(), &before);
    }
}
