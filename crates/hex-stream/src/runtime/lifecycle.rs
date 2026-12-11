//! `StreamRuntime` construction, worker spawning, and facade delegation.
use super::*;

pub(super) struct RuntimeSources {
    pub(super) definitions: Vec<SourceDefinition>,
    pub(super) scalar_definitions: Vec<ScalarSourceDefinition>,
    pub(super) granular: Option<crate::worker::granular::PreparedGranular>,
}

impl StreamRuntime {
    pub fn new(
        config: StreamConfig,
        definitions: Vec<SourceDefinition>,
    ) -> Result<Self, StreamRuntimeError> {
        Self::new_inner(
            config,
            definitions,
            #[cfg(test)]
            None,
            #[cfg(feature = "test-support")]
            None,
        )
    }

    /// Construct a real stream worker with one optional test-only page hold.
    #[cfg(feature = "test-support")]
    pub fn new_with_page_gate(
        config: StreamConfig,
        definitions: Vec<SourceDefinition>,
        gate: crate::test_support::PageGate,
    ) -> Result<Self, StreamRuntimeError> {
        Self::new_inner(
            config,
            definitions,
            #[cfg(test)]
            None,
            Some(gate),
        )
    }

    pub(super) fn new_inner(
        config: StreamConfig,
        definitions: Vec<SourceDefinition>,
        #[cfg(test)] test_hooks: Option<crate::worker::TestWorkerHooks>,
        #[cfg(feature = "test-support")] page_gate: Option<crate::test_support::PageGate>,
    ) -> Result<Self, StreamRuntimeError> {
        Self::new_factory(
            config,
            definitions,
            false,
            #[cfg(test)]
            test_hooks,
            #[cfg(feature = "test-support")]
            page_gate,
        )
        .map(|(runtime, _)| runtime)
    }
    /// Mixed resources use the same worker, queues, fixed page pool and exact
    /// pair disposal contract. Scalar readers/projections move to the worker.
    pub fn spawn_with_scalar_sources(
        config: StreamConfig,
        definitions: Vec<SourceDefinition>,
        scalar_definitions: Vec<ScalarSourceDefinition>,
    ) -> Result<Self, StreamRuntimeError> {
        Self::new_factory_with_scalar_sources(
            config,
            definitions,
            scalar_definitions,
            false,
            #[cfg(test)]
            None,
            #[cfg(feature = "test-support")]
            None,
        )
        .map(|(runtime, _)| runtime)
    }
    fn new_factory(
        config: StreamConfig,
        definitions: Vec<SourceDefinition>,
        reserve_disposal: bool,
        #[cfg(test)] test_hooks: Option<crate::worker::TestWorkerHooks>,
        #[cfg(feature = "test-support")] page_gate: Option<crate::test_support::PageGate>,
    ) -> Result<(Self, Option<PreparedStreamDisposal>), StreamRuntimeError> {
        Self::new_factory_with_scalar_sources(
            config,
            definitions,
            Vec::new(),
            reserve_disposal,
            #[cfg(test)]
            test_hooks,
            #[cfg(feature = "test-support")]
            page_gate,
        )
    }
    pub(super) fn new_factory_with_scalar_sources(
        config: StreamConfig,
        definitions: Vec<SourceDefinition>,
        scalar_definitions: Vec<ScalarSourceDefinition>,
        reserve_disposal: bool,
        #[cfg(test)] test_hooks: Option<crate::worker::TestWorkerHooks>,
        #[cfg(feature = "test-support")] page_gate: Option<crate::test_support::PageGate>,
    ) -> Result<(Self, Option<PreparedStreamDisposal>), StreamRuntimeError> {
        Self::new_factory_with_granular(
            config,
            RuntimeSources {
                definitions,
                scalar_definitions,
                granular: None,
            },
            reserve_disposal,
            #[cfg(test)]
            test_hooks,
            #[cfg(feature = "test-support")]
            page_gate,
        )
    }
    /// Route an already prepared/admitted granular bank through this runtime's
    /// existing endpoint and original page pool, alongside raw/scalar sources.
    /// The allowance covers the dedicated worker's listed DATA/known handles;
    /// ordinary runtime and loan metadata DATA remain separate. This blocking
    /// control constructor is not pending aggregate admission. Hosts should use
    /// PendingStreamDomain's combined granular preparation allowance.
    /// At least three pool buffers are required: one granular loan, cached
    /// content and ordinary turnover. Granular admission keeps only one loan
    /// active and reduces the endpoint cache limit by one.
    pub fn spawn_with_granular_sources(
        config: StreamConfig,
        definitions: Vec<SourceDefinition>,
        scalar_definitions: Vec<ScalarSourceDefinition>,
        bank: crate::GranularWorkerBank,
        allowance: crate::GranularWorkerAllowance,
    ) -> Result<Self, StreamRuntimeError> {
        let config = config.validate()?;
        let granular = crate::worker::granular::PreparedGranular::new(bank, config, allowance)?;
        Self::new_factory_with_granular(
            config,
            RuntimeSources {
                definitions,
                scalar_definitions,
                granular: Some(granular),
            },
            false,
            #[cfg(test)]
            None,
            #[cfg(feature = "test-support")]
            None,
        )
        .map(|(runtime, _)| runtime)
    }
    /// Hold the dedicated granular worker before its first active step. Stop
    /// releases this real-worker test hold; raw/scalar service remains live.
    #[cfg(feature = "test-support")]
    pub fn new_with_granular_page_gate(
        config: StreamConfig,
        definitions: Vec<SourceDefinition>,
        scalar_definitions: Vec<ScalarSourceDefinition>,
        bank: crate::GranularWorkerBank,
        allowance: crate::GranularWorkerAllowance,
        gate: crate::test_support::PageGate,
    ) -> Result<Self, StreamRuntimeError> {
        let config = config.validate()?;
        let mut granular = crate::worker::granular::PreparedGranular::new(bank, config, allowance)?;
        granular.gate = Some(gate);
        Self::new_factory_with_granular(
            config,
            RuntimeSources {
                definitions,
                scalar_definitions,
                granular: Some(granular),
            },
            false,
            #[cfg(test)]
            None,
            None,
        )
        .map(|(runtime, _)| runtime)
    }
    pub(super) fn new_factory_with_granular(
        config: StreamConfig,
        sources: RuntimeSources,
        reserve_disposal: bool,
        #[cfg(test)] test_hooks: Option<crate::worker::TestWorkerHooks>,
        #[cfg(feature = "test-support")] page_gate: Option<crate::test_support::PageGate>,
    ) -> Result<(Self, Option<PreparedStreamDisposal>), StreamRuntimeError> {
        let RuntimeSources {
            definitions,
            scalar_definitions,
            granular,
        } = sources;
        let config = config.validate()?;
        let granular_count = granular.as_ref().map_or(0, |g| g.metadata().len());
        if definitions
            .len()
            .checked_add(scalar_definitions.len())
            .and_then(|n| n.checked_add(granular_count))
            .is_none_or(|count| count > config.max_sources)
        {
            return Err(StreamRuntimeError::InvalidConfiguration);
        }
        crate::worker::preparation_data_bound_with_scalar_sources(
            config,
            &definitions,
            definitions.capacity(),
            &scalar_definitions,
            scalar_definitions.capacity(),
        )
        .ok_or(StreamRuntimeError::InvalidConfiguration)?;
        let mut source_keys = Vec::new();
        source_keys
            .try_reserve_exact(definitions.len() + scalar_definitions.len() + granular_count)
            .map_err(|_| StreamRuntimeError::AllocationFailed)?;
        for definition in &definitions {
            if definition.key != definition.metadata.key()
                || source_keys.contains(&hex_engine::StreamResourceKey::from(definition.key))
            {
                return Err(StreamRuntimeError::InvalidConfiguration);
            }
            source_keys.push(definition.key.into());
        }
        for definition in &scalar_definitions {
            let key = hex_engine::StreamResourceKey::from(definition.metadata().key());
            if source_keys.contains(&key) {
                return Err(StreamRuntimeError::InvalidConfiguration);
            }
            source_keys.push(key);
        }
        if let Some(granular) = &granular {
            for source in granular.metadata() {
                let key = hex_engine::StreamResourceKey::from(source.key());
                if source_keys.contains(&key) {
                    return Err(StreamRuntimeError::InvalidConfiguration);
                }
                source_keys.push(key);
            }
        }
        source_keys.sort_unstable();
        let mut free_pages = Vec::new();
        free_pages
            .try_reserve_exact(config.page_buffers)
            .map_err(|_| StreamRuntimeError::AllocationFailed)?;
        let mut transport_data = crate::TransportData::default();
        for _ in 0..config.page_buffers {
            let (page, old_capacity) = PageBuffer::new_with_capacity(false)
                .map_err(|_| StreamRuntimeError::AllocationFailed)?;
            transport_data.page_objects = crate::footprint::add(
                transport_data.page_objects,
                std::mem::size_of_val(page.as_ref()),
            )?;
            transport_data.pcm_boxes = crate::footprint::add(
                transport_data.pcm_boxes,
                page.frames
                    .len()
                    .checked_mul(std::mem::size_of::<hex_engine::Frame>())
                    .ok_or(StreamRuntimeError::AllocationFailed)?,
            )?;
            transport_data.page_boxing_overlap =
                transport_data.page_boxing_overlap.max(old_capacity);
            free_pages.push(page);
        }
        let scalar_backings_len =
            scalar_backing_count(config.page_buffers, scalar_definitions.len());
        let mut free_scalar_backings = Vec::new();
        free_scalar_backings
            .try_reserve_exact(scalar_backings_len)
            .map_err(|_| StreamRuntimeError::AllocationFailed)?;
        transport_data.page_objects = crate::footprint::add(
            transport_data.page_objects,
            free_scalar_backings
                .capacity()
                .checked_mul(std::mem::size_of::<Box<ScalarPayload>>())
                .ok_or(StreamRuntimeError::AllocationFailed)?,
        )?;
        for _ in 0..scalar_backings_len {
            let (payload, old_capacity) = ScalarPayload::new_with_capacity()
                .map_err(|_| StreamRuntimeError::AllocationFailed)?;
            transport_data.page_objects = crate::footprint::add(
                transport_data.page_objects,
                std::mem::size_of_val(payload.as_ref()),
            )?;
            transport_data.scalar_boxes = crate::footprint::add(
                transport_data.scalar_boxes,
                payload
                    .values
                    .len()
                    .checked_mul(std::mem::size_of::<f32>())
                    .ok_or(StreamRuntimeError::AllocationFailed)?,
            )?;
            transport_data.scalar_coverage_boxes = crate::footprint::add(
                transport_data.scalar_coverage_boxes,
                payload
                    .coverage
                    .len()
                    .checked_mul(std::mem::size_of::<u64>())
                    .ok_or(StreamRuntimeError::AllocationFailed)?,
            )?;
            transport_data.page_boxing_overlap =
                transport_data.page_boxing_overlap.max(old_capacity);
            free_scalar_backings.push(payload);
        }
        let (request_tx, request_rx) = RingBuffer::new(config.request_capacity);
        let (ready_tx, ready_rx) = RingBuffer::new(config.ready_capacity);
        let (return_tx, return_rx) = RingBuffer::new(config.return_capacity);
        let (failure_tx, failure_rx) = RingBuffer::new(config.failure_capacity);
        transport_data.queue_slot_data_declared = crate::footprint::sum([
            request_tx
                .buffer()
                .capacity()
                .checked_mul(std::mem::size_of::<crate::endpoint::PageRequest>())
                .ok_or(StreamRuntimeError::AllocationFailed)?,
            ready_tx
                .buffer()
                .capacity()
                .checked_mul(std::mem::size_of::<Box<PageBuffer>>())
                .ok_or(StreamRuntimeError::AllocationFailed)?,
            return_tx
                .buffer()
                .capacity()
                .checked_mul(std::mem::size_of::<Box<PageBuffer>>())
                .ok_or(StreamRuntimeError::AllocationFailed)?,
            failure_tx
                .buffer()
                .capacity()
                .checked_mul(std::mem::size_of::<StreamFailure>())
                .ok_or(StreamRuntimeError::AllocationFailed)?,
        ])
        .ok_or(StreamRuntimeError::AllocationFailed)?;
        transport_data.queue_object_data = crate::footprint::sum([
            std::mem::size_of_val(request_tx.buffer()),
            std::mem::size_of_val(ready_tx.buffer()),
            std::mem::size_of_val(return_tx.buffer()),
            std::mem::size_of_val(failure_tx.buffer()),
        ])
        .ok_or(StreamRuntimeError::AllocationFailed)?;
        transport_data.queue_constructor_supported = crate::footprint::queue_family_supported();
        transport_data.catalog_owner_data = std::mem::size_of::<CatalogOwner>();
        transport_data.stop_flag_data = std::mem::size_of::<WorkerSignal>();
        transport_data.pair_owner_data = std::mem::size_of::<()>();
        let (catalog_sender, catalog_result) = mpsc::sync_channel(1);
        let stop = Arc::new(WorkerSignal::new());
        let thread_stop = Arc::clone(&stop);
        let worker_queues = WorkerQueues {
            requests: request_rx,
            ready: ready_tx,
            returns: return_rx,
            failures: failure_tx,
        };
        #[cfg(test)]
        let worker_finished = Arc::new(AtomicBool::new(false));
        #[cfg(test)]
        let worker_finished_signal = Arc::clone(&worker_finished);
        #[cfg(test)]
        let test_panic = disposal::take_worker_test_panic();
        let pair_id = Arc::new(());
        let mut endpoint = Endpoint::new(
            config.page_buffers,
            config.request_capacity,
            source_keys,
            EndpointQueues {
                request_tx,
                ready_rx,
                return_tx,
                failure_rx,
            },
        )
        .map_err(|_| StreamRuntimeError::AllocationFailed)?;
        if granular.is_some() {
            endpoint
                .reserve_granular_loan_on_control()
                .map_err(|_| StreamRuntimeError::InvalidConfiguration)?;
        }
        let disposal = reserve_disposal
            .then(|| {
                PreparedStreamDisposal::reserve_for_pair(Arc::clone(&pair_id), config.page_buffers)
            })
            .transpose()
            .map_err(|_| StreamRuntimeError::AllocationFailed)?;
        if reserve_disposal {
            // The caller's requested allowance was checked before allocation.
            // Now validate the actual control-side capacities before a live
            // JoinHandle can exist. Worker payload is separately capped by its
            // exact source/manifest/kernel/scratch constructor limits.
            let bound = PendingStreamDomain::preparation_bound_inner(
                config,
                &definitions,
                definitions.capacity(),
                &scalar_definitions,
                scalar_definitions.capacity(),
                granular.as_ref().map(|prepared| prepared.bank()),
                None,
            )?;
            let (worker_data, worker_peak) =
                crate::worker::preparation_data_bound_with_scalar_sources(
                    config,
                    &definitions,
                    definitions.capacity(),
                    &scalar_definitions,
                    scalar_definitions.capacity(),
                )
                .ok_or(StreamRuntimeError::InvalidConfiguration)?;
            let free_handles = free_pages
                .capacity()
                .checked_sub(config.page_buffers)
                .and_then(|n| n.checked_mul(std::mem::size_of::<Box<PageBuffer>>()))
                .ok_or(StreamRuntimeError::AllocationFailed)?;
            let common = crate::footprint::sum([
                endpoint
                    .data_footprint()
                    .bytes()
                    .ok_or(StreamRuntimeError::InvalidConfiguration)?,
                transport_data
                    .bytes()
                    .ok_or(StreamRuntimeError::InvalidConfiguration)?,
                disposal
                    .as_ref()
                    .and_then(PreparedStreamDisposal::metadata_bytes)
                    .ok_or(StreamRuntimeError::InvalidConfiguration)?,
                free_handles,
            ])
            .ok_or(StreamRuntimeError::AllocationFailed)?;
            let granular_extra = granular
                .as_ref()
                .map_or(Some(0), |prepared| {
                    prepared.data().bytes()?.checked_add(
                        prepared.metadata().len().checked_mul(std::mem::size_of::<
                            hex_engine::StreamedSourceMetadata,
                        >())?,
                    )
                })
                .ok_or(StreamRuntimeError::AllocationFailed)?;
            let actual = common
                .checked_add(granular_extra)
                .and_then(|n| n.checked_add(worker_data))
                .ok_or(StreamRuntimeError::AllocationFailed)?;
            let peak = common
                .checked_add(granular_extra)
                .and_then(|n| n.checked_add(worker_peak))
                .and_then(|n| n.checked_add(transport_data.page_boxing_overlap))
                .ok_or(StreamRuntimeError::AllocationFailed)?;
            if actual > bound.retained_data_bytes || peak > bound.construction_peak_data_bytes {
                return Err(StreamRuntimeError::InvalidConfiguration);
            }
        }
        let offline_consumer = config.wake_offline_consumer.then(thread::current);
        let worker = thread::Builder::new()
            .name("hex-stream-worker".to_owned())
            .spawn(move || {
                #[cfg(test)]
                if let Some(payload) = test_panic {
                    std::panic::resume_unwind(payload);
                }
                let pages = run_worker(WorkerInit {
                    config,
                    definitions,
                    scalar_definitions,
                    granular,
                    free_pages,
                    free_scalar_backings,
                    queues: worker_queues,
                    signal: thread_stop,
                    catalog_result: catalog_sender,
                    offline_consumer,
                    #[cfg(test)]
                    test_hooks,
                    #[cfg(feature = "test-support")]
                    page_gate,
                });
                #[cfg(test)]
                worker_finished_signal.store(true, Ordering::Release);
                pages
            })
            .map_err(|_| StreamRuntimeError::WorkerSpawnFailed)?;
        let worker_wake = worker.thread().clone();
        let owner = Arc::new(CatalogOwner {
            transport_data,
            config,
            stop,
            worker_wake,
            worker: Mutex::new(Some(worker)),
            catalog_state: Mutex::new(CatalogState {
                receiver: catalog_result,
                result: None,
            }),
            #[cfg(test)]
            worker_finished,
        });
        Ok((
            Self {
                control: Some(StreamControl {
                    pair_id: Arc::clone(&pair_id),
                    owner: Arc::clone(&owner),
                }),
                pages: Some(StreamCallbackPages {
                    pair_id,
                    endpoint,
                    max_ready_pages_per_pump: config.max_ready_pages_per_pump,
                    _owner: owner,
                }),
            },
            disposal,
        ))
    }

    /// Separate control lifecycle from the callback-borrowed page endpoint.
    /// A failed extraction returns this still-owning facade intact.
    // Returning the intact facade on an impossible partial state is part of
    // the consuming extraction contract, so this error intentionally owns both
    // large halves rather than boxing them or dropping one.
    #[allow(clippy::result_large_err)]
    pub fn split(mut self) -> Result<(StreamControl, StreamCallbackPages), Self> {
        match (self.control.take(), self.pages.take()) {
            (Some(control), Some(pages)) => Ok((control, pages)),
            (control, pages) => {
                self.control = control;
                self.pages = pages;
                Err(self)
            }
        }
    }

    pub fn wait_until_ready(&mut self, timeout: Duration) -> Result<(), StreamRuntimeError> {
        self.control
            .as_mut()
            .ok_or(StreamRuntimeError::WorkerUnavailable)?
            .wait_until_ready(timeout)
    }

    pub fn catalog_ready(&self) -> bool {
        self.control
            .as_ref()
            .is_some_and(StreamControl::catalog_ready)
    }

    pub fn catalog_footprint(&self) -> Option<CatalogFootprint> {
        self.control
            .as_ref()
            .and_then(StreamControl::catalog_footprint)
    }

    pub fn pump_ready(&mut self, limit: usize) -> usize {
        self.pages
            .as_mut()
            .map_or(0, |pages| pages.pump_ready(limit))
    }

    pub fn take_failures(&mut self, output: &mut [StreamFailure]) -> usize {
        self.pages
            .as_mut()
            .map_or(0, |pages| pages.take_failures(output))
    }

    pub fn stats(&self) -> crate::endpoint::EndpointStats {
        self.pages.as_ref().map_or_else(
            crate::endpoint::EndpointStats::default,
            StreamCallbackPages::stats,
        )
    }

    pub fn wake_worker(&self) {
        if let Some(control) = self.control.as_ref() {
            control.wake_worker();
        }
    }

    /// Actual simultaneous cache capacity. The worker retains a turnover page;
    /// this scalar is only a bound, never source readiness or native authority.
    pub fn page_capacity(&self) -> usize {
        self.pages
            .as_ref()
            .map_or(0, |pages| pages.endpoint.cache_capacity())
    }

    pub fn pin_pages(&mut self, keys: &[crate::PageKey]) -> bool {
        self.pages
            .as_mut()
            .is_some_and(|pages| pages.pin_pages(keys))
    }

    pub fn request_pages_bounded(&mut self, keys: &[crate::PageKey]) -> bool {
        self.pages
            .as_mut()
            .is_some_and(|pages| pages.request_pages_bounded(keys))
    }

    pub fn unpin_all(&mut self) {
        if let Some(pages) = self.pages.as_mut() {
            pages.unpin_all();
        }
    }

    /// Stops and joins the worker and explicitly accounts for every pool box.
    pub fn shutdown(mut self) -> Result<PagePoolReport, StreamRuntimeError> {
        let Some(control) = self.control.take() else {
            return Err(StreamRuntimeError::WorkerUnavailable);
        };
        let Some(pages) = self.pages.take() else {
            drop(control);
            return Err(StreamRuntimeError::WorkerUnavailable);
        };
        control.shutdown(pages).map_err(|error| match error {
            ShutdownError::PairMismatch(_) => StreamRuntimeError::InvalidConfiguration,
            ShutdownError::Busy(_) => StreamRuntimeError::CatalogBusy,
            ShutdownError::Runtime(error) => error,
        })
    }
}
