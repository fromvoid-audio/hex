//! Hosted plug-in effect preparation queries, topology checks, and offline bounce contract.
use super::*;

impl<'a> ResidentEffectPreparation<'a> {
    fn sole_played_main(&self) -> Option<&'a hex_project::Device> {
        let [device] = self.project.main_devices() else {
            return None;
        };
        if !is_plugin_effect(device)
            || !device.playback_automation().is_empty()
            || !device.modulation().sources().is_empty()
            || !device.modulation().routes().is_empty()
        {
            return None;
        }
        let mut played = playback_plugin_devices(self.project);
        let (destination, actual) = played.next()?;
        (played.next().is_none()
            && destination.owner() == hex_engine::ProcessorChainOwner::Main
            && actual.id() == device.id())
        .then_some(device)
    }

    /// One saved Off Main on a playback route, without automation or modulation.
    /// This declaration grants no worker, endpoint or applied-source authority.
    pub fn powered_off_main(&self) -> Option<(u64, &'a NativeDeviceState)> {
        let device = self.sole_played_main().filter(|device| device.bypassed())?;
        Some((device.id().value(), device.state()))
    }

    /// The sole hosted Return authored Off on a playback route. This
    /// declaration grants no preparation or installation authority.
    pub fn powered_off_return(
        &self,
    ) -> Option<(hex_engine::ProcessorChainOwner, u64, &'a NativeDeviceState)> {
        let (owner, device) = sole_hosted_return(self.project)?;
        device
            .bypassed()
            .then_some((owner, device.id().value(), device.state()))
    }

    /// Only a staged running PowerDevice may replace the exact On source by Off.
    pub fn running_power_off(&self) -> Option<ResidentRunningPowerOff> {
        let intent = self.running_power_off?;
        let device = match intent.owner {
            hex_engine::ProcessorChainOwner::Main => self.sole_played_main()?,
            hex_engine::ProcessorChainOwner::Return(_) => {
                let (owner, device) = sole_hosted_return(self.project)?;
                if owner != intent.owner {
                    return None;
                }
                device
            }
            _ => return None,
        };
        (self.preparing_edit
            && device.bypassed()
            && device.id().value() == intent.device
            && intent.source.context.project_generation == self.context.project_generation
            && intent.source.context.editor_revision.checked_add(1)
                == Some(self.context.editor_revision))
        .then_some(intent)
    }

    /// Only the explicit power command can prepare a fresh On worker.
    /// Generic history/moves and changed owner, bypass or context cannot use it.
    pub fn power_on(&self) -> Option<ResidentPowerOn> {
        let intent = self.power_on?;
        let device = match intent.owner() {
            hex_engine::ProcessorChainOwner::Main => self.sole_played_main()?,
            hex_engine::ProcessorChainOwner::Return(_) => {
                let (owner, device) = sole_hosted_return(self.project)?;
                if owner != intent.owner() {
                    return None;
                }
                device
            }
            _ => return None,
        };
        let source = intent.source_context();
        (self.preparing_edit
            && !device.bypassed()
            && device.id().value() == intent.device
            && source.project_generation == self.context.project_generation
            && source.editor_revision.checked_add(1) == Some(self.context.editor_revision))
        .then_some(intent)
    }

    pub fn hosted_instrument_move(&self) -> Option<&ResidentHostedInstrumentMove> {
        match self.hosted_move.as_ref()? {
            ResidentHostedMove::Instrument(route) => Some(route),
            ResidentHostedMove::TrackEffect(_)
            | ResidentHostedMove::Reorder(_)
            | ResidentHostedMove::ShiftAfterRemoval { .. } => None,
        }
    }

    pub fn hosted_track_effect_move(&self) -> Option<&ResidentHostedTrackEffectMove> {
        match self.hosted_move.as_ref()? {
            ResidentHostedMove::Instrument(_)
            | ResidentHostedMove::Reorder(_)
            | ResidentHostedMove::ShiftAfterRemoval { .. } => None,
            ResidentHostedMove::TrackEffect(route) => Some(route),
        }
    }

    pub fn hosted_track_effect_reorder(&self) -> Option<&ResidentHostedTrackEffectReorder> {
        match self.hosted_move.as_ref()? {
            ResidentHostedMove::Reorder(route) => Some(route),
            ResidentHostedMove::Instrument(_)
            | ResidentHostedMove::TrackEffect(_)
            | ResidentHostedMove::ShiftAfterRemoval { .. } => None,
        }
    }

    pub fn reload_plugin_device(&self) -> Option<u64> {
        self.preparing_edit.then_some(self.reload_plugin_device?)
    }

    pub fn sample_rate(&self) -> u32 {
        self.project.sample_rate()
    }

    pub fn context(&self) -> hex_engine::AudioSourceContext {
        self.context
    }

    /// Read-only cancellation for this sample import's synchronous compiler borrow.
    /// The borrow ends before commit and grants no native source replacement.
    pub fn import_cancellation(&self) -> Option<&RequestCancellation> {
        self.import_cancellation
    }

    /// Only the canonical Editor's prepared transition enables native source
    /// changes. Preview, seek and document-restoration queries cannot do so.
    pub fn preparing_edit(&self) -> bool {
        self.preparing_edit
    }

    /// Only the unchanged canonical fresh-output continuation sets this bit.
    /// Ordinary edits and transient audition requests cannot consume its sources.
    pub fn restoring_plugin_state(&self) -> bool {
        self.restoring_plugin_state
    }

    /// Canonical bypass state of a plug-in on a playback route. An unbound
    /// instrument can retain authored state without having a playback worker.
    /// This observation does not admit a native source.
    pub fn plugin_device_bypassed(&self, id: u64) -> Option<bool> {
        playback_plugin_devices(self.project)
            .map(|(_, device)| device)
            .find(|device| device.id().value() == id)
            .map(|device| device.bypassed())
    }

    /// Whether the saved document needs the fixed-quantum plugin output profile.
    pub fn requires_plugin_profile(&self) -> bool {
        requires_plugin_profile(self.project)
    }

    /// Borrow all saved raw targets, including lanes currently set to Base. The
    /// native source owner still validates the class and exact SDK capabilities.
    pub fn authored_plugin_targets(
        &self,
        device: u64,
    ) -> impl Iterator<Item = (u32, Option<[u8; 16]>)> + '_ {
        self.project
            .automation_devices()
            .find(|candidate| candidate.id().value() == device && is_plugin_effect(candidate))
            .into_iter()
            .flat_map(|device| device.playback_automation().iter())
            .filter_map(|lane| match lane.target {
                hex_lattice_contract::DeviceAutomationTarget::Vst3 { parameter } => {
                    Some((parameter, lane.vst3_class))
                }
                _ => None,
            })
    }

    /// Canonical raw target for this effect's requested dense reservation.
    /// The host independently validates the actual original source metadata.
    pub fn modulated_plugin_target(&self, device: u64) -> Result<Option<(u32, [u8; 16])>, String> {
        let Some(candidate) = self
            .project
            .automation_devices()
            .find(|candidate| candidate.id().value() == device && is_plugin_effect(candidate))
        else {
            return Ok(None);
        };
        let selected = hex_engine::project_vst3_modulation_target(candidate)
            .map_err(|error| error.to_string())?;
        if selected.is_some()
            && !self
                .project
                .device_location(candidate.id())
                .is_some_and(|location| {
                    location.class == hex_project::DeviceUnitClass::Effect
                        && !matches!(location.owner, hex_project::DeviceOwner::Source(_))
                })
        {
            return Err("vst3 modulation requires a track, return or main effect".into());
        }
        Ok(selected)
    }

    /// Whether the tempo map and loop-wrap origin budget keep the existing
    /// native worker epoch eligible for authored automation lane edits on
    /// `device` (without changing processor state or dense modulation).
    pub fn preserves_authored_plugin_timing(
        &self,
        previous: &Self,
        device: u64,
        quantum_frames: Option<u16>,
    ) -> bool {
        let mut current = authored_plugin_lanes(self.project, device).peekable();
        let mut old = authored_plugin_lanes(previous.project, device).peekable();
        if current.peek().is_none() && old.peek().is_none() {
            return true;
        }
        let next_loop = self.project.loop_region();
        let previous_loop = previous.project.loop_region();
        let same_loop_budget = next_loop == previous_loop || {
            let instrument = self
                .project
                .native_sources()
                .iter()
                .any(|source| source.instrument().id().value() == device);
            if instrument {
                quantum_frames.is_some_and(|frames| {
                    hex_engine::foreign_automation::QuantumProfile::keeps_instrument_epoch(
                        frames,
                        previous_loop,
                        next_loop,
                    )
                })
            } else {
                hex_engine::foreign_automation::QuantumProfile::keeps_effect_epoch(
                    quantum_frames,
                    previous_loop,
                    next_loop,
                )
            }
        };
        self.project.tempo_map() == previous.project.tempo_map() && same_loop_budget
    }

    /// Whether the authored program can stay on its original native worker.
    /// Effect loop activation and deactivation use the prepared origin budget
    /// for delayed audio and partial worker quanta. Instruments also need to
    /// preserve their transport and MIDI gate continuity.
    pub fn same_authored_plugin_program(
        &self,
        previous: &Self,
        device: u64,
        quantum_frames: Option<u16>,
    ) -> bool {
        self.preserves_authored_plugin_timing(previous, device, quantum_frames)
            && authored_plugin_lanes(self.project, device)
                .eq(authored_plugin_lanes(previous.project, device))
    }

    /// A pure recompile of an authored effect's time coordinates can
    /// retain the original processor. Runtime admission still proves the
    /// compatible graph and exact delayed-clock history at the stopped/live cut.
    pub fn retimes_existing_authored_effect(&self, previous: &Self, device: u64) -> bool {
        let mut current = authored_plugin_lanes(self.project, device).peekable();
        !self
            .project
            .tempo_map()
            .proves_same_clock(previous.project.tempo_map())
            && current.peek().is_some()
            && current.eq(authored_plugin_lanes(previous.project, device))
    }

    /// Whether a change before this effect requires a fresh worker. A staged
    /// native removal can retain the old binding only at the same input clock,
    /// with the same instrument and all other preceding stages in order.
    pub fn upstream_chain_topology_changed(
        &self,
        previous: &Self,
        destination: PluginEffectDestination,
        device: u64,
    ) -> bool {
        match destination {
            PluginEffectDestination::Instrument(_)
            | PluginEffectDestination::ReplaceInstrument { .. }
            | PluginEffectDestination::NewDrumPad { .. }
            | PluginEffectDestination::NewTrack { .. } => false,
            PluginEffectDestination::Track(track_id)
            | PluginEffectDestination::TrackOut(track_id)
            | PluginEffectDestination::ReplaceTrackEffect {
                track: track_id, ..
            } => {
                let (Some(current), Some(old)) = (
                    self.project.track(track_id),
                    previous.project.track(track_id),
                ) else {
                    return false;
                };
                let (Some(current_prefix), Some(old_prefix)) = (
                    upstream_effect_ids(current.devices(), device),
                    upstream_effect_ids(old.devices(), device),
                ) else {
                    return false;
                };
                let current_instrument = current
                    .instrument()
                    .filter(|_| current.receives_source_audio())
                    .map(hex_project::Device::id);
                let old_instrument = old
                    .instrument()
                    .filter(|_| old.receives_source_audio())
                    .map(hex_project::Device::id);
                let skip = match self.hosted_move {
                    Some(ResidentHostedMove::ShiftAfterRemoval {
                        track,
                        removed,
                        predecessor,
                    }) if track == track_id
                        && predecessor == previous.context
                        && self.project.device(removed).is_none() =>
                    {
                        Some(removed)
                    }
                    _ => None,
                };
                current_instrument != old_instrument
                    || current_prefix.ne(old_prefix.filter(|&id| Some(id) != skip))
            }
            PluginEffectDestination::Return(return_id)
            | PluginEffectDestination::ReturnOut(return_id)
            | PluginEffectDestination::ReplaceReturnEffect {
                return_track: return_id,
                ..
            } => {
                let (Some(current), Some(old)) = (
                    self.project
                        .return_tracks()
                        .iter()
                        .find(|bus| bus.id() == return_id),
                    previous
                        .project
                        .return_tracks()
                        .iter()
                        .find(|bus| bus.id() == return_id),
                ) else {
                    return false;
                };
                let (Some(current_prefix), Some(old_prefix)) = (
                    upstream_effect_ids(current.devices(), device),
                    upstream_effect_ids(old.devices(), device),
                ) else {
                    return false;
                };
                current_prefix.ne(old_prefix)
            }
            PluginEffectDestination::Main
            | PluginEffectDestination::MainOut
            | PluginEffectDestination::ReplaceMainEffect { .. } => {
                let (Some(current_prefix), Some(old_prefix)) = (
                    upstream_effect_ids(self.project.main_devices(), device),
                    upstream_effect_ids(previous.project.main_devices(), device),
                ) else {
                    return false;
                };
                current_prefix.ne(old_prefix)
            }
        }
    }

    pub fn visit_plugin_devices(
        &self,
        mut visit: impl FnMut(PluginEffectDestination, u64, &'a NativeDeviceState) -> Result<(), String>,
    ) -> Result<(), String> {
        for (destination, device) in playback_plugin_devices(self.project) {
            visit(destination, device.id().value(), device.state())?;
        }
        Ok(())
    }

    pub fn is_track_frozen(&self, track: hex_project::TrackId) -> bool {
        self.project
            .track(track)
            .is_some_and(hex_project::Track::is_frozen)
    }
}

fn upstream_effect_ids(
    devices: &[hex_project::Device],
    device: u64,
) -> Option<impl Iterator<Item = hex_project::DeviceId> + '_> {
    let position = devices
        .iter()
        .position(|candidate| candidate.id().value() == device)?;
    Some(devices[..position].iter().map(hex_project::Device::id))
}

/// One private native bounce owner. It supplies exact compile facts before
/// rendering and is dropped before Session adopts any of the output media.
pub trait OfflineBounceSource: hex_export::ForeignBounceRenderer + Send {
    fn retained_data_bytes(&self) -> usize;
    /// Finalize this private source against the one compiled graph before any
    /// render or publication. Failure aborts the export/bounce without adoption.
    fn finalize_on_control(
        &mut self,
        revision: &hex_engine::PreparedRevision,
        control: &hex_export::ExportControl,
    ) -> Result<(), String>;
    fn prepare(
        &self,
        compile: &mut dyn FnMut(
            &hex_engine::AudioCandidateEffects<'_, '_>,
        )
            -> Result<hex_engine::PreparedRevision, hex_engine::Invalid>,
    ) -> Result<hex_engine::PreparedRevision, String>;
}

fn authored_plugin_lanes(
    project: &Project,
    device: u64,
) -> impl Iterator<Item = &hex_project::DeviceAutomation> {
    project
        .automation_devices()
        .find(|candidate| candidate.id().value() == device && is_plugin_effect(candidate))
        .into_iter()
        .flat_map(hex_project::Device::reading_automation)
        .filter(|lane| {
            matches!(
                lane.target,
                hex_lattice_contract::DeviceAutomationTarget::Vst3 { .. }
            )
        })
}

fn is_plugin_effect(device: &hex_project::Device) -> bool {
    matches!(
        device.state().type_id(),
        hex_lattice_contract::VST3_DEVICE_TYPE_ID | hex_lattice_contract::CLAP_DEVICE_TYPE_ID
    )
}

pub(in crate::service) fn sole_hosted_return(
    project: &Project,
) -> Option<(hex_engine::ProcessorChainOwner, &hex_project::Device)> {
    let [bus] = project.return_tracks() else {
        return None;
    };
    let [device] = bus.devices() else { return None };
    let mut played = playback_plugin_devices(project);
    let (destination, actual) = played.next()?;
    let owner = hex_engine::ProcessorChainOwner::Return(bus.id().value());
    (destination.owner() == owner
        && actual.id() == device.id()
        && played.next().is_none()
        && device.playback_automation().is_empty()
        && device.modulation().sources().is_empty()
        && device.modulation().routes().is_empty())
    .then_some((owner, device))
}

fn playback_plugin_devices(
    project: &Project,
) -> impl Iterator<Item = (PluginEffectDestination, &hex_project::Device)> {
    project
        .tracks()
        .iter()
        .flat_map(|track| {
            track
                .instrument()
                .filter(|_| track.receives_source_audio())
                .map(|device| (PluginEffectDestination::Instrument(track.id()), device))
                .into_iter()
                .chain(
                    track
                        .devices()
                        .iter()
                        .map(|device| (PluginEffectDestination::Track(track.id()), device)),
                )
        })
        .chain(project.return_tracks().iter().flat_map(|bus| {
            bus.devices()
                .iter()
                .map(|device| (PluginEffectDestination::Return(bus.id()), device))
        }))
        .chain(
            project
                .main_devices()
                .iter()
                .map(|device| (PluginEffectDestination::Main, device)),
        )
        .filter(|(_, device)| is_plugin_effect(device))
}

pub(in crate::service) fn requires_plugin_profile(project: &Project) -> bool {
    playback_plugin_devices(project).next().is_some()
}
