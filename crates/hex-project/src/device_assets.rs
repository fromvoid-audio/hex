//! Control-side catalog resolution for neutral device asset references.
use crate::{AssetId, Invalid, Project};
use std::collections::BTreeSet;

impl Project {
    /// Build a document image without media left behind by removed content.
    /// Keep every authored dependency, including inactive device states and
    /// frozen originals. Never remove source files or recycle allocated IDs.
    pub fn without_unused_assets(mut self) -> Self {
        if self.assets.is_empty() {
            return self;
        }
        let frozen = self
            .tracks()
            .iter()
            .filter_map(|track| track.frozen().map(|f| f.asset));
        let reference = self.reference_track.as_ref().map(|r| r.asset);
        let used: BTreeSet<_> = self
            .clip_asset_ids()
            .chain(self.device_asset_ids())
            .chain(frozen)
            .chain(reference)
            .collect();
        if used.len() < self.assets.len() {
            self.assets.retain(|id, _| used.contains(id));
            self.offline_assets.retain(|id| used.contains(id));
        }
        self
    }

    fn clip_asset_ids(&self) -> impl Iterator<Item = AssetId> + '_ {
        self.tracks()
            .iter()
            .flat_map(|t| t.clips())
            .chain(
                self.scene_lanes()
                    .flat_map(crate::TrackContent::audio_clips),
            )
            .flat_map(|c| c.referenced_assets())
            .chain(
                self.session_cells()
                    .iter()
                    .filter_map(|cell| match cell.content() {
                        crate::SessionCellContent::Audio(clip) => Some(clip),
                        _ => None,
                    })
                    .flat_map(crate::SessionAudioClip::referenced_assets),
            )
    }

    /// Resolve identities only; this performs no file access or PCM admission.
    pub fn validate_device_asset_references(&self) -> Result<(), Invalid> {
        for asset in self.clip_asset_ids() {
            if self
                .asset(asset)
                .is_some_and(|a| a.original_source().is_some())
            {
                return Err(Invalid(
                    "device-original media cannot be used as a clip derivative",
                ));
            }
        }
        if self.device_asset_ids().any(|id| self.asset(id).is_none()) {
            return Err(Invalid("device references missing project media"));
        }
        self.validate_offline_references(&self.offline_assets)
    }

    /// Editing and loading must agree about which missing sources can play silence.
    pub(crate) fn validate_offline_references(
        &self,
        missing: &BTreeSet<AssetId>,
    ) -> Result<(), Invalid> {
        if missing.is_empty() {
            return Ok(());
        }
        if self.session.cells.iter().any(
            |cell| matches!(&cell.content, crate::SessionCellContent::Audio(clip) if clip.referenced_assets().any(|id|missing.contains(&id))),
        ) {
            return Err(Invalid("relink missing media before using it in the console"));
        }
        Ok(())
    }

    /// Look up a device binding without walking every project asset on repaint.
    pub fn device_asset(&self, key: hex_lattice_contract::DeviceAssetKey) -> Option<&crate::Asset> {
        self.asset(AssetId(key.value()))
    }

    pub(crate) fn device_asset_ids(&self) -> impl Iterator<Item = AssetId> + '_ {
        self.devices()
            .flat_map(|device| device.authored_states())
            .flat_map(|state| state.asset_references())
            .map(|reference| AssetId(reference.asset.value()))
    }

    pub(crate) fn device_uses_asset(&self, asset: AssetId) -> bool {
        self.device_asset_ids().any(|id| id == asset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Command, Created, Editor};
    use hex_lattice_contract::{DeviceAssetSlot, DeviceTypeId, NativeDeviceState};
    #[test]
    fn save_keeps_console_freeze_and_offline_clip_media_without_orphans() {
        use crate::{ClipCommand, TrackCommand};
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Imported {
            track,
            asset: arrangement,
            ..
        } = editor
            .execute(Command::from(ClipCommand::ImportAudioTrack {
                name: "source".into(),
                path: "source.wav".into(),
                sample_rate: 48_000,
                frames: 128,
            }))
            .unwrap()
        else {
            panic!("import")
        };
        let mut add = |name: &str| {
            let Created::Asset(id) = editor
                .execute(Command::from(ClipCommand::AddAsset {
                    path: name.into(),
                    sample_rate: 48_000,
                    frames: 128,
                }))
                .unwrap()
            else {
                panic!("asset")
            };
            id
        };
        let console = add("console.wav");
        let unused = add("unused.wav");
        let Created::Scene(scene) = editor
            .execute(Command::from(ClipCommand::AddScene {
                name: "scene".into(),
            }))
            .unwrap()
        else {
            panic!("scene")
        };
        editor
            .execute(Command::from(ClipCommand::CreateSessionAudioClip {
                track,
                scene,
                name: "cell".into(),
                asset: console,
                source_start: 0,
                source_end: 128,
            }))
            .unwrap();
        let Created::Asset(frozen) = editor
            .execute(Command::from(TrackCommand::FreezeTrack {
                track,
                path: "freeze.wav".into(),
                start: 0,
                duration: 128,
                frames: 128,
            }))
            .unwrap()
        else {
            panic!("freeze")
        };
        let saved = editor
            .project()
            .clone()
            .with_offline_assets([arrangement, unused])
            .unwrap()
            .without_unused_assets();
        assert_eq!(
            saved.assets().map(|asset| asset.id()).collect::<Vec<_>>(),
            [arrangement, console, frozen]
        );
        assert_eq!(saved.offline_assets().collect::<Vec<_>>(), [arrangement]);
        Project::from_snapshot(saved.snapshot()).unwrap();
    }

    #[test]
    fn instrument_pattern_is_one_validated_asset_and_note_edit() {
        use crate::{BeatTime as Beat, MidiNoteInsert};
        let mut editor = Editor::new(Project::new(48000).unwrap(), 8).unwrap();
        let original = editor.project().clone();
        let note = MidiNoteInsert {
            active: true,
            start: Beat::ZERO,
            duration: Beat::ONE,
            pitch: 36,
            channel: 0,
            velocity: 127,
        };
        let create = |notes| {
            Command::from(crate::DeviceCommand::ImportDeviceAssetIntoNewInstrument {
                destination: crate::InstrumentLoadDestination::PatternTrack {
                    start: Beat::ONE,
                    length: Beat::from_quarters(2).unwrap(),
                    notes,
                },
                path: "break.wav".into(),
                sample_rate: 48000,
                frames: 48000,
                state: NativeDeviceState::new(
                    DeviceTypeId::new("test.instrument.resource").unwrap(),
                    1,
                    vec![],
                )
                .unwrap(),
                source_slot: DeviceAssetSlot::new(1).unwrap(),
            })
        };
        for bad in [
            vec![],
            vec![note; 129],
            vec![MidiNoteInsert {
                duration: Beat::ZERO,
                ..note
            }],
        ] {
            assert!(editor.execute(create(bad)).is_err());
            assert_eq!(editor.project(), &original);
        }
        let Created::Asset(asset) = editor
            .execute(create(vec![
                note,
                MidiNoteInsert {
                    start: Beat::ONE,
                    pitch: 37,
                    ..note
                },
            ]))
            .unwrap()
        else {
            panic!("missing original")
        };
        let after = editor.project().clone();
        let track = &after.tracks()[0];
        assert_eq!(
            track.instrument().unwrap().state().asset_references()[0]
                .asset
                .value(),
            asset.value()
        );
        let clip = &track.midi_clips()[0];
        assert_eq!(clip.start(), Beat::ONE);
        assert_eq!(clip.notes().len(), 2);
        assert_eq!(clip.notes()[1].pitch(), 37);
        assert_eq!(Project::from_snapshot(after.snapshot()).unwrap(), after);
        assert!(editor.undo());
        // History keeps allocated identities reserved even after undo.
        let mut restored = original.snapshot();
        restored.next_id = after.snapshot().next_id;
        assert_eq!(editor.project().snapshot(), restored);
        assert!(editor.redo());
        assert_eq!(editor.project(), &after);
    }

    #[test]
    fn prepared_source_and_empty_instrument_binding_share_one_commit_and_undo() {
        let mut editor = Editor::new(Project::new(16000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(crate::MidiCommand::AddMidiTrack {
                name: "sample".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let before = editor.project().snapshot();
        let command = || {
            Command::from(crate::DeviceCommand::ImportDeviceAssetIntoNewInstrument {
                destination: crate::InstrumentLoadDestination::Track {
                    track,
                    placement: crate::InstrumentLoadPlacement::First,
                },
                path: "source.wav".into(),
                sample_rate: 8000,
                frames: 4,
                state: NativeDeviceState::new(
                    DeviceTypeId::new("test.instrument.resource").unwrap(),
                    1,
                    vec![],
                )
                .unwrap(),
                source_slot: DeviceAssetSlot::new(1).unwrap(),
            })
        };
        let rejected: Result<_, Invalid> = editor.execute_prepared(command(), |candidate| {
            assert_eq!(candidate.assets().count(), 1);
            let target = candidate.track(track).unwrap().instrument().unwrap();
            assert_eq!(target.state().asset_references().len(), 1);
            Err::<(), _>(Invalid("prepared source refused"))
        });
        assert!(rejected.is_err());
        assert_eq!(editor.project().snapshot(), before);
        let (Created::Asset(asset), ()) = editor
            .execute_prepared(command(), |_| Ok::<_, Invalid>(()))
            .unwrap()
        else {
            panic!("asset")
        };
        let binding = editor
            .project()
            .track(track)
            .unwrap()
            .instrument()
            .unwrap()
            .state()
            .asset_references()[0];
        assert_eq!(
            editor.project().device_asset(binding.asset).unwrap().id(),
            asset
        );
        let loaded = editor.project().snapshot();
        assert!(editor.execute(command()).is_err());
        assert_eq!(editor.project().snapshot(), loaded);
        assert!(editor.undo());
        assert!(editor.project().device_asset(binding.asset).is_none());
        assert_eq!(editor.project().assets().count(), 0);
        assert!(
            editor
                .project()
                .track(track)
                .unwrap()
                .instrument()
                .is_none()
        );
        assert!(editor.undo());
        assert!(
            editor.project().track(track).is_none(),
            "one source+binding command makes one undo entry"
        );
    }

    #[test]
    fn prepared_instrument_import_does_not_leave_a_track_or_asset_on_refusal() {
        let mut editor = Editor::new(Project::new(16000).unwrap(), 8).unwrap();
        let Created::Track(anchor) = editor
            .execute(Command::from(crate::MidiCommand::AddMidiTrack {
                name: "existing".into(),
            }))
            .unwrap()
        else {
            panic!("anchor");
        };
        let before = editor.project().snapshot();
        let command = Command::from(crate::DeviceCommand::ImportDeviceAssetIntoNewInstrument {
            destination: crate::InstrumentLoadDestination::NewTrack {
                before_track: Some(anchor),
            },
            path: "source.wav".into(),
            sample_rate: 8000,
            frames: 4,
            state: NativeDeviceState::new(
                DeviceTypeId::new("test.instrument.resource").unwrap(),
                1,
                vec![],
            )
            .unwrap(),
            source_slot: DeviceAssetSlot::new(1).unwrap(),
        });
        let rejected: Result<_, Invalid> = editor.execute_prepared(command.clone(), |candidate| {
            let [inserted, existing] = candidate.tracks() else {
                panic!("candidate should have two tracks");
            };
            assert_eq!(existing.id(), anchor);
            let instrument = inserted.instrument().unwrap();
            let asset = candidate.assets().next().unwrap();
            assert_eq!(
                instrument.state().asset_references()[0].asset.value(),
                asset.id().value()
            );
            Err::<(), _>(Invalid("prepared source refused"))
        });
        assert_eq!(rejected, Err(Invalid("prepared source refused")));
        assert_eq!(editor.project().snapshot(), before);
        editor.execute(command).unwrap();
        assert!(editor.undo());
        assert_eq!(editor.project().tracks().len(), 1);
        assert_eq!(editor.project().tracks()[0].id(), anchor);
        assert_eq!(editor.project().assets().count(), 0);
    }
}

#[cfg(test)]
mod replacement_tests {
    use crate::{Command, Created, Editor, Invalid, Project};
    use hex_lattice_contract::{DeviceAssetSlot, DeviceTypeId, NativeDeviceState};
    #[test]
    fn original_replacement_is_one_prepared_identity_preserving_history_edge() {
        let mut editor = Editor::new(Project::new(16000).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(crate::MidiCommand::AddMidiTrack {
                name: "sample".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let slot = DeviceAssetSlot::new(1).unwrap();
        editor
            .execute(Command::from(
                crate::DeviceCommand::ImportDeviceAssetIntoNewInstrument {
                    destination: crate::InstrumentLoadDestination::Track {
                        track,
                        placement: crate::InstrumentLoadPlacement::First,
                    },
                    path: "old.wav".into(),
                    sample_rate: 8000,
                    frames: 4,
                    state: NativeDeviceState::new(
                        DeviceTypeId::from_static("test.resource"),
                        1,
                        vec![1],
                    )
                    .unwrap(),
                    source_slot: slot,
                },
            ))
            .unwrap();
        let device = editor.project().track(track).unwrap().instrument().unwrap();
        let id = device.id();
        let state = device
            .state()
            .clone()
            .with_input_gain_millidb(3000)
            .unwrap()
            .with_output_gain_millidb(-1000)
            .unwrap();
        editor
            .execute(Command::from(crate::DeviceCommand::ReplaceDeviceState {
                device: id,
                state,
            }))
            .unwrap();
        let before = editor.project().clone();
        let expected = before.device(id).unwrap().state().clone();
        let state = NativeDeviceState::new(expected.type_id(), 1, vec![9])
            .unwrap()
            .with_host_metadata_from(&expected)
            .unwrap();
        let command = || {
            Command::from(crate::DeviceCommand::ImportDeviceAssetReplacingInstrument {
                owner: crate::InstrumentAssetOwner::Track(track),
                device: id,
                expected_state: expected.clone(),
                path: "new.wav".into(),
                sample_rate: 12000,
                frames: 6,
                state: state.clone(),
                source_slot: slot,
            })
        };
        let refused = editor.execute_prepared::<(), Invalid>(command(), |candidate| {
            assert_eq!(candidate.assets().count(), 2);
            Err(Invalid("native refused"))
        });
        assert!(refused.is_err());
        assert_eq!(editor.project(), &before);
        assert!(!editor.can_redo());
        for case in 0..3 {
            let mut bad = command();
            if let Some(crate::DeviceCommand::ImportDeviceAssetReplacingInstrument {
                expected_state,
                state,
                source_slot,
                ..
            }) = bad.as_device_mut()
            {
                match case {
                    0 => {
                        *expected_state =
                            expected_state.clone().with_output_gain_millidb(0).unwrap()
                    }
                    1 => {
                        *state = NativeDeviceState::new(
                            DeviceTypeId::from_static("other.resource"),
                            1,
                            vec![9],
                        )
                        .unwrap()
                    }
                    _ => *source_slot = DeviceAssetSlot::new(2).unwrap(),
                }
            }
            assert!(editor.execute(bad).is_err());
            assert_eq!(editor.project(), &before);
        }
        let Created::Asset(new) = editor.execute(command()).unwrap() else {
            panic!("asset")
        };
        let after = editor.project().clone();
        let device = after.device(id).unwrap();
        assert_eq!(after.assets().count(), 2);
        let saved = after.clone().without_unused_assets();
        assert_eq!(saved.assets().map(|a| a.id()).collect::<Vec<_>>(), [new]);
        assert_eq!(Project::from_snapshot(saved.snapshot()).unwrap(), saved);
        assert_eq!(device.state().payload(), &[9]);
        assert_eq!(
            (
                device.state().input_gain_millidb(),
                device.state().output_gain_millidb()
            ),
            (3000, -1000)
        );
        assert_eq!(
            device.state().asset_references()[0].asset.value(),
            new.value()
        );
        assert_eq!(
            after.track(track).unwrap().instrument_position(),
            before.track(track).unwrap().instrument_position()
        );
        assert!(editor.undo());
        let mut normalized = before.snapshot();
        normalized.next_id = after.snapshot().next_id;
        assert_eq!(editor.project().snapshot(), normalized);
        assert!(editor.redo());
        assert_eq!(editor.project(), &after);
    }
}

#[cfg(test)]
mod first_binding_tests {
    use crate::{Command, Created, Editor, Invalid, Project};
    use hex_lattice_contract::{
        DeviceAssetKey, DeviceAssetReference, DeviceAssetSlot, DeviceTypeId, NativeDeviceState,
    };
    #[test]
    fn first_source_binding_preserves_existing_device_and_refuses_stale_or_forged_metadata() {
        let mut editor = Editor::new(Project::new(16000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(crate::MidiCommand::AddMidiTrack {
                name: "target".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let empty = NativeDeviceState::new(DeviceTypeId::from_static("test.resource"), 1, vec![0])
            .unwrap()
            .with_input_gain_millidb(3000)
            .unwrap();
        let Created::Device(device) = editor
            .execute(Command::from(crate::DeviceCommand::InsertInstrument {
                track,
                state: empty.clone(),
            }))
            .unwrap()
        else {
            panic!("device")
        };
        let before = editor.project().clone();
        let template = NativeDeviceState::new(empty.type_id(), 1, vec![1])
            .unwrap()
            .with_host_metadata_from(&empty)
            .unwrap();
        let slot = DeviceAssetSlot::new(1).unwrap();
        let command = || {
            Command::from(crate::DeviceCommand::ImportDeviceAssetReplacingInstrument {
                owner: crate::InstrumentAssetOwner::Track(track),
                device,
                expected_state: empty.clone(),
                path: "original.wav".into(),
                sample_rate: 8000,
                frames: 4,
                state: template.clone(),
                source_slot: slot,
            })
        };
        assert!(
            editor
                .execute_prepared::<(), Invalid>(command(), |_| Err(Invalid("prepare refused")))
                .is_err()
        );
        assert_eq!(editor.project(), &before);
        for case in 0..4 {
            let mut bad = command();
            if let Some(crate::DeviceCommand::ImportDeviceAssetReplacingInstrument {
                expected_state,
                state,
                source_slot,
                ..
            }) = bad.as_device_mut()
            {
                match case {
                    0 => {
                        *expected_state = expected_state
                            .clone()
                            .with_output_gain_millidb(1000)
                            .unwrap()
                    }
                    1 => *state = state.clone().with_input_gain_millidb(0).unwrap(),
                    2 => {
                        *state = state
                            .clone()
                            .with_asset_references(vec![DeviceAssetReference {
                                slot,
                                asset: DeviceAssetKey::new(99).unwrap(),
                            }])
                            .unwrap()
                    }
                    _ => {
                        let references = vec![DeviceAssetReference {
                            slot: DeviceAssetSlot::new(2).unwrap(),
                            asset: DeviceAssetKey::new(99).unwrap(),
                        }];
                        *expected_state = expected_state
                            .clone()
                            .with_asset_references(references.clone())
                            .unwrap();
                        *state = state.clone().with_asset_references(references).unwrap();
                        *source_slot = slot;
                    }
                }
            }
            assert!(editor.execute(bad).is_err());
            assert_eq!(editor.project(), &before);
        }
        let Created::Asset(asset) = editor.execute(command()).unwrap() else {
            panic!("asset")
        };
        let after = editor.project().clone();
        let bound = after.device(device).unwrap();
        assert_eq!(bound.id(), device);
        assert_eq!(bound.state().input_gain_millidb(), 3000);
        assert_eq!(bound.state().payload(), &[1]);
        assert_eq!(
            bound.state().asset_references(),
            &[DeviceAssetReference {
                slot,
                asset: DeviceAssetKey::new(asset.value()).unwrap()
            }]
        );
        assert!(editor.undo());
        assert_eq!(editor.project().device(device).unwrap().state(), &empty);
        assert!(editor.project().assets().next().is_none());
        assert!(editor.redo());
        assert_eq!(editor.project(), &after);
    }
}

#[cfg(test)]
mod unassigned_instrument_asset_tests {
    use crate::{Command, Created, Editor, InstrumentAssetOwner, Invalid, Project};
    use hex_lattice_contract::{DeviceAssetSlot, DeviceTypeId, NativeDeviceState};

    #[test]
    fn original_asset_binding_to_unassigned_source_is_atomic_and_history_safe() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(crate::MidiCommand::AddMidiTrack {
                name: "track".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let empty = NativeDeviceState::new(DeviceTypeId::from_static("test.resource"), 1, vec![0])
            .unwrap()
            .with_input_gain_millidb(3000)
            .unwrap();
        let create = |name: &str| {
            Command::from(crate::LinkedSourceEdit::CreateNativeSource {
                name: name.into(),
                devices: vec![empty.clone()],
                instrument_index: 0,
            })
        };
        let Created::NativeSource(source) = editor.execute(create("source")).unwrap() else {
            panic!("source")
        };
        let Created::NativeSource(other) = editor.execute(create("other")).unwrap() else {
            panic!("other")
        };
        let device = editor
            .project()
            .native_source(source)
            .unwrap()
            .instrument()
            .id();
        let other_device = editor
            .project()
            .native_source(other)
            .unwrap()
            .instrument()
            .id();
        let slot = DeviceAssetSlot::new(1).unwrap();
        for generation in 1..=2 {
            let before = editor.project().clone();
            let expected = before.device(device).unwrap().state().clone();
            let template = NativeDeviceState::new(expected.type_id(), 1, vec![generation])
                .unwrap()
                .with_host_metadata_from(&expected)
                .unwrap();
            let command = || {
                Command::from(crate::DeviceCommand::ImportDeviceAssetReplacingInstrument {
                    owner: InstrumentAssetOwner::Source(source),
                    device,
                    expected_state: expected.clone(),
                    path: format!("original-{generation}.wav").into(),
                    sample_rate: 48_000,
                    frames: 4,
                    state: template.clone(),
                    source_slot: slot,
                })
            };
            assert!(
                editor
                    .execute_prepared::<(), Invalid>(command(), |_| Err(Invalid("refused")))
                    .is_err()
            );
            assert_eq!(editor.project(), &before);
            for case in 0..4 {
                let mut invalid = command();
                if let Some(crate::DeviceCommand::ImportDeviceAssetReplacingInstrument {
                    owner,
                    device,
                    expected_state,
                    state,
                    ..
                }) = invalid.as_device_mut()
                {
                    match case {
                        0 => *device = other_device,
                        1 => *owner = InstrumentAssetOwner::Source(other),
                        2 => *state = state.clone().with_input_gain_millidb(0).unwrap(),
                        _ => {
                            *expected_state = expected_state
                                .clone()
                                .with_output_gain_millidb(1000)
                                .unwrap()
                        }
                    }
                }
                assert!(editor.execute(invalid).is_err());
                assert_eq!(editor.project(), &before);
            }
            let Created::Asset(asset) = editor.execute(command()).unwrap() else {
                panic!("asset")
            };
            let after = editor.project().clone();
            let instrument = after.native_source(source).unwrap().instrument();
            assert_eq!(instrument.id(), device);
            assert_eq!(instrument.state().input_gain_millidb(), 3000);
            assert_eq!(
                instrument.state().asset_references()[0].asset.value(),
                asset.value()
            );
            assert_eq!(after.track(track).unwrap().source_id(), None);
            let delta = after
                .instrument_history_delta(&before)
                .expect("source asset history");
            assert_eq!(
                delta.owner,
                crate::InstrumentHistoryOwner::UnassignedSource(source)
            );
            assert!(
                matches!(delta.assets, crate::InstrumentAssetHistoryDelta::Removed(removed) if removed.id() == asset)
            );
            assert!(editor.undo());
            // Undo retains the monotonic identity allocator while restoring all
            // authored state and asset custody.
            let mut before_with_retired_id = before.clone();
            before_with_retired_id.next_id = editor.project().next_id;
            assert_eq!(editor.project(), &before_with_retired_id);
            let redo = editor
                .project()
                .instrument_history_delta(&after)
                .expect("redo source asset history");
            assert_eq!(
                redo.owner,
                crate::InstrumentHistoryOwner::UnassignedSource(source)
            );
            assert!(
                matches!(redo.assets, crate::InstrumentAssetHistoryDelta::Added(added) if added.id() == asset)
            );
            assert!(editor.redo());
            assert_eq!(editor.project(), &after);
        }
        let expected = editor.project().device(device).unwrap().state().clone();
        let template = expected.clone();
        editor
            .execute(Command::from(crate::LinkedSourceEdit::RemoveNativeSource(
                other,
            )))
            .unwrap();
        let missing = editor.project().clone();
        assert!(
            editor
                .execute(Command::from(
                    crate::DeviceCommand::ImportDeviceAssetReplacingInstrument {
                        owner: InstrumentAssetOwner::Source(other),
                        device,
                        expected_state: expected.clone(),
                        path: "missing.wav".into(),
                        sample_rate: 48_000,
                        frames: 4,
                        state: template.clone(),
                        source_slot: slot,
                    }
                ))
                .is_err()
        );
        assert_eq!(editor.project(), &missing);
        editor
            .execute(Command::from(crate::LinkedSourceEdit::BindTrackSource {
                track,
                source: Some(source),
            }))
            .unwrap();
        let bound = editor.project().clone();
        let command = Command::from(crate::DeviceCommand::ImportDeviceAssetReplacingInstrument {
            owner: InstrumentAssetOwner::Source(source),
            device,
            expected_state: expected,
            path: "refused.wav".into(),
            sample_rate: 48_000,
            frames: 4,
            state: template,
            source_slot: slot,
        });
        assert!(editor.execute(command).is_err());
        assert_eq!(editor.project(), &bound);
    }

    #[test]
    fn place_clip_refuses_device_original_asset_on_both_apply_and_editor() {
        let mut editor = Editor::new(Project::new(16_000).unwrap(), 8).unwrap();
        let Created::Asset(asset) = editor
            .execute(Command::from(crate::DeviceCommand::ImportDeviceAsset {
                path: "original.wav".into(),
                sample_rate: 8_000,
                frames: 4,
            }))
            .unwrap()
        else {
            panic!("asset");
        };
        let mut snapshot = editor.project().snapshot();
        snapshot.assets[0].original_source =
            Some(crate::OriginalSourceFacts::new(1, [42; 32]).unwrap());
        let project = Project::from_snapshot(snapshot).unwrap();
        let mut editor = Editor::new(project, 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "audio".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        let before = editor.project().clone();
        let place = || {
            Command::from(crate::ClipCommand::PlaceClip {
                track,
                asset,
                start: 0,
                duration: 8,
                source_offset: 0,
                source_length: 8,
                looping: false,
            })
        };
        let err = editor.execute(place()).unwrap_err();
        assert_eq!(
            err.to_string(),
            "device-original media cannot be used as a clip derivative"
        );
        assert_eq!(editor.project(), &before);

        let mut direct = before.clone();
        let direct_err = direct.apply(place()).unwrap_err();
        assert_eq!(
            direct_err.to_string(),
            "device-original media cannot be used as a clip derivative"
        );
        assert_eq!(direct, before);
    }
}
