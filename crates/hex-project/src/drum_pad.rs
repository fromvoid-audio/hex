//! A channel's ordinary track routes also name its rack. No second device tree
//! or parallel identity map is required when the rack is copied or restored.
use crate::{
    Command, Created, DeviceCommand, Invalid, Project, Track, TrackId, TrackKind,
    TrackOutputDestination, TrackSelectionIds,
};
use hex_lattice_contract::{DRUM_RACK_TYPE_ID, NativeDeviceState};
use std::{borrow::Cow, collections::BTreeSet, sync::Arc};

impl TrackKind {
    /// Project the selected MIDI bus into a destination's input key space.
    pub fn routed_pitch(self, pitch: u8) -> Option<u8> {
        match self {
            Self::DrumPad {
                receive_note,
                play_note,
            } => (pitch == receive_note).then_some(play_note),
            _ => Some(pitch),
        }
    }

    fn pad_source(self, original: &crate::MidiSource) -> Result<Arc<crate::MidiSource>, Invalid> {
        let notes = original
            .playback_notes()?
            .iter()
            .filter_map(|note| {
                let pitch = self.routed_pitch(note.pitch())?;
                let mut projected = note.clone();
                projected.pitch = pitch;
                Some(projected)
            })
            .collect();
        let mut source = original.clone();
        source.generator = None;
        source.content = Arc::new(crate::MidiContent {
            source_length: original.source_length(),
            notes,
            expression_lanes: original.expression_lanes().to_vec(),
        });
        source.pattern_lengths.retain_mut(|(pitch, _)| {
            let Some(mapped) = self.routed_pitch(*pitch) else {
                return false;
            };
            *pitch = mapped;
            true
        });
        Ok(Arc::new(source))
    }

    /// Control-side compilation view. Ordinary destinations retain the exact
    /// authored source. Pad notes keep their identities, gates and expression.
    pub fn routed_arrangement(self, original: &Track) -> Result<Cow<'_, Track>, Invalid> {
        if !matches!(self, Self::DrumPad { .. }) || original.midi_clips().is_empty() {
            return Ok(Cow::Borrowed(original));
        }
        let mut view = original.clone();
        let mut midi_clips = original.midi_clips().to_vec();
        for clip in &mut midi_clips {
            clip.source = self.pad_source(clip.source())?;
        }
        view.content = crate::TrackContent {
            midi_clips,
            ..Default::default()
        }
        .into();
        Ok(Cow::Owned(view))
    }

    /// Same key mapping for Console templates, without changing the saved clip.
    pub fn routed_session_clip(
        self,
        original: &crate::SessionMidiClip,
    ) -> Result<Cow<'_, crate::SessionMidiClip>, Invalid> {
        if !matches!(self, Self::DrumPad { .. }) {
            return Ok(Cow::Borrowed(original));
        }
        let mut clip = original.clone();
        clip.source = self.pad_source(original.source())?;
        Ok(Cow::Owned(clip))
    }
}

impl Track {
    pub fn is_drum_pad(&self) -> bool {
        matches!(self.kind(), TrackKind::DrumPad { .. })
    }

    /// The parent of a pad channel, never inferred from ordinary track routing.
    pub fn drum_rack(&self) -> Option<TrackId> {
        match (self.kind(), self.output_destination()) {
            (TrackKind::DrumPad { .. }, TrackOutputDestination::Track(id)) => Some(id),
            _ => None,
        }
    }
}

impl Project {
    pub fn drum_pad_track(&self, rack: TrackId, key: u8) -> Option<&Track> {
        self.tracks().iter().find(|track| {
            track.drum_rack() == Some(rack)
                && matches!(track.kind(), TrackKind::DrumPad { receive_note, .. } if receive_note == key)
        })
    }

    pub(crate) fn insert_drum_pad(
        &mut self,
        rack: TrackId,
        receive_note: u8,
        play_note: u8,
        name: String,
        state: NativeDeviceState,
    ) -> Result<Created, Invalid> {
        if self.drum_pad_track(rack, receive_note).is_some() {
            return Err(Invalid("drum pad already has a channel"));
        }
        let index = self
            .tracks
            .iter()
            .position(|t| t.id() == rack)
            .ok_or(Invalid("drum rack track no longer exists"))?;
        let parent = self.tracks[index].parent_group();
        let mut channel = crate::edit::new_track(
            self,
            name,
            TrackKind::DrumPad {
                receive_note,
                play_note,
            },
            parent,
        )?;
        channel.output_destination = TrackOutputDestination::Track(rack);
        let id = channel.id();
        let mut insert = index + 1;
        while self.tracks.get(insert).is_some_and(|t| t.drum_rack() == Some(rack)
            && matches!(t.kind(), TrackKind::DrumPad { receive_note: n, .. } if n < receive_note)) {
            insert += 1;
        }
        self.tracks.insert(insert, channel);
        self.apply(Command::from(DeviceCommand::InsertInstrument {
            track: id,
            state,
        }))?;
        self.set_midi_source(id, Some(rack))?;
        Ok(Created::Track(id))
    }

    pub(crate) fn transfer_drum_pad(
        &mut self,
        track: TrackId,
        to: u8,
        copy: bool,
    ) -> Result<Created, Invalid> {
        let channel = self
            .track(track)
            .ok_or(Invalid("drum pad no longer exists"))?;
        let rack = channel
            .drum_rack()
            .ok_or(Invalid("select a drum pad channel"))?;
        let TrackKind::DrumPad {
            receive_note: from, ..
        } = channel.kind()
        else {
            return Err(Invalid("select a drum pad channel"));
        };
        if to > 127 || to == from {
            return Err(Invalid("select a different drum pad key within 0..127"));
        }
        let other = self.drum_pad_track(rack, to).map(Track::id);
        let created = if copy {
            if other.is_some() {
                return Err(Invalid(
                    "copy to an empty pad or drag without option to swap",
                ));
            }
            Created::Track(crate::track_clipboard::copy_drum_pad(self, track, to)?)
        } else {
            for (id, key) in [(Some(track), to), (other, from)] {
                if let Some(id) = id
                    && let TrackKind::DrumPad { receive_note, .. } = &mut self.track_mut(id)?.kind
                {
                    *receive_note = key;
                }
            }
            Created::None
        };
        // Keep the rack's Console strips in key order without moving an
        // unrelated lane or changing the identities of the moved sounds.
        let first = self
            .tracks
            .iter()
            .position(|t| t.id() == rack)
            .ok_or(Invalid("drum rack track no longer exists"))?
            + 1;
        let count = self.tracks[first..]
            .iter()
            .take_while(|t| t.drum_rack() == Some(rack))
            .count();
        self.tracks[first..first + count].sort_unstable_by_key(|t| match t.kind() {
            TrackKind::DrumPad { receive_note, .. } => receive_note,
            _ => u8::MAX,
        });
        Ok(created)
    }

    pub(crate) fn validate_drum_pad_channels(&self) -> Result<(), Invalid> {
        let mut keys = BTreeSet::new();
        for channel in self.tracks() {
            let TrackKind::DrumPad {
                receive_note,
                play_note,
            } = channel.kind()
            else {
                continue;
            };
            if receive_note > 127 || play_note > 127 {
                return Err(Invalid("drum pad notes must be within 0..127"));
            }
            let rack = channel
                .drum_rack()
                .and_then(|id| self.track(id))
                .filter(|t| {
                    t.kind() == TrackKind::Ordinary
                        && t.receives_source_audio()
                        && t.instrument()
                            .is_some_and(|d| d.state().type_id() == DRUM_RACK_TYPE_ID)
                })
                .ok_or(Invalid("pad output requires its drum rack"))?;
            if !keys.insert((rack.id(), receive_note)) {
                return Err(Invalid("duplicate drum pad key on rack"));
            }
            if !self
                .midi_routes()
                .iter()
                .any(|r| r.source() == rack.id() && r.destination() == channel.id())
            {
                return Err(Invalid("pad MIDI must come from its drum rack"));
            }
            if !channel.receives_source_audio()
                || channel
                    .instrument()
                    .is_none_or(|d| d.state().type_id() == DRUM_RACK_TYPE_ID)
                || !channel.clips().is_empty()
                || !channel.midi_clips().is_empty()
            {
                return Err(Invalid(
                    "pad channels require an instrument and take their clips from the rack",
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn expand_with_drum_pads(
        &self,
        selection: &TrackSelectionIds,
    ) -> Result<TrackSelectionIds, Invalid> {
        let expanded = self.expand_track_selection(selection)?;
        if !self.tracks().iter().any(Track::is_drum_pad) {
            return Ok(expanded);
        }
        let tracks: Vec<_> = self
            .tracks()
            .iter()
            .filter(|t| {
                expanded.ids().contains(&t.id())
                    || t.drum_rack()
                        .is_some_and(|rack| expanded.ids().contains(&rack))
            })
            .map(Track::id)
            .collect();
        TrackSelectionIds::new(&tracks)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Editor, RoutingCommand, TrackCommand, TrackDeviceSlot};
    use hex_lattice_contract::DeviceTypeId;

    fn fixture() -> (Editor, TrackId) {
        let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
        let Created::Track(rack) = editor
            .execute(
                TrackCommand::InsertTrackWithDevice {
                    name: "kit".into(),
                    slot: TrackDeviceSlot::Instrument,
                    state: NativeDeviceState::new(DRUM_RACK_TYPE_ID, 5, vec![1]).unwrap(),
                    before_track: None,
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("rack")
        };
        (editor, rack)
    }

    fn pad(rack: TrackId, receive_note: u8) -> Command {
        TrackCommand::InsertDrumPad {
            rack,
            receive_note,
            play_note: 60,
            name: "hat".into(),
            state: NativeDeviceState::new(DeviceTypeId::from_static("hex.test.sine"), 1, vec![42])
                .unwrap(),
        }
        .into()
    }

    #[test]
    fn moving_and_copying_pad_trees_keeps_keys_routes_bypass_and_history() {
        let (mut editor, rack) = fixture();
        let Created::Track(track) = editor.execute(pad(rack, 42)).unwrap() else {
            panic!("channel")
        };
        let instrument = editor
            .project()
            .track(track)
            .unwrap()
            .instrument()
            .unwrap()
            .id();
        let mut append = |parent| {
            let Created::Device(id) = editor
                .execute(
                    DeviceCommand::InsertNestedDevice {
                        parent,
                        state: NativeDeviceState::new(
                            DeviceTypeId::from_static("hex.test.effect"),
                            1,
                            vec![4],
                        )
                        .unwrap(),
                    }
                    .into(),
                )
                .unwrap()
            else {
                panic!("nested device")
            };
            id
        };
        let effect = append(instrument);
        let child = append(effect);
        let last = append(instrument);
        editor
            .execute(
                DeviceCommand::SetDeviceBypass {
                    device: effect,
                    bypassed: true,
                }
                .into(),
            )
            .unwrap();
        editor
            .execute(
                TrackCommand::SetDrumPadPlayNote {
                    track,
                    play_note: 71,
                }
                .into(),
            )
            .unwrap();
        let transfer = |receive_note, copy| {
            Command::from(TrackCommand::TransferDrumPad {
                track,
                receive_note,
                copy,
            })
        };
        editor.execute(transfer(39, true)).unwrap();
        let p = editor.project();
        let copied = p.drum_pad_track(rack, 39).unwrap();
        assert_eq!(copied.kind().routed_pitch(39), Some(71));
        assert_eq!(p.midi_source_track(copied.id()), rack);
        assert_eq!(copied.drum_rack(), Some(rack));
        let root = copied.instrument().unwrap().id();
        assert_ne!(root, instrument);
        let chain = p
            .native_source(copied.source_id().unwrap())
            .unwrap()
            .post_instrument_effects();
        assert_eq!(chain.len(), 3);
        assert_eq!(chain[0].parent(), Some(root));
        assert_eq!(chain[1].parent(), Some(chain[0].id()));
        assert_eq!(chain[2].parent(), Some(root));
        assert!(chain[0].bypassed());
        assert!(!chain[1].bypassed());
        for (old, new) in [effect, child, last].into_iter().zip(chain) {
            assert_ne!(old, new.id());
            assert_eq!(p.device(old).unwrap().state(), new.state());
        }
        let duplicate = copied.id();
        let original = p.clone();
        for invalid in [
            transfer(39, true),
            transfer(42, false),
            transfer(128, false),
            TrackCommand::SetDrumPadPlayNote {
                track: rack,
                play_note: 36,
            }
            .into(),
            TrackCommand::SetDrumPadPlayNote {
                track,
                play_note: 128,
            }
            .into(),
        ] {
            assert!(editor.execute(invalid).is_err());
            assert_eq!(editor.project(), &original);
        }
        editor.execute(transfer(36, false)).unwrap();
        assert_eq!(
            editor.project().drum_pad_track(rack, 36).unwrap().id(),
            track
        );
        assert!(editor.project().drum_pad_track(rack, 42).is_none());
        editor.execute(transfer(39, false)).unwrap();
        let p = editor.project();
        assert_eq!(p.drum_pad_track(rack, 39).unwrap().id(), track);
        assert_eq!(p.drum_pad_track(rack, 36).unwrap().id(), duplicate);
        assert_eq!(p.device(child).unwrap().parent(), Some(effect));
        assert_eq!(
            p.tracks().iter().map(Track::id).collect::<Vec<_>>(),
            [rack, duplicate, track]
        );
        assert_eq!(Project::from_snapshot(p.snapshot()).unwrap(), *p);
        assert!(editor.undo() && editor.undo());
        assert_eq!(editor.project(), &original);
        assert!(editor.redo() && editor.redo());
        assert_eq!(
            editor.project().drum_pad_track(rack, 39).unwrap().id(),
            track
        );
    }

    #[test]
    fn channels_are_independent_but_move_through_history_with_the_rack() {
        let (mut editor, rack) = fixture();
        let Created::Track(hat) = editor.execute(pad(rack, 42)).unwrap() else {
            panic!("pad")
        };
        editor.execute(pad(rack, 36)).unwrap();
        let original = editor.project().clone();
        assert_eq!(original.tracks()[2].id(), hat);
        assert_eq!(original.midi_source_track(hat), rack);
        assert_eq!(
            original.drum_pad_track(rack, 42).unwrap().drum_rack(),
            Some(rack)
        );
        assert_eq!(
            Project::from_snapshot(original.snapshot()).unwrap(),
            original
        );
        editor
            .execute(
                TrackCommand::DuplicateTracks {
                    tracks: TrackSelectionIds::new(&[rack]).unwrap(),
                    without_clips: false,
                }
                .into(),
            )
            .unwrap();
        let p = editor.project();
        let next_id = p.next_id;
        assert_eq!(p.tracks().len(), 6);
        let other = p
            .tracks()
            .iter()
            .find(|t| t.id() != rack && !t.is_drum_pad())
            .unwrap()
            .id();
        let copy = p.drum_pad_track(other, 42).unwrap();
        assert_eq!(p.midi_source_track(copy.id()), other);
        assert_ne!(
            copy.instrument().unwrap().id(),
            p.track(hat).unwrap().instrument().unwrap().id()
        );
        editor
            .execute(TrackCommand::RemoveTrack(rack).into())
            .unwrap();
        assert_eq!(editor.project().tracks().len(), 3);
        assert!(editor.project().track(hat).is_none());
        assert!(editor.project().drum_pad_track(other, 36).is_some());
        assert!(editor.undo() && editor.undo());
        // History retains the identity high-water mark to prevent ID reuse.
        let mut restored = original;
        restored.next_id = next_id;
        assert_eq!(editor.project(), &restored);
        assert!(editor.redo() && editor.redo());
        assert_eq!(editor.project().tracks().len(), 3);
    }

    #[test]
    fn keys_and_owner_routes_are_validated_without_reinterpreting_ordinary_tracks() {
        let (mut editor, rack) = fixture();
        let Created::Track(hat) = editor.execute(pad(rack, 42)).unwrap() else {
            panic!("pad")
        };
        let original = editor.project().clone();
        for edit in [
            pad(rack, 42),
            pad(rack, 128),
            pad(hat, 43),
            RoutingCommand::SetMidiSource {
                destination: hat,
                source: None,
            }
            .into(),
            RoutingCommand::SetTrackOutput {
                track: hat,
                destination: TrackOutputDestination::Main,
            }
            .into(),
        ] {
            assert!(editor.execute(edit).is_err());
            assert_eq!(editor.project(), &original);
        }
        let mut broken = original.snapshot();
        broken.midi_routes.clear();
        assert!(Project::from_snapshot(broken).is_err());
        editor
            .execute(TrackCommand::RemoveTrack(hat).into())
            .unwrap();
        assert!(editor.project().track(rack).is_some());
        assert!(editor.project().midi_routes().is_empty());
    }
}
