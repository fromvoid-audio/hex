//! Control-side preparation, renewal, storage inspection, and worker teardown
//! for [`NativeEffect`].
use super::*;

impl NativeEffect {
    /// Root calls this only after all graph references and the unique endpoint
    /// loan have returned. Old copied queues/dry history are destroyed on this
    /// control lane; failures retain the exact native/transport custody packet.
    pub(crate) fn into_quiescent_on_control(
        self,
    ) -> Result<(hex_plugin_host::native::Quiescent, NativeEffectRenewal), NativeWorkerStartFailure>
    {
        let Self { inner, callback } = self;
        let NativeEffectInner {
            worker,
            source_metadata,
            state_authority,
            canonical_state_data_bytes: _,
        } = *inner;
        let NativeEffectCallbackInner {
            transport,
            configuration,
            dry,
            ..
        } = *callback.inner;
        let renewal = NativeEffectRenewal {
            binding: configuration.binding,
            identity: configuration.identity,
            sample_rate: configuration.sample_rate,
            prepared: configuration.prepared,
            authored: configuration.authored,
            dense_raw_id: configuration.dense_raw_id,
            unpersisted: configuration.manual_persistence.unpersisted(),
            state_authority,
            canonical_state: configuration.state,
        };
        drop((dry, source_metadata));
        transport
            .into_quiescent_on_control(worker)
            .map(|owner| (owner, renewal))
    }

    pub fn prepare_on_control(
        identity: ProcessorInstanceIdentity,
        instance: Prepared,
    ) -> Result<Self, Error> {
        Self::prepare_retained_on_control(identity, instance)
            .map_err(NativeWorkerStartFailure::finish_on_control)
    }

    /// Preserve the actual source/queue owners on every preparation refusal.
    /// Root must retain the failure until observed native disposal and final
    /// control destruction; successful construction is not graph admission.
    pub fn prepare_retained_on_control(
        identity: ProcessorInstanceIdentity,
        instance: Prepared,
    ) -> Result<Self, NativeWorkerStartFailure> {
        Self::prepare_retained_with_data_limit_on_control(identity, instance, usize::MAX)
    }

    /// Root's known steady DATA check, before dry storage, queues, owner Boxes
    /// or the joining thread are constructed. Includes the native constructor's
    /// original diagnostic allowance; preparation/exchange peaks and opaque
    /// resource reservations remain separate and cannot alone seal
    /// a native publication. Refusal retains the original instance for disposal.
    pub(crate) fn prepare_retained_with_data_limit_on_control(
        identity: ProcessorInstanceIdentity,
        instance: Prepared,
        max_data_bytes: usize,
    ) -> Result<Self, NativeWorkerStartFailure> {
        Self::prepare_retained_with_authored_selection_on_control(
            identity,
            instance,
            max_data_bytes,
            None,
        )
    }

    pub(super) fn preconstruction_data_bytes_on_control(
        instance: &Prepared,
        prepared: PreparedForeignProcessor,
        reserve_dense: bool,
        canonical_state_data_bytes: usize,
    ) -> Option<usize> {
        let source =
            instance.storage_with_authored_capacity_on_control(MAX_FOREIGN_AUTOMATION_TARGETS)?;
        let worker = if reserve_dense {
            NativeWorker::preconstruction_dense_effect_for_source_on_control(source)?
        } else {
            NativeWorker::preconstruction_data_bytes_for_source_on_control(source)?
        };
        worker
            .checked_add(
                (prepared.total_latency_frames() as usize)
                    .checked_mul(std::mem::size_of::<[f32; 2]>())?,
            )?
            .checked_add(EffectSourceMetadata::required_data_bytes(
                instance.configuration(),
            )?)?
            .checked_add(canonical_state_data_bytes)
    }

    /// Query and arm selected raw parameters on the original source before it
    /// moves to the worker. IDs must be sorted and unique. This control-only
    /// preparation grants no graph admission, and refusal preserves custody.
    pub fn prepare_retained_with_authored_selection_on_control(
        identity: ProcessorInstanceIdentity,
        instance: Prepared,
        max_data_bytes: usize,
        authored: Option<(hex_plugin_state::ClassId, &[u32])>,
    ) -> Result<Self, NativeWorkerStartFailure> {
        Self::prepare_with_renewal_on_control(
            identity,
            instance,
            max_data_bytes,
            authored,
            None,
            None,
        )
    }

    pub(crate) fn prepare_with_renewal_on_control(
        identity: ProcessorInstanceIdentity,
        instance: Prepared,
        max_data_bytes: usize,
        authored: Option<(hex_plugin_state::ClassId, &[u32])>,
        renewal: Option<NativeEffectRenewal>,
        requested_dense: Option<u32>,
    ) -> Result<Self, NativeWorkerStartFailure> {
        Self::prepare_with_renewal_and_canonical_on_control(
            identity,
            instance,
            max_data_bytes,
            authored,
            renewal,
            requested_dense,
            None,
        )
    }

    pub(crate) fn prepare_with_renewal_and_canonical_on_control(
        identity: ProcessorInstanceIdentity,
        instance: Prepared,
        max_data_bytes: usize,
        authored: Option<(hex_plugin_state::ClassId, &[u32])>,
        renewal: Option<NativeEffectRenewal>,
        requested_dense: Option<u32>,
        canonical_state: Option<NativeDeviceState>,
    ) -> Result<Self, NativeWorkerStartFailure> {
        let previous_dense = renewal.as_ref().and_then(|old| old.dense_raw_id);
        if previous_dense.is_some_and(|previous| requested_dense.is_some_and(|id| id != previous)) {
            return Err(NativeWorkerStartFailure::retain_source_on_control(
                Error::Protocol("native renewal dense parameter differs"),
                instance,
            ));
        }
        let dense_raw_id = requested_dense.or(previous_dense);
        Self::prepare_with_transport_on_control(
            identity,
            instance,
            max_data_bytes,
            authored,
            renewal,
            dense_raw_id,
            canonical_state,
        )
    }

    /// Reserve one exact continuous raw parameter on the original stereo
    /// effect. The selected raw ID must be included in the source metadata
    /// request. The host still owns graph admission and callback acceptance.
    pub fn prepare_retained_with_dense_parameter_on_control(
        identity: ProcessorInstanceIdentity,
        instance: Prepared,
        max_data_bytes: usize,
        authored: (hex_plugin_state::ClassId, &[u32]),
        dense_raw_id: u32,
    ) -> Result<Self, NativeWorkerStartFailure> {
        Self::prepare_with_transport_on_control(
            identity,
            instance,
            max_data_bytes,
            Some(authored),
            None,
            Some(dense_raw_id),
            None,
        )
    }

    fn prepare_with_transport_on_control(
        identity: ProcessorInstanceIdentity,
        mut instance: Prepared,
        max_data_bytes: usize,
        authored: Option<(hex_plugin_state::ClassId, &[u32])>,
        renewal: Option<NativeEffectRenewal>,
        dense_raw_id: Option<u32>,
        canonical_state: Option<NativeDeviceState>,
    ) -> Result<Self, NativeWorkerStartFailure> {
        let effective_canonical =
            canonical_state.or_else(|| renewal.as_ref().map(|old| old.canonical_state.clone()));
        let mut configuration =
            match Self::configuration_on_control(identity, &instance, effective_canonical) {
                Ok(configuration) => configuration,
                Err(cause) => {
                    return Err(NativeWorkerStartFailure::retain_source_on_control(
                        cause, instance,
                    ));
                }
            };
        if renewal.as_ref().is_some_and(|old| {
            old.identity != identity
                || old.sample_rate != configuration.sample_rate
                || old.binding.root != configuration.binding.root
                || old.binding.instance != configuration.binding.instance
                || old.binding.graph > configuration.binding.graph
                || old.binding.epoch >= configuration.binding.epoch
        }) {
            return Err(NativeWorkerStartFailure::retain_source_on_control(
                Error::Protocol("native renewal source differs"),
                instance,
            ));
        }
        if dense_raw_id.is_some_and(|id| {
            configuration.prepared.is_instrument_profile()
                || authored.is_none_or(|(_, selected)| selected.binary_search(&id).is_err())
        }) {
            return Err(NativeWorkerStartFailure::retain_source_on_control(
                Error::Protocol("native dense parameter selection differs"),
                instance,
            ));
        }
        let (retained, retained_unpersisted, authority) = match renewal {
            Some(old) => {
                // A changed processing profile (quantum, bridge latency, or
                // instrument/effect profile) must be qualified again before old
                // isolated states can reuse this worker. Latency-only and tail
                // updates on the same SDK instance retain state approval.
                let authority =
                    renewal_preserves_state_authority(old.prepared, configuration.prepared)
                        .then_some(old.state_authority);
                (Some(old.authored), Some(old.unpersisted), authority)
            }
            None => (None, None, None),
        };
        let state_authority = match authority
            .map(Ok)
            .unwrap_or_else(hex_lattice_contract::Vst3StateAuthority::new_on_control)
        {
            Ok(authority) => authority,
            Err(_) => {
                return Err(NativeWorkerStartFailure::retain_source_on_control(
                    Error::Protocol("native state approval authorities exhausted"),
                    instance,
                ));
            }
        };
        configuration.state =
            match state_authority.approve_processing_on_control(configuration.state.clone()) {
                Ok(state) => state,
                Err(_) => {
                    return Err(NativeWorkerStartFailure::retain_source_on_control(
                        Error::Protocol("native original processing approval refused"),
                        instance,
                    ));
                }
            };
        configuration.state_verifier = Some(state_authority.verifier());
        // Preserve an already known lease refusal before considering the
        // budget. Worker transfer validates again against a later close/exit.
        if let Err(cause) = instance.validate_worker_transfer_on_control() {
            return Err(NativeWorkerStartFailure::retain_source_on_control(
                cause, instance,
            ));
        }
        let worker_state = instance
            .configuration()
            .restore
            .as_ref()
            .unwrap_or(&instance.ready().initial_state);
        let canonical_state_data_bytes = if configuration
            .state
            .shares_payload_storage_with(worker_state)
        {
            0
        } else {
            configuration.state.payload().len()
        };
        let dry_frames = configuration.prepared.total_latency_frames() as usize;
        // Reserve the actual retirement diagnostics before starting the worker;
        // the unused allowance is not part of its resident storage inventory.
        let known_data = Self::preconstruction_data_bytes_on_control(
            &instance,
            configuration.prepared,
            dense_raw_id.is_some(),
            canonical_state_data_bytes,
        )
        .and_then(|n| n.checked_add(hex_plugin_host::NATIVE_DIAGNOSTIC_DATA_BYTES));
        if known_data.is_none_or(|bytes| bytes > max_data_bytes) {
            return Err(NativeWorkerStartFailure::retain_source_on_control(
                Error::Protocol("native effect data reservation exceeded or unavailable"),
                instance,
            ));
        }
        let mut authored_bases = [None; MAX_FOREIGN_AUTOMATION_TARGETS];
        if let Some((class, ids)) = authored {
            let (capabilities, bases) = match automation::SourceCapabilities::arm(
                &mut instance,
                class,
                ids,
                retained.as_ref(),
            ) {
                Ok(observed) => observed,
                Err(cause) => {
                    return Err(NativeWorkerStartFailure::retain_source_on_control(
                        cause, instance,
                    ));
                }
            };
            configuration.authored = capabilities;
            authored_bases = bases;
        }
        if dense_raw_id.is_some_and(|id| {
            !configuration
                .authored
                .parameters()
                .iter()
                .any(|parameter| parameter.id == id && parameter.steps == 0)
        }) {
            return Err(NativeWorkerStartFailure::retain_source_on_control(
                Error::Protocol("native dense parameter must be continuous"),
                instance,
            ));
        }
        configuration.dense_raw_id = dense_raw_id;
        if let Err(cause) =
            instance.reserve_authored_parameter_capacity_on_control(MAX_FOREIGN_AUTOMATION_TARGETS)
        {
            return Err(NativeWorkerStartFailure::retain_source_on_control(
                cause, instance,
            ));
        }
        if authored.is_none() {
            configuration.authored =
                automation::SourceCapabilities::reserved(instance.configuration().identity.class);
        }
        if let Some(unpersisted) = retained_unpersisted {
            configuration.manual_persistence =
                state_approval::ManualPersistenceTracker::from_renewal(
                    unpersisted,
                    &configuration.authored,
                );
        }
        let mut source_metadata =
            match EffectSourceMetadata::from_configuration(instance.configuration()) {
                Ok(source) => source,
                Err(cause) => {
                    return Err(NativeWorkerStartFailure::retain_source_on_control(
                        cause, instance,
                    ));
                }
            };
        source_metadata.authored_bases = authored_bases;
        source_metadata.dense_parameter = dense_raw_id;
        let mut dry = Vec::new();
        if dry.try_reserve_exact(dry_frames).is_err() || dry.capacity() != dry_frames {
            return Err(NativeWorkerStartFailure::retain_source_on_control(
                Error::Protocol("native effect dry history allocation refused"),
                instance,
            ));
        }
        dry.resize(dry_frames, [0.0; 2]);
        let tail = tail::TailDrain::new(
            instance.ready().tail_frames,
            configuration.prepared.total_latency_frames(),
        );
        let offline = instance.is_offline_on_control();
        let callback_clock = if offline {
            crate::callback_clock::CallbackClock::unavailable()
        } else {
            crate::callback_clock::CallbackClock::prewarm_monotonic()
        };
        let (worker, transport) = if dense_raw_id.is_some() {
            let (worker, callback) =
                NativeWorker::start_retained_dense_effect_on_control(instance)?;
            (worker, EffectTransport::Dense(callback))
        } else {
            let (worker, callback) = NativeWorker::start_retained_on_control(instance)?;
            (worker, EffectTransport::Ordinary(callback))
        };
        Ok(Self {
            inner: Box::new(NativeEffectInner {
                worker,
                source_metadata,
                state_authority,
                canonical_state_data_bytes,
            }),
            callback: NativeEffectCallback::prepared_endpoint(
                configuration,
                transport,
                callback_clock,
                dry,
                tail,
            ),
        })
    }

    pub(super) fn configuration_on_control(
        identity: ProcessorInstanceIdentity,
        instance: &Prepared,
        canonical_state: Option<NativeDeviceState>,
    ) -> Result<Configuration, Error> {
        let config = instance.configuration();
        if config.binding.instance != identity.device_id()
            || !config.sample_rate.is_finite()
            || config.sample_rate <= 0.0
            || config.sample_rate.fract() != 0.0
            || config.sample_rate > f64::from(u32::MAX)
        {
            return Err(Error::Protocol(
                "native effect identity or sample rate differs",
            ));
        }
        // A restored canonical envelope remains original; normalized startup
        // capture is not a replacement edit to the user's saved configuration.
        // When a chain-edit successor restores live captured runtime bytes, the
        // explicit canonical project state stays authoritative for host matching.
        let state = canonical_state.unwrap_or_else(|| {
            config
                .restore
                .as_ref()
                .unwrap_or(&instance.ready().initial_state)
                .clone()
        });
        state
            .require_asset_free_processing()
            .map_err(|_| Error::Protocol("native effect configuration requires assets"))?;
        hex_plugin_state::available(&state, Some(config.identity)).map_err(Error::State)?;
        let prepared = PreparedForeignProcessor::new(
            config.quantum,
            instance.ready().algorithmic_latency_frames,
            u32::from(config.quantum) * 2,
        )
        .map(|prepared| {
            let prepared = if config.input_channels == 0 {
                prepared.with_instrument_profile()
            } else {
                prepared
            };
            prepared.with_output_tail(if instance.ready().tail_frames == u32::MAX {
                hex_lattice::OutputTail::Unbounded
            } else {
                hex_lattice::OutputTail::Finite {
                    // Acceptance is observed on a later physical callback;
                    // a visited endpoint must also finish its complete extent.
                    // Two quanta bound that observation/coverage rounding. This
                    // does not add algorithmic latency or delay audible samples.
                    // SDK u32 + two validated u16 quanta fits this u64 bound.
                    max_tail_frames: u64::from(instance.ready().tail_frames)
                        + u64::from(config.quantum) * 2,
                }
            })
        })
        .and_then(|prepared| prepared.with_binding(config.binding))
        .map_err(|_| Error::Protocol("native effect latency overflow"))?;
        if prepared.total_latency_frames() > hex_engine::compensation::MAX_COMPENSATION_FRAMES {
            return Err(Error::Protocol("native effect latency exceeds graph limit"));
        }
        Ok(Configuration {
            identity,
            binding: config.binding,
            sample_rate: config.sample_rate as u32,
            state,
            prepared,
            authored: automation::SourceCapabilities::default(),
            dense_raw_id: None,
            manual_persistence: state_approval::ManualPersistenceTracker::default(),
            program_revision: std::num::NonZeroU64::new(config.binding.epoch)
                .ok_or(Error::Protocol("native automation source epoch is invalid"))?,
            state_verifier: None,
        })
    }

    pub(crate) fn reserve_program_revision_on_control(
        &mut self,
    ) -> Result<std::num::NonZeroU64, &'static str> {
        self.callback
            .inner
            .configuration
            .reserve_program_revision_on_control()
    }

    pub(crate) fn retire_on_control(
        &mut self,
    ) -> Result<crate::plugin_worker::NativeWorkerRetirement, Error> {
        self.inner.worker.retire_on_control()
    }

    pub fn identity(&self) -> ProcessorInstanceIdentity {
        self.callback.inner.configuration.identity
    }

    pub fn configuration(&self) -> &NativeDeviceState {
        &self.callback.inner.configuration.state
    }

    pub fn binding(&self) -> Binding {
        self.callback.inner.configuration.binding
    }

    pub fn prepared(&self) -> PreparedForeignProcessor {
        self.callback.inner.configuration.prepared
    }

    pub fn finite_tail_frames(&self) -> Option<u64> {
        match self.prepared().output_tail() {
            hex_lattice::OutputTail::Finite { max_tail_frames } => Some(max_tail_frames),
            hex_lattice::OutputTail::Unbounded => None,
        }
    }

    /// Borrow the actual unsplit pair's copied-channel backing. This partial
    /// inventory excludes dry history, state, worker/native owners and all
    /// construction temporaries; it cannot close a Root resource witness.
    pub fn transport_storage_on_control(
        &self,
    ) -> Option<hex_plugin_host::transport::ConstructorStorage> {
        self.callback
            .inner
            .transport
            .storage_on_control(&self.inner.worker)
    }

    /// Immutable source backing from this exact unsplit constructor pair.
    /// Other worker/dry/error resources and preparation peaks remain separate.
    pub fn retained_source_storage_on_control(
        &self,
    ) -> Option<hex_plugin_host::native::PreparedStorage> {
        self.callback
            .inner
            .transport
            .source_storage_on_control(&self.inner.worker)
    }

    /// Inspect the original worker/source/queues plus actual aligned dry Vec
    /// capacity. Equal state is not used to deduplicate payloads: the alias is
    /// established by this private constructor's direct clone of that source.
    /// This still cannot seal publication without diagnostics/peak reservations
    /// and the existing callback loan/return and physical disposal contracts.
    pub fn constructor_storage_on_control(&self) -> Option<NativeEffectStorage> {
        Some(NativeEffectStorage {
            worker: self
                .callback
                .inner
                .transport
                .worker_storage_on_control(&self.inner.worker)?,
            dry_data_bytes: self
                .callback
                .inner
                .dry
                .capacity()
                .checked_mul(std::mem::size_of::<[f32; 2]>())?,
            source_metadata_data_bytes: self.inner.source_metadata.data_bytes()?,
            canonical_state_data_bytes: self.inner.canonical_state_data_bytes,
            state_alias_handles: 1,
        })
    }

    /// Unique owner transfer, never a source/Root/publication ACK. The caller
    /// retains worker control custody until its actual callback carrier returns.
    pub fn into_parts(self) -> (NativeWorker, NativeEffectCallback) {
        (self.inner.worker, self.callback)
    }
}

pub(super) fn renewal_preserves_state_authority(
    old: PreparedForeignProcessor,
    next: PreparedForeignProcessor,
) -> bool {
    old.quantum_frames() == next.quantum_frames()
        && old.bridge_latency_frames() == next.bridge_latency_frames()
        && old.is_instrument_profile() == next.is_instrument_profile()
}

impl NativeEffectCallback {
    pub(super) fn prepared_endpoint(
        configuration: Configuration,
        transport: EffectTransport,
        callback_clock: crate::callback_clock::CallbackClock,
        dry: Vec<[f32; 2]>,
        tail: tail::TailDrain,
    ) -> Self {
        NativeEffectCallback {
            inner: Box::new(NativeEffectCallbackInner {
                configuration,
                transport,
                callback_clock,
                input: [[0.0; 2]; MAX_FRAMES],
                dry_output: [[0.0; 2]; MAX_FRAMES],
                dry,
                dry_cursor: 0,
                concealed_output: false,
                tail,
                bypass: bypass::BypassMix::default(),
                return_bypass_frame: None,
                output_events: super::segment::OutputMidiQueue::new(),
                raw_output_events: hex_plugin_host::transport::Events::default(),
            }),
        }
    }
}
