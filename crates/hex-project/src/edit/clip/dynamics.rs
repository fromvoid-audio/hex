//! A brush stroke is one history candidate. Reuse the canonical source
//! commands so linked clips keep their usual propagation and validation.
use crate::{
    ClipCommand, ClipId, Command, Created, Invalid, MAX_CLIPS, NoteId, Project, SourceGainPoint,
};
use std::collections::{BTreeMap, BTreeSet};

impl Project {
    pub(super) fn paint_clip_dynamics(
        &mut self,
        audio: Vec<(ClipId, Vec<SourceGainPoint>)>,
        velocities: Vec<(ClipId, Vec<(NoteId, u8)>)>,
    ) -> Result<Created, Invalid> {
        if audio.len() + velocities.len() > MAX_CLIPS || (audio.is_empty() && velocities.is_empty())
        {
            return Err(Invalid("invalid gain brush targets"));
        }

        let mut commands = Vec::with_capacity(audio.len() + velocities.len());
        for (clip, points) in audio {
            commands.push((
                clip,
                Command::from(ClipCommand::SetAudioClipSourceGain { clip, points }),
            ));
        }
        for (clip, changes) in velocities {
            let source = self
                .midi_clip(clip)
                .ok_or(Invalid("missing brush MIDI clip"))?;
            let count = changes.len();
            let changes: BTreeMap<_, _> = changes.into_iter().collect();
            let notes: Vec<_> = source
                .notes()
                .iter()
                .filter_map(|note| {
                    Some(crate::MidiNoteUpdate {
                        note: note.id(),
                        start: note.start(),
                        duration: note.duration(),
                        pitch: note.pitch(),
                        channel: note.channel(),
                        velocity: *changes.get(&note.id())?,
                    })
                })
                .collect();
            if count == 0 || count != notes.len() {
                return Err(Invalid("invalid velocity brush notes"));
            }
            commands.push((
                clip,
                Command::from(crate::MidiCommand::UpdateMidiNotes { clip, notes }),
            ));
        }
        let mut sources = BTreeSet::new();
        let mut targets = BTreeSet::new();
        for (id, mut command) in commands {
            if !targets.insert(id) {
                return Err(Invalid("duplicate gain brush clip"));
            }
            if self
                .clip_alias(id)
                .is_some_and(|source| !sources.insert(source))
            {
                return Err(Invalid("paint one instance of a linked source at a time"));
            }
            let aliases = crate::clip_alias_edit::Plan::capture(self, &mut command)?;
            self.apply(command)?;
            if aliases.finish(self)? {
                self.validate_aliases()?;
            }
        }

        Ok(Created::None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClipCommandScope, Editor};

    #[test]
    fn invalid_second_target_rolls_back_the_whole_stroke() {
        let mut editor = Editor::new(Project::new(48000).unwrap(), 4).unwrap();
        let Created::Imported { clip, .. } = editor
            .execute(
                ClipCommand::ImportAudioTrack {
                    name: "source".into(),
                    path: "source.wav".into(),
                    sample_rate: 48000,
                    frames: 128,
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("import")
        };
        let before = editor.project().snapshot();
        let command = Command::from(ClipCommand::PaintClipDynamics {
            audio: vec![
                (
                    clip,
                    vec![SourceGainPoint {
                        frame: 12,
                        gain_q16: 123,
                    }],
                ),
                (clip, vec![]),
            ],
            velocities: vec![],
        });
        assert_eq!(command.clip_scope(), ClipCommandScope::Explicit);
        assert!(editor.execute(command).is_err());
        assert_eq!(editor.project().snapshot(), before);
        assert!(editor.undo());
        assert!(editor.project().tracks().is_empty());
    }
}
