//! Control-side effective power over a bounded canonical effect preorder.
//! Uses a fixed ancestor stack; authored state and callback ownership never change.
//! Model validation owns identities and membership. A missing active ancestor
//! still refuses here so a sliced or misordered chain cannot silently lose power.
use crate::Invalid;
use hex_project::{Device, DeviceId, MAX_SERIAL_DEVICE_DEPTH};

pub(crate) struct EffectPower<'a> {
    devices: &'a [Device],
    cursor: usize,
    ancestors: [Option<(DeviceId, bool)>; MAX_SERIAL_DEVICE_DEPTH],
    depth: usize,
}
impl<'a> EffectPower<'a> {
    pub(crate) fn new(devices: &'a [Device]) -> Result<Self, Invalid> {
        if devices.len() > hex_project::MAX_DEVICES_PER_TRACK {
            return Err(Invalid("effect chain exceeds its device limit"));
        }
        Ok(Self {
            devices,
            cursor: 0,
            ancestors: [None; MAX_SERIAL_DEVICE_DEPTH],
            depth: 0,
        })
    }

    /// Seed the suffix with the omitted instrument. A root sibling still
    /// resets inherited power, just as in the full authored preorder.
    pub(crate) fn after_instrument(
        devices: &'a [Device],
        instrument: &Device,
    ) -> Result<Self, Invalid> {
        let mut power = Self::new(devices)?;
        power.ancestors[0] = Some((instrument.id(), instrument.bypassed()));
        power.depth = 1;
        Ok(power)
    }

    pub(crate) fn remaining(&self) -> usize {
        self.devices.len() - self.cursor
    }
}
impl<'a> Iterator for EffectPower<'a> {
    type Item = Result<(&'a Device, bool), Invalid>;
    fn next(&mut self) -> Option<Self::Item> {
        let device = self.devices.get(self.cursor)?;
        self.cursor += 1;
        let parent = match device.parent() {
            None => Some((0, false)),
            Some(parent) => {
                self.ancestors[..self.depth]
                    .iter()
                    .enumerate()
                    .find_map(|(index, ancestor)| match ancestor {
                        Some((id, bypassed)) if *id == parent => Some((index + 1, *bypassed)),
                        _ => None,
                    })
            }
        };
        let Some((depth, inherited)) = parent else {
            self.cursor = self.devices.len();
            return Some(Err(Invalid(
                "effect parent is outside the active ancestor chain",
            )));
        };
        let Some(slot) = self.ancestors.get_mut(depth) else {
            self.cursor = self.devices.len();
            return Some(Err(Invalid("effect unit exceeds its depth limit")));
        };
        let bypassed = inherited || device.bypassed();
        *slot = Some((device.id(), bypassed));
        self.depth = depth + 1;
        Some(Ok((device, bypassed)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_lattice_contract::NativeDeviceMetadata;
    use hex_project::{Command, Editor, Project};

    fn fixture() -> Project {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        for _ in 0..7 {
            editor
                .execute(Command::from(
                    hex_project::DeviceCommand::InsertMainDevice {
                        before: None,
                        state: hex_devices::utility::UTILITY_DEFINITION
                            .default_state()
                            .unwrap(),
                    },
                ))
                .unwrap();
        }
        let mut snapshot = editor.project().snapshot();
        let chain = &mut snapshot.main_devices;
        chain[1].parent = Some(chain[0].id);
        chain[2].parent = Some(chain[1].id);
        chain[3].parent = Some(chain[0].id);
        chain[5].parent = Some(chain[4].id);
        chain[1].bypassed = true;
        chain[4].bypassed = true;
        Project::from_snapshot(snapshot).unwrap()
    }
    fn flags(devices: &[Device]) -> Result<Vec<bool>, Invalid> {
        EffectPower::new(devices)?
            .map(|entry| entry.map(|(_, bypassed)| bypassed))
            .collect()
    }
    #[test]
    fn ancestor_power_stops_at_siblings_and_reenable_preserves_child_switches() {
        let project = fixture();
        let before = project.snapshot();
        assert_eq!(
            flags(project.main_devices()).unwrap(),
            [false, true, true, false, true, true, false]
        );
        let mut editor = Editor::new(project, 8).unwrap();
        let root = editor.project().main_devices()[0].id();
        editor
            .execute(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
                device: root,
                bypassed: true,
            }))
            .unwrap();
        assert_eq!(
            flags(editor.project().main_devices()).unwrap(),
            [true, true, true, true, true, true, false]
        );
        editor
            .execute(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
                device: root,
                bypassed: false,
            }))
            .unwrap();
        assert_eq!(editor.project().snapshot(), before);
        assert_eq!(
            flags(editor.project().main_devices()).unwrap(),
            [false, true, true, false, true, true, false]
        );
    }
    #[test]
    fn flat_capacity_control_and_missing_ancestor_refuse_without_partial_continuation() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        for _ in 0..hex_project::MAX_DEVICES_PER_TRACK {
            editor
                .execute(Command::from(
                    hex_project::DeviceCommand::InsertMainDevice {
                        before: None,
                        state: hex_devices::utility::UTILITY_DEFINITION
                            .default_state()
                            .unwrap(),
                    },
                ))
                .unwrap();
        }
        assert_eq!(
            flags(editor.project().main_devices()).unwrap(),
            vec![false; 64]
        );
        let mut deep = editor.project().snapshot();
        for i in 1..MAX_SERIAL_DEVICE_DEPTH {
            deep.main_devices[i].parent = Some(deep.main_devices[i - 1].id);
        }
        let deep = Project::from_snapshot(deep).unwrap();
        assert_eq!(flags(deep.main_devices()).unwrap(), vec![false; 64]);
        let mut oversized = editor.project().main_devices().to_vec();
        oversized.push(oversized[0].clone());
        assert!(EffectPower::new(&oversized).is_err());
        let project = fixture();
        let mut missing = EffectPower::new(&project.main_devices()[1..]).unwrap();
        assert!(missing.next().unwrap().is_err());
        assert!(missing.next().is_none());
        let reordered = vec![
            project.main_devices()[1].clone(),
            project.main_devices()[0].clone(),
        ];
        assert!(flags(&reordered).is_err());
    }

    #[test]
    fn depth_eight_serial_chain_plays_back_and_parent_bypass_preserves_child_switches() {
        use crate::{
            PreparedRevision, SineTable,
            session_playback::{SessionPlayback, SessionPlaybackCommand},
        };
        use hex_lattice_contract::{NativeDeviceMetadata, ParameterId, ParameterValue};
        use hex_project::{BeatTime, Created};
        use std::{collections::BTreeMap, sync::Arc};

        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(
                hex_project::TrackCommand::InsertTrackWithDevice {
                    name: "nested".into(),
                    before_track: None,
                    slot: hex_project::TrackDeviceSlot::Instrument,
                    state: hex_project::default_instrument_state().unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("track");
        };
        let Created::Clip(clip) = editor
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(2).unwrap(),
            }))
            .unwrap()
        else {
            panic!("clip");
        };
        editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip,
                pitch: 60,
                start: BeatTime::ZERO,
                duration: BeatTime::from_quarters(1).unwrap(),
                velocity: 100,
                channel: 0,
            }))
            .unwrap();

        let render = |project: &Project| {
            let revision = Arc::new(
                PreparedRevision::prepare(
                    project,
                    &BTreeMap::new(),
                    Arc::new(SineTable::new()),
                    None,
                )
                .unwrap(),
            );
            let mut playback = SessionPlayback::new(revision).unwrap();
            playback.apply(SessionPlaybackCommand::Play).unwrap();
            let mut frames = [[0.0_f32; 2]; 256];
            playback.render(&mut frames).unwrap();
            frames
        };

        let dry = render(editor.project());
        assert!(dry.iter().flatten().any(|s| s.abs() > 1e-3));

        // Build a depth-8 (`MAX_SERIAL_DEVICE_DEPTH`) nested `hex.utility` chain,
        // each stage attenuating by 0.5x linear gain.
        let half_gain = hex_devices::utility::UTILITY_DEFINITION
            .patch_parameter(
                &hex_devices::utility::UTILITY_DEFINITION
                    .default_state()
                    .unwrap(),
                ParameterId::from_static(1),
                ParameterValue::Float(0.5),
            )
            .unwrap();
        let Created::Device(root) = editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: half_gain.clone(),
            }))
            .unwrap()
        else {
            panic!("root");
        };
        let mut chain_ids = vec![root];
        for _ in 1..MAX_SERIAL_DEVICE_DEPTH {
            let parent = *chain_ids.last().unwrap();
            let Created::Device(child) = editor
                .execute(Command::from(
                    hex_project::DeviceCommand::InsertNestedDevice {
                        parent,
                        state: half_gain.clone(),
                    },
                ))
                .unwrap()
            else {
                panic!("child");
            };
            chain_ids.push(child);
        }
        assert_eq!(chain_ids.len(), MAX_SERIAL_DEVICE_DEPTH);
        // Exceeding MAX_SERIAL_DEVICE_DEPTH (depth 9) must refuse cleanly.
        assert!(
            editor
                .execute(Command::from(
                    hex_project::DeviceCommand::InsertNestedDevice {
                        parent: *chain_ids.last().unwrap(),
                        state: half_gain.clone(),
                    }
                ))
                .is_err()
        );

        // Bypass level-3 child individually: levels 3..8 are effectively bypassed,
        // leaving 3 active 0.5x stages (levels 0, 1, 2 -> 0.125x total).
        let level3 = chain_ids[3];
        editor
            .execute(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
                device: level3,
                bypassed: true,
            }))
            .unwrap();
        let active_with_child_bypassed = render(editor.project());
        for (wet, dry_sample) in active_with_child_bypassed.iter().zip(dry.iter()) {
            assert!(
                (wet[0] - dry_sample[0] * 0.125).abs() < 1e-4,
                "expected 3 active 0.5x stages (0.125x), got wet={} dry={}",
                wet[0],
                dry_sample[0]
            );
        }

        // Bypassing the root passes dry input around the entire depth-8 suffix
        // while preserving every individual child power switch.
        editor
            .execute(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
                device: root,
                bypassed: true,
            }))
            .unwrap();
        let root_bypassed = render(editor.project());
        assert_eq!(root_bypassed, dry);
        assert!(editor.project().device(level3).unwrap().bypassed());
        assert!(!editor.project().device(chain_ids[4]).unwrap().bypassed());

        // Re-enabling root via Undo restores exact PCM and keeps level3 bypassed.
        assert!(editor.undo());
        assert_eq!(render(editor.project()), active_with_child_bypassed);
        assert!(editor.project().device(level3).unwrap().bypassed());
        assert!(!editor.project().device(chain_ids[4]).unwrap().bypassed());
    }
}
