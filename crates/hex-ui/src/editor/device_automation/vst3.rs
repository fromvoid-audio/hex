//! Copied SDK rows become class-stamped lane entries on the canonical owner.
//! Native admission and metadata refresh stay with Session and its audio sink.
use super::model::inside_group;
use super::*;

impl Entry {
    pub(super) fn vst3(
        project: &Project,
        generation: u64,
        owner: Owner,
        device: DeviceId,
        row: &PluginParameterRow,
    ) -> Option<Self> {
        let target = Self::vst3_target(
            project,
            generation,
            owner,
            device,
            row.id,
            row.automation_class?,
        )?;
        Some(Self {
            target,
            label: format!("vst3 · {}", hex_session::service::text::verbatim(&row.name)).into(),
            metadata: EntryMetadata::Vst3 { steps: row.steps },
            base: AutomationValue::new(row.normalized as f32).ok()?.get(),
            end: target.lane(project).and_then(automation_extent),
        })
    }

    /// Saved lanes have class-stamped normalized values. The controller page
    /// supplies the parameter name and step count when it becomes available.
    pub(super) fn saved_vst3(
        project: &Project,
        generation: u64,
        owner: Owner,
        device: DeviceId,
        lane: &DeviceAutomation,
    ) -> Option<Self> {
        let DeviceAutomationTarget::Vst3 { parameter } = lane.target else {
            return None;
        };
        let target = Self::vst3_target(
            project,
            generation,
            owner,
            device,
            parameter,
            lane.vst3_class?,
        )?;
        let base = lane
            .points
            .first()
            .map(|point| point.value)
            .or_else(|| lane.touch.first()?.steps.first().map(|step| step.value))?;
        Some(Self {
            target,
            label: format!("vst3 · parameter {parameter}").into(),
            metadata: EntryMetadata::Vst3 { steps: 0 },
            base: base.get(),
            end: target.lane(project).and_then(automation_extent),
        })
    }

    fn vst3_target(
        project: &Project,
        generation: u64,
        owner: Owner,
        device: DeviceId,
        parameter: u32,
        class: [u8; 16],
    ) -> Option<Target> {
        let kind = DeviceAutomationTarget::Vst3 { parameter };
        kind.validate().ok()?;
        let target = Target {
            generation,
            owner,
            device,
            kind,
            class: devices(project, owner)
                .into_iter()
                .find_map(|(current, class)| (current.id() == device).then_some(class))?,
            provider: Some(hex_lattice_contract::VST3_DEVICE_TYPE_ID),
            vst3_class: Some(class),
            inside: inside_group(project, owner, device),
        };
        target.current(project, generation)?;
        Some(target)
    }
}

impl EditorView {
    /// Keep the touched VST3 target as the main Arrangement preview. This is
    /// transient view state; it never changes view mode or authored automation points.
    pub(in crate::editor) fn remember_touched_vst3(
        &mut self,
        owner: Owner,
        device: DeviceId,
        row: &PluginParameterRow,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(entry) = self.state.as_ref().and_then(|state| {
            Entry::vst3(&state.project, self.project_generation, owner, device, row)
        }) else {
            self.tracks
                .automation_view
                .devices
                .main
                .retain(|old| old.target.owner != owner);
            self.tracks.automation_view.devices.known.retain(|old| {
                old.target.owner != owner
                    || old.target.device != device
                    || !matches!(old.target.kind, DeviceAutomationTarget::Vst3 { parameter } if parameter == row.id)
            });
            if self.mode == crate::editor::EditorMode::Arrangement {
                self.tracks.scroll.remeasure();
            }
            cx.notify();
            return false;
        };
        self.install_vst3_lane(entry, cx);
        true
    }

    /// Select a valid hosted parameter from the device panel without clearing
    /// the current lane if the captured row no longer resolves.
    pub(in crate::editor) fn select_vst3_automation_parameter(
        &mut self,
        owner: Owner,
        device: DeviceId,
        row: &PluginParameterRow,
        cx: &mut Context<Self>,
    ) {
        if let Some(entry) = self.state.as_ref().and_then(|state| {
            Entry::vst3(&state.project, self.project_generation, owner, device, row)
        }) {
            self.install_vst3_lane(entry, cx);
        }
    }

    fn install_vst3_lane(&mut self, entry: Entry, cx: &mut Context<Self>) {
        // The first controller page can arrive before the first worker publication.
        self.device_automation_state_installed(false);
        let target = entry.target;
        let lanes = &mut self.tracks.automation_view.devices;
        lanes.replace_main(entry.clone());
        for extra in lanes
            .extra
            .iter_mut()
            .filter(|extra| extra.target == target)
        {
            *extra = entry.clone();
        }
        if let Some(known) = lanes.known.iter_mut().find(|old| old.target == target) {
            *known = entry;
        } else {
            lanes.known.push(entry);
        }
        if self.mode == crate::editor::EditorMode::Arrangement {
            self.tracks.scroll.remeasure();
        }
        cx.notify();
    }

    pub(in crate::editor) fn request_vst3_automation_focus(
        &mut self,
        owner: Owner,
        device: DeviceId,
        parameter: u32,
        binding: hex_lattice_contract::ForeignProcessorBinding,
    ) {
        self.tracks.automation_view.devices.vst3_focus = Some((owner, device, parameter, binding));
    }

    /// Polls refresh values in place. Only an outstanding native editor touch
    /// can claim the preview when its controller metadata arrives.
    pub(in crate::editor) fn refresh_vst3_automation(
        &mut self,
        owner: Owner,
        device: DeviceId,
        row: &PluginParameterRow,
        binding: hex_lattice_contract::ForeignProcessorBinding,
        cx: &mut Context<Self>,
    ) {
        if self.tracks.automation_view.devices.vst3_focus == Some((owner, device, row.id, binding))
        {
            self.tracks.automation_view.devices.vst3_focus = None;
            self.remember_touched_vst3(owner, device, row, cx);
            return;
        }
        let Some(entry) = self.state.as_ref().and_then(|state| {
            Entry::vst3(&state.project, self.project_generation, owner, device, row)
        }) else {
            return;
        };
        let lanes = &mut self.tracks.automation_view.devices;
        for old in lanes
            .main
            .iter_mut()
            .chain(&mut lanes.extra)
            .chain(&mut lanes.known)
        {
            if old.target == entry.target {
                *old = entry.clone();
            }
        }
    }

    /// Install an accepted plugin commit into existing transient lane entries.
    /// It never adds or changes authored automation points.
    pub(in crate::editor) fn accept_touched_vst3_commit(
        &mut self,
        snapshot: hex_session::device_gesture::GestureSnapshot,
    ) -> bool {
        let hex_session::device_gesture::GestureTarget::PluginParameter { device, parameter } =
            snapshot.target
        else {
            return false;
        };
        if snapshot.key.generation != self.project_generation {
            return false;
        }
        let Some(value) = snapshot.plugin_value else {
            return false;
        };
        let Ok(base) = AutomationValue::new(value.normalized() as f32) else {
            return false;
        };
        let Some(project) = self.state.as_ref().map(|state| &state.project) else {
            return false;
        };
        let mut updated = false;
        for entry in self
            .tracks
            .automation_view
            .devices
            .main
            .iter_mut()
            .chain(self.tracks.automation_view.devices.extra.iter_mut())
            .chain(self.tracks.automation_view.devices.known.iter_mut())
        {
            if entry.target.generation == snapshot.key.generation
                && entry.target.device == device
                && entry.target.kind == (DeviceAutomationTarget::Vst3 { parameter })
                && entry
                    .target
                    .identity_current(project, self.project_generation)
                    .is_some()
            {
                entry.base = base.get();
                updated = true;
            }
        }
        updated
    }

    #[cfg(feature = "ui-test-support")]
    pub(in crate::editor) fn test_touched_vst3_lane(
        &self,
        owner: Owner,
        device: DeviceId,
        parameter: u32,
    ) -> bool {
        self.tracks.automation_view.devices.main.iter().any(|entry| {
            entry.target.owner == owner
                && entry.target.device == device
                && matches!(entry.target.kind, DeviceAutomationTarget::Vst3 { parameter: id } if id == parameter)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_lattice_contract::NativeDeviceState;
    use hex_project::{Command, Created, Editor};

    #[test]
    fn vst3_lane_keeps_the_actual_instrument_or_effect_class_and_raw_zero() {
        // Minimal current envelope from hex-plugin-state's documented fixed header.
        let mut payload = vec![0; 96];
        payload[..4].copy_from_slice(b"HXVS");
        payload[4] = 1;
        payload[8..24].fill(2);
        payload[24..88].fill(3);
        let state =
            NativeDeviceState::new(DeviceTypeId::from_static("hex.vst3"), 1, payload).unwrap();
        let row = PluginParameterRow {
            id: 0,
            name: "gain".into(),
            value: "0.5".into(),
            normalized: 0.5,
            default_normalized: 0.25,
            steps: 0,
            editable: true,
            automation_class: Some([2; 16]),
            page_first: 0,
            metadata_revision: 7,
            editor_sequence: 0,
        };
        for instrument in [false, true] {
            let mut model = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
            let Created::Track(track) = model
                .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                    name: "owner".into(),
                }))
                .unwrap()
            else {
                panic!("track")
            };
            let command = if instrument {
                Command::from(hex_project::DeviceCommand::InsertInstrument {
                    track,
                    state: state.clone(),
                })
            } else {
                Command::from(hex_project::DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state: state.clone(),
                })
            };
            let Created::Device(device) = model.execute(command).unwrap() else {
                panic!("device")
            };
            let entry = Entry::vst3(model.project(), 4, Owner::Track(track), device, &row).unwrap();
            assert_eq!(
                entry.target.kind,
                DeviceAutomationTarget::Vst3 { parameter: 0 }
            );
            assert_eq!(
                entry.target.class,
                if instrument {
                    NativeDeviceClass::Instrument
                } else {
                    NativeDeviceClass::Effect
                }
            );
            model
                .execute(Command::from(
                    hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                        device,
                        target: entry.target.kind,
                        points: vec![AutomationPoint {
                            beat: BeatTime::ZERO,
                            value: AutomationValue::new(0.5).unwrap(),
                            outgoing: AutomationInterpolation::Linear,
                        }],
                    },
                ))
                .unwrap();
            let mut reopened = Lanes::default();
            reopened.sync_authored(model.project(), 4);
            assert_eq!(
                reopened.extra.len(),
                1,
                "saved plug-in automation needs a row before a controller page arrives"
            );
            assert_eq!(reopened.extra[0].target, entry.target);
            assert!(entry.target.current(model.project(), 4).is_some());
            assert!(entry.target.current(model.project(), 5).is_none());
            let mut wrong = row.clone();
            wrong.automation_class = Some([8; 16]);
            assert!(Entry::vst3(model.project(), 4, Owner::Track(track), device, &wrong).is_none());
            wrong.automation_class = None;
            assert!(Entry::vst3(model.project(), 4, Owner::Track(track), device, &wrong).is_none());
            let mut displaced = entry.target;
            displaced.owner = Owner::Main;
            assert!(displaced.current(model.project(), 4).is_none());
            displaced = entry.target;
            displaced.class = if instrument {
                NativeDeviceClass::Effect
            } else {
                NativeDeviceClass::Instrument
            };
            assert!(displaced.current(model.project(), 4).is_none());
        }
    }
}
