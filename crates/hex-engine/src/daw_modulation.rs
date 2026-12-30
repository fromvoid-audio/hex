//! Project-wide cross-device and mixer modulation preparation and callback runtime.
//!
//! Control-side [`PreparedDawModulation`] resolves every enabled
//! [`hex_project::ModulationDestination::PeerDevice`] and
//! [`hex_project::ModulationDestination::Mixer`] route across all project devices
//! into a single bounded source bank, per-peer [`hex_lattice::PreparedModulation`]
//! programs, and per-mixer target curves.
//!
//! Callback-side [`DawModulationRuntime`] preallocates fixed 256-frame scratch
//! lanes at construction and evaluates sources, peer parameters, and mixer
//! parameters with zero heap allocations on the audio thread. Peer targets plug
//! directly into the existing [`hex_lattice::NativeExternalAutomationSet`]
//! boundary so effects, instruments, and MIDI processors consume sample-accurate
//! cross-device modulation through their canonical automation pipelines.

use crate::{Invalid, NativeDeviceClass};
use hex_lattice::{
    ExternalParameterAutomation, HostGainModulationRoute, MAX_MODULATION_SOURCES, ModulationBlock,
    ModulationRoute, ModulationSourceBank, ModulationTarget, ModulatorPreparationContext,
    NativeExternalAutomation, NativeExternalAutomationSet, NativeInstrumentClock,
    NativeParameterAutomation, NormalizedAutomationValue, PreparedModulation,
    PreparedModulationSource, ProcessorInstanceIdentity,
};
use hex_lattice::{ModulationOutputMeter, ModulationReading};
use hex_lattice_contract::{
    DeviceAutomationTarget, HostGain, ModulationOutputId, ModulationSourceId, ParameterId,
    ParameterModulation,
};
use hex_project::{
    DeviceId, MixerModulationTarget, ModulationDestination, Project, ReturnId, TrackId,
};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Maximum frames evaluated in a single DAW-wide modulation chunk.
pub const DAW_MODULATION_CHUNK_FRAMES: usize = 256;

const TRACK_GAIN_MAX: f64 = 2.0;
const RETURN_GAIN_MAX: f64 = 2.0;
const MAIN_GAIN_MAX: f64 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq)]
struct ScalarContribution {
    source: usize,
    transfer: hex_lattice::ModulationContribution,
    fixed_db: bool,
}

impl ScalarContribution {
    fn prepare(
        source: usize,
        amount: f32,
        range: [f32; 2],
        fixed_db: bool,
    ) -> Result<Self, Invalid> {
        let transfer = hex_lattice::ModulationContribution::prepare(amount, range)
            .map_err(|_| Invalid("daw modulation route amount or range is invalid"))?;
        Ok(Self {
            source,
            transfer,
            fixed_db,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
struct PreparedHostGainRouteSet {
    base_normalized: f32,
    routes: Vec<ScalarContribution>,
}

impl PreparedHostGainRouteSet {
    #[inline]
    fn evaluate(&self, sources: &[&[f32]], offset: usize) -> Option<NormalizedAutomationValue> {
        let mut sum = 0.0_f64;
        for route in &self.routes {
            let sample = *sources.get(route.source)?.get(offset)?;
            sum += route.transfer.sample(sample);
        }
        let normalized = (f64::from(self.base_normalized) + sum).clamp(0.0, 1.0) as f32;
        NormalizedAutomationValue::new(normalized).ok()
    }
}

#[derive(Clone, Debug)]
struct PreparedPeerDevice {
    device_id: DeviceId,
    identity: ProcessorInstanceIdentity,
    program: PreparedModulation,
    host_input: Option<PreparedHostGainRouteSet>,
    host_output: Option<PreparedHostGainRouteSet>,
    targets: Vec<DeviceAutomationTarget>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MixerValueScale {
    Linear0To2,
    Linear0To1,
    BipolarMinus1To1,
}

impl MixerValueScale {
    fn of(target: MixerModulationTarget) -> Self {
        match target {
            MixerModulationTarget::TrackGain(_)
            | MixerModulationTarget::ReturnGain(_)
            | MixerModulationTarget::MainGain => Self::Linear0To2,
            MixerModulationTarget::TrackSend { .. } => Self::Linear0To1,
            MixerModulationTarget::TrackPan(_) | MixerModulationTarget::ReturnPan(_) => {
                Self::BipolarMinus1To1
            }
        }
    }

    #[inline]
    fn to_normalized(self, value: f32) -> f64 {
        match self {
            Self::Linear0To2 => (f64::from(value) / TRACK_GAIN_MAX).clamp(0.0, 1.0),
            Self::Linear0To1 => f64::from(value).clamp(0.0, 1.0),
            Self::BipolarMinus1To1 => ((f64::from(value) + 1.0) * 0.5).clamp(0.0, 1.0),
        }
    }

    #[inline]
    fn denormalize(self, normalized: f64) -> f32 {
        let clamped = normalized.clamp(0.0, 1.0);
        match self {
            Self::Linear0To2 => (clamped * MAIN_GAIN_MAX) as f32,
            Self::Linear0To1 => clamped as f32,
            Self::BipolarMinus1To1 => (clamped * 2.0 - 1.0) as f32,
        }
    }
}

#[derive(Clone, Debug)]
struct PreparedMixerTarget {
    target: MixerModulationTarget,
    base_normalized: f64,
    scale: MixerValueScale,
    routes: Vec<ScalarContribution>,
}

impl PreparedMixerTarget {
    #[inline]
    fn evaluate(&self, sources: &[&[f32]], offset: usize) -> f32 {
        let mut sum = 0.0_f64;
        let mut depth = 0.;
        for route in &self.routes {
            if let Some(&sample) = sources.get(route.source).and_then(|s| s.get(offset)) {
                let contribution = route.transfer.sample(sample);
                if route.fixed_db {
                    depth += contribution;
                } else {
                    sum += contribution;
                }
            }
        }
        self.scale.denormalize(hex_lattice::apply_gain_depth(
            (self.base_normalized + sum).clamp(0., 1.),
            depth,
        ))
    }
}

/// Latest applied sample of each DAW-wide modulator output, for display.
/// The render thread stores it once per committed block and never waits; each
/// value stands on its own. It keeps its last value after playback stops.
#[derive(Debug)]
pub struct DawModulationMeter {
    keys: Box<[(ModulationSourceId, ModulationOutputId)]>,
    samples: Box<[ModulationOutputMeter]>,
}

impl DawModulationMeter {
    fn new(keys: &[(ModulationSourceId, ModulationOutputId)]) -> Self {
        Self {
            keys: keys.into(),
            samples: keys
                .iter()
                .map(|_| ModulationOutputMeter::default())
                .collect(),
        }
    }

    pub(crate) fn storage_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + 2 * std::mem::size_of::<usize>()
            + std::mem::size_of_val(&*self.keys)
            + std::mem::size_of_val(&*self.samples)
    }

    /// `None` until the output has been rendered.
    pub fn sample(&self, source: ModulationSourceId, output: ModulationOutputId) -> Option<f32> {
        Some(self.reading(source, output)?.sample)
    }

    /// Committed level and source position, retained when playback stops.
    pub fn reading(
        &self,
        source: ModulationSourceId,
        output: ModulationOutputId,
    ) -> Option<ModulationReading> {
        let index = self.keys.binary_search(&(source, output)).ok()?;
        self.samples.get(index)?.read()
    }
}

/// `value` of a mixer control in the space where modulation routes add up.
pub fn mixer_modulation_position(target: MixerModulationTarget, value: f32) -> f32 {
    MixerValueScale::of(target).to_normalized(value) as f32
}

/// The mixer value at a position from [`mixer_modulation_position`].
pub fn mixer_modulation_value(target: MixerModulationTarget, position: f32) -> f32 {
    MixerValueScale::of(target).denormalize(f64::from(position))
}

/// Control-prepared immutable DAW-wide modulation plan attached to a compiled
/// [`crate::Project`].
#[derive(Clone, Debug)]
pub struct PreparedDawModulation {
    sources: Vec<PreparedModulationSource>,
    source_keys: Vec<(ModulationSourceId, ModulationOutputId)>,
    peer_devices: Vec<PreparedPeerDevice>,
    mixer_targets: Vec<PreparedMixerTarget>,
    external_targets: Vec<crate::NativeParameterInputTarget>,
    meter: Arc<DawModulationMeter>,
}

impl PreparedDawModulation {
    /// Validate every DAW-wide (`PeerDevice` and `Mixer`) modulation route in
    /// `project` without constructing audio runtimes.
    pub fn validate(project: &Project) -> Result<(), Invalid> {
        let _ = Self::prepare(project)?;
        Ok(())
    }

    /// Collect the deduplicated [`crate::NativeParameterInputTarget`] slots
    /// required for active `PeerDevice` modulation routes so effect, instrument,
    /// and MIDI-processor compilers prepare their external automation slots.
    pub(crate) fn peer_external_targets(
        project: &Project,
    ) -> Result<Vec<crate::NativeParameterInputTarget>, Invalid> {
        let Some(prepared) = Self::prepare(project)? else {
            return Ok(Vec::new());
        };
        Ok(prepared.external_targets)
    }

    /// Compile all enabled `PeerDevice` and `Mixer` routes across `project`.
    /// Returns `Ok(None)` when the project has no active external routes.
    pub fn prepare(project: &Project) -> Result<Option<Self>, Invalid> {
        let mut has_any_external_route = false;
        for device in project.devices() {
            if device.modulation().routes().iter().any(|route| {
                matches!(
                    route.destination,
                    ModulationDestination::PeerDevice { .. } | ModulationDestination::Mixer(_)
                )
            }) {
                has_any_external_route = true;
                break;
            }
        }
        if !has_any_external_route {
            return Ok(None);
        }

        let modulator_registry = hex_devices::native_modulator_registry()
            .map_err(|_| Invalid("modulator registry is unavailable"))?;
        let tempo_map = project.tempo_map();
        let fallback_micro = tempo_map.tempo_at(hex_project::BeatTime::ZERO).micro_bpm();
        let max_micro = tempo_map
            .points()
            .iter()
            .map(|point| point.tempo().micro_bpm())
            .max()
            .unwrap_or(fallback_micro);
        let prep_context = ModulatorPreparationContext {
            sample_rate: project.sample_rate(),
            fallback_bpm: f64::from(fallback_micro) / 1e6,
            maximum_bpm: f64::from(max_micro) / 1e6,
            instrument_events: false,
        };

        // Gather every enabled modulator slot that participates in at least one
        // external route (enabled or disabled, so validation checks its source).
        let mut used_source_ids: Vec<(DeviceId, ModulationSourceId)> = Vec::new();
        for device in project.devices() {
            let bank = device.modulation();
            for route in bank.routes() {
                if !matches!(
                    route.destination,
                    ModulationDestination::PeerDevice { .. } | ModulationDestination::Mixer(_)
                ) {
                    continue;
                }
                if !used_source_ids.contains(&(device.id(), route.source)) {
                    used_source_ids.push((device.id(), route.source));
                }
            }
        }
        used_source_ids.sort_unstable_by_key(|&(_, source_id)| source_id);

        let mut prepared_sources: Vec<PreparedModulationSource> = Vec::new();
        let mut source_keys: Vec<(ModulationSourceId, ModulationOutputId)> = Vec::new();
        let mut slot_outputs = Vec::new();
        for (owner_id, source_id) in used_source_ids {
            let Some(device) = project.device(owner_id) else {
                return Err(Invalid("daw modulation source device no longer exists"));
            };
            let Some(slot) = device
                .modulation()
                .sources()
                .iter()
                .find(|candidate| candidate.id == source_id)
            else {
                return Err(Invalid("daw modulation source slot no longer exists"));
            };
            slot_outputs.clear();
            modulator_registry
                .prepare_outputs(slot.id, &slot.state, prep_context, &mut slot_outputs)
                .map_err(|_| Invalid("daw modulator state or rate is unsupported"))?;
            for prepared in slot_outputs.drain(..) {
                if prepared.source.reads_audio_input() {
                    return Err(Invalid(
                        "audio-input modulators cannot target cross-device or mixer routes",
                    ));
                }
                if prepared.source.reads_note_events() {
                    return Err(Invalid(
                        "note-triggered modulators cannot target cross-device or mixer routes",
                    ));
                }
                if slot.enabled {
                    source_keys.push((slot.id, prepared.output));
                    prepared_sources.push(prepared.source);
                }
            }
        }

        if prepared_sources.len() > MAX_MODULATION_SOURCES {
            return Err(Invalid("daw modulation source output capacity reached"));
        }

        // Ensure strictly increasing source keys for ModulationSourceBank::new.
        let mut indexed: Vec<(
            (ModulationSourceId, ModulationOutputId),
            PreparedModulationSource,
        )> = source_keys.into_iter().zip(prepared_sources).collect();
        indexed.sort_unstable_by_key(|(key, _)| *key);
        if indexed.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return Err(Invalid("duplicate daw modulation source identity"));
        }
        let (source_keys, prepared_sources): (Vec<_>, Vec<_>) = indexed.into_iter().unzip();

        // Collect all enabled external routes grouped by PeerDevice or Mixer target.
        struct RawPeerRoute {
            source_index: usize,
            target: DeviceAutomationTarget,
            amount: f32,
            fixed_db: bool,
            range: [f32; 2],
        }
        let mut peer_route_map: BTreeMap<DeviceId, Vec<RawPeerRoute>> = BTreeMap::new();
        let mut mixer_route_map: BTreeMap<MixerModulationTarget, Vec<ScalarContribution>> =
            BTreeMap::new();

        for device in project.devices() {
            let bank = device.modulation();
            for route in bank.routes() {
                let is_external = matches!(
                    route.destination,
                    ModulationDestination::PeerDevice { .. } | ModulationDestination::Mixer(_)
                );
                if !is_external {
                    continue;
                }
                let range = [route.range.start.get(), route.range.end.get()];
                if range != [-1.0, 1.0]
                    && bank.sources().iter().any(|slot| {
                        slot.id == route.source
                            && modulator_registry.uses_identity_range(slot.state.type_id())
                    })
                {
                    return Err(Invalid("button assignments use the original on/off values"));
                }
                if !route.enabled {
                    continue;
                }
                let Ok(source_index) = source_keys.binary_search(&(route.source, route.output))
                else {
                    if source_keys
                        .binary_search_by_key(&route.source, |(id, _)| *id)
                        .is_ok()
                    {
                        return Err(Invalid("daw modulator source output is unsupported"));
                    }
                    // Source slot is disabled.
                    continue;
                };
                match route.destination {
                    ModulationDestination::PeerDevice {
                        device: target_device,
                        device_type,
                        target,
                        vst3_class,
                    } => {
                        if vst3_class.is_some()
                            || matches!(target, DeviceAutomationTarget::Vst3 { .. })
                        {
                            return Err(Invalid(
                                "cross-device modulation to vst3 parameters is unsupported",
                            ));
                        }
                        let Some(peer) = project.device(target_device) else {
                            return Err(Invalid(
                                "cross-device modulation target device no longer exists",
                            ));
                        };
                        if peer.state().type_id() != device_type {
                            return Err(Invalid(
                                "cross-device modulation target device type differs",
                            ));
                        }
                        peer_route_map
                            .entry(target_device)
                            .or_default()
                            .push(RawPeerRoute {
                                source_index,
                                target,
                                amount: bank.scaled_amount(route),
                                fixed_db: route.amount.is_gain_depth(),
                                range,
                            });
                    }
                    ModulationDestination::Mixer(mixer_target) => {
                        let contrib = ScalarContribution::prepare(
                            source_index,
                            bank.scaled_amount(route),
                            range,
                            route.amount.is_gain_depth(),
                        )?;
                        mixer_route_map
                            .entry(mixer_target)
                            .or_default()
                            .push(contrib);
                    }
                    _ => {}
                }
            }
        }

        if peer_route_map.is_empty() && mixer_route_map.is_empty() {
            return Ok(None);
        }

        let source_count = prepared_sources.len();
        let mut peer_devices = Vec::new();
        let mut external_targets = Vec::new();

        for (target_device_id, raw_routes) in peer_route_map {
            let peer = project
                .device(target_device_id)
                .ok_or(Invalid("cross-device modulation target no longer exists"))?;
            let mut provider_params: Vec<ParameterId> = Vec::new();
            let mut provider_routes: Vec<ModulationRoute> = Vec::new();
            let mut gain_depths = Vec::new();
            let mut host_in_routes: Vec<HostGainModulationRoute> = Vec::new();
            let mut host_out_routes: Vec<HostGainModulationRoute> = Vec::new();
            let mut host_in_scalar: Vec<ScalarContribution> = Vec::new();
            let mut host_out_scalar: Vec<ScalarContribution> = Vec::new();
            let mut targets_set: Vec<DeviceAutomationTarget> = Vec::new();

            // Resolve target class & validate parameter descriptors/semantics.
            let device_class = classify_device(project, target_device_id)?;
            let view = crate::native_device_view_for_class(device_class, peer.state())?;

            for raw in &raw_routes {
                match raw.target {
                    DeviceAutomationTarget::HostInputGain => {
                        if device_class != NativeDeviceClass::Effect {
                            return Err(Invalid(
                                "host input gain modulation requires an audio effect target",
                            ));
                        }
                        host_in_routes.push(HostGainModulationRoute {
                            source: raw.source_index,
                            amount: raw.amount,
                            range: raw.range,
                        });
                        host_in_scalar.push(ScalarContribution::prepare(
                            raw.source_index,
                            raw.amount,
                            raw.range,
                            raw.fixed_db,
                        )?);
                    }
                    DeviceAutomationTarget::HostOutputGain => {
                        if device_class != NativeDeviceClass::Effect {
                            return Err(Invalid(
                                "host output gain modulation requires an audio effect target",
                            ));
                        }
                        host_out_routes.push(HostGainModulationRoute {
                            source: raw.source_index,
                            amount: raw.amount,
                            range: raw.range,
                        });
                        host_out_scalar.push(ScalarContribution::prepare(
                            raw.source_index,
                            raw.amount,
                            raw.range,
                            raw.fixed_db,
                        )?);
                    }
                    DeviceAutomationTarget::Parameter(param_id) => {
                        let Some(param) = view
                            .parameters
                            .iter()
                            .find(|candidate| candidate.descriptor.id == param_id)
                        else {
                            return Err(Invalid(
                                "cross-device modulation target parameter is unavailable",
                            ));
                        };
                        let semantics = param.semantics.ok_or(Invalid(
                            "cross-device modulation target parameter has no semantics",
                        ))?;
                        if semantics.modulation != ParameterModulation::SampleRate {
                            return Err(Invalid(
                                "cross-device modulation target parameter is not sample-rate modulatable",
                            ));
                        }
                        provider_params.push(param_id);
                        let routes = if raw.fixed_db {
                            &mut gain_depths
                        } else {
                            &mut provider_routes
                        };
                        routes.push(ModulationRoute {
                            source: raw.source_index,
                            target: param_id,
                            amount: raw.amount,
                            range: raw.range,
                        });
                    }
                    DeviceAutomationTarget::HostBypass | DeviceAutomationTarget::Vst3 { .. } => {
                        return Err(Invalid("cross-device modulation target is unsupported"));
                    }
                }
                if !targets_set.contains(&raw.target) {
                    targets_set.push(raw.target);
                }
            }

            // Skip runtime registration if the target device itself is bypassed
            // (validation above already checked parameter/device legality).
            if peer.bypassed() {
                continue;
            }

            // Resolve canonical NativeParameterInputTarget for each distinct target
            // so the owning effect/instrument/MIDI processor prepares its external slot.
            let mut peer_identity = None;
            let mut active_for_runtime = true;
            for &target in &targets_set {
                match crate::native_parameter_input_target(project, target_device_id, target) {
                    Ok(input_target) => {
                        peer_identity = Some(input_target.identity());
                        if !external_targets.contains(&input_target) {
                            external_targets.push(input_target);
                        }
                    }
                    Err(_) => {
                        // Unbound source instruments/effects have no active audio
                        // receiver yet; retain the authored route cleanly.
                        if device_has_unbound_source(project, target_device_id) {
                            active_for_runtime = false;
                            break;
                        }
                        return Err(Invalid(
                            "cross-device modulation target is not eligible for playback",
                        ));
                    }
                }
            }
            if !active_for_runtime {
                continue;
            }
            let Some(identity) = peer_identity else {
                continue;
            };

            provider_params.sort_unstable();
            provider_params.dedup();
            let mut mod_targets = Vec::with_capacity(provider_params.len());
            for param_id in provider_params {
                let param = view
                    .parameters
                    .iter()
                    .find(|candidate| candidate.descriptor.id == param_id)
                    .ok_or(Invalid("cross-device modulation target parameter missing"))?;
                let semantics = param.semantics.ok_or(Invalid(
                    "cross-device modulation parameter semantics missing",
                ))?;
                mod_targets.push(ModulationTarget {
                    descriptor: param.descriptor,
                    semantics,
                    base: param.value,
                });
            }

            let input_base = HostGain::from_db(peer.state().input_gain_db())
                .map_err(|_| Invalid("peer device input gain is invalid"))?;
            let output_base = HostGain::from_db(peer.state().output_gain_db())
                .map_err(|_| Invalid("peer device output gain is invalid"))?;
            let program = PreparedModulation::with_gain_depths(
                &mod_targets,
                &provider_routes,
                &gain_depths,
                source_count,
                (!host_in_routes.is_empty()).then_some((input_base, host_in_routes.as_slice())),
                (!host_out_routes.is_empty()).then_some((output_base, host_out_routes.as_slice())),
            )
            .map_err(|_| Invalid("cross-device modulation program could not be prepared"))?;

            targets_set.sort_unstable();
            targets_set.dedup();

            peer_devices.push(PreparedPeerDevice {
                device_id: target_device_id,
                identity,
                program,
                host_input: (!host_in_scalar.is_empty()).then_some(PreparedHostGainRouteSet {
                    base_normalized: input_base.normalized(),
                    routes: host_in_scalar,
                }),
                host_output: (!host_out_scalar.is_empty()).then_some(PreparedHostGainRouteSet {
                    base_normalized: output_base.normalized(),
                    routes: host_out_scalar,
                }),
                targets: targets_set,
            });
        }

        let mut mixer_targets = Vec::with_capacity(mixer_route_map.len());
        for (target, routes) in mixer_route_map {
            let base = resolve_mixer_base(project, target)?;
            let scale = MixerValueScale::of(target);
            mixer_targets.push(PreparedMixerTarget {
                target,
                base_normalized: scale.to_normalized(base),
                scale,
                routes,
            });
        }

        if peer_devices.is_empty() && mixer_targets.is_empty() {
            return Ok(None);
        }

        Ok(Some(Self {
            meter: Arc::new(DawModulationMeter::new(&source_keys)),
            sources: prepared_sources,
            source_keys,
            peer_devices,
            mixer_targets,
            external_targets,
        }))
    }

    pub fn meter(&self) -> &Arc<DawModulationMeter> {
        &self.meter
    }

    pub(crate) fn external_targets(&self) -> &[crate::NativeParameterInputTarget] {
        &self.external_targets
    }

    pub fn has_main_gain(&self) -> bool {
        self.mixer_targets
            .iter()
            .any(|entry| entry.target == MixerModulationTarget::MainGain)
    }

    pub fn affects_track(&self, track: TrackId) -> bool {
        self.mixer_targets.iter().any(|entry| match entry.target {
            MixerModulationTarget::TrackGain(id)
            | MixerModulationTarget::TrackPan(id)
            | MixerModulationTarget::TrackSend { track: id, .. } => id == track,
            _ => false,
        })
    }

    pub fn affects_return(&self, return_id: ReturnId) -> bool {
        self.mixer_targets.iter().any(|entry| match entry.target {
            MixerModulationTarget::ReturnGain(id) | MixerModulationTarget::ReturnPan(id) => {
                id == return_id
            }
            _ => false,
        })
    }

    pub fn modulated_sends_for_track(&self, track: TrackId) -> impl Iterator<Item = ReturnId> + '_ {
        self.mixer_targets.iter().filter_map(move |entry| {
            if let MixerModulationTarget::TrackSend {
                track: id,
                return_track,
            } = entry.target
                && id == track
            {
                Some(return_track)
            } else {
                None
            }
        })
    }

    pub fn has_peer_devices(&self) -> bool {
        !self.peer_devices.is_empty()
    }

    /// Approximate runtime storage bytes reserved by [`DawModulationRuntime::new`].
    pub(crate) fn runtime_storage_bytes(&self) -> Option<usize> {
        let bank_bytes = self
            .sources
            .len()
            .checked_mul(DAW_MODULATION_CHUNK_FRAMES)?
            .checked_mul(std::mem::size_of::<f32>())?;
        let peer_lanes: usize = self
            .peer_devices
            .iter()
            .map(|peer| peer.targets.len())
            .sum();
        let peer_bytes = peer_lanes
            .checked_mul(
                DAW_MODULATION_CHUNK_FRAMES
                    .checked_mul(std::mem::size_of::<Option<NormalizedAutomationValue>>())?,
            )?
            .checked_add(
                self.peer_devices
                    .len()
                    .checked_mul(std::mem::size_of::<PeerDeviceBuffer>())?,
            )?;
        let mixer_bytes = self
            .mixer_targets
            .len()
            .checked_mul(DAW_MODULATION_CHUNK_FRAMES.checked_mul(std::mem::size_of::<f32>())?)?;
        std::mem::size_of::<DawModulationRuntime>()
            .checked_add(bank_bytes)?
            .checked_add(peer_bytes)?
            .checked_add(mixer_bytes)
    }
}

fn classify_device(project: &Project, device_id: DeviceId) -> Result<NativeDeviceClass, Invalid> {
    if project
        .native_sources()
        .iter()
        .any(|source| source.instrument().id() == device_id)
    {
        return Ok(NativeDeviceClass::Instrument);
    }
    if project.native_sources().iter().any(|source| {
        source
            .pre_instrument_devices()
            .iter()
            .any(|device| device.id() == device_id)
    }) {
        return Ok(NativeDeviceClass::MidiProcessor);
    }
    if project.tracks().iter().any(|track| {
        track
            .midi_processors()
            .iter()
            .any(|device| device.id() == device_id)
    }) {
        return Ok(NativeDeviceClass::MidiProcessor);
    }
    if project.device(device_id).is_some() {
        Ok(NativeDeviceClass::Effect)
    } else {
        Err(Invalid("cross-device modulation target does not exist"))
    }
}

fn device_has_unbound_source(project: &Project, device_id: DeviceId) -> bool {
    project.native_sources().iter().any(|source| {
        source.receiver().is_none()
            && source
                .devices()
                .any(|candidate| candidate.id() == device_id)
    })
}

fn resolve_mixer_base(project: &Project, target: MixerModulationTarget) -> Result<f32, Invalid> {
    match target {
        MixerModulationTarget::TrackGain(track_id) => {
            let track = project
                .track(track_id)
                .ok_or(Invalid("mixer modulation track no longer exists"))?;
            Ok(track.gain())
        }
        MixerModulationTarget::TrackPan(track_id) => {
            let track = project
                .track(track_id)
                .ok_or(Invalid("mixer modulation track no longer exists"))?;
            Ok(track.balance())
        }
        MixerModulationTarget::TrackSend {
            track: track_id,
            return_track,
        } => {
            let track = project
                .track(track_id)
                .ok_or(Invalid("mixer modulation track no longer exists"))?;
            if !project
                .return_tracks()
                .iter()
                .any(|bus| bus.id() == return_track)
            {
                return Err(Invalid("mixer modulation return track no longer exists"));
            }
            let base = track
                .sends()
                .iter()
                .find(|send| send.return_track() == return_track)
                .map_or(0.0, |send| send.gain());
            Ok(base)
        }
        MixerModulationTarget::ReturnGain(return_id) => {
            let bus = project
                .return_tracks()
                .iter()
                .find(|bus| bus.id() == return_id)
                .ok_or(Invalid("mixer modulation return track no longer exists"))?;
            let gain = bus.gain().clamp(0.0, RETURN_GAIN_MAX as f32);
            Ok(gain)
        }
        MixerModulationTarget::ReturnPan(return_id) => {
            if !project
                .return_tracks()
                .iter()
                .any(|bus| bus.id() == return_id)
            {
                return Err(Invalid("mixer modulation return track no longer exists"));
            }
            Ok(0.0)
        }
        MixerModulationTarget::MainGain => Ok(project.master_gain()),
    }
}

struct PeerDeviceBuffer {
    device_id: DeviceId,
    identity: ProcessorInstanceIdentity,
    targets: Vec<DeviceAutomationTarget>,
    lanes: Vec<[Option<NormalizedAutomationValue>; DAW_MODULATION_CHUNK_FRAMES]>,
    frames: usize,
}

impl ExternalParameterAutomation for PeerDeviceBuffer {
    fn frames(&self) -> usize {
        self.frames
    }

    fn targets(&self) -> &[DeviceAutomationTarget] {
        &self.targets
    }

    fn value_at(
        &self,
        target: DeviceAutomationTarget,
        offset: usize,
    ) -> Option<NormalizedAutomationValue> {
        if offset >= self.frames {
            return None;
        }
        let index = self.targets.binary_search(&target).ok()?;
        self.lanes.get(index)?.get(offset).copied().flatten()
    }
}

/// Callback-safe DAW-wide modulation runtime. All buffers are preallocated at
/// construction; rendering performs zero heap allocations.
pub struct DawModulationRuntime {
    prepared: Arc<PreparedDawModulation>,
    sources: ModulationSourceBank,
    peer_buffers: Vec<PeerDeviceBuffer>,
    mixer_buffers: Vec<[f32; DAW_MODULATION_CHUNK_FRAMES]>,
    chunk_frames: usize,
    chunk_offset: usize,
    active: bool,
}

impl DawModulationRuntime {
    /// Allocate and initialize the DAW-wide modulation runtime on the control thread.
    pub fn new(prepared: Arc<PreparedDawModulation>) -> Result<Self, Invalid> {
        let sources = ModulationSourceBank::new(&prepared.sources, DAW_MODULATION_CHUNK_FRAMES)
            .map_err(|_| Invalid("could not construct daw modulation source bank"))?;

        let mut peer_buffers = Vec::new();
        peer_buffers
            .try_reserve_exact(prepared.peer_devices.len())
            .map_err(|_| Invalid("could not reserve daw modulation peer buffers"))?;
        for peer in &prepared.peer_devices {
            let mut targets = Vec::new();
            targets
                .try_reserve_exact(peer.targets.len())
                .map_err(|_| Invalid("could not reserve daw modulation peer targets"))?;
            targets.extend_from_slice(&peer.targets);

            let mut lanes = Vec::new();
            lanes
                .try_reserve_exact(peer.targets.len())
                .map_err(|_| Invalid("could not reserve daw modulation peer lanes"))?;
            lanes.resize(peer.targets.len(), [None; DAW_MODULATION_CHUNK_FRAMES]);

            peer_buffers.push(PeerDeviceBuffer {
                device_id: peer.device_id,
                identity: peer.identity,
                targets,
                lanes,
                frames: 0,
            });
        }

        let mut mixer_buffers = Vec::new();
        mixer_buffers
            .try_reserve_exact(prepared.mixer_targets.len())
            .map_err(|_| Invalid("could not reserve daw modulation mixer buffers"))?;
        mixer_buffers.resize(
            prepared.mixer_targets.len(),
            [0.0; DAW_MODULATION_CHUNK_FRAMES],
        );

        Ok(Self {
            prepared,
            sources,
            peer_buffers,
            mixer_buffers,
            chunk_frames: 0,
            chunk_offset: 0,
            active: false,
        })
    }

    pub fn begin_block(&mut self) {
        self.sources.begin();
        self.chunk_frames = 0;
        self.chunk_offset = 0;
        self.active = true;
    }

    /// Evaluate all DAW-wide modulator sources, peer device parameter curves,
    /// and mixer targets for one chunk (`frames <= 256`) with zero allocations.
    pub fn render_chunk(
        &mut self,
        frames: usize,
        offset: usize,
        clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<(), Invalid> {
        if !self.active || frames > DAW_MODULATION_CHUNK_FRAMES {
            return Err(Invalid("daw modulation render chunk is invalid"));
        }
        if frames == 0 {
            self.chunk_frames = 0;
            self.chunk_offset = offset;
            for peer in &mut self.peer_buffers {
                peer.frames = 0;
            }
            return Ok(());
        }
        self.sources
            .render_chunk_with_clock(frames, clock)
            .map_err(|_| Invalid("daw modulation source bank render failed"))?;

        let source_count = self.prepared.source_keys.len();
        let mut source_slices: [&[f32]; MAX_MODULATION_SOURCES] = [&[]; MAX_MODULATION_SOURCES];
        for (idx, &(source_id, output_id)) in self.prepared.source_keys.iter().enumerate() {
            source_slices[idx] = self
                .sources
                .samples_for_output(source_id, output_id)
                .ok_or(Invalid("daw modulation source samples unavailable"))?;
        }
        let slices = &source_slices[..source_count];

        for (prepared_peer, buffer) in self
            .prepared
            .peer_devices
            .iter()
            .zip(self.peer_buffers.iter_mut())
        {
            let block = prepared_peer
                .program
                .block(None, slices, frames)
                .map_err(|_| Invalid("daw modulation peer block evaluation failed"))?;
            for (lane_idx, &target) in buffer.targets.iter().enumerate() {
                let lane = &mut buffer.lanes[lane_idx][..frames];
                match target {
                    DeviceAutomationTarget::Parameter(param_id) => {
                        for (sample_idx, slot) in lane.iter_mut().enumerate() {
                            *slot = block
                                .normalized_value_at(param_id, sample_idx)
                                .and_then(|v| NormalizedAutomationValue::new(v).ok());
                        }
                    }
                    DeviceAutomationTarget::HostInputGain => {
                        if let Some(host_in) = &prepared_peer.host_input {
                            for (sample_idx, slot) in lane.iter_mut().enumerate() {
                                *slot = host_in.evaluate(slices, sample_idx);
                            }
                        } else {
                            lane.fill(None);
                        }
                    }
                    DeviceAutomationTarget::HostOutputGain => {
                        if let Some(host_out) = &prepared_peer.host_output {
                            for (sample_idx, slot) in lane.iter_mut().enumerate() {
                                *slot = host_out.evaluate(slices, sample_idx);
                            }
                        } else {
                            lane.fill(None);
                        }
                    }
                    DeviceAutomationTarget::HostBypass | DeviceAutomationTarget::Vst3 { .. } => {
                        lane.fill(None);
                    }
                }
            }
            buffer.frames = frames;
        }

        for (prepared_mixer, buffer) in self
            .prepared
            .mixer_targets
            .iter()
            .zip(self.mixer_buffers.iter_mut())
        {
            for (sample_idx, slot) in buffer[..frames].iter_mut().enumerate() {
                *slot = prepared_mixer.evaluate(slices, sample_idx);
            }
        }

        self.chunk_frames = frames;
        self.chunk_offset = offset;
        Ok(())
    }

    pub fn commit_block(&mut self) {
        if self.active {
            if self.chunk_frames > 0 {
                let meter = &self.prepared.meter;
                for (&(source, output), slot) in meter.keys.iter().zip(meter.samples.iter()) {
                    if let Some(reading) = self.sources.reading_for_output(source, output) {
                        slot.publish(reading);
                    }
                }
            }
            let _ = self.sources.commit();
            self.active = false;
            self.chunk_frames = 0;
        }
    }

    pub fn rollback_block(&mut self) {
        self.sources.rollback();
        self.active = false;
        self.chunk_frames = 0;
    }

    pub fn inherit_committed(&mut self, previous: &Self) {
        let _ = self.sources.inherit_committed(&previous.sources);
    }

    /// Borrow a [`ModulationBlock`] directly for one peer device in the
    /// currently rendered chunk.
    pub fn with_peer_modulation_block<R>(
        &self,
        device: DeviceId,
        f: impl FnOnce(ModulationBlock<'_>) -> R,
    ) -> Result<Option<R>, Invalid> {
        if !self.active || self.chunk_frames == 0 {
            return Ok(None);
        }
        let Some(prepared_peer) = self
            .prepared
            .peer_devices
            .iter()
            .find(|peer| peer.device_id == device)
        else {
            return Ok(None);
        };
        let source_count = self.prepared.source_keys.len();
        let mut source_slices: [&[f32]; MAX_MODULATION_SOURCES] = [&[]; MAX_MODULATION_SOURCES];
        for (idx, &(source_id, output_id)) in self.prepared.source_keys.iter().enumerate() {
            source_slices[idx] = self
                .sources
                .samples_for_output(source_id, output_id)
                .ok_or(Invalid("daw modulation source samples unavailable"))?;
        }
        let block = prepared_peer
            .program
            .block(None, &source_slices[..source_count], self.chunk_frames)
            .map_err(|_| Invalid("daw modulation peer block evaluation failed"))?;
        Ok(Some(f(block)))
    }

    #[inline]
    pub fn mixer_value_at(&self, target: MixerModulationTarget, offset: usize) -> Option<f32> {
        self.mixer_values(target)?.get(offset).copied()
    }

    /// Borrow just the current chunk so block renders resolve each target once.
    pub(crate) fn mixer_values(&self, target: MixerModulationTarget) -> Option<&[f32]> {
        let index = self
            .prepared
            .mixer_targets
            .iter()
            .position(|entry| entry.target == target)?;
        self.mixer_buffers.get(index)?.get(..self.chunk_frames)
    }

    #[inline]
    pub fn track_gain_at(&self, track: TrackId, offset: usize) -> Option<f32> {
        self.mixer_value_at(MixerModulationTarget::TrackGain(track), offset)
    }

    #[inline]
    pub fn track_pan_at(&self, track: TrackId, offset: usize) -> Option<f32> {
        self.mixer_value_at(MixerModulationTarget::TrackPan(track), offset)
    }

    #[inline]
    pub fn track_send_at(
        &self,
        track: TrackId,
        return_track: ReturnId,
        offset: usize,
    ) -> Option<f32> {
        self.mixer_value_at(
            MixerModulationTarget::TrackSend {
                track,
                return_track,
            },
            offset,
        )
    }

    #[inline]
    pub fn return_gain_at(&self, return_id: ReturnId, offset: usize) -> Option<f32> {
        self.mixer_value_at(MixerModulationTarget::ReturnGain(return_id), offset)
    }

    #[inline]
    pub fn return_pan_at(&self, return_id: ReturnId, offset: usize) -> Option<f32> {
        self.mixer_value_at(MixerModulationTarget::ReturnPan(return_id), offset)
    }

    #[inline]
    pub fn main_gain_at(&self, offset: usize) -> Option<f32> {
        self.mixer_value_at(MixerModulationTarget::MainGain, offset)
    }

    #[inline]
    pub fn affects_track(&self, track: TrackId) -> bool {
        self.prepared.affects_track(track)
    }

    #[inline]
    pub fn affects_return(&self, return_id: ReturnId) -> bool {
        self.prepared.affects_return(return_id)
    }

    #[inline]
    pub fn has_main_gain(&self) -> bool {
        self.prepared.has_main_gain()
    }

    /// Apply per-sample modulated master gain (preserving mono fold-down) to
    /// `output` when a `MainGain` route is active.
    #[inline]
    pub(crate) fn apply_main_gain(&self, output: &mut [crate::Frame], base_gain: f32, mono: bool) {
        for (sample_idx, frame) in output.iter_mut().enumerate() {
            let gain = self.main_gain_at(sample_idx).unwrap_or(base_gain);
            if mono {
                let sum = (frame[0] + frame[1]) * 0.5 * gain;
                frame[0] = sum;
                frame[1] = sum;
            } else {
                frame[0] *= gain;
                frame[1] *= gain;
            }
        }
    }

    #[inline]
    pub fn has_peer_devices(&self) -> bool {
        self.prepared.has_peer_devices()
    }

    #[inline]
    pub(crate) fn peer_window_for_device(
        &self,
        device: DeviceId,
    ) -> Option<NativeExternalAutomation<'_>> {
        let buffer = self
            .peer_buffers
            .iter()
            .find(|buffer| buffer.device_id == device)?;
        Some(NativeExternalAutomation {
            identity: buffer.identity,
            frame_offset: self.chunk_offset,
            values: buffer,
        })
    }
}

impl NativeExternalAutomationSet for DawModulationRuntime {
    fn window(&self, identity: ProcessorInstanceIdentity) -> Option<NativeExternalAutomation<'_>> {
        let buffer = self
            .peer_buffers
            .iter()
            .find(|buffer| buffer.identity == identity)?;
        Some(NativeExternalAutomation {
            identity,
            frame_offset: self.chunk_offset,
            values: buffer,
        })
    }
}

/// Zero-allocation stack adapter composing optional scalar-automation windows
/// with optional DAW-wide peer-device modulation windows.
#[derive(Clone, Copy)]
pub(crate) struct CombinedExternalAutomation<'a> {
    pub(crate) scalar: Option<&'a crate::scalar_automation::StateSet>,
    pub(crate) daw: Option<&'a DawModulationRuntime>,
}

impl<'a> CombinedExternalAutomation<'a> {
    #[inline]
    pub(crate) fn as_option(&self) -> Option<&dyn NativeExternalAutomationSet> {
        if self.scalar.is_some() || self.daw.is_some() {
            Some(self as &dyn NativeExternalAutomationSet)
        } else {
            None
        }
    }
}

impl NativeExternalAutomationSet for CombinedExternalAutomation<'_> {
    fn window(&self, identity: ProcessorInstanceIdentity) -> Option<NativeExternalAutomation<'_>> {
        if let Some(window) = self.scalar.and_then(|s| s.window(identity)) {
            return Some(window);
        }
        self.daw.and_then(|d| d.window(identity))
    }
}

/// Apply stereo gain + balance to one frame using the canonical
/// [`crate::PreparedTrackMix`] linear balance law.
#[inline]
pub(crate) fn apply_gain_and_pan(frame: crate::Frame, gain: f32, pan: f32) -> crate::Frame {
    let left = gain * (1.0 - pan.max(0.0));
    let right = gain * (1.0 + pan.min(0.0));
    [frame[0] * left, frame[1] * right]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Audio, PreparedRevision, SessionPlayback, SessionPlaybackCommand, SineTable};
    use hex_devices::modulation::{adsr, envelope_follower, lfo};
    use hex_devices::utility::{UTILITY_TYPE_ID, parameter as utility_param};
    use hex_lattice_contract::{DeviceAutomationTarget, ModulationOutputId, ModulationSourceId};
    use hex_project::{
        Command, Created, DeviceCommand, DeviceModulation, DeviceModulationRoute, Editor,
        ElementColor, MixerModulationTarget, ModulationAmount, ModulationDestination,
        ModulationRange, ModulationRouteId, Modulator, Project, TrackCommand,
    };
    use std::collections::BTreeMap;

    fn utility_state() -> hex_lattice_contract::NativeDeviceState {
        crate::default_native_device_state(UTILITY_TYPE_ID).unwrap()
    }

    fn lfo_state(rate_hz: f64) -> hex_lattice_contract::NativeDeviceState {
        lfo::Settings {
            rate: lfo::Rate::Hertz(rate_hz),
            phase: 0.0,
            waveform: lfo::Waveform::Sine,
            ..Default::default()
        }
        .encode()
        .unwrap()
    }

    fn constant_audio_project(
        frames: usize,
        value: f32,
    ) -> (Editor, TrackId, BTreeMap<hex_project::AssetId, Audio>) {
        let mut editor =
            Editor::new(crate::audio_preparation::candidate_test_project(), 16).unwrap();
        let track = editor.project().tracks()[0].id();
        let asset = editor.project().assets().next().unwrap().id();
        // Extend the first clip to cover `frames` samples by looping the 8-frame asset.
        let asset_frames = editor.project().assets().next().unwrap().frames();
        editor
            .execute(Command::from(hex_project::ClipCommand::PlaceClip {
                track,
                asset,
                start: asset_frames,
                duration: (frames as u64).saturating_sub(asset_frames),
                source_offset: 0,
                source_length: asset_frames,
                looping: true,
            }))
            .unwrap();
        let mut assets = BTreeMap::new();
        assets.insert(
            asset,
            Audio::new(48_000, vec![[value, value]; asset_frames as usize]).unwrap(),
        );
        (editor, track, assets)
    }

    fn prepared_playback(
        project: &Project,
        assets: &BTreeMap<hex_project::AssetId, Audio>,
    ) -> SessionPlayback {
        let revision = Arc::new(
            PreparedRevision::prepare(project, assets, Arc::new(SineTable::new()), None).unwrap(),
        );
        SessionPlayback::new(revision).unwrap()
    }

    fn render_project(
        project: &Project,
        assets: &BTreeMap<hex_project::AssetId, Audio>,
        frames: usize,
    ) -> Vec<crate::Frame> {
        let mut playback = prepared_playback(project, assets);
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        let mut out = vec![[0.0; 2]; frames];
        playback.render(&mut out).unwrap();
        out
    }

    #[test]
    fn cross_device_modulation_drives_peer_utility_audibly() {
        let frames = 2_048;
        let (mut editor, audio_track, assets) = constant_audio_project(frames, 0.5);
        let Created::Track(mod_track) = editor
            .execute(Command::from(TrackCommand::AddTrack {
                name: "mod_host".into(),
            }))
            .unwrap()
        else {
            panic!("mod_track");
        };
        let Created::Device(util_a) = editor
            .execute(Command::from(DeviceCommand::InsertDevice {
                track: mod_track,
                before: None,
                state: utility_state(),
            }))
            .unwrap()
        else {
            panic!("util_a");
        };
        let Created::Device(util_b) = editor
            .execute(Command::from(DeviceCommand::InsertDevice {
                track: audio_track,
                before: None,
                state: utility_state(),
            }))
            .unwrap()
        else {
            panic!("util_b");
        };

        let baseline = render_project(editor.project(), &assets, frames);

        let next = editor.project().next_identity();
        let source_id = ModulationSourceId::new(next).unwrap();
        let route_id = ModulationRouteId::new(next + 1).unwrap();
        let bank = DeviceModulation::new(
            vec![Modulator {
                input_track: None,
                scale: Default::default(),
                id: source_id,
                color: ElementColor::default(),
                enabled: true,
                state: lfo_state(24.0),
            }],
            vec![DeviceModulationRoute {
                id: route_id,
                source: source_id,
                output: ModulationOutputId::MAIN,
                destination: ModulationDestination::PeerDevice {
                    device: util_b,
                    device_type: UTILITY_TYPE_ID,
                    target: DeviceAutomationTarget::Parameter(utility_param::GAIN),
                    vst3_class: None,
                },
                amount: ModulationAmount::new(0.5).unwrap(),
                range: ModulationRange::default(),
                enabled: true,
            }],
        )
        .unwrap();
        editor
            .execute(Command::from(DeviceCommand::ReplaceDeviceModulation {
                device: util_a,
                modulation: bank,
            }))
            .unwrap();

        // Verify direct PreparedDawModulation & with_peer_modulation_block query.
        let prepared = Arc::new(
            PreparedDawModulation::prepare(editor.project())
                .unwrap()
                .unwrap(),
        );
        let meter = Arc::clone(prepared.meter());
        let mut runtime = DawModulationRuntime::new(prepared).unwrap();
        let reading = || meter.reading(source_id, ModulationOutputId::MAIN);
        runtime.begin_block();
        runtime.render_chunk(256, 0, None).unwrap();
        assert!(reading().is_none());
        let direct_vals = runtime
            .with_peer_modulation_block(util_b, |block| {
                let v0 = block.normalized_value_at(utility_param::GAIN, 0);
                let v200 = block.normalized_value_at(utility_param::GAIN, 200);
                (v0, v200)
            })
            .unwrap()
            .unwrap();
        assert!(direct_vals.0.is_some() && direct_vals.1.is_some());
        assert_ne!(direct_vals.0, direct_vals.1);
        runtime.commit_block();
        let committed = reading().unwrap();
        let expected_phase = 255. * 24. / editor.project().sample_rate() as f32;
        let Some(hex_lattice::ModulationPosition::Phase(phase)) = committed.position else {
            panic!("missing committed oscillator phase")
        };
        assert!((phase - expected_phase).abs() < 1e-6);
        assert!((committed.sample - (expected_phase * std::f32::consts::TAU).sin()).abs() < 1e-6);
        runtime.begin_block();
        runtime.render_chunk(20, 0, None).unwrap();
        runtime.rollback_block();
        assert_eq!(reading(), Some(committed));

        // Verify end-to-end audible PCM modulation through SessionPlayback::render.
        let modulated = render_project(editor.project(), &assets, frames);
        let max_diff = baseline
            .iter()
            .zip(&modulated)
            .map(|(a, b)| (a[0] - b[0]).abs())
            .fold(0.0_f32, f32::max);
        assert!(
            max_diff > 0.05,
            "expected cross-device modulation to audibly change Utility B gain, max_diff={max_diff}"
        );
    }

    #[test]
    fn curve_ducks_track_gain_then_recovers_in_playback() {
        let frames = 16000;
        let (mut editor, track, assets) = constant_audio_project(frames, 0.5);
        let Created::Device(host) = editor
            .execute(Command::from(DeviceCommand::InsertDevice {
                track,
                before: None,
                state: utility_state(),
            }))
            .unwrap()
        else {
            panic!("host")
        };
        let baseline = render_project(editor.project(), &assets, frames);
        let next = editor.project().next_identity();
        let source = ModulationSourceId::new(next).unwrap();
        let modulation = DeviceModulation::new(
            vec![Modulator {
                input_track: None,
                scale: Default::default(),
                id: source,
                color: ElementColor::default(),
                enabled: true,
                state: hex_devices::modulation::curve::Settings::default()
                    .encode()
                    .unwrap(),
            }],
            vec![DeviceModulationRoute {
                id: ModulationRouteId::new(next + 1).unwrap(),
                source,
                output: ModulationOutputId::MAIN,
                destination: ModulationDestination::Mixer(MixerModulationTarget::TrackGain(track)),
                amount: ModulationAmount::new(1.0).unwrap(),
                range: ModulationRange::default(),
                enabled: true,
            }],
        )
        .unwrap();
        editor
            .execute(Command::from(DeviceCommand::ReplaceDeviceModulation {
                device: host,
                modulation,
            }))
            .unwrap();
        let ducked = render_project(editor.project(), &assets, frames);
        // The meter reports the sample that was applied to the last frame.
        let revision = Arc::new(
            PreparedRevision::prepare(editor.project(), &assets, Arc::new(SineTable::new()), None)
                .unwrap(),
        );
        let plan = revision.arrangement().daw_modulation().unwrap();
        let meter = Arc::clone(plan.meter());
        let mut playback = SessionPlayback::new(revision).unwrap();
        assert_eq!(meter.sample(source, ModulationOutputId::MAIN), None);
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        // Late enough for the duck to have partly recovered.
        let mut out = vec![[0.0; 2]; 8_001];
        playback.render(&mut out).unwrap();
        let sample = meter.sample(source, ModulationOutputId::MAIN).unwrap();
        let target = MixerModulationTarget::TrackGain(track);
        let base = mixer_modulation_position(target, 1.0);
        // The route has full amount and range, so the sample adds unscaled.
        let gain = mixer_modulation_value(target, base + sample);
        assert!(gain > 0.05 && gain < 1.0, "{gain}");
        let heard = out[8_000][0] / baseline[8_000][0];
        assert!((heard - gain).abs() < 1e-3, "heard {heard}, meter {gain}");
        assert!(ducked[128][0].abs() < baseline[128][0].abs() * 0.5);
        assert!(baseline[15000][0].abs() > 0.1);
        assert!((ducked[15000][0] - baseline[15000][0]).abs() < 1e-5);
    }

    fn add_return_and_host(editor: &mut Editor, track: TrackId) -> (ReturnId, DeviceId) {
        let Created::ReturnTrack(ret) = editor
            .execute(Command::from(TrackCommand::AddReturnTrack {
                name: "ret".into(),
            }))
            .unwrap()
        else {
            panic!("ret");
        };
        let Created::Device(host) = editor
            .execute(Command::from(DeviceCommand::InsertDevice {
                track,
                before: None,
                state: utility_state(),
            }))
            .unwrap()
        else {
            panic!("host");
        };
        (ret, host)
    }

    fn modulate_mixer(editor: &mut Editor, host: DeviceId, target: MixerModulationTarget) {
        let next = editor.project().next_identity();
        let source = ModulationSourceId::new(next).unwrap();
        let modulation = DeviceModulation::new(
            vec![Modulator {
                input_track: None,
                scale: Default::default(),
                id: source,
                color: ElementColor::default(),
                enabled: true,
                state: lfo_state(48.0),
            }],
            vec![DeviceModulationRoute {
                id: ModulationRouteId::new(next + 1).unwrap(),
                source,
                output: ModulationOutputId::MAIN,
                destination: ModulationDestination::Mixer(target),
                amount: ModulationAmount::new(1.0).unwrap(),
                range: ModulationRange::default(),
                enabled: true,
            }],
        )
        .unwrap();
        editor
            .execute(Command::from(DeviceCommand::ReplaceDeviceModulation {
                device: host,
                modulation,
            }))
            .unwrap();
    }

    #[test]
    fn track_gain_edit_keeps_main_lfo_in_phase() {
        let (mut editor, track, assets) = constant_audio_project(1024, 0.5);
        let (_, host) = add_return_and_host(&mut editor, track);
        modulate_mixer(&mut editor, host, MixerModulationTarget::MainGain);
        let reference = render_project(editor.project(), &assets, 512);
        let mut playing = prepared_playback(editor.project(), &assets);
        playing.apply(SessionPlaybackCommand::Play).unwrap();
        // Publish mid-cycle, then republish the same edit partway through its ramp.
        let mut warm = [[0.0; 2]; 192];
        playing.render(&mut warm).unwrap();
        assert_eq!(warm, reference[..192]);
        let initial_gain = editor.project().track(track).unwrap().gain();
        editor
            .execute(Command::from(TrackCommand::Gain {
                track,
                gain: initial_gain * 0.5,
            }))
            .unwrap();
        for block in 0..5 {
            if block == 0 || block == 2 {
                let mut next = prepared_playback(editor.project(), &assets);
                next.try_inherit_state_from(&mut playing).unwrap();
                playing = next;
            }
            let mut output = [[0.0; 2]; 64];
            playing.render(&mut output).unwrap();
            for (i, frame) in output.iter().enumerate() {
                let elapsed = block * 64 + i;
                let scale = 1.0 - 0.5 * ((elapsed + 1) as f32 / 240.0).min(1.0);
                let expected = reference[warm.len() + elapsed][0] * scale;
                assert!(
                    (frame[0] - expected).abs() < 1e-5,
                    "frame {elapsed}: {frame:?}, expected {expected}"
                );
            }
        }
    }

    #[test]
    fn send_modulation_preserves_track_gain_ramp() {
        check_send_gain_ramp(false);
    }

    #[test]
    fn live_send_touch_preserves_track_gain_ramp() {
        check_send_gain_ramp(true);
    }

    fn check_send_gain_ramp(live_touch: bool) {
        let (mut editor, track, assets) = constant_audio_project(1_024, 0.5);
        let (ret, host) = add_return_and_host(&mut editor, track);
        if !live_touch {
            modulate_mixer(
                &mut editor,
                host,
                MixerModulationTarget::TrackSend {
                    track,
                    return_track: ret,
                },
            );
        }
        // Isolate the dry output while the send changes.
        editor
            .execute(Command::from(TrackCommand::ToggleReturnMute(ret)))
            .unwrap();
        let mut old = prepared_playback(editor.project(), &assets);
        old.apply(SessionPlaybackCommand::Play).unwrap();
        let mut before = [[0.0; 2]; 64];
        old.render(&mut before).unwrap();
        let level = before[63][0];
        assert!(level > 0.1);
        editor
            .execute(Command::from(TrackCommand::Gain { track, gain: 0.0 }))
            .unwrap();
        let mut next = prepared_playback(editor.project(), &assets);
        next.try_inherit_state_from(&mut old).unwrap();
        if live_touch {
            next.set_mixer_recording_override(
                track.value(),
                crate::MixerRecordingControl::Send(ret.value()),
                0.75,
            )
            .unwrap();
        }
        let mut output = [[0.0; 2]; 256];
        for block in output.chunks_mut(32) {
            next.render(block).unwrap();
        }
        for (i, frame) in output.iter().enumerate() {
            let expected = level * (1.0 - (i + 1) as f32 / 240.0).max(0.0);
            assert!(
                frame.iter().all(|sample| (sample - expected).abs() < 1e-5),
                "frame {i}: {frame:?}, expected {expected}"
            );
        }
    }

    #[test]
    fn neutral_group_preserves_mixer_modulation() {
        let (mut base, track, assets) = constant_audio_project(1024, 0.5);
        let (ret, host) = add_return_and_host(&mut base, track);
        for target in [
            MixerModulationTarget::TrackGain(track),
            MixerModulationTarget::TrackPan(track),
            MixerModulationTarget::TrackSend {
                track,
                return_track: ret,
            },
            MixerModulationTarget::ReturnGain(ret),
            MixerModulationTarget::ReturnPan(ret),
            MixerModulationTarget::MainGain,
        ] {
            let mut editor = Editor::new(base.project().clone(), 16).unwrap();
            if matches!(
                target,
                MixerModulationTarget::ReturnGain(_) | MixerModulationTarget::ReturnPan(_)
            ) {
                editor
                    .execute(Command::from(TrackCommand::SetReturnSend {
                        track,
                        return_track: ret,
                        gain: 0.5,
                    }))
                    .unwrap();
            }
            modulate_mixer(&mut editor, host, target);
            let expected = render_project(editor.project(), &assets, 512);
            assert!(expected.iter().any(|frame| *frame != expected[0]));
            editor
                .execute(Command::from(TrackCommand::GroupTracks {
                    tracks: hex_project::TrackSelectionIds::new(&[track]).unwrap(),
                    name: "neutral".into(),
                }))
                .unwrap();
            for block in [256, 1] {
                let mut playback = prepared_playback(editor.project(), &assets);
                playback.apply(SessionPlaybackCommand::Play).unwrap();
                let mut actual = [[0.0; 2]; 512];
                for chunk in actual.chunks_mut(block) {
                    playback.render(chunk).unwrap();
                }
                for (i, (frame, reference)) in actual.iter().zip(&expected).enumerate() {
                    for side in 0..2 {
                        assert!(
                            (frame[side] - reference[side]).abs() < 1e-5,
                            "{target:?} block {block} frame {i}: {frame:?} vs {reference:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn fixed_db_depth_moves_local_peer_and_mixer_from_their_current_amplitude() {
        use hex_lattice_contract::{NativeDeviceMetadata, ParameterValue};
        for (db, shaped) in [(-20.0_f32, false), (-4.0, false), (-20., true)] {
            for destination in ["local", "peer", "mixer"] {
                let (mut editor, track, assets) = constant_audio_project(1024, 0.125);
                let base = 10.0_f32.powf(db / 20.);
                let mut insert = |gain| {
                    let state = hex_devices::utility::UTILITY_DEFINITION
                        .patch_parameter(
                            &utility_state(),
                            utility_param::GAIN,
                            ParameterValue::Float(gain),
                        )
                        .unwrap();
                    let Created::Device(id) = editor
                        .execute(Command::from(DeviceCommand::InsertDevice {
                            track,
                            before: None,
                            state,
                        }))
                        .unwrap()
                    else {
                        panic!("missing utility")
                    };
                    id
                };
                let host = insert(if destination == "local" { base } else { 1. });
                let target = DeviceAutomationTarget::Parameter(utility_param::GAIN);
                let route = match destination {
                    "local" => ModulationDestination::Device {
                        device_type: UTILITY_TYPE_ID,
                        target,
                        vst3_class: None,
                    },
                    "peer" => ModulationDestination::PeerDevice {
                        device: insert(base),
                        device_type: UTILITY_TYPE_ID,
                        target,
                        vst3_class: None,
                    },
                    _ => {
                        editor
                            .execute(Command::from(TrackCommand::Gain { track, gain: base }))
                            .unwrap();
                        ModulationDestination::Mixer(MixerModulationTarget::TrackGain(track))
                    }
                };
                let baseline = render_project(editor.project(), &assets, 512)[511][0];
                assert!(baseline > 0.);
                let next = editor.project().next_identity();
                let source = ModulationSourceId::new(next).unwrap();
                let high = ModulationAmount::new(1.).unwrap();
                let sign = if db == -20.0 { 1.0 } else { -1.0 };
                let modulation = DeviceModulation::new(
                    vec![Modulator {
                        input_track: None,
                        id: source,
                        scale: hex_project::ModulationScale::new(0.5).unwrap(),
                        color: ElementColor::default(),
                        enabled: true,
                        state: if shaped {
                            // At 1 Hz, phase .6 remains high only with the delayed edge.
                            lfo::Settings {
                                rate: lfo::Rate::Hertz(1.),
                                phase: 0.6,
                                waveform: lfo::Waveform::Square,
                                skew: 0.5,
                                fade_micros: 21_333,
                                bipolar: false,
                                ..Default::default()
                            }
                            .encode()
                            .unwrap()
                        } else {
                            lfo_state(24.)
                        },
                    }],
                    vec![DeviceModulationRoute {
                        id: ModulationRouteId::new(next + 1).unwrap(),
                        source,
                        output: ModulationOutputId::MAIN,
                        destination: route,
                        amount: ModulationAmount::gain_depth(
                            sign * 10.0 / hex_lattice::GAIN_DEPTH_DB,
                        )
                        .unwrap(),
                        range: if shaped {
                            ModulationRange::default()
                        } else {
                            ModulationRange {
                                start: high,
                                end: high,
                            }
                        },
                        enabled: true,
                    }],
                )
                .unwrap();
                editor
                    .execute(Command::from(DeviceCommand::ReplaceDeviceModulation {
                        device: host,
                        modulation,
                    }))
                    .unwrap();
                let output = render_project(editor.project(), &assets, 512)[511][0];
                let fade = if shaped { 511. / 1024. } else { 1. };
                let change_db = 20. * (output / baseline).log10();
                assert!(
                    (change_db - sign * 5. * fade).abs() < 0.001,
                    "{destination} base {db}, measured change {change_db} dB"
                );
                if destination == "mixer" && !shaped {
                    let mut playback = prepared_playback(editor.project(), &assets);
                    playback.apply(SessionPlaybackCommand::Play).unwrap();
                    let mut block = [[0.; 2]; 384];
                    playback.render(&mut block).unwrap();
                    let gain = if db == -20. { 0.5 } else { 0.1 };
                    editor
                        .execute(Command::from(TrackCommand::Gain { track, gain }))
                        .unwrap();
                    let mut next = prepared_playback(editor.project(), &assets);
                    next.try_inherit_state_from(&mut playback).unwrap();
                    next.render(&mut block).unwrap();
                    let expected = output * gain / base;
                    assert!((block[383][0] / expected - 1.).abs() < 1e-4);
                }
            }
        }
    }

    #[test]
    fn mixer_modulation_covers_all_six_targets_and_renders_audibly() {
        let frames = 1_024;
        let (mut editor, track, assets) = constant_audio_project(frames, 0.5);
        let (ret, host) = add_return_and_host(&mut editor, track);

        let next = editor.project().next_identity();
        let source_id = ModulationSourceId::new(next).unwrap();
        let all_targets = [
            MixerModulationTarget::TrackGain(track),
            MixerModulationTarget::TrackPan(track),
            MixerModulationTarget::TrackSend {
                track,
                return_track: ret,
            },
            MixerModulationTarget::ReturnGain(ret),
            MixerModulationTarget::ReturnPan(ret),
            MixerModulationTarget::MainGain,
        ];
        let routes: Vec<_> = all_targets
            .iter()
            .enumerate()
            .map(|(i, &target)| DeviceModulationRoute {
                id: ModulationRouteId::new(next + 1 + i as u64).unwrap(),
                source: source_id,
                output: ModulationOutputId::MAIN,
                destination: ModulationDestination::Mixer(target),
                amount: ModulationAmount::new(0.5).unwrap(),
                range: ModulationRange::default(),
                enabled: true,
            })
            .collect();
        let bank = DeviceModulation::new(
            vec![Modulator {
                input_track: None,
                scale: Default::default(),
                id: source_id,
                color: ElementColor::default(),
                enabled: true,
                state: lfo_state(48.0),
            }],
            routes,
        )
        .unwrap();
        editor
            .execute(Command::from(DeviceCommand::ReplaceDeviceModulation {
                device: host,
                modulation: bank,
            }))
            .unwrap();

        let prepared = Arc::new(
            PreparedDawModulation::prepare(editor.project())
                .unwrap()
                .unwrap(),
        );
        let mut runtime = DawModulationRuntime::new(prepared).unwrap();
        runtime.begin_block();
        runtime.render_chunk(256, 0, None).unwrap();
        for target in all_targets {
            let v0 = runtime.mixer_value_at(target, 0).unwrap();
            let v200 = runtime.mixer_value_at(target, 200).unwrap();
            assert!(v0.is_finite() && v200.is_finite());
            assert!(
                (v0 - v200).abs() > 1e-3,
                "expected {target:?} to modulate over 200 samples: v0={v0}, v200={v200}"
            );
        }
        runtime.commit_block();

        // Render end-to-end and verify stereo pan asymmetry (L != R) and dynamic output.
        let rendered = render_project(editor.project(), &assets, frames);
        let max_lr_diff = rendered
            .iter()
            .map(|f| (f[0] - f[1]).abs())
            .fold(0.0_f32, f32::max);
        assert!(
            max_lr_diff > 0.05,
            "expected TrackPan/ReturnPan modulation to create stereo L/R difference, max_lr_diff={max_lr_diff}"
        );
    }

    #[test]
    fn daw_modulation_runtime_buffers_stay_fixed_across_chunks() {
        let (mut editor, track, _) = constant_audio_project(512, 0.5);
        let Created::Device(util_a) = editor
            .execute(Command::from(DeviceCommand::InsertDevice {
                track,
                before: None,
                state: utility_state(),
            }))
            .unwrap()
        else {
            panic!("util_a");
        };
        let Created::Device(util_b) = editor
            .execute(Command::from(DeviceCommand::InsertDevice {
                track,
                before: None,
                state: utility_state(),
            }))
            .unwrap()
        else {
            panic!("util_b");
        };
        let next = editor.project().next_identity();
        let source_id = ModulationSourceId::new(next).unwrap();
        let bank = DeviceModulation::new(
            vec![Modulator {
                input_track: None,
                scale: Default::default(),
                id: source_id,
                color: ElementColor::default(),
                enabled: true,
                state: lfo_state(10.0),
            }],
            vec![
                DeviceModulationRoute {
                    id: ModulationRouteId::new(next + 1).unwrap(),
                    source: source_id,
                    output: ModulationOutputId::MAIN,
                    destination: ModulationDestination::PeerDevice {
                        device: util_b,
                        device_type: UTILITY_TYPE_ID,
                        target: DeviceAutomationTarget::Parameter(utility_param::GAIN),
                        vst3_class: None,
                    },
                    amount: ModulationAmount::new(0.5).unwrap(),
                    range: ModulationRange::default(),
                    enabled: true,
                },
                DeviceModulationRoute {
                    id: ModulationRouteId::new(next + 2).unwrap(),
                    source: source_id,
                    output: ModulationOutputId::MAIN,
                    destination: ModulationDestination::Mixer(MixerModulationTarget::MainGain),
                    amount: ModulationAmount::new(0.25).unwrap(),
                    range: ModulationRange::default(),
                    enabled: true,
                },
            ],
        )
        .unwrap();
        editor
            .execute(Command::from(DeviceCommand::ReplaceDeviceModulation {
                device: util_a,
                modulation: bank,
            }))
            .unwrap();

        let prepared = Arc::new(
            PreparedDawModulation::prepare(editor.project())
                .unwrap()
                .unwrap(),
        );
        let mut runtime = DawModulationRuntime::new(prepared).unwrap();
        let peer_ptr = runtime.peer_buffers.as_ptr();
        let lane_ptr = runtime.peer_buffers[0].lanes.as_ptr();
        let mixer_ptr = runtime.mixer_buffers.as_ptr();
        let peer_cap = runtime.peer_buffers.capacity();
        let mixer_cap = runtime.mixer_buffers.capacity();

        for _ in 0..8 {
            runtime.begin_block();
            runtime.render_chunk(256, 0, None).unwrap();
            assert!(runtime.main_gain_at(128).is_some());
            assert!(runtime.peer_window_for_device(util_b).is_some());
            runtime.commit_block();
        }
        assert_eq!(runtime.peer_buffers.as_ptr(), peer_ptr);
        assert_eq!(runtime.peer_buffers[0].lanes.as_ptr(), lane_ptr);
        assert_eq!(runtime.mixer_buffers.as_ptr(), mixer_ptr);
        assert_eq!(runtime.peer_buffers.capacity(), peer_cap);
        assert_eq!(runtime.mixer_buffers.capacity(), mixer_cap);
    }

    #[test]
    fn audio_input_and_note_triggered_modulators_are_refused_on_daw_routes() {
        let (mut editor, track, _) = constant_audio_project(512, 0.5);
        let Created::Device(util) = editor
            .execute(Command::from(DeviceCommand::InsertDevice {
                track,
                before: None,
                state: utility_state(),
            }))
            .unwrap()
        else {
            panic!("util");
        };

        // Envelope follower (reads_audio_input) must be refused on DAW routes.
        let next = editor.project().next_identity();
        let source_id = ModulationSourceId::new(next).unwrap();
        let bank = DeviceModulation::new(
            vec![Modulator {
                input_track: None,
                scale: Default::default(),
                id: source_id,
                color: ElementColor::default(),
                enabled: true,
                state: envelope_follower::Settings::default().encode().unwrap(),
            }],
            vec![DeviceModulationRoute {
                id: ModulationRouteId::new(next + 1).unwrap(),
                source: source_id,
                output: ModulationOutputId::MAIN,
                destination: ModulationDestination::Mixer(MixerModulationTarget::MainGain),
                amount: ModulationAmount::new(0.5).unwrap(),
                range: ModulationRange::default(),
                enabled: true,
            }],
        )
        .unwrap();
        editor
            .execute(Command::from(DeviceCommand::ReplaceDeviceModulation {
                device: util,
                modulation: bank,
            }))
            .unwrap();
        let err = PreparedDawModulation::validate(editor.project()).unwrap_err();
        assert!(err.0.contains("audio-input"), "unexpected error: {}", err.0);

        use hex_devices::modulation::{curve, random_hold as random, steps};
        for state in [
            curve::Settings {
                options: curve::Options {
                    unit: curve::Unit::Pitch,
                    trigger: curve::Trigger::Free,
                    ..Default::default()
                },
                ..Default::default()
            }
            .encode()
            .unwrap(),
            steps::Settings {
                options: steps::Options {
                    trigger: steps::Trigger::Advance,
                    ..Default::default()
                },
                ..Default::default()
            }
            .encode()
            .unwrap(),
            random::Settings {
                trigger: random::Trigger::Note,
                ..Default::default()
            }
            .encode()
            .unwrap(),
            adsr::Settings::default().encode().unwrap(),
            lfo::Settings {
                trigger: lfo::Trigger::Note,
                ..Default::default()
            }
            .encode()
            .unwrap(),
            lfo::Settings {
                trigger: lfo::Trigger::RandomNote,
                ..Default::default()
            }
            .encode()
            .unwrap(),
        ] {
            let next = editor.project().next_identity();
            let note_id = ModulationSourceId::new(next).unwrap();
            let note_bank = DeviceModulation::new(
                vec![Modulator {
                    input_track: None,
                    scale: Default::default(),
                    id: note_id,
                    color: ElementColor::default(),
                    enabled: true,
                    state,
                }],
                vec![DeviceModulationRoute {
                    id: ModulationRouteId::new(next + 1).unwrap(),
                    source: note_id,
                    output: ModulationOutputId::MAIN,
                    destination: ModulationDestination::Mixer(MixerModulationTarget::MainGain),
                    amount: ModulationAmount::new(0.5).unwrap(),
                    range: ModulationRange::default(),
                    enabled: true,
                }],
            )
            .unwrap();
            editor
                .execute(Command::from(DeviceCommand::ReplaceDeviceModulation {
                    device: util,
                    modulation: note_bank,
                }))
                .unwrap();
            let err = PreparedDawModulation::validate(editor.project()).unwrap_err();
            assert!(
                err.0.contains("note-triggered"),
                "unexpected error: {}",
                err.0
            );
            let project = editor.project();
            let err = crate::device_modulation::EffectModulation::validate(
                project.device(util).unwrap(),
                project,
            )
            .unwrap_err();
            assert!(err.0.contains("instrument note events"), "{}", err.0);
        }
    }
}
