//! Authored device-local modules and routes, independent of playback state.
//!
//! Module payloads use the existing versioned native-state envelope. The source
//! registry validates their algorithms, outputs and parameter capabilities during
//! prepare-before-commit; this owner validates identity, finite routing values,
//! aggregate bounds and an acyclic enabled source-dependency graph. Effective
//! values and oscillator phase never enter a project snapshot or history edge.
//! New source and route IDs reserve one contiguous range from the project cursor;
//! history never rewinds it. An existing slot keeps its source type. Copies
//! retain local IDs under a fresh DeviceId.
use crate::{Created, DeviceId, ElementColor, Invalid, Project, ReturnId, TrackId};
use hex_lattice_contract::{DeviceAutomationTarget, DeviceTypeId, NativeDeviceState, ParameterId};
pub use hex_lattice_contract::{ModulationOutputId, ModulationSourceId};

pub const MAX_MODULATORS_PER_DEVICE: usize = 32;
pub const MAX_MODULATION_ROUTES_PER_DEVICE: usize = 256;
pub const MAX_PROJECT_MODULATORS: usize = 1_024;
pub const MAX_PROJECT_MODULATION_ROUTES: usize = 8_192;
pub const MAX_PROJECT_MODULATOR_STATE_BYTES: usize = 8 * 1024 * 1024;

/// Stable route identity scoped by the owning device, independent of order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModulationRouteId(u64);
impl ModulationRouteId {
    pub fn new(value: u64) -> Result<Self, Invalid> {
        if value == 0 {
            return Err(Invalid("modulation route identity must be nonzero"));
        }
        Ok(Self(value))
    }
    pub fn value(self) -> u64 {
        self.0
    }
}

/// A finite signed normalized offset. Negative amounts reverse modulation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModulationAmount {
    bits: u32,
    fixed_db: bool,
}
impl ModulationAmount {
    pub fn new(value: f32) -> Result<Self, Invalid> {
        if !value.is_finite() || !(-1.0..=1.0).contains(&value) {
            return Err(Invalid("modulation amount must be finite and within -1..1"));
        }
        Ok(Self {
            bits: if value == 0.0 { 0 } else { value.to_bits() },
            fixed_db: false,
        })
    }

    /// Keep a signed reach in the host gain span when the amplitude base changes.
    pub fn gain_depth(value: f32) -> Result<Self, Invalid> {
        Ok(Self {
            fixed_db: true,
            ..Self::new(value)?
        })
    }
    pub fn is_gain_depth(self) -> bool {
        self.fixed_db
    }
    pub fn get(self) -> f32 {
        f32::from_bits(self.bits)
    }
}

/// Input range maps a source's -1..1 output linearly onto these endpoints.
/// Signed amount is applied afterwards, followed by the host's final clamp.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModulationRange {
    pub start: ModulationAmount,
    pub end: ModulationAmount,
}
impl Default for ModulationRange {
    fn default() -> Self {
        Self {
            start: ModulationAmount {
                bits: (-1.0_f32).to_bits(),
                fixed_db: false,
            },
            end: ModulationAmount {
                bits: 1.0_f32.to_bits(),
                fixed_db: false,
            },
        }
    }
}

/// Independent output level for every route from one source. Older slots use unity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModulationScale(u32);
impl ModulationScale {
    pub fn new(scale: f32) -> Result<Self, Invalid> {
        if !(0.0..=1.0).contains(&scale) {
            return Err(Invalid("modulator scale must be finite and within 0..1"));
        }
        Ok(Self(scale.max(0.).to_bits()))
    }

    pub fn get(self) -> f32 {
        f32::from_bits(self.0)
    }
}
impl Default for ModulationScale {
    fn default() -> Self {
        Self(1.0_f32.to_bits())
    }
}

/// A slot in its owning device’s authored bank. Routes follow the stable ID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Modulator {
    /// A separately routed track signal for this Audio Rate slot, or the local effect input.
    pub input_track: Option<TrackId>,
    pub scale: ModulationScale,
    pub id: ModulationSourceId,
    pub color: ElementColor,
    pub enabled: bool,
    pub state: NativeDeviceState,
}

impl Modulator {
    pub fn input_track_from_raw(id: u64) -> Result<TrackId, Invalid> {
        if id == 0 {
            return Err(Invalid("modulation input track identity is invalid"));
        }
        Ok(TrackId(id))
    }
}

/// A post-fader signal used only for control, independently of processor sidechains.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AudioModulationInput {
    pub device: DeviceId,
    pub source: ModulationSourceId,
    pub track: TrackId,
}

/// DAW-wide mixer parameter target for a device modulation route.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MixerModulationTarget {
    TrackGain(TrackId),
    TrackPan(TrackId),
    TrackSend {
        track: TrackId,
        return_track: ReturnId,
    },
    ReturnGain(ReturnId),
    ReturnPan(ReturnId),
    MainGain,
}

impl MixerModulationTarget {
    pub fn track_gain_from_raw(track: u64) -> Result<Self, Invalid> {
        if track == 0 {
            return Err(Invalid("track identity must be nonzero"));
        }
        Ok(Self::TrackGain(TrackId(track)))
    }
    pub fn track_pan_from_raw(track: u64) -> Result<Self, Invalid> {
        if track == 0 {
            return Err(Invalid("track identity must be nonzero"));
        }
        Ok(Self::TrackPan(TrackId(track)))
    }
    pub fn track_send_from_raw(track: u64, return_track: u64) -> Result<Self, Invalid> {
        if track == 0 || return_track == 0 {
            return Err(Invalid("track and return identities must be nonzero"));
        }
        Ok(Self::TrackSend {
            track: TrackId(track),
            return_track: ReturnId(return_track),
        })
    }
    pub fn return_gain_from_raw(return_track: u64) -> Result<Self, Invalid> {
        if return_track == 0 {
            return Err(Invalid("return identity must be nonzero"));
        }
        Ok(Self::ReturnGain(ReturnId(return_track)))
    }
    pub fn return_pan_from_raw(return_track: u64) -> Result<Self, Invalid> {
        if return_track == 0 {
            return Err(Invalid("return identity must be nonzero"));
        }
        Ok(Self::ReturnPan(ReturnId(return_track)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModulationDestination {
    Device {
        device_type: DeviceTypeId,
        target: DeviceAutomationTarget,
        vst3_class: Option<[u8; 16]>,
    },
    Modulator {
        source: ModulationSourceId,
        module_type: DeviceTypeId,
        parameter: ParameterId,
    },
    PeerDevice {
        device: DeviceId,
        device_type: DeviceTypeId,
        target: DeviceAutomationTarget,
        vst3_class: Option<[u8; 16]>,
    },
    Mixer(MixerModulationTarget),
}

impl ModulationDestination {
    pub fn peer_device_from_raw(
        device: u64,
        device_type: DeviceTypeId,
        target: DeviceAutomationTarget,
        vst3_class: Option<[u8; 16]>,
    ) -> Result<Self, Invalid> {
        if device == 0 {
            return Err(Invalid("device identity must be nonzero"));
        }
        Ok(Self::PeerDevice {
            device: DeviceId(device),
            device_type,
            target,
            vst3_class,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceModulationRoute {
    pub id: ModulationRouteId,
    pub source: ModulationSourceId,
    pub output: ModulationOutputId,
    pub destination: ModulationDestination,
    pub amount: ModulationAmount,
    pub range: ModulationRange,
    pub enabled: bool,
}

/// Validated authored order; reordering never changes source or route identity.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceModulation {
    sources: Vec<Modulator>,
    routes: Vec<DeviceModulationRoute>,
}
impl DeviceModulation {
    pub fn new(
        sources: Vec<Modulator>,
        routes: Vec<DeviceModulationRoute>,
    ) -> Result<Self, Invalid> {
        if sources.len() > MAX_MODULATORS_PER_DEVICE
            || sources.capacity() > MAX_MODULATORS_PER_DEVICE
            || routes.capacity() > MAX_MODULATION_ROUTES_PER_DEVICE
            || routes.len() > MAX_MODULATION_ROUTES_PER_DEVICE
        {
            return Err(Invalid("device modulation capacity reached"));
        }
        for (index, source) in sources.iter().enumerate() {
            if source.input_track.is_some()
                && source.state.type_id() != DeviceTypeId::from_static("hex.modulator.audio-rate")
            {
                return Err(Invalid("only Audio Rate supports a modulation input track"));
            }
            // Compact large-state storage belongs to device and comparison slots.
            // A modulator retains its historical per-slot envelope bound.
            if source.state.payload().len() > hex_lattice_contract::MAX_VST3_DEVICE_STATE_BYTES {
                return Err(Invalid("modulator state exceeds its per-slot byte limit"));
            }
            if !source.state.asset_references().is_empty() {
                return Err(Invalid(
                    "asset-backed modulators are not supported by this build; keep the original project and use a compatible build",
                ));
            }
            if sources[..index].iter().any(|old| old.id == source.id) {
                return Err(Invalid("duplicate modulator identity"));
            }
        }
        for (index, route) in routes.iter().enumerate() {
            if routes[..index].iter().any(|old| old.id == route.id) {
                return Err(Invalid("duplicate modulation route identity"));
            }
            if !sources.iter().any(|source| source.id == route.source) {
                return Err(Invalid("modulation route source is missing"));
            }
            if route.range.start.is_gain_depth() || route.range.end.is_gain_depth() {
                return Err(Invalid("modulation range endpoints must be normalized"));
            }
            // The provider confirms the amplitude descriptor when preparing its routes.
            if route.amount.is_gain_depth()
                && !matches!(
                    route.destination,
                    ModulationDestination::Device {
                        target: DeviceAutomationTarget::Parameter(_),
                        vst3_class: None,
                        ..
                    } | ModulationDestination::PeerDevice {
                        target: DeviceAutomationTarget::Parameter(_),
                        vst3_class: None,
                        ..
                    } | ModulationDestination::Mixer(
                        MixerModulationTarget::TrackGain(_)
                            | MixerModulationTarget::TrackSend { .. }
                            | MixerModulationTarget::ReturnGain(_)
                            | MixerModulationTarget::MainGain
                    )
                )
            {
                return Err(Invalid(
                    "decibel modulation requires an amplitude destination",
                ));
            }
            match route.destination {
                ModulationDestination::Device { target, .. }
                | ModulationDestination::PeerDevice { target, .. } => {
                    target
                        .validate()
                        .map_err(|_| Invalid("invalid modulation destination"))?;
                    if target == DeviceAutomationTarget::HostBypass {
                        return Err(Invalid("device bypass cannot be a modulation destination"));
                    }
                }
                ModulationDestination::Modulator {
                    source,
                    module_type,
                    parameter,
                } => {
                    parameter
                        .validate()
                        .map_err(|_| Invalid("invalid modulator parameter identity"))?;
                    if !sources.iter().any(|candidate| {
                        candidate.id == source && candidate.state.type_id() == module_type
                    }) {
                        return Err(Invalid("modulation destination source is missing"));
                    }
                }
                ModulationDestination::Mixer(_) => {}
            }
        }
        // Stable Kahn traversal, bounded by 32 nodes and 256 edges. Disabled
        // routes are retained but must pass this check when enabled by an edit.
        let mut visited = [false; MAX_MODULATORS_PER_DEVICE];
        for _ in 0..sources.len() {
            let next = sources.iter().enumerate().position(|(index, source)| {
                !visited[index]
                    && !routes.iter().any(|route| {
                        route.enabled
                            && matches!(route.destination,
                                ModulationDestination::Modulator { source: target, .. }
                                    if target == source.id)
                            && sources.iter().enumerate().any(|(upstream, candidate)| {
                                candidate.id == route.source && !visited[upstream]
                            })
                    })
            });
            let Some(next) = next else {
                return Err(Invalid("modulation routes form a cycle"));
            };
            visited[next] = true;
        }
        Ok(Self { sources, routes })
    }
    fn next_identity(&self, previous: &Self, mut next: u64) -> Result<u64, Invalid> {
        let mut added = [0u64; MAX_MODULATORS_PER_DEVICE + MAX_MODULATION_ROUTES_PER_DEVICE];
        let mut count = 0usize;
        for id in self
            .sources
            .iter()
            .filter(|source| !previous.sources.iter().any(|old| old.id == source.id))
            .map(|source| source.id.value())
            .chain(
                self.routes
                    .iter()
                    .filter(|route| !previous.routes.iter().any(|old| old.id == route.id))
                    .map(|route| route.id.value()),
            )
        {
            *added
                .get_mut(count)
                .ok_or(Invalid("modulation identity capacity reached"))? = id;
            count += 1;
        }
        let added = added
            .get_mut(..count)
            .ok_or(Invalid("modulation identity capacity reached"))?;
        added.sort_unstable();
        for &id in added.iter() {
            if id != next {
                return Err(Invalid(
                    "new modulation identities are stale; retry from the current project",
                ));
            }
            next = next
                .checked_add(1)
                .ok_or(Invalid("project identity capacity reached"))?;
        }
        Ok(next)
    }

    /// Copy one slot and its incident assignments into a revision-bound draft.
    /// The copy starts disabled. Inserting the draft with the existing bank
    /// command validates the project cursor and commits one history entry.
    pub fn duplicate_source(
        &self,
        source: ModulationSourceId,
        next_identity: u64,
    ) -> Result<Self, Invalid> {
        let index = self
            .sources
            .iter()
            .position(|slot| slot.id == source)
            .ok_or(Invalid("modulator no longer exists"))?;
        let related = |route: &&DeviceModulationRoute| {
            route.source == source
                || matches!(
                    route.destination,
                    ModulationDestination::Modulator { source: target, .. } if target == source
                )
        };
        let added = self.routes.iter().filter(related).count();
        let count = self.routes.len() + added;
        if self.sources.len() >= MAX_MODULATORS_PER_DEVICE
            || count > MAX_MODULATION_ROUTES_PER_DEVICE
        {
            return Err(Invalid("device modulation capacity reached"));
        }
        next_identity
            .checked_add(added as u64 + 1)
            .ok_or(Invalid("project identity capacity reached"))?;
        let copy = ModulationSourceId::new(next_identity)
            .map_err(|_| Invalid("invalid modulator identity"))?;
        let mut slot = self.sources[index].clone();
        slot.id = copy;
        slot.enabled = false;
        let mut sources = Vec::with_capacity(self.sources.len() + 1);
        sources.extend_from_slice(&self.sources[..=index]);
        sources.push(slot);
        sources.extend_from_slice(&self.sources[index + 1..]);

        let mut routes = Vec::with_capacity(count);
        routes.extend_from_slice(&self.routes);
        for (index, route) in self.routes.iter().filter(related).enumerate() {
            let mut route = *route;
            route.id = ModulationRouteId::new(next_identity + index as u64 + 1)?;
            if route.source == source {
                route.source = copy;
            }
            if let ModulationDestination::Modulator { source: target, .. } = &mut route.destination
                && *target == source
            {
                *target = copy;
            }
            routes.push(route);
        }
        Self::new(sources, routes)
    }

    /// Remove one slot modulator and every route sourced from or targeting it in
    /// one atomic bank replacement (single-step Undo/Redo via `ReplaceDeviceModulation`).
    pub fn remove_source(&self, source: ModulationSourceId) -> Result<Self, Invalid> {
        if !self.sources.iter().any(|slot| slot.id == source) {
            return Err(Invalid("modulator no longer exists"));
        }
        let sources: Vec<_> = self
            .sources
            .iter()
            .filter(|slot| slot.id != source)
            .cloned()
            .collect();
        let routes: Vec<_> = self
            .routes
            .iter()
            .filter(|route| {
                route.source != source
                    && !matches!(
                        route.destination,
                        ModulationDestination::Modulator { source: target, .. } if target == source
                    )
            })
            .copied()
            .collect();
        Self::new(sources, routes)
    }

    pub(crate) fn remap_input_tracks(&mut self, map: impl Fn(TrackId) -> Option<TrackId>) {
        for source in &mut self.sources {
            source.input_track = source.input_track.and_then(&map);
        }
    }

    pub fn sources(&self) -> &[Modulator] {
        &self.sources
    }
    /// Apply source scale to the whole signed excursion, including legacy
    /// range offsets. The authored depth and the modulation signal stay intact.
    pub fn scaled_amount(&self, route: &DeviceModulationRoute) -> f32 {
        self.sources
            .iter()
            .find(|source| source.id == route.source)
            .map_or(0., |source| route.amount.get() * source.scale.get())
    }

    pub fn routes(&self) -> &[DeviceModulationRoute] {
        &self.routes
    }
    /// Sources that can already feed this slot through enabled routes. The slot
    /// itself is included so a mapping picker can exclude self and cycle edges.
    pub fn source_route_ancestors(
        &self,
        source: ModulationSourceId,
    ) -> impl Iterator<Item = ModulationSourceId> {
        let mut reached = [None; MAX_MODULATORS_PER_DEVICE];
        if self.sources.iter().any(|slot| slot.id == source) {
            reached[0] = Some(source);
        }
        let mut count = usize::from(reached[0].is_some());
        for index in 0..self.sources.len() {
            let Some(target) = reached[index] else { break };
            for route in self.routes.iter().filter(|route| route.enabled) {
                if matches!(route.destination, ModulationDestination::Modulator { source, .. } if source == target)
                    && !reached[..count].contains(&Some(route.source))
                    && let Some(slot) = reached.get_mut(count)
                {
                    *slot = Some(route.source);
                    count += 1;
                }
            }
        }
        reached.into_iter().flatten()
    }

    pub fn is_empty(&self) -> bool {
        self.sources.is_empty() && self.routes.is_empty()
    }
}

impl crate::Snapshot {
    /// Only for a render extracted from an already validated project. Omitted
    /// tracks, returns and devices no longer receive modulation. Kept routes
    /// pass through normal snapshot validation with their original identities.
    pub fn retain_modulation_after_projection(&mut self) {
        use MixerModulationTarget as Mixer;
        use std::collections::BTreeSet;
        if !self.modulation_devices().any(|d| {
            !d.modulation.routes.is_empty()
                || d.modulation
                    .sources()
                    .iter()
                    .any(|s| s.input_track.is_some())
        }) {
            return;
        }
        let tracks: BTreeSet<_> = self.tracks.iter().map(|t| t.id).collect();
        let returns: BTreeSet<_> = self.return_tracks.iter().map(|t| t.id).collect();
        let devices: BTreeSet<_> = self.modulation_devices().map(|d| d.id).collect();
        for owner in self.modulation_devices() {
            owner
                .modulation
                .remap_input_tracks(|id| tracks.contains(&id.value()).then_some(id));
            owner
                .modulation
                .routes
                .retain(|route| match route.destination {
                    ModulationDestination::PeerDevice { device, .. } => {
                        devices.contains(&device.value())
                    }
                    ModulationDestination::Mixer(target) => match target {
                        Mixer::TrackGain(track) | Mixer::TrackPan(track) => {
                            tracks.contains(&track.value())
                        }
                        Mixer::TrackSend {
                            track,
                            return_track,
                        } => {
                            tracks.contains(&track.value())
                                && returns.contains(&return_track.value())
                        }
                        Mixer::ReturnGain(ret) | Mixer::ReturnPan(ret) => {
                            returns.contains(&ret.value())
                        }
                        Mixer::MainGain => true,
                    },
                    ModulationDestination::Device { .. }
                    | ModulationDestination::Modulator { .. } => true,
                });
        }
    }

    fn modulation_devices(&mut self) -> impl Iterator<Item = &mut crate::DeviceSnapshot> {
        // Instrument bindings refer to the bank on their native source.
        self.tracks
            .iter_mut()
            .flat_map(|t| &mut t.devices)
            .chain(
                self.track_midi_processors
                    .iter_mut()
                    .map(|entry| &mut entry.device),
            )
            .chain(self.native_sources.iter_mut().flat_map(|s| &mut s.devices))
            .chain(self.return_tracks.iter_mut().flat_map(|r| &mut r.devices))
            .chain(&mut self.main_devices)
    }
}

impl Project {
    pub fn audio_modulation_inputs(&self) -> impl Iterator<Item = AudioModulationInput> + '_ {
        self.devices().flat_map(|device| {
            device
                .modulation()
                .sources()
                .iter()
                .filter_map(move |source| {
                    Some(AudioModulationInput {
                        device: device.id(),
                        source: source.id,
                        track: source.input_track?,
                    })
                })
        })
    }

    pub fn modulation_input_destination(
        &self,
        device: DeviceId,
    ) -> Result<crate::RoutingOwner, Invalid> {
        use crate::{DeviceOwner, DeviceUnitClass, RoutingOwner};
        let location = self
            .device_location(device)
            .ok_or(Invalid("modulation input device is missing"))?;
        match (location.class, location.owner) {
            (DeviceUnitClass::Effect, DeviceOwner::Track(id)) => Ok(RoutingOwner::Track(id)),
            (DeviceUnitClass::Effect, DeviceOwner::Return(id)) => Ok(RoutingOwner::Return(id)),
            (DeviceUnitClass::Effect, DeviceOwner::Main) => Ok(RoutingOwner::Main),
            _ => Err(Invalid(
                "track inputs require a track, return or main effect",
            )),
        }
    }

    pub(crate) fn replace_device_modulation(
        &mut self,
        device: DeviceId,
        modulation: DeviceModulation,
    ) -> Result<Created, Invalid> {
        let previous = self
            .device(device)
            .ok_or(Invalid("device no longer exists"))?;
        let previous = previous.modulation();
        for slot in modulation.sources() {
            if previous
                .sources()
                .iter()
                .any(|old| old.id == slot.id && old.state.type_id() != slot.state.type_id())
            {
                return Err(Invalid("modulator type changed for an existing slot"));
            }
        }
        let next = modulation.next_identity(previous, self.next_id)?;
        self.validate_modulation_inventory(Some((device, &modulation)), next)?;
        self.edit_device(device, move |entry| {
            entry.modulation = modulation;
            Ok(())
        })?;
        self.next_id = next;
        Ok(Created::None)
    }

    pub(crate) fn validate_device_modulation(&self) -> Result<(), Invalid> {
        self.validate_modulation_inventory(None, self.next_id)
    }

    /// Prune cross-device and mixer modulation routes whose targets were removed
    /// or replaced by an incompatible provider during another command.
    pub(crate) fn prune_invalid_modulation_routes(&mut self) {
        let mut updates: Vec<(DeviceId, DeviceModulation)> = Vec::new();
        for device in self.devices() {
            let owner = device.id();
            let bank = device.modulation();
            let lost_input = bank
                .sources()
                .iter()
                .filter_map(|s| s.input_track)
                .any(|track| self.track(track).is_none());
            if !lost_input
                && !bank.routes().iter().any(|route| {
                    matches!(
                        route.destination,
                        ModulationDestination::PeerDevice { .. } | ModulationDestination::Mixer(_)
                    )
                })
            {
                continue;
            }
            let kept: Vec<_> = bank
                .routes()
                .iter()
                .copied()
                .filter(|route| {
                    self.external_modulation_destination_valid(owner, route.destination)
                })
                .collect();
            if lost_input || kept.len() != bank.routes().len() {
                let mut pruned = bank.clone();
                pruned.routes = kept;
                pruned.remap_input_tracks(|track| self.track(track).map(|t| t.id()));
                updates.push((owner, pruned));
            }
        }
        for (device, modulation) in updates {
            let _ = self.edit_device(device, move |entry| {
                entry.modulation = modulation;
                Ok(())
            });
        }
    }

    fn external_modulation_destination_valid(
        &self,
        owner: DeviceId,
        destination: ModulationDestination,
    ) -> bool {
        match destination {
            ModulationDestination::Device { .. } | ModulationDestination::Modulator { .. } => true,
            ModulationDestination::PeerDevice {
                device: target_id,
                device_type,
                target,
                vst3_class,
            } => {
                if target_id == owner {
                    return false;
                }
                let Some(peer) = self.device(target_id) else {
                    return false;
                };
                (target.is_host() || peer.state().type_id() == device_type)
                    && peer.automation_target_class(target).ok() == Some(vst3_class)
            }
            ModulationDestination::Mixer(target) => match target {
                MixerModulationTarget::TrackGain(track)
                | MixerModulationTarget::TrackPan(track) => self.track(track).is_some(),
                MixerModulationTarget::TrackSend {
                    track,
                    return_track,
                } => {
                    self.track(track).is_some()
                        && self.return_tracks().iter().any(|r| r.id() == return_track)
                }
                MixerModulationTarget::ReturnGain(ret) | MixerModulationTarget::ReturnPan(ret) => {
                    self.return_tracks().iter().any(|r| r.id() == ret)
                }
                MixerModulationTarget::MainGain => true,
            },
        }
    }

    fn validate_modulation_inventory(
        &self,
        replacement: Option<(DeviceId, &DeviceModulation)>,
        next_id: u64,
    ) -> Result<(), Invalid> {
        let mut sources = 0usize;
        let mut routes = 0usize;
        let mut bytes = 0usize;
        let mut peer_edges: Vec<(DeviceId, DeviceId)> = Vec::new();
        let mut peer_nodes: Vec<DeviceId> = Vec::new();
        for device in self.devices() {
            let owner = device.id();
            let modulation = replacement
                .filter(|(id, _)| *id == owner)
                .map_or(&device.modulation, |(_, value)| value);
            for input in modulation.sources().iter().filter_map(|s| s.input_track) {
                self.modulation_input_destination(owner)?;
                if self.track(input).is_none() {
                    return Err(Invalid("modulation input track is missing"));
                }
            }
            if modulation
                .sources()
                .iter()
                .any(|source| source.id.value() >= next_id)
                || modulation
                    .routes()
                    .iter()
                    .any(|route| route.id.value() >= next_id)
            {
                return Err(Invalid(
                    "next project identity must exceed modulation identities",
                ));
            }
            for route in modulation.routes() {
                match route.destination {
                    ModulationDestination::Device {
                        device_type,
                        target,
                        vst3_class,
                    } => {
                        if (!target.is_host() && device.state().type_id() != device_type)
                            || device.automation_target_class(target)? != vst3_class
                        {
                            return Err(Invalid(
                                "modulation destination provider changed; remove or reassign its routes",
                            ));
                        }
                    }
                    ModulationDestination::Modulator { .. } => {}
                    ModulationDestination::PeerDevice {
                        device: target_id,
                        device_type,
                        target,
                        vst3_class,
                    } => {
                        if target_id == owner {
                            return Err(Invalid(
                                "cross-device modulation destination must target a different device",
                            ));
                        }
                        let peer = self.device(target_id).ok_or(Invalid(
                            "cross-device modulation destination device is missing",
                        ))?;
                        if (!target.is_host() && peer.state().type_id() != device_type)
                            || peer.automation_target_class(target)? != vst3_class
                        {
                            return Err(Invalid(
                                "cross-device modulation destination provider changed; remove or reassign its routes",
                            ));
                        }
                        if route.enabled {
                            peer_edges.push((owner, target_id));
                            if !peer_nodes.contains(&owner) {
                                peer_nodes.push(owner);
                            }
                            if !peer_nodes.contains(&target_id) {
                                peer_nodes.push(target_id);
                            }
                        }
                    }
                    ModulationDestination::Mixer(target) => match target {
                        MixerModulationTarget::TrackGain(track)
                        | MixerModulationTarget::TrackPan(track) => {
                            if self.track(track).is_none() {
                                return Err(Invalid("modulation destination track is missing"));
                            }
                        }
                        MixerModulationTarget::TrackSend {
                            track,
                            return_track,
                        } => {
                            if self.track(track).is_none() {
                                return Err(Invalid("modulation destination track is missing"));
                            }
                            if !self.return_tracks().iter().any(|r| r.id() == return_track) {
                                return Err(Invalid(
                                    "modulation destination return track is missing",
                                ));
                            }
                        }
                        MixerModulationTarget::ReturnGain(ret)
                        | MixerModulationTarget::ReturnPan(ret) => {
                            if !self.return_tracks().iter().any(|r| r.id() == ret) {
                                return Err(Invalid(
                                    "modulation destination return track is missing",
                                ));
                            }
                        }
                        MixerModulationTarget::MainGain => {}
                    },
                }
            }
            sources = sources
                .checked_add(modulation.sources.len())
                .ok_or(Invalid("modulator count overflow"))?;
            routes = routes
                .checked_add(modulation.routes.len())
                .ok_or(Invalid("modulation route count overflow"))?;
            for source in &modulation.sources {
                bytes = bytes
                    .checked_add(
                        source
                            .state
                            .retained_control_metadata_bytes()
                            .ok_or(Invalid("modulator state size overflow"))?,
                    )
                    .ok_or(Invalid("modulator state size overflow"))?;
            }
            if sources > MAX_PROJECT_MODULATORS
                || routes > MAX_PROJECT_MODULATION_ROUTES
                || bytes > MAX_PROJECT_MODULATOR_STATE_BYTES
            {
                return Err(Invalid("project modulation capacity reached"));
            }
        }
        if !peer_edges.is_empty() {
            let mut visited = vec![false; peer_nodes.len()];
            for _ in 0..peer_nodes.len() {
                let next = peer_nodes.iter().enumerate().position(|(idx, &node)| {
                    !visited[idx]
                        && !peer_edges.iter().any(|&(src, dst)| {
                            dst == node
                                && peer_nodes
                                    .iter()
                                    .position(|&n| n == src)
                                    .is_some_and(|src_idx| !visited[src_idx])
                        })
                });
                let Some(next) = next else {
                    return Err(Invalid("cross-device modulation routes form a cycle"));
                };
                visited[next] = true;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
