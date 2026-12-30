//! Exact original-source configurations for ordinary registered instruments.
//!
//! Providers receive only borrowed inventories. Runtime leases are created on control and move
//! with their runtime, including into an outgoing tail; configuration equality never rebinds a
//! carried voice. The revision carries a nonowning set identity, not a source owner.
//! A retained source contributes one configuration at its explicit audio receiver;
//! contributor tracks borrow its provider and never create a second resource lease.
use super::{resident::NativeBankLoan, *};
use crate::{AudioRootStorageLedger, owned_shared::OwnedShared};
use hex_lattice::{DevicePreparationContext, NativeInstrumentRegistry, PreparedNativeInstrument};
use hex_lattice_contract::{DeviceTypeId, NativeDeviceState};
use hex_project::{DeviceId, Project, TrackId};
use std::cell::Cell;
mod pcm;
use pcm::{PcmPublication, PcmPublications};

struct Binding {
    slot: DeviceAssetSlot,
    source: NativeBankLoan,
    source_index: usize,
}
struct Configuration {
    track: TrackId,
    device: DeviceId,
    type_id: DeviceTypeId,
    version: u32,
    input: i32,
    output: i32,
    payload: Vec<u8>,
    bindings: Vec<Binding>,
    factory_inline_bound: usize,
}
impl Configuration {
    fn matches(&self, state: &NativeDeviceState) -> bool {
        self.type_id == state.type_id()
            && self.version == state.state_version()
            && self.input == state.input_gain_millidb()
            && self.output == state.output_gain_millidb()
            && self.payload == state.payload()
            && self.bindings.len() == state.asset_references().len()
            && self
                .bindings
                .iter()
                .zip(state.asset_references())
                .all(|(binding, reference)| {
                    binding.slot == reference.slot
                        && binding.source.catalog.sources[binding.source_index]
                            .identity
                            .asset
                            == reference.asset
                })
    }
    fn visit_backing<'a>(
        &'a self,
        ledger: &mut AudioRootStorageLedger<'a>,
    ) -> Result<u64, AudioStorageError> {
        if !ledger.native_payload_once(self)? {
            return Ok(0);
        }
        ledger.vec(&self.payload)?;
        ledger.vec(&self.bindings)?;
        self.bindings.iter().try_fold(0u64, |frames, binding| {
            frames
                .checked_add(binding.source.visit(ledger)?)
                .ok_or(AudioStorageError::Overflow)
        })
    }
    fn scan_frames(&self) -> Result<u64, ResourcePreparationError> {
        self.bindings.iter().try_fold(0u64, |frames, binding| {
            frames
                .checked_add(
                    binding.source.catalog.sources[binding.source_index]
                        .expected
                        .frames,
                )
                .ok_or(AudioStorageError::Overflow.into())
        })
    }
    fn metadata_bytes(&self) -> Result<usize, ResourcePreparationError> {
        let (payload, overhead) = OwnedShared::<Self>::declared_parts()
            .ok_or(AudioStorageError::UnsupportedConstructor)?;
        quoted_bytes::<Binding>(self.bindings.capacity(), payload)?
            .checked_add(self.payload.capacity())
            .and_then(|n| n.checked_add(overhead))
            .ok_or(AudioStorageError::Overflow.into())
    }
}
impl DeviceResources for Configuration {
    fn len(&self) -> usize {
        self.bindings.len()
    }
    fn slot(&self, slot: DeviceAssetSlot) -> Option<DeviceResourceView<'_>> {
        // Bindings retain NativeDeviceState's unique slot order. Resolve PCM only
        // for the requested pad, including when several pads share one source.
        let index = self
            .bindings
            .binary_search_by_key(&slot, |binding| binding.slot)
            .ok()?;
        self.get(index)
    }
    fn get(&self, index: usize) -> Option<DeviceResourceView<'_>> {
        let binding = self.bindings.get(index)?;
        let fact = binding.source.catalog.sources.get(binding.source_index)?;
        let source = binding.source.bank.source_view(&fact.token).ok()?;
        let pcm = source.resident_frames()?;
        if source.sample_rate() != fact.expected.sample_rate
            || u64::try_from(pcm.len()).ok()? != fact.expected.frames
        {
            return None;
        }
        Some(DeviceResourceView {
            slot: binding.slot,
            identity: fact.identity,
            sample_rate: fact.expected.sample_rate,
            pcm: DeviceResourcePcm::Stereo(pcm),
        })
    }
    fn is_verified_finite(&self, index: usize) -> bool {
        // Every resident source in a `NativeBankLoan` is backed by an immutable
        // `hex_pcm::Audio` verified finite at construction and native ingress.
        self.get(index).is_some()
    }
}

/// Opaque control-side set built only from actual retained or staged original PCM.
/// Empty sets are valid. No sampler type dispatch, decoded-PCM substitute, owning clone or raw
/// bank projection is exposed. Every current/staged/captured set and runtime lease must be charged
/// together before publication; constructing this set alone grants no publication authority.
pub struct PreparedDeviceResources {
    id: u64,
    sample_rate: u32,
    tuning: hex_lattice::TuningTable,
    configurations: Vec<OwnedShared<Configuration>>,
    configuration_handles: Vec<u64>,
    offline_devices: Vec<DeviceId>,
}
impl PreparedDeviceResources {
    /// Select a physical loan only after the new decode has passed catalog
    /// preparation. A path or a prospective project asset number can be reused
    /// for entirely different auditions.
    pub(super) fn matching_original(&self, incoming: &SourceFact) -> Option<&NativeBankLoan> {
        self.configurations
            .iter()
            .flat_map(|config| &config.bindings)
            .find_map(|binding| {
                let original = binding.source.catalog.sources.get(binding.source_index)?;
                (original.identity == incoming.identity
                    && original.expected.sample_rate == incoming.expected.sample_rate
                    && original.expected.frames == incoming.expected.frames)
                    .then_some(&binding.source)
            })
    }

    pub fn prepare_on_control(
        store: &ResidentDeviceAssets,
        project: &Project,
        metadata_bytes: usize,
        cancel: &AtomicBool,
    ) -> Result<Self, ResourcePreparationError> {
        let registry = hex_devices::native_instrument_registry()
            .map_err(|_| ResourcePreparationError::InvalidScope)?;
        Self::prepare_on_control_with_registry(store, project, &registry, metadata_bytes, cancel)
    }
    /// Prepare one immutable original-source configuration set against a
    /// host-supplied instrument registry (including admitted installed packages,
    /// `#3002`). Retains the exact same storage, cancellation, and custody law.
    pub fn prepare_on_control_with_registry(
        store: &ResidentDeviceAssets,
        project: &Project,
        registry: &NativeInstrumentRegistry<'_>,
        metadata_bytes: usize,
        cancel: &AtomicBool,
    ) -> Result<Self, ResourcePreparationError> {
        Self::prepare_with_sources(project, registry, metadata_bytes, cancel, |asset| {
            store
                .assets
                .iter()
                .find(|(id, _)| *id == asset)
                .map(|(_, source)| source)
        })
    }
    pub fn prepare_staged_on_control(
        stage: &StagedNativeAssetView<'_>,
        project: &Project,
        metadata_bytes: usize,
        cancel: &AtomicBool,
    ) -> Result<Self, ResourcePreparationError> {
        let registry = hex_devices::native_instrument_registry()
            .map_err(|_| ResourcePreparationError::InvalidScope)?;
        Self::prepare_with_sources(project, &registry, metadata_bytes, cancel, |asset| {
            stage.loan(asset)
        })
    }
    fn prepare_with_sources<'a>(
        project: &Project,
        registry: &NativeInstrumentRegistry<'_>,
        metadata_bytes: usize,
        cancel: &AtomicBool,
        source_for: impl Fn(AssetId) -> Option<&'a NativeBankLoan>,
    ) -> Result<Self, ResourcePreparationError> {
        cancellation(cancel)?;
        let all_devices = || {
            project
                .tracks()
                .iter()
                .filter(|track| track.receives_source_audio())
                .filter_map(|track| {
                    track
                        .instrument()
                        .filter(|device| !device.state().asset_references().is_empty())
                        .map(|device| (track.id(), device))
                })
        };
        let devices = || {
            all_devices()
                .filter(|(_, device)| !super::device_has_offline_asset(project, device.state()))
        };
        let offline_count = all_devices()
            .filter(|(_, device)| super::device_has_offline_asset(project, device.state()))
            .count();
        let count = devices().count();
        let (configuration_bytes, overhead) = OwnedShared::<Configuration>::declared_parts()
            .ok_or(AudioStorageError::UnsupportedConstructor)?;
        let mut minimum =
            quoted_bytes::<OwnedShared<Configuration>>(count, std::mem::size_of::<Self>())?;
        minimum = minimum
            .checked_add(
                count
                    .checked_mul(std::mem::size_of::<u64>())
                    .ok_or(AudioStorageError::Overflow)?,
            )
            .and_then(|n| {
                n.checked_add(offline_count.checked_mul(std::mem::size_of::<DeviceId>())?)
            })
            .ok_or(AudioStorageError::Overflow)?;
        for (_, device) in devices() {
            if !registry
                .definition(device.state().type_id())
                .is_some_and(|definition| {
                    definition.supports_asset_resources()
                        && definition
                            .resource_factory_inline_bound()
                            .is_some_and(|bytes| bytes != 0)
                })
            {
                return Err(ResourcePreparationError::InvalidScope);
            }
            minimum = minimum
                .checked_add(configuration_bytes)
                .and_then(|n| n.checked_add(overhead))
                .and_then(|n| n.checked_add(device.state().payload().len()))
                .and_then(|n| {
                    n.checked_add(
                        device
                            .state()
                            .asset_references()
                            .len()
                            .checked_mul(std::mem::size_of::<Binding>())?,
                    )
                })
                .ok_or(AudioStorageError::Overflow)?;
        }
        if minimum > metadata_bytes {
            return Err(ResourcePreparationError::MetadataCapacity);
        }
        let mut result = Self {
            id: crate::audio_only_inputs::handle()?,
            sample_rate: project.sample_rate(),
            tuning: project
                .tuning()
                .table()
                .map_err(|_| ResourcePreparationError::InvalidScope)?,
            configurations: Vec::new(),
            configuration_handles: Vec::new(),
            offline_devices: Vec::new(),
        };
        result
            .configurations
            .try_reserve_exact(count)
            .map_err(|_| AudioStorageError::Allocation)?;
        result
            .configuration_handles
            .try_reserve_exact(count)
            .map_err(|_| AudioStorageError::Allocation)?;
        result
            .offline_devices
            .try_reserve_exact(offline_count)
            .map_err(|_| AudioStorageError::Allocation)?;
        for (_, device) in all_devices() {
            if super::device_has_offline_asset(project, device.state()) {
                result.offline_devices.push(device.id());
            }
        }
        for (track, device) in devices() {
            cancellation(cancel)?;
            let state = device.state();
            let mut payload = Vec::new();
            payload
                .try_reserve_exact(state.payload().len())
                .map_err(|_| AudioStorageError::Allocation)?;
            payload.extend_from_slice(state.payload());
            let mut bindings = Vec::new();
            bindings
                .try_reserve_exact(state.asset_references().len())
                .map_err(|_| AudioStorageError::Allocation)?;
            for reference in state.asset_references() {
                cancellation(cancel)?;
                let asset = project
                    .assets()
                    .find(|asset| asset.id().value() == reference.asset.value())
                    .ok_or(ResourcePreparationError::InvalidSource)?
                    .id();
                let source = source_for(asset).ok_or(ResourcePreparationError::InvalidSource)?;
                let source_index = source
                    .catalog
                    .source_index(asset.value())
                    .ok_or(ResourcePreparationError::InvalidSource)?;
                source
                    .bank
                    .source_view(&source.catalog.sources[source_index].token)?;
                bindings.push(Binding {
                    slot: reference.slot,
                    source: source.capture_on_control()?,
                    source_index,
                });
            }
            let factory_inline_bound = registry
                .definition(state.type_id())
                .and_then(|definition| definition.resource_factory_inline_bound())
                .filter(|bytes| *bytes != 0)
                .ok_or(AudioStorageError::UnknownStorage)?;
            let handle = crate::audio_only_inputs::handle()?;
            result
                .configurations
                .push(OwnedShared::new_owned(Configuration {
                    track,
                    device: device.id(),
                    type_id: state.type_id(),
                    version: state.state_version(),
                    input: state.input_gain_millidb(),
                    output: state.output_gain_millidb(),
                    payload,
                    bindings,
                    factory_inline_bound,
                }));
            result.configuration_handles.push(handle);
            if result.metadata_bytes()? > metadata_bytes {
                return Err(ResourcePreparationError::MetadataCapacity);
            }
        }
        cancellation(cancel)?;
        Ok(result)
    }
    pub fn metadata_bytes(&self) -> Result<usize, ResourcePreparationError> {
        self.configurations.iter().try_fold(
            quoted_bytes::<OwnedShared<Configuration>>(
                self.configurations.capacity(),
                std::mem::size_of::<Self>(),
            )?
            .checked_add(
                self.configuration_handles
                    .capacity()
                    .checked_mul(std::mem::size_of::<u64>())
                    .ok_or(AudioStorageError::Overflow)?,
            )
            .and_then(|n| {
                n.checked_add(
                    self.offline_devices
                        .capacity()
                        .checked_mul(std::mem::size_of::<DeviceId>())?,
                )
            })
            .ok_or(AudioStorageError::Overflow)?,
            |bytes, configuration| {
                bytes
                    .checked_add(configuration.metadata_bytes()?)
                    .ok_or(AudioStorageError::Overflow.into())
            },
        )
    }
    pub(super) fn visit<'a>(
        &'a self,
        ledger: &mut AudioRootStorageLedger<'a>,
    ) -> Result<u64, AudioStorageError> {
        ledger.root(self, crate::AudioStorageRole::Current)?;
        ledger.vec(&self.configurations)?;
        ledger.vec(&self.configuration_handles)?;
        ledger.vec(&self.offline_devices)?;
        let mut frames = 0u64;
        for (configuration, handle) in self.configurations.iter().zip(&self.configuration_handles) {
            ledger.shared(
                configuration.arc(),
                configuration.parts(),
                crate::audio_storage::Owner::exclusive(configuration),
                *handle,
                None,
            )?;
            frames = frames
                .checked_add(configuration.visit_backing(ledger)?)
                .ok_or(AudioStorageError::Overflow)?;
        }
        Ok(frames)
    }
    /// Capture the same immutable configuration set for an existing worker job. The scope identity
    /// stays exact; every new physical configuration handle is minted and inventoried separately.
    /// No PCM copy or raw owning Arc projection is exposed. All live captures must be selected in
    /// the caller's control admission union until their actual worker-side destruction completes.
    pub fn capture_on_control(
        &self,
        metadata_bytes: usize,
    ) -> Result<Self, ResourcePreparationError> {
        if self.metadata_bytes()? > metadata_bytes {
            return Err(ResourcePreparationError::MetadataCapacity);
        }
        let mut captured = Self {
            id: self.id,
            sample_rate: self.sample_rate,
            tuning: self.tuning,
            configurations: Vec::new(),
            configuration_handles: Vec::new(),
            offline_devices: Vec::new(),
        };
        captured
            .configurations
            .try_reserve_exact(self.configurations.len())
            .map_err(|_| AudioStorageError::Allocation)?;
        captured
            .configuration_handles
            .try_reserve_exact(self.configurations.len())
            .map_err(|_| AudioStorageError::Allocation)?;
        captured
            .offline_devices
            .try_reserve_exact(self.offline_devices.len())
            .map_err(|_| AudioStorageError::Allocation)?;
        captured
            .offline_devices
            .extend_from_slice(&self.offline_devices);
        for configuration in &self.configurations {
            let handle = crate::audio_only_inputs::handle()?;
            captured
                .configurations
                .push(configuration.clone_on_control());
            captured.configuration_handles.push(handle);
        }
        if captured.metadata_bytes()? > metadata_bytes {
            return Err(ResourcePreparationError::MetadataCapacity);
        }
        Ok(captured)
    }
    pub(crate) fn factory_inline_bound(&self, track: TrackId) -> Option<usize> {
        self.configurations
            .iter()
            .find(|configuration| configuration.track == track)
            .map(|configuration| configuration.factory_inline_bound)
    }
    /// Registry and mutable factory copies can coexist with the scalar proof.
    /// Both rack copies share one immutable pad table. Retained owners are
    /// charged separately from the actual revision in the same control union.
    pub fn compiler_construction_allowance_bytes(&self) -> Result<usize, ResourcePreparationError> {
        use hex_lattice::drum_rack::{DRUM_RACK_TYPE_ID, DrumRackRuntime};
        use hex_lattice::instrument_rack::{INSTRUMENT_RACK_TYPE_ID, InstrumentRackRuntime};

        self.configurations
            .iter()
            .try_fold(0usize, |total, configuration| {
                let extra = if configuration.type_id == hex_devices::sampler::state::TYPE_ID {
                    hex_devices::sampler::PreparedSamplerRuntime::history_retarget_inline_bound()
                } else if configuration.type_id == DRUM_RACK_TYPE_ID {
                    DrumRackRuntime::RETARGET_BYTES + DrumRackRuntime::FACTORY_BACKING_LIMIT
                } else if configuration.type_id == INSTRUMENT_RACK_TYPE_ID {
                    InstrumentRackRuntime::RETARGET_BYTES
                        + InstrumentRackRuntime::FACTORY_BACKING_LIMIT
                } else {
                    0
                };
                configuration
                    .factory_inline_bound
                    .checked_mul(2)
                    .and_then(|bytes| bytes.checked_add(extra))
                    .and_then(|bytes| total.checked_add(bytes))
                    .ok_or(AudioStorageError::Overflow.into())
            })
    }
    /// Quote aggregate PCM-frame visits for the actual bounded compiler factory sites. This is
    /// work, not source extent/storage: each configured instrument (enabled or bypassed) prepares
    /// once per revision and shares that immutable preparation across shared-context, Arrangement,
    /// and Session stages, with two source scans per call. No PCM scan occurs here.
    pub fn compiler_scan_work_on_control(
        &self,
        project: &Project,
    ) -> Result<u64, ResourcePreparationError> {
        self.validate_project(project)
            .map_err(|_| ResourcePreparationError::InvalidScope)?;
        self.configurations
            .iter()
            .try_fold(0u64, |frames, configuration| {
                let _device = project
                    .track(configuration.track)
                    .and_then(|track| track.instrument())
                    .ok_or(ResourcePreparationError::InvalidScope)?;
                frames
                    .checked_add(
                        configuration
                            .scan_frames()?
                            .checked_mul(2)
                            .ok_or(AudioStorageError::Overflow)?,
                    )
                    .ok_or(AudioStorageError::Overflow.into())
            })
    }
    pub(crate) fn id(&self) -> u64 {
        self.id
    }
    pub(crate) fn validate_project(&self, project: &Project) -> Result<(), crate::Invalid> {
        if project.sample_rate() != self.sample_rate
            || project.tuning().table().ok().as_ref() != Some(&self.tuning)
        {
            return Err(crate::Invalid(
                "device resource preparation context differs",
            ));
        }
        let mut count = 0usize;
        let mut offline_count = 0usize;
        for track in project
            .tracks()
            .iter()
            .filter(|track| track.receives_source_audio())
        {
            let Some(device) = track
                .instrument()
                .filter(|device| !device.state().asset_references().is_empty())
            else {
                continue;
            };
            if super::device_has_offline_asset(project, device.state()) {
                if !self.offline_devices.contains(&device.id()) {
                    return Err(crate::Invalid(
                        "offline device differs from its prepared resource set",
                    ));
                }
                offline_count += 1;
                continue;
            }
            if !self.configurations.iter().any(|configuration| {
                configuration.track == track.id()
                    && configuration.device == device.id()
                    && configuration.matches(device.state())
            }) {
                return Err(crate::Invalid(
                    "device configuration differs from its exact resource set",
                ));
            }
            count += 1;
        }
        if count != self.configurations.len() || offline_count != self.offline_devices.len() {
            return Err(crate::Invalid("device resource configuration set differs"));
        }
        Ok(())
    }
    pub(crate) fn lease_on_control(
        &self,
        track: TrackId,
    ) -> Result<Option<PreparedDeviceResourceLease>, ResourcePreparationError> {
        self.configurations
            .iter()
            .find(|configuration| configuration.track == track)
            .map(|configuration| {
                Ok(PreparedDeviceResourceLease {
                    configuration: configuration.clone_on_control(),
                    id: crate::audio_only_inputs::handle()?,
                })
            })
            .transpose()
    }
}

/// One actual runtime's original-source owner. No Clone or public constructor is available.
/// Moving the runtime moves this lease unchanged; its destruction belongs on control.
pub struct PreparedDeviceResourceLease {
    configuration: OwnedShared<Configuration>,
    id: u64,
}
impl PreparedDeviceResourceLease {
    fn visit<'a>(
        &'a self,
        ledger: &mut AudioRootStorageLedger<'a>,
    ) -> Result<u64, AudioStorageError> {
        ledger.shared(
            self.configuration.arc(),
            self.configuration.parts(),
            crate::audio_storage::Owner::exclusive(self),
            self.id,
            None,
        )?;
        self.configuration.visit_backing(ledger)
    }
    pub(crate) fn resources(&self) -> &dyn DeviceResources {
        self.configuration.as_ref()
    }
    pub(crate) fn capture_on_control(&self) -> Result<Self, ResourcePreparationError> {
        Ok(Self {
            configuration: self.configuration.clone_on_control(),
            id: crate::audio_only_inputs::handle()?,
        })
    }
    fn capture_obligation_on_control(
        &self,
    ) -> Result<DeviceResourceLeaseObligation, ResourcePreparationError> {
        Ok(DeviceResourceLeaseObligation {
            configuration: self.configuration.clone_on_control(),
            lease: self.id,
            anchor: crate::audio_only_inputs::handle()?,
            returning: false,
        })
    }
    fn matches_obligation(&self, obligation: &DeviceResourceLeaseObligation) -> bool {
        self.id == obligation.lease
            && std::ptr::eq(
                self.configuration.as_ref(),
                obligation.configuration.as_ref(),
            )
    }
    pub(crate) fn compatible(&self, other: &Self) -> bool {
        self.configuration.bindings.len() == other.configuration.bindings.len()
            && self
                .configuration
                .bindings
                .iter()
                .zip(&other.configuration.bindings)
                .all(|(a, b)| {
                    a.slot == b.slot
                        && a.source_index == b.source_index
                        && std::ptr::eq(a.source.owner.as_ref(), b.source.owner.as_ref())
                })
    }
}

/// One synchronous compiler transaction. Every registry invocation consumes its actual two finite
/// PCM scans before either scan starts. Cancellation is checked at the inventory query separating
/// registry validation from provider binding, and again after provider completion.
pub(crate) struct CompilerDeviceResources<'a> {
    pub(crate) resources: &'a PreparedDeviceResources,
    remaining_scan_frames: Cell<u64>,
    cancel: &'a AtomicBool,
}
impl<'a> CompilerDeviceResources<'a> {
    pub(crate) fn new(
        resources: &'a PreparedDeviceResources,
        max_scan_frames: u64,
        cancel: &'a AtomicBool,
    ) -> Self {
        Self {
            resources,
            remaining_scan_frames: Cell::new(max_scan_frames),
            cancel,
        }
    }
    pub(crate) fn prepare_instrument(
        &self,
        registry: &NativeInstrumentRegistry<'_>,
        device: DeviceId,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Box<dyn PreparedNativeInstrument>, crate::Invalid> {
        let configuration = self
            .resources
            .configurations
            .iter()
            .find(|configuration| configuration.device == device);
        if state.asset_references().is_empty() {
            if configuration.is_some() || self.resources.offline_devices.contains(&device) {
                return Err(crate::Invalid("unexpected device resource configuration"));
            }
            return registry
                .prepare_instrument_with_runtime_limits(
                    state,
                    context,
                    crate::mutable_instrument::runtime_limits(context.sample_rate)?,
                )
                .map_err(|_| crate::Invalid("track instrument state is unsupported"));
        }
        if self.resources.offline_devices.contains(&device) {
            registry
                .migrate_state(state)
                .map_err(|_| crate::Invalid("track instrument state is unsupported"))?;
            return Ok(Box::new(super::OfflineSilentInstrument));
        }
        let configuration = configuration
            .filter(|configuration| configuration.matches(state))
            .ok_or(crate::Invalid(
                "device configuration differs from its exact resource set",
            ))?;
        let work = configuration
            .scan_frames()
            .ok()
            .and_then(|frames| frames.checked_mul(2))
            .and_then(|frames| self.remaining_scan_frames.get().checked_sub(frames))
            .ok_or(crate::Invalid(
                "device resource compiler scan budget exceeded",
            ))?;
        self.remaining_scan_frames.set(work);
        cancellation(self.cancel)
            .map_err(|_| crate::Invalid("device resource preparation cancelled"))?;
        let resources = CancellableResources {
            configuration,
            cancel: self.cancel,
        };
        let result = registry
            .prepare_instrument_with_runtime_limits(
                state,
                &DevicePreparationContext {
                    sample_rate: context.sample_rate,
                    tuning: context.tuning,
                    resources: &resources,
                },
                crate::mutable_instrument::runtime_limits(context.sample_rate)?,
            )
            .map_err(|_| crate::Invalid("track instrument state is unsupported"));
        cancellation(self.cancel)
            .map_err(|_| crate::Invalid("device resource preparation cancelled"))?;
        result
    }
}
struct CancellableResources<'a> {
    configuration: &'a Configuration,
    cancel: &'a AtomicBool,
}
impl DeviceResources for CancellableResources<'_> {
    fn len(&self) -> usize {
        self.configuration.len()
    }
    fn slot(&self, slot: DeviceAssetSlot) -> Option<DeviceResourceView<'_>> {
        if self.cancel.load(Ordering::Relaxed) {
            None
        } else {
            self.configuration.slot(slot)
        }
    }
    fn get(&self, index: usize) -> Option<DeviceResourceView<'_>> {
        if self.cancel.load(Ordering::Relaxed) {
            None
        } else {
            self.configuration.get(index)
        }
    }
    fn is_verified_finite(&self, index: usize) -> bool {
        !self.cancel.load(Ordering::Relaxed) && self.configuration.is_verified_finite(index)
    }
}

impl super::InstrumentResourcePreparation for CompilerDeviceResources<'_> {
    fn device_scope(&self) -> Option<u64> {
        Some(self.resources.id())
    }
    fn prepare(
        &self,
        registry: &NativeInstrumentRegistry<'_>,
        device: DeviceId,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Box<dyn PreparedNativeInstrument>, crate::Invalid> {
        self.prepare_instrument(registry, device, state, context)
    }
}

#[cfg(test)]
mod tests;

mod publication;
use self::publication::DeviceResourceLeaseObligation;
pub(crate) use self::publication::resource_factory_storage_bytes;
pub use self::publication::{
    DeviceResourceAdmission, DeviceResourcePublication, DeviceResourcePublishError,
    MAX_PLAYBACK_DEVICE_RESOURCE_LEASES,
};
