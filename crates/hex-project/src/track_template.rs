//! Portable regular-track defaults, independent of clips and mixer state.
//! Each independent root uses the existing complete-unit remapping contract.
//! The instrument gap counts track effects, including nested children.

use crate::{
    Command, DeviceChainOwner, DeviceChainSection, DeviceCommand, DeviceInitialization,
    DeviceUnitClass, Invalid, PortableDeviceUnit, Project, TrackDeviceRef, TrackId,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackTemplate {
    units: Vec<(DeviceChainSection, PortableDeviceUnit)>,
    // Control-side resolution only. Never read a filesystem path from a preset.
    originals: std::collections::BTreeMap<[u8; 32], std::path::PathBuf>,
}

impl Project {
    /// Capture authored device state only. The caller owns persistence and media.
    pub fn capture_track_template(&self, track: TrackId) -> Result<TrackTemplate, Invalid> {
        self.capture_track_template_with_verified_originals(track, |_| None)
    }

    /// Resolve unstamped source identities from the control worker without
    /// mutating the source track or excluding inactive comparison settings.
    pub fn capture_track_template_with_verified_originals(
        &self,
        track: TrackId,
        mut verified: impl FnMut(crate::AssetId) -> Option<crate::OriginalSourceFacts>,
    ) -> Result<TrackTemplate, Invalid> {
        let row = self.track(track).ok_or(Invalid("missing template track"))?;
        if row.is_group() || row.is_frozen() {
            return Err(Invalid("choose an unfrozen regular track"));
        }
        let mut units = Vec::new();
        for entry in self.own_device_chain(row) {
            let device = match entry {
                TrackDeviceRef::Instrument(d)
                | TrackDeviceRef::MidiProcessor(d)
                | TrackDeviceRef::Effect(d) => d,
            };
            if device.parent().is_some() {
                continue;
            }
            let section = row
                .device_section(device.id())
                .ok_or(Invalid("missing device section"))?;
            units.push((
                section,
                self.capture_portable_device_unit_with_verified_originals(
                    device.id(),
                    &mut verified,
                )?,
            ));
        }
        TrackTemplate::new(units)
    }
}

impl TrackTemplate {
    /// Validate root order and section membership on capture and disk restore.
    pub fn new(units: Vec<(DeviceChainSection, PortableDeviceUnit)>) -> Result<Self, Invalid> {
        let mut instrument = false;
        let mut effects = 0;
        let mut midi = 0;
        let mut out = false;
        for (section, unit) in &units {
            if unit.roots().len() != 1 || (out && *section != DeviceChainSection::Out) {
                return Err(Invalid("invalid track template section order"));
            }
            out = *section == DeviceChainSection::Out;
            match unit.class() {
                DeviceUnitClass::MidiProcessor if !out && !instrument && effects == 0 => midi += 1,
                DeviceUnitClass::Instrument if !out && !instrument => instrument = true,
                DeviceUnitClass::Effect => effects += unit.nodes().len(),
                _ => return Err(Invalid("invalid track template device order")),
            }
            if midi > crate::MAX_MIDI_PROCESSORS_PER_TRACK || effects > crate::MAX_DEVICES_PER_TRACK
            {
                return Err(Invalid("track template exceeds device limits"));
            }
        }
        Ok(Self {
            units,
            originals: Default::default(),
        })
    }

    /// Bind an application-owned path to each original digest for this session.
    /// The caller verifies the decoded content before publishing a candidate.
    pub fn bind_original_paths(
        &mut self,
        path: impl Fn(crate::PortableDeviceAsset) -> std::path::PathBuf,
    ) {
        self.originals = self
            .units
            .iter()
            .flat_map(|(_, u)| u.assets())
            .map(|&a| (a.facts.content_digest(), path(a)))
            .collect();
    }

    pub fn original_path(&self, facts: crate::OriginalSourceFacts) -> Option<&std::path::Path> {
        self.originals
            .get(&facts.content_digest())
            .map(std::path::PathBuf::as_path)
    }

    pub fn has_bound_originals(&self) -> bool {
        !self.originals.is_empty()
    }

    pub fn units(&self) -> &[(DeviceChainSection, PortableDeviceUnit)] {
        &self.units
    }

    /// Apply to a freshly created track in a private candidate. An explicit
    /// instrument wins. Failure leaves the input project and its ID space intact.
    pub fn instantiate(&self, project: &Project, track: TrackId) -> Result<Project, Invalid> {
        let mut candidate = project.clone();
        self.apply_to_candidate(&mut candidate, track)?;
        candidate.validate_serial_units()?;
        candidate.validate_source_bindings()?;
        candidate.validate_device_asset_references()?;
        candidate.validate_device_modulation()?;
        candidate.validate_playable_routes()?;
        Ok(candidate)
    }

    /// The caller validates the entire private candidate before publication.
    pub(crate) fn apply_to_candidate(
        &self,
        project: &mut Project,
        track: TrackId,
    ) -> Result<(), Invalid> {
        let row = project
            .track(track)
            .ok_or(Invalid("missing template destination"))?;
        if row.is_group() || row.is_frozen() {
            return Err(Invalid("invalid template destination"));
        }
        let replace_instrument = project.has_own_instrument(row);
        let before_main = row.main_devices().first().map(crate::Device::id);
        let mut gap = None;
        let mut effects = 0;
        for (section, unit) in &self.units {
            let command = match unit.class() {
                DeviceUnitClass::Instrument => {
                    gap = Some(effects);
                    if replace_instrument {
                        continue;
                    }
                    unit.append_command(track)
                }
                DeviceUnitClass::Effect => {
                    effects += unit.nodes().len();
                    DeviceCommand::InsertDeviceInSection {
                        owner: DeviceChainOwner::Track(track),
                        section: *section,
                        before: if *section == DeviceChainSection::Main {
                            before_main
                        } else {
                            None
                        },
                        state: unit.nodes()[0].state.clone(),
                    }
                    .into()
                }
                DeviceUnitClass::MidiProcessor => unit.append_command(track),
            };
            let assets = unit
                .assets()
                .iter()
                .map(|asset| {
                    if let Some(id) = project.find_portable_original(*asset) {
                        return Ok(crate::UnitAssetResolution::Existing(id));
                    }
                    let path = self
                        .original_path(asset.facts)
                        .ok_or(Invalid("default track requires a missing original sample"))?;
                    Ok(crate::UnitAssetResolution::Register(
                        crate::RegisterUnitOriginal {
                            path: path.to_owned(),
                            source_rate: asset.source_rate,
                            source_frames: asset.source_frames,
                            facts: asset.facts,
                        },
                    ))
                })
                .collect::<Result<Vec<_>, Invalid>>()?;
            // Apply one root at a time so later units can reuse its fresh asset IDs.
            let init = DeviceInitialization::new_unit_with_originals(
                project,
                command,
                unit.clone(),
                assets,
            )?;
            project.apply(Command::from(DeviceCommand::InitializeDevice(Box::new(
                init,
            ))))?;
        }
        if let Some(position) = gap {
            project.track_mut(track)?.instrument_position = Some(position);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Created, DeviceChainOwner, DeviceCommand, Editor, MidiCommand, default_instrument_state,
    };
    use hex_lattice_contract::{DeviceTypeId, NativeDeviceState};
    fn state(n: u8) -> NativeDeviceState {
        NativeDeviceState::new(DeviceTypeId::from_static("test.template"), 1, vec![n]).unwrap()
    }
    fn track(editor: &mut Editor) -> TrackId {
        let Created::Track(track) = editor
            .execute(
                MidiCommand::AddMidiTrack {
                    name: "track".into(),
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("expected track")
        };
        track
    }

    #[test]
    fn captures_both_sections_and_nested_settings_once() {
        let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
        let source = track(&mut editor);
        editor
            .execute(
                DeviceCommand::InsertMidiProcessor {
                    track: source,
                    state: state(1),
                }
                .into(),
            )
            .unwrap();
        editor
            .execute(
                DeviceCommand::InsertInstrument {
                    track: source,
                    state: default_instrument_state().unwrap(),
                }
                .into(),
            )
            .unwrap();
        let Created::Device(parent) = editor
            .execute(
                DeviceCommand::InsertDevice {
                    track: source,
                    before: None,
                    state: state(2),
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("expected effect")
        };
        editor
            .execute(
                DeviceCommand::InsertNestedDevice {
                    parent,
                    state: state(3),
                }
                .into(),
            )
            .unwrap();
        editor
            .execute(
                DeviceCommand::InsertDeviceInSection {
                    owner: DeviceChainOwner::Track(source),
                    section: DeviceChainSection::Out,
                    before: None,
                    state: state(4),
                }
                .into(),
            )
            .unwrap();
        let template = editor.project().capture_track_template(source).unwrap();
        assert_eq!(template.units.len(), 4);
        assert_eq!(template.units[2].1.nodes()[1].state, state(3));
        assert_eq!(template.units[3].0, DeviceChainSection::Out);
        check_drops(&mut editor, &template);
        let empty = track(&mut editor);
        let dropped = track(&mut editor);
        editor
            .execute(
                DeviceCommand::InsertInstrument {
                    track: dropped,
                    state: state(9),
                }
                .into(),
            )
            .unwrap();
        let first = template.instantiate(editor.project(), empty).unwrap();
        let both = template.instantiate(&first, dropped).unwrap();
        let a = both.track(empty).unwrap();
        let b = both.track(dropped).unwrap();
        assert_eq!(
            a.instrument().unwrap().state(),
            &default_instrument_state().unwrap()
        );
        assert_eq!(b.instrument().unwrap().state(), &state(9));
        for row in [a, b] {
            assert_eq!(row.midi_processors()[0].state(), &state(1));
            assert_eq!(row.main_devices().len(), 2);
            assert_eq!(row.main_devices()[0].state(), &state(2));
            assert_eq!(
                row.main_devices()[1].parent(),
                Some(row.main_devices()[0].id())
            );
            assert_eq!(row.out_devices().len(), 1);
            assert_eq!(row.out_devices()[0].state(), &state(4));
        }
        assert_ne!(a.out_devices()[0].id(), b.out_devices()[0].id());
        assert_ne!(a.main_devices()[0].id(), parent);
        assert!(editor.project().track(empty).unwrap().devices().is_empty());
    }

    fn check_drops(editor: &mut Editor, template: &TrackTemplate) {
        editor.set_default_track_template(Some(std::sync::Arc::new(template.clone())));
        let drop = Command::from(crate::TrackCommand::InsertDefaultTrackWithDeviceAndGain {
            before_track: None,
            slot: crate::TrackDeviceSlot::Instrument,
            state: state(8),
            device_name: "lead".into(),
            gain: 0.6,
        });
        let preview = editor.stage_preview(drop.clone()).unwrap();
        let Created::Track(id) = editor.execute(drop).unwrap() else {
            panic!("expected track")
        };
        // Each separate creation chooses its own track color.
        let mut preview = (*preview).clone();
        preview.track_mut(id).unwrap().color = editor.project().track(id).unwrap().color();
        assert_eq!(&preview, editor.project());
        let row = editor.project().track(id).unwrap();
        assert_eq!(row.instrument().unwrap().state(), &state(8));
        assert_eq!(row.gain(), 0.6);
        assert_eq!(row.midi_processors().len(), 1);
        assert_eq!(row.main_devices().len(), 2);
        assert_eq!(row.out_devices().len(), 1);
        let import = crate::ClipCommand::ImportPreparedAudioTrackAt {
            before_track: None,
            name: "sample".into(),
            path: "sample.wav".into(),
            source_sample_rate: 48000,
            source_frames: 48000,
            playback_frames: 48000,
            conversion_version: 0,
            start: 0,
        };
        editor
            .execute_audio_imports_prepared(vec![import.into()], |candidate, results| {
                let Created::Imported { track, .. } = results[0] else {
                    panic!("expected import")
                };
                let row = candidate.track(track).unwrap();
                assert_eq!(row.name(), "sample");
                assert!(row.instrument().is_some());
                assert_eq!(row.out_devices().len(), 1);
                Ok::<_, Invalid>(())
            })
            .unwrap();
        editor.set_default_track_template(None);
    }

    #[test]
    fn out_only_and_empty_templates_preserve_the_section_boundary() {
        let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
        let source = track(&mut editor);
        let target = track(&mut editor);
        let blank = editor.project().capture_track_template(source).unwrap();
        assert!(blank.units().is_empty());
        for n in [5, 6] {
            editor
                .execute(
                    DeviceCommand::InsertDeviceInSection {
                        owner: DeviceChainOwner::Track(source),
                        section: DeviceChainSection::Out,
                        before: None,
                        state: state(n),
                    }
                    .into(),
                )
                .unwrap();
        }
        let template = editor.project().capture_track_template(source).unwrap();
        editor.set_default_track_template(Some(std::sync::Arc::new(template.clone())));
        let before = editor.project_arc();
        let refused = editor.execute_validated(
            crate::TrackCommand::InsertDefaultTrack { before_track: None }.into(),
            |_| Err(Invalid("refused")),
        );
        assert_eq!(refused, Err(Invalid("refused")));
        assert_eq!(editor.project(), &*before);
        editor
            .execute(
                crate::TrackCommand::DuplicateTracks {
                    tracks: crate::TrackSelectionIds::new(&[source]).unwrap(),
                    without_clips: true,
                }
                .into(),
            )
            .unwrap();
        assert_eq!(editor.project().tracks()[1].out_devices().len(), 2);
        let born = track(&mut editor);
        let saved = editor.project().track(born).unwrap().out_devices().to_vec();
        assert_eq!(saved.len(), 2);
        editor.set_default_track_template(None);
        assert!(editor.undo());
        assert!(editor.project().track(born).is_none());
        assert!(editor.redo());
        assert_eq!(editor.project().track(born).unwrap().out_devices(), saved);
        let clean = track(&mut editor);
        assert!(
            editor
                .project()
                .track(clean)
                .unwrap()
                .out_devices()
                .is_empty()
        );
        let candidate = template.instantiate(editor.project(), target).unwrap();
        let row = candidate.track(target).unwrap();
        assert!(row.main_devices().is_empty());
        assert_eq!(
            row.out_devices()
                .iter()
                .map(|d| d.state().clone())
                .collect::<Vec<_>>(),
            [state(5), state(6)]
        );
        let mut invalid = template.units().to_vec();
        invalid[1].0 = DeviceChainSection::Main;
        assert!(TrackTemplate::new(invalid).is_err());
        assert!(
            template
                .instantiate(&Project::new(48000).unwrap(), target)
                .is_err()
        );
    }
}
