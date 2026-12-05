//! Automatic first Arrangement section lifecycle.
//!
//! When armed on a new project, adding the first Arrangement audio or MIDI clip
//! automatically creates `section 1` spanning bar 1 (`BeatTime::ZERO`) through
//! the latest Arrangement clip end rounded up to full bars under the project's
//! meter map. While `Active(id)`, subsequent clip additions, moves, trims,
//! deletions, or tempo/meter edits grow or shrink that sole section in the same
//! undo step. Clearing all Arrangement clips removes the automatic section and
//! returns to `Armed`.
//!
//! Any manual structural or range section edit (adding, moving, resizing,
//! splitting, merging, duplicating, pasting, linking, deleting, or removing a
//! section) transitions to `Manual`, preserving user intent—including explicit
//! deletion of the first section. Renaming or recoloring the automatic section
//! keeps auto-sizing active without overwriting the user's chosen name or color.
use super::*;

/// Default color for the automatically created first section.
const AUTO_FIRST_SECTION_COLOR: ElementColor = ElementColor::Cyan;

/// Lifecycle state for the automatic first arrangement section.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AutoFirstSection {
    /// Empty project awaiting its first Arrangement clip.
    Armed,
    /// The sole automatic first section tracks Arrangement clip extent.
    Active(SectionId),
    /// User-managed sections (or historical projects). No automatic creation
    /// or resizing occurs.
    #[default]
    Manual,
}

/// Snapshot representation of [`AutoFirstSection`] for storage adapters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AutoFirstSectionSnapshot {
    Armed,
    Active(u64),
    #[default]
    Manual,
}

impl From<AutoFirstSection> for AutoFirstSectionSnapshot {
    fn from(state: AutoFirstSection) -> Self {
        match state {
            AutoFirstSection::Armed => Self::Armed,
            AutoFirstSection::Active(id) => Self::Active(id.value()),
            AutoFirstSection::Manual => Self::Manual,
        }
    }
}

pub(crate) fn from_snapshot(
    snapshot: AutoFirstSectionSnapshot,
    sections: &[ArrangementSection],
) -> Result<AutoFirstSection, Invalid> {
    match snapshot {
        AutoFirstSectionSnapshot::Manual => Ok(AutoFirstSection::Manual),
        AutoFirstSectionSnapshot::Armed => {
            if !sections.is_empty() {
                return Err(Invalid(
                    "armed automatic first section cannot coexist with existing sections",
                ));
            }
            Ok(AutoFirstSection::Armed)
        }
        AutoFirstSectionSnapshot::Active(raw) => {
            if raw == 0 {
                return Err(Invalid("automatic first section id must be nonzero"));
            }
            let id = SectionId(raw);
            let [sole] = sections else {
                return Err(Invalid(
                    "active automatic first section requires exactly one arrangement section",
                ));
            };
            if sole.id != id || sole.linked_scene.is_some() {
                return Err(Invalid(
                    "active automatic first section must reference the sole standalone section",
                ));
            }
            Ok(AutoFirstSection::Active(id))
        }
    }
}

impl Project {
    /// Enable automatic first-section creation and sizing on an empty project
    /// that has no sections yet.
    pub fn with_auto_first_section(mut self) -> Result<Self, Invalid> {
        if !self.arrangement_sections.is_empty() {
            return Err(Invalid(
                "cannot arm automatic first section on a project with existing sections",
            ));
        }
        self.auto_first_section = AutoFirstSection::Armed;
        Ok(self)
    }

    /// Current automatic first-section lifecycle state.
    pub fn auto_first_section(&self) -> AutoFirstSection {
        self.auto_first_section
    }

    /// Latest Arrangement clip end across all tracks, rounded up to the next
    /// full bar boundary under the project's meter map. Returns `None` when
    /// no Arrangement audio or MIDI clips exist.
    pub fn arrangement_content_bar_end(&self) -> Result<Option<BeatTime>, Invalid> {
        let mut latest_audio_frame = 0;
        let mut latest = BeatTime::ZERO;
        for track in &self.tracks {
            for clip in track.clips() {
                let end = clip
                    .start()
                    .checked_add(clip.duration())
                    .ok_or(Invalid("arrangement audio clip end overflow"))?;
                latest_audio_frame = latest_audio_frame.max(end);
            }
            for clip in track.midi_clips() {
                let end = clip
                    .start()
                    .raw()
                    .checked_add(clip.length().raw())
                    .ok_or(Invalid("arrangement midi clip end overflow"))?;
                latest = latest.max(BeatTime::from_raw(end));
            }
        }
        // The tempo map is monotonic. Only the last audio endpoint can
        // extend the section past the latest MIDI beat.
        if latest_audio_frame != 0 {
            latest = latest.max(self.tempo_map.frame_to_beat(latest_audio_frame)?);
        }
        if latest == BeatTime::ZERO {
            return Ok(None);
        }
        let pos = self.meter_map.position(latest)?;
        let rounded = if latest == pos.bar_start() {
            latest
        } else {
            pos.bar_end().unwrap_or(latest)
        };
        let end = if self.tempo_map.beat_to_frame(rounded).is_ok() {
            rounded
        } else {
            self.tempo_map.beat_to_frame(latest)?;
            latest
        };
        Ok(Some(end))
    }

    /// Synchronize the automatic first section after an Arrangement edit.
    /// No-op in `Manual` mode.
    pub(crate) fn sync_auto_first_section(&mut self) -> Result<(), Invalid> {
        if self.auto_first_section == AutoFirstSection::Manual {
            return Ok(());
        }
        let desired_end = self.arrangement_content_bar_end()?;
        match (self.auto_first_section, desired_end) {
            (AutoFirstSection::Armed, None) => Ok(()),
            (AutoFirstSection::Armed, Some(end)) => {
                if !self.arrangement_sections.is_empty() {
                    self.auto_first_section = AutoFirstSection::Manual;
                    return Ok(());
                }
                let id = SectionId(self.allocate_id()?);
                self.arrangement_sections.push(ArrangementSection {
                    id,
                    name: "section 1".into(),
                    color: AUTO_FIRST_SECTION_COLOR,
                    start: BeatTime::ZERO,
                    end,
                    linked_scene: None,
                });
                super::validate(&self.arrangement_sections, self.tempo_map())?;
                self.auto_first_section = AutoFirstSection::Active(id);
                Ok(())
            }
            (AutoFirstSection::Active(id), None) => {
                if self.arrangement_sections.len() == 1 && self.arrangement_sections[0].id == id {
                    self.arrangement_sections.clear();
                    self.auto_first_section = AutoFirstSection::Armed;
                } else {
                    self.auto_first_section = AutoFirstSection::Manual;
                }
                Ok(())
            }
            (AutoFirstSection::Active(id), Some(end)) => {
                if self.arrangement_sections.len() != 1 || self.arrangement_sections[0].id != id {
                    self.auto_first_section = AutoFirstSection::Manual;
                    return Ok(());
                }
                if self.arrangement_sections[0].start != BeatTime::ZERO
                    || self.arrangement_sections[0].end != end
                {
                    self.arrangement_sections[0].start = BeatTime::ZERO;
                    self.arrangement_sections[0].end = end;
                    super::validate(&self.arrangement_sections, self.tempo_map())?;
                }
                Ok(())
            }
            (AutoFirstSection::Manual, _) => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Editor, Meter, TrimEdge};

    fn q(beats: u64) -> BeatTime {
        BeatTime::from_quarters(beats).unwrap()
    }

    fn armed_editor() -> Editor {
        Editor::new(
            Project::new(48_000)
                .unwrap()
                .with_auto_first_section()
                .unwrap(),
            32,
        )
        .unwrap()
    }

    #[test]
    fn creates_grows_shrinks_and_clears_first_section_rounded_to_bars() {
        let mut editor = armed_editor();
        assert_eq!(
            editor.project().auto_first_section(),
            AutoFirstSection::Armed
        );
        assert!(editor.project().arrangement_sections().is_empty());

        // Adding an empty track does not create a section yet.
        let Created::Track(track) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "synth".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        assert!(editor.project().arrangement_sections().is_empty());
        assert_eq!(
            editor.project().auto_first_section(),
            AutoFirstSection::Armed
        );

        // Placing a 3-beat MIDI clip creates section 1 rounded up to 1 full bar (4 beats).
        let Created::Clip(clip1) = editor
            .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
                track,
                start: q(0),
                length: q(3),
            }))
            .unwrap()
        else {
            panic!("clip");
        };
        let [section] = editor.project().arrangement_sections() else {
            panic!("auto section");
        };
        let auto_id = section.id();
        assert_eq!(section.name(), "section 1");
        assert_eq!(section.start(), q(0));
        assert_eq!(section.end(), q(4));
        assert_eq!(
            editor.project().auto_first_section(),
            AutoFirstSection::Active(auto_id)
        );

        // Single undo removes both clip and automatic section.
        assert!(editor.undo());
        assert!(editor.project().arrangement_sections().is_empty());
        assert_eq!(
            editor.project().auto_first_section(),
            AutoFirstSection::Armed
        );
        assert!(editor.redo());
        assert_eq!(editor.project().arrangement_sections().len(), 1);
        assert_eq!(
            editor.project().auto_first_section(),
            AutoFirstSection::Active(auto_id)
        );

        // Renaming and recoloring keep auto-sizing active without losing user choices.
        editor
            .execute(Command::from(
                crate::SectionCommand::RenameArrangementSection {
                    section: auto_id,
                    name: "intro".into(),
                },
            ))
            .unwrap();
        editor
            .execute(Command::from(
                crate::SectionCommand::SetArrangementSectionColor {
                    section: auto_id,
                    color: ElementColor::Rose,
                },
            ))
            .unwrap();
        assert_eq!(
            editor.project().auto_first_section(),
            AutoFirstSection::Active(auto_id)
        );

        // Adding a clip at beat 8..13 grows section 1 to bar 4 (beat 16) while preserving name/color.
        let Created::Clip(clip2) = editor
            .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
                track,
                start: q(8),
                length: q(5),
            }))
            .unwrap()
        else {
            panic!("clip2");
        };
        let [section] = editor.project().arrangement_sections() else {
            panic!("auto section");
        };
        assert_eq!(section.id(), auto_id);
        assert_eq!(section.name(), "intro");
        assert_eq!(section.color(), ElementColor::Rose);
        assert_eq!(section.start(), q(0));
        assert_eq!(section.end(), q(16));

        // Removing clip2 shrinks section 1 back to 1 bar (beat 4).
        editor
            .execute(Command::from(crate::MidiCommand::RemoveMidiClip(clip2)))
            .unwrap();
        assert_eq!(editor.project().arrangement_sections()[0].end(), q(4));

        // Removing the last clip removes the automatic section and returns to Armed.
        editor
            .execute(Command::from(crate::MidiCommand::RemoveMidiClip(clip1)))
            .unwrap();
        assert!(editor.project().arrangement_sections().is_empty());
        assert_eq!(
            editor.project().auto_first_section(),
            AutoFirstSection::Armed
        );

        // Undo restores the clip and section together.
        assert!(editor.undo());
        assert_eq!(editor.project().arrangement_sections().len(), 1);
        assert_eq!(editor.project().arrangement_sections()[0].id(), auto_id);
    }

    #[test]
    fn respects_meter_changes_and_audio_clips_and_ignores_session_clips() {
        let mut editor = armed_editor();
        editor
            .execute(Command::from(crate::TrackCommand::SetMeterPoint {
                beat: q(0),
                meter: Meter::new(3, 4).unwrap(),
            }))
            .unwrap();
        // Console/Session scene + clip must not trigger an Arrangement section.
        let Created::Track(track) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "drums".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        let Created::Scene(scene) = editor
            .execute(Command::from(crate::ClipCommand::AddScene {
                name: "scene 1".into(),
            }))
            .unwrap()
        else {
            panic!("scene");
        };
        editor
            .execute(Command::from(crate::ClipCommand::CreateSessionMidiClip {
                track,
                scene,
                name: "cell".into(),
                source_length: q(4),
            }))
            .unwrap();
        assert!(editor.project().arrangement_sections().is_empty());
        assert_eq!(
            editor.project().auto_first_section(),
            AutoFirstSection::Armed
        );

        // Audio clip of 1.5s at 120 BPM = 3 beats = exact 1 bar in 3/4.
        editor
            .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
                name: "audio".into(),
                path: "loop.wav".into(),
                sample_rate: 48_000,
                frames: 72_000,
            }))
            .unwrap();
        let [section] = editor.project().arrangement_sections() else {
            panic!("auto section");
        };
        assert_eq!(section.start(), q(0));
        assert_eq!(section.end(), q(3));

        // Meter change to 4/4 at beat 0 grows the existing 3-beat clip to a 4-beat bar.
        editor
            .execute(Command::from(crate::TrackCommand::SetMeterPoint {
                beat: q(0),
                meter: Meter::COMMON_TIME,
            }))
            .unwrap();
        assert_eq!(editor.project().arrangement_sections()[0].end(), q(4));
    }

    #[test]
    fn manual_section_deletion_and_edits_lock_out_auto_sizing() {
        let mut editor = armed_editor();
        let Created::Track(track) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "keys".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        editor
            .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
                track,
                start: q(0),
                length: q(4),
            }))
            .unwrap();
        let auto_id = editor.project().arrangement_sections()[0].id();

        // Manual marker removal transitions to Manual and stays gone on later clip edits.
        editor
            .execute(Command::from(
                crate::SectionCommand::RemoveArrangementSection(auto_id),
            ))
            .unwrap();
        assert!(editor.project().arrangement_sections().is_empty());
        assert_eq!(
            editor.project().auto_first_section(),
            AutoFirstSection::Manual
        );
        editor
            .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
                track,
                start: q(4),
                length: q(4),
            }))
            .unwrap();
        assert!(editor.project().arrangement_sections().is_empty());

        // Undo back before removal, then manually resize -> locks size at 8 beats.
        assert!(editor.undo());
        assert!(editor.undo());
        assert_eq!(
            editor.project().auto_first_section(),
            AutoFirstSection::Active(auto_id)
        );
        editor
            .execute(Command::from(
                crate::SectionCommand::ResizeArrangementSectionMarker {
                    section: auto_id,
                    edge: TrimEdge::Right,
                    boundary: q(8),
                },
            ))
            .unwrap();
        assert_eq!(
            editor.project().auto_first_section(),
            AutoFirstSection::Manual
        );
        editor
            .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
                track,
                start: q(12),
                length: q(4),
            }))
            .unwrap();
        assert_eq!(editor.project().arrangement_sections()[0].end(), q(8));
    }

    #[test]
    fn snapshot_validates_auto_first_section_invariants() {
        let mut editor = armed_editor();
        let Created::Track(track) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "bass".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        editor
            .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
                track,
                start: q(0),
                length: q(4),
            }))
            .unwrap();
        let snap = editor.project().snapshot();
        assert_eq!(
            Project::from_snapshot(snap.clone()).unwrap(),
            *editor.project()
        );

        let mut bad_armed = snap.clone();
        bad_armed.auto_first_section = AutoFirstSectionSnapshot::Armed;
        assert!(Project::from_snapshot(bad_armed).is_err());

        let mut bad_active = snap;
        bad_active.auto_first_section = AutoFirstSectionSnapshot::Active(999_999);
        assert!(Project::from_snapshot(bad_active).is_err());
    }

    #[test]
    fn audio_clip_edits_sync_auto_first_section_when_armed_or_active() {
        let mut editor = armed_editor();
        let Created::Track(track) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "audio".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        let Created::Asset(asset) = editor
            .execute(Command::from(crate::DeviceCommand::ImportDeviceAsset {
                path: "loop.wav".into(),
                sample_rate: 48_000,
                frames: 48_000 * 4,
            }))
            .unwrap()
        else {
            panic!("asset");
        };
        // At 120 bpm and 48 kHz, 1 beat = 24,000 frames; 1 bar (4 beats) = 96,000 frames.
        // Placing a 2-beat audio clip at beat 0 must create Section 1 ending at bar 1 (4 beats).
        let Created::Clip(clip) = editor
            .execute(Command::from(crate::ClipCommand::PlaceClip {
                track,
                asset,
                start: 0,
                duration: 48_000,
                source_offset: 0,
                source_length: 48_000,
                looping: false,
            }))
            .unwrap()
        else {
            panic!("clip");
        };
        assert_eq!(editor.project().arrangement_sections().len(), 1);
        assert_eq!(editor.project().arrangement_sections()[0].end(), q(4));
        assert!(matches!(
            editor.project().auto_first_section(),
            AutoFirstSection::Active(_)
        ));

        // Moving the clip to beat 4..6 grows Section 1 to bar 2 (8 beats).
        editor
            .execute(Command::from(crate::ClipCommand::MoveClip {
                clip,
                track,
                start: 96_000,
            }))
            .unwrap();
        assert_eq!(editor.project().arrangement_sections()[0].end(), q(8));

        // Trimming back into bar 1 shrinks Section 1 to 4 beats.
        editor
            .execute(Command::from(crate::ClipCommand::MoveClip {
                clip,
                track,
                start: 0,
            }))
            .unwrap();
        assert_eq!(editor.project().arrangement_sections()[0].end(), q(4));

        // Removing the clip removes Section 1 and re-arms auto_first_section.
        editor
            .execute(Command::from(crate::ClipCommand::RemoveClip(clip)))
            .unwrap();
        assert!(editor.project().arrangement_sections().is_empty());
        assert_eq!(
            editor.project().auto_first_section(),
            AutoFirstSection::Armed
        );
    }
}
