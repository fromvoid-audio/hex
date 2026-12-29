//! Device, routing, automation, modulation and instrument-asset edit dispatch.
use super::{
    AutomationCommand, Command, Created, DeviceCommand, InstrumentAssetOwner,
    InstrumentLoadDestination, InstrumentLoadPlacement, RoutingCommand, TrackDeviceSlot,
};
use crate::{Invalid, Project, converted_frame_count};

impl Project {
    pub(super) fn apply_routing_command(
        &mut self,
        command: RoutingCommand,
    ) -> Result<Created, Invalid> {
        match command {
            RoutingCommand::SetRouting(edges) => self.adopt_routing(edges),
            RoutingCommand::SetAudioFeed {
                source,
                destination,
                gain,
            } => self.set_audio_feed(source, destination, gain),
            RoutingCommand::SetSidechain { device, source } => self.set_sidechain(device, source),
            RoutingCommand::SetDeviceOutputRoute {
                device,
                bus_index,
                destination,
            } => self.set_device_output_route(device, bus_index, destination),
            RoutingCommand::SetMidiSource {
                destination,
                source,
            } => self.set_midi_source(destination, source),
            RoutingCommand::AssignTrackAudioInput {
                destination,
                source,
            } => self.assign_track_audio_input(destination, source),
            RoutingCommand::SetTrackOutput { track, destination } => {
                self.set_track_output(track, destination)
            }
            RoutingCommand::SetTrackInputMonitoring { track, mode } => {
                self.set_track_input_monitoring(track, mode)
            }
            RoutingCommand::SetReturnFeed {
                source,
                destination,
                gain,
            } => self.set_return_feed(source, destination, gain),
        }
    }

    pub(super) fn apply_automation_command(
        &mut self,
        command: AutomationCommand,
    ) -> Result<Created, Invalid> {
        match command {
            AutomationCommand::WithLockedAutomation(inner) => {
                self.apply_with_locked_automation(*inner)
            }
            AutomationCommand::SpliceGainTouchBatch {
                track,
                expected_epoch,
                spans,
            } => {
                let lane = self.gain_lane_after_take(track, expected_epoch, spans)?;
                self.track_mut(track)?.gain_lane = lane;
                Ok(Created::None)
            }
            AutomationCommand::SpliceGainTouch {
                track,
                expected_epoch,
                span,
            } => {
                let owner = self.track(track).ok_or(Invalid("track no longer exists"))?;
                if span.context.sample_rate != self.sample_rate {
                    return Err(Invalid("gain touch sample rate differs from project"));
                }
                let available = self.available_gain_units(track)?;
                let proposed =
                    owner
                        .gain_lane
                        .with_touch_budget(expected_epoch, span, available)?;
                self.track_mut(track)?.gain_lane = proposed;
                Ok(Created::None)
            }
            AutomationCommand::ReplaceTrackGainEnvelope { track, points } => {
                self.replace_gain_envelope(track, points)
            }
            AutomationCommand::UpsertTrackGainPoint { track, point } => {
                self.upsert_gain_point(track, point)
            }
            AutomationCommand::MoveTrackGainPoint { track, from, to } => {
                self.move_gain_point(track, from, to)
            }
            AutomationCommand::RemoveTrackGainPoint { track, beat } => {
                self.remove_gain_point(track, beat)
            }
            AutomationCommand::ClearTrackGainEnvelope { track } => {
                let lane = &mut self.track_mut(track)?.gain_lane;
                lane.base.clear();
                lane.spans.clear();
                Ok(Created::None)
            }
            AutomationCommand::SetTrackMixerAutomation {
                track,
                target,
                points,
            } => self.set_track_mixer_automation(track, target, points),
            AutomationCommand::SetDeviceAutomationReadSelection {
                device,
                target,
                selection,
            } => self.set_device_automation_read_selection(device, target, selection),
            AutomationCommand::ReenableDeviceAutomation => self.reenable_device_automation(),
            AutomationCommand::SetAutomationMode { owner, mode } => {
                self.set_automation_mode(owner, mode)
            }
            AutomationCommand::SetAutomationModes { changes } => {
                self.set_automation_modes(&changes)
            }
            AutomationCommand::SpliceDeviceAutomationTouch {
                device,
                target,
                vst3_class,
                spans,
            } => self.splice_device_automation_touch(device, target, vst3_class, spans),
            AutomationCommand::SpliceVst3AutomationTouchGroup {
                device,
                class,
                lanes,
            } => self.splice_vst3_automation_touch_group(device, class, lanes),
            AutomationCommand::ReplaceDeviceAutomationTarget {
                device,
                target,
                points,
            } => self.replace_device_automation_target(device, target, points),
            AutomationCommand::ReplaceGroupDeviceAutomation {
                track,
                device,
                target,
                points,
            } => self.replace_group_device_automation(track, device, target, points),
            AutomationCommand::ReplaceDeviceAutomation {
                device,
                parameter,
                points,
            } => self.replace_device_automation(device, parameter, points),
        }
    }

    pub(super) fn apply_device_command(
        &mut self,
        command: DeviceCommand,
    ) -> Result<Created, Invalid> {
        match command {
            DeviceCommand::RecallTrackSound { track, slot, only } => {
                self.recall_track_sound(track, slot, only)
            }
            DeviceCommand::CaptureTrackSound {
                track,
                slot,
                overwrite,
            } => self.capture_track_sound(track, slot, overwrite),
            #[cfg(any(test, feature = "linked-source-fixtures"))]
            DeviceCommand::LinkedSource(edit) => crate::native_sources::apply(self, edit),
            main_cmd @ (DeviceCommand::InsertMainDevice { .. }
            | DeviceCommand::ReplaceMainDevice { .. }
            | DeviceCommand::MoveMainDevice { .. }) => crate::main_devices::apply(self, main_cmd),
            return_cmd @ (DeviceCommand::InsertReturnDevice { .. }
            | DeviceCommand::ReplaceReturnDevice { .. }
            | DeviceCommand::MoveReturnDevice { .. }) => {
                crate::returns::apply_device(self, return_cmd)
            }
            chain_cmd @ (DeviceCommand::InsertDevice { .. }
            | DeviceCommand::ReplaceTrackDevice { .. }
            | DeviceCommand::InsertMidiProcessor { .. }
            | DeviceCommand::RemoveMidiProcessor { .. }
            | DeviceCommand::ReplaceTrackMidiProcessor { .. }
            | DeviceCommand::InsertInstrument { .. }
            | DeviceCommand::RemoveInstrument { .. }
            | DeviceCommand::ReplaceTrackInstrument { .. }
            | DeviceCommand::RemoveDevice(_)
            | DeviceCommand::MoveDevice { .. }
            | DeviceCommand::MoveTrackDevice { .. }
            | DeviceCommand::MoveTrackDevices { .. }
            | DeviceCommand::ReorderDevices { .. }
            | DeviceCommand::InsertDeviceInSection { .. }
            | DeviceCommand::ReorderDevicesInSection { .. }
            | DeviceCommand::MoveNativeSourceDevice { .. }
            | DeviceCommand::GroupDevices { .. }
            | DeviceCommand::ReparentDevice { .. }
            | DeviceCommand::InsertNestedDevice { .. }
            | DeviceCommand::ReplaceDeviceState { .. }
            | DeviceCommand::ReplaceDeviceStateWithIdentityReservation { .. }
            | DeviceCommand::SetDeviceBypass { .. }
            | DeviceCommand::SetDevicesBypass { .. }
            | DeviceCommand::ToggleDeviceBypass { .. }
            | DeviceCommand::CompareDevice { .. }
            | DeviceCommand::ReplaceDeviceComparison { .. }) => {
                crate::device::apply(self, chain_cmd)
            }
            DeviceCommand::LoadInstrument {
                track,
                replacing,
                state,
                device_name,
            } => crate::track_name::load_instrument(self, track, replacing, state, device_name),
            DeviceCommand::ManualDeviceEdit {
                device,
                state,
                targets,
            } => self.manual_device_edit(device, state, targets),
            DeviceCommand::ReplaceDeviceModulation { device, modulation } => {
                self.replace_device_modulation(device, modulation)
            }
            DeviceCommand::InitializeDevice(initialization) => initialization.apply(self),
            DeviceCommand::ImportDeviceAsset {
                path,
                sample_rate,
                frames,
            } => {
                let playback = converted_frame_count(frames, sample_rate, self.sample_rate)?;
                let conversion = crate::import_conversion_version(sample_rate, self.sample_rate);
                self.add_prepared_asset(path, sample_rate, frames, playback, conversion)
                    .map(Created::Asset)
            }
            DeviceCommand::ImportDeviceAssetIntoNewInstrument {
                destination,
                path,
                sample_rate,
                frames,
                state,
                source_slot,
            } => {
                if !state.asset_references().is_empty() {
                    return Err(Invalid("device source template is already bound"));
                }
                if let InstrumentLoadDestination::Track { track, placement } = destination {
                    let target = self
                        .track(track)
                        .ok_or(Invalid("instrument track no longer exists"))?;
                    let replacing = placement.replacement();
                    let own = self.own_instrument(track).map(crate::Device::id);
                    if own != replacing || (replacing.is_some() && !target.receives_source_audio())
                    {
                        return Err(Invalid(
                            "device source import target changed or is ineligible",
                        ));
                    }
                }
                let playback = converted_frame_count(frames, sample_rate, self.sample_rate)?;
                let conversion = crate::import_conversion_version(sample_rate, self.sample_rate);
                let asset =
                    self.add_prepared_asset(path, sample_rate, frames, playback, conversion)?;
                let state = state
                    .with_asset_references(vec![hex_lattice_contract::DeviceAssetReference {
                        slot: source_slot,
                        asset: hex_lattice_contract::DeviceAssetKey::new(asset.value())
                            .map_err(|_| Invalid("invalid device source id"))?,
                    }])
                    .map_err(|_| Invalid("invalid device source binding"))?;
                // Asset, instrument and any new track belong to one private candidate.
                let insert_sampler = |before_track, state| {
                    Command::from(crate::TrackCommand::InsertDefaultTrackWithDevice {
                        before_track,
                        slot: TrackDeviceSlot::Instrument,
                        state,
                        device_name: "sampler".into(),
                    })
                };
                let (track, placement) = match destination {
                    InstrumentLoadDestination::DrumPad {
                        rack,
                        receive_note,
                        play_note,
                        name,
                    } => {
                        self.insert_drum_pad(rack, receive_note, play_note, name, state)?;
                        return Ok(Created::Asset(asset));
                    }
                    InstrumentLoadDestination::Track { track, placement } => (track, placement),
                    InstrumentLoadDestination::NewTrack { before_track } => {
                        self.apply(insert_sampler(before_track, state))?;
                        return Ok(Created::Asset(asset));
                    }
                    InstrumentLoadDestination::PatternTrack {
                        start,
                        length,
                        notes,
                    } => {
                        if notes.is_empty() || notes.len() > 128 {
                            return Err(Invalid("sampler needs between 1 and 128 triggers"));
                        }
                        let Created::Track(track) = self.apply(insert_sampler(None, state))? else {
                            return Err(Invalid("missing sampler track"));
                        };
                        self.apply(Command::from(crate::MidiCommand::PlaceMidiClipWithNotes {
                            track,
                            start,
                            length,
                            notes,
                        }))?;
                        return Ok(Created::Asset(asset));
                    }
                };
                let replacing = placement.replacement();
                if replacing.is_some() {
                    self.apply(Command::from(DeviceCommand::LoadInstrument {
                        track,
                        replacing,
                        state,
                        device_name: "sampler".into(),
                    }))?;
                } else {
                    let created = self.apply(Command::from(DeviceCommand::InsertInstrument {
                        track,
                        state,
                    }))?;
                    if placement == InstrumentLoadPlacement::Append {
                        let Created::Device(device) = created else {
                            return Err(Invalid("imported instrument identity is unavailable"));
                        };
                        self.apply(Command::from(DeviceCommand::MoveTrackDevice {
                            device,
                            track,
                            before: None,
                        }))?;
                    }
                }
                Ok(Created::Asset(asset))
            }
            DeviceCommand::ImportDeviceAssetReplacingInstrument {
                owner,
                device,
                expected_state,
                path,
                sample_rate,
                frames,
                state,
                source_slot,
            } => {
                let instrument = match owner {
                    InstrumentAssetOwner::Track(track) => {
                        self.track(track).and_then(|track| track.instrument())
                    }
                    InstrumentAssetOwner::Source(source) => {
                        if self
                            .tracks()
                            .iter()
                            .any(|track| track.source_id() == Some(source))
                        {
                            return Err(Invalid("instrument source is already assigned"));
                        }
                        self.native_source(source).map(|source| source.instrument())
                    }
                };
                let target = instrument
                    .filter(|target| target.id() == device && target.state() == &expected_state)
                    .ok_or(Invalid("instrument source replacement target changed"))?;
                if state.type_id() != target.state().type_id()
                    || state.input_gain_millidb() != expected_state.input_gain_millidb()
                    || state.output_gain_millidb() != expected_state.output_gain_millidb()
                    || state.asset_references() != expected_state.asset_references()
                    || (!state.asset_references().is_empty()
                        && state
                            .asset_references()
                            .iter()
                            .filter(|r| r.slot == source_slot)
                            .count()
                            != 1)
                {
                    return Err(Invalid(
                        "instrument replacement must preserve provider and host metadata",
                    ));
                }
                let playback = converted_frame_count(frames, sample_rate, self.sample_rate)?;
                let conversion = crate::import_conversion_version(sample_rate, self.sample_rate);
                let asset =
                    self.add_prepared_asset(path, sample_rate, frames, playback, conversion)?;
                let key = hex_lattice_contract::DeviceAssetKey::new(asset.value())
                    .map_err(|_| Invalid("invalid device source id"))?;
                let references = if state.asset_references().is_empty() {
                    vec![hex_lattice_contract::DeviceAssetReference {
                        slot: source_slot,
                        asset: key,
                    }]
                } else {
                    state
                        .asset_references()
                        .iter()
                        .map(|reference| hex_lattice_contract::DeviceAssetReference {
                            slot: reference.slot,
                            asset: if reference.slot == source_slot {
                                key
                            } else {
                                reference.asset
                            },
                        })
                        .collect()
                };
                let state = state
                    .with_asset_references(references)
                    .map_err(|_| Invalid("invalid device source binding"))?;
                self.apply(Command::from(DeviceCommand::ReplaceDeviceState {
                    device,
                    state,
                }))?;
                Ok(Created::Asset(asset))
            }
            DeviceCommand::ImportDeviceAssetForDeviceState {
                device,
                expected_state,
                path,
                sample_rate,
                frames,
                expected_asset,
                next_state,
            } => {
                let target = self
                    .device(device)
                    .filter(|entry| entry.state() == &expected_state)
                    .ok_or(Invalid(
                        "device changed; retry the edit from its current state",
                    ))?;
                if next_state.type_id() != target.state().type_id()
                    || next_state.input_gain_millidb() != expected_state.input_gain_millidb()
                    || next_state.output_gain_millidb() != expected_state.output_gain_millidb()
                {
                    return Err(Invalid(
                        "device replacement must preserve provider and host metadata",
                    ));
                }
                let playback = converted_frame_count(frames, sample_rate, self.sample_rate)?;
                let conversion = crate::import_conversion_version(sample_rate, self.sample_rate);
                let asset =
                    self.add_prepared_asset(path, sample_rate, frames, playback, conversion)?;
                if asset != expected_asset {
                    return Err(Invalid("imported asset identity drifted"));
                }
                if !next_state
                    .asset_references()
                    .iter()
                    .any(|reference| reference.asset.value() == asset.value())
                {
                    return Err(Invalid(
                        "updated device state must reference the imported asset",
                    ));
                }
                self.apply(Command::from(DeviceCommand::ReplaceDeviceState {
                    device,
                    state: next_state,
                }))?;
                Ok(Created::Asset(asset))
            }
            DeviceCommand::RemoveDevices { owner, selected } => {
                crate::device_clipboard::remove(self, owner, &selected)
            }
            DeviceCommand::PasteDevices {
                clipboard,
                owner,
                before,
            } => crate::device_clipboard::paste(self, &clipboard, owner, before),
            DeviceCommand::PasteDevicesInSection {
                clipboard,
                owner,
                section,
                before,
            } => {
                crate::device_clipboard::paste_in_section(self, &clipboard, owner, section, before)
            }
        }
    }
}
