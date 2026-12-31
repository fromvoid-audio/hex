//! Custody preparation, progress, advancement, and recovery for native sources.
use super::root::native_pool_preflight;
use super::*;

pub(super) fn validate_canonical_state_input(
    canonical_state: Option<&NativeDeviceState>,
    has_restore: bool,
    identity: hex_plugin_state::Identity,
) -> Result<usize, crate::prepared::NativeControlError> {
    use crate::prepared::NativeControlError;
    let Some(canonical) = canonical_state else {
        return Ok(0);
    };
    if !has_restore {
        return Err(NativeControlError::failed(
            "native canonical state requires a restore state",
        ));
    }
    canonical
        .require_asset_free_processing()
        .map_err(|_| NativeControlError::failed("native canonical state requires assets"))?;
    hex_plugin_state::available(canonical, Some(identity))
        .map_err(|error| NativeControlError::failed(error.to_string()))?;
    Ok(canonical.payload().len())
}

crate::include_vst3_sdk_tests! {
    impl Custody {
        pub(in crate::candidate_custody) fn begin_native_source(
            &self,
            request: NativeSourcePreparationRequest<'_>,
        ) -> Result<Binding, crate::prepared::NativeControlError> {
            self.begin_native_source_with_canonical(request, None)
        }

        pub(super) fn begin_native_source_between(
            &self,
            request: NativeSourcePreparationRequest<'_>,
            make_cancellation: impl FnOnce() -> Result<
                native::PreparationCancellation,
                hex_plugin_host::Error,
            >,
            after_reservation: impl FnOnce(),
        ) -> Result<Binding, crate::prepared::NativeControlError> {
            self.begin_native_source_with_canonical_between(
                request,
                None,
                make_cancellation,
                after_reservation,
            )
        }
    }
}

impl Custody {
    pub(in crate::candidate_custody) fn configure_native_sources(
        &self,
        capacity: usize,
        limits: NativeSourceDataReservation,
    ) -> Result<(), crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        limits.validate().map_err(NativeControlError::failed)?;
        if capacity == 0 || capacity > MAX_SOURCES {
            return Err(NativeControlError::failed(
                "native preparation capacity is invalid",
            ));
        }
        let resources = resources::PoolResources::new(capacity).ok_or_else(|| {
            NativeControlError::failed("native source resource reservation overflow")
        })?;
        let Ok(mut work) = self.work.try_lock() else {
            return Err(NativeControlError::PreparationBusy);
        };
        let quote = capacity
            .checked_mul(std::mem::size_of::<Slot>() + std::mem::size_of::<Execution>())
            .ok_or_else(|| NativeControlError::failed("native preparation metadata overflow"))?;
        let retained = capacity
            .checked_mul(limits.max_retained_data_bytes)
            .ok_or_else(|| NativeControlError::failed("native source reservation overflow"))?;
        let peak = capacity
            .checked_mul(limits.max_construction_peak_data_bytes)
            .ok_or_else(|| NativeControlError::failed("native source reservation overflow"))?;
        let (retained_quote, peak_quote) = limits
            .pool_data_bytes(capacity)
            .ok_or_else(|| NativeControlError::failed("native source reservation overflow"))?;
        {
            let bank = lock(&self.bank);
            native_pool_preflight(&bank, retained_quote, peak_quote, resources.shared_handles)
                .map_err(NativeControlError::failed)?;
        }
        let mut slots = Vec::new();
        let mut cells = Vec::new();
        slots
            .try_reserve_exact(capacity)
            .map_err(|_| NativeControlError::failed("native preparation allocation refused"))?;
        cells
            .try_reserve_exact(capacity)
            .map_err(|_| NativeControlError::failed("native preparation allocation refused"))?;
        if slots.capacity() != capacity || cells.capacity() != capacity {
            return Err(NativeControlError::failed(
                "native preparation allocator capacity differs",
            ));
        }
        slots.resize_with(capacity, Slot::vacant);
        cells.resize_with(capacity, Execution::default);
        let mut bank = lock(&self.bank);
        if let Err(error) =
            native_pool_preflight(&bank, retained_quote, peak_quote, resources.shared_handles)
        {
            drop(bank); // Refused temporary allocation drops outside the ordinary lock.
            return Err(NativeControlError::failed(error));
        }
        bank.sources = Bank {
            slots,
            next_epoch: 1,
            limits: Some(limits),
            retained_reserved: retained,
            peak_reserved: peak,
            resources: Some(resources),
        };
        bank.metadata_bytes += quote;
        work.sources = Work { cells };
        Ok(())
    }

    pub(in crate::candidate_custody) fn begin_native_source_with_canonical(
        &self,
        request: NativeSourcePreparationRequest<'_>,
        canonical_state: Option<NativeDeviceState>,
    ) -> Result<Binding, crate::prepared::NativeControlError> {
        self.begin_native_source_with_canonical_between(
            request,
            canonical_state,
            native::PreparationCancellation::new_on_control,
            || {},
        )
    }

    fn begin_native_source_with_canonical_between(
        &self,
        request: NativeSourcePreparationRequest<'_>,
        canonical_state: Option<NativeDeviceState>,
        make_cancellation: impl FnOnce() -> Result<
            native::PreparationCancellation,
            hex_plugin_host::Error,
        >,
        after_reservation: impl FnOnce(),
    ) -> Result<Binding, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        let mut work = self
            .work
            .try_lock()
            .map_err(|_| NativeControlError::PreparationBusy)?;
        let mut request = request;
        let index = self.reserve_source(&work.sources, &mut request, canonical_state.as_ref())?;
        let binding = request.preparation.binding;
        let cell = &mut work.sources.cells[index];
        cell.canonical_state = canonical_state;
        self.construct_source(
            index,
            Some(cell),
            request,
            make_cancellation,
            after_reservation,
        );
        Ok(binding)
    }

    /// Keep the execution lock across both starts. Each constructor gets one
    /// reserved cell and cancellation pair, never a loan on the other's worker.
    pub(in crate::candidate_custody) fn begin_source_pair(
        &self,
        [mut first, mut second]: [NativeSourcePreparationRequest<'_>; 2],
        first_start: impl FnOnce(),
        second_start: impl FnOnce() + Send,
    ) -> Result<[Binding; 2], crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        let mut work = self
            .work
            .try_lock()
            .map_err(|_| NativeControlError::PreparationBusy)?;
        let a = self.reserve_source(&work.sources, &mut first, None)?;
        let b = self
            .reserve_source(&work.sources, &mut second, None)
            .inspect_err(|_| {
                // Neither constructor has run. The epoch stays consumed.
                lock(&self.bank).sources.slots[a] = Slot::vacant();
            })?;
        let bindings = [first.preparation.binding, second.preparation.binding];
        let Ok([left, right]) = work.sources.cells.get_disjoint_mut([a, b]) else {
            let mut bank = lock(&self.bank);
            bank.sources.slots[a] = Slot::vacant();
            bank.sources.slots[b] = Slot::vacant();
            return Err(NativeControlError::failed(
                "native preparation cells overlap",
            ));
        };
        let mut other = Some(move || {
            self.construct_source(
                b,
                Some(right),
                second,
                native::PreparationCancellation::new_on_control,
                second_start,
            );
        });
        std::thread::scope(|scope| {
            let _thread = std::thread::Builder::new().spawn_scoped(scope, || {
                if let Some(run) = other.take() {
                    run();
                }
            });
            self.construct_source(
                a,
                Some(left),
                first,
                native::PreparationCancellation::new_on_control,
                first_start,
            );
        });
        // Thread creation can fail under resource pressure. Finish serially.
        if let Some(run) = other {
            run();
        }
        Ok(bindings)
    }

    fn reserve_source(
        &self,
        work: &Work,
        request: &mut NativeSourcePreparationRequest<'_>,
        canonical: Option<&NativeDeviceState>,
    ) -> Result<usize, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        let identity = request.identity;
        let graph = request.graph;
        let source = &request.source;
        let restore = &request.restore;
        let build = request.build;
        let canonical_bytes =
            validate_canonical_state_input(canonical, restore.is_some(), source.identity())?;
        let storage_bound = source
            .preparation_storage_bound_on_control(build, restore.as_ref())
            .ok_or_else(|| {
                NativeControlError::failed("native source input storage is invalid or overflowing")
            })?;
        let (index, binding) =
            {
                let mut bank = lock(&self.bank);
                if !self.enabled() || bank.closing || graph == 0 {
                    return Err(NativeControlError::failed(
                        "native preparation is closing or invalid",
                    ));
                }
                let limits = bank.sources.limits.ok_or_else(|| {
                    NativeControlError::failed("native source data is not reserved")
                })?;
                if storage_bound
                    .input_data_bytes
                    .checked_add(canonical_bytes)
                    .is_none_or(|bytes| bytes > limits.max_retained_data_bytes)
                {
                    return Err(NativeControlError::failed(
                        "native source input exceeds retained data reservation",
                    ));
                }
                if storage_bound
                    .max_retained_data_bytes()
                    .checked_add(canonical_bytes)
                    .is_none_or(|bytes| bytes > limits.max_retained_data_bytes)
                {
                    return Err(NativeControlError::failed(
                        "native preparation exceeds retained data reservation",
                    ));
                }
                if storage_bound
                    .base_peak_data_bytes()
                    .and_then(|bytes| bytes.checked_add(canonical_bytes))
                    .ok_or_else(|| {
                        NativeControlError::failed("native preparation peak storage overflow")
                    })?
                    > limits.max_construction_peak_data_bytes
                {
                    return Err(NativeControlError::failed(
                        "native preparation exceeds known peak data reservation",
                    ));
                }
                let Some(index) = bank
                    .sources
                    .slots
                    .iter()
                    .position(|s| s.phase == Phase::Vacant)
                else {
                    // Evict any idle parked warm scratch slot so normal source
                    // preparation never stalls behind a cached scratch helper.
                    let evicted = bank.sources.evict_idle_warm_scratch(|_| true);
                    drop(bank);
                    if let Some(cancel) = evicted {
                        cancel.cancel_on_control();
                    }
                    return Err(NativeControlError::failed(
                        "native preparation cells are full",
                    ));
                };
                let binding = Binding {
                    root: bank.root,
                    instance: identity.device_id(),
                    graph,
                    epoch: bank.sources.next_epoch,
                };
                let next = bank.sources.next_epoch.checked_add(1).ok_or_else(|| {
                    NativeControlError::failed("native preparation epoch exhausted")
                })?;
                if work
                    .cells
                    .get(index)
                    .is_none_or(|c| c.owner.is_some() || c.pending)
                {
                    return Err(NativeControlError::failed(
                        "native preparation destination is occupied",
                    ));
                }
                let slot = &mut bank.sources.slots[index];
                slot.binding = Some(binding);
                slot.identity = Some(identity);
                // Root creates and retains its own pair after reserving this cell.
                slot.cancellation = None;
                slot.starting = true;
                slot.retiring = false;
                slot.phase = Phase::Reserved;
                bank.sources.next_epoch = next;
                (index, binding)
            };
        request.preparation.binding = binding;
        Ok(index)
    }

    fn construct_source(
        &self,
        index: usize,
        mut cell: Option<&mut Execution>,
        request: NativeSourcePreparationRequest<'_>,
        make_cancellation: impl FnOnce() -> Result<
            native::PreparationCancellation,
            hex_plugin_host::Error,
        >,
        after_reservation: impl FnOnce(),
    ) {
        if let Some(cell) = cell.as_deref_mut() {
            cell.pending = true;
        }
        let NativeSourcePreparationRequest {
            build,
            source,
            preparation,
            restore,
            trust,
            timings,
            ..
        } = request;
        let result = make_cancellation().map(|cancellation| {
            let cancel = {
                let mut bank = lock(&self.bank);
                let closing = bank.closing;
                let slot = &mut bank.sources.slots[index];
                slot.cancellation = Some(cancellation.token_on_control());
                if closing || slot.retiring {
                    slot.request_cancellation()
                } else {
                    None
                }
            };
            if let Some(cancel) = cancel {
                cancel.cancel_on_control();
            }
            catch_unwind(AssertUnwindSafe(|| {
                after_reservation();
                match restore {
                    Some(state) => Pending::prepare_restored_retained_on_control(
                        build,
                        source,
                        preparation,
                        state,
                        cancellation,
                        trust,
                    ),
                    None => Pending::prepare_retained_on_control(
                        build,
                        source,
                        preparation,
                        cancellation,
                        trust,
                        timings,
                    ),
                }
            }))
        });

        // Synchronous constructors already own their cell. A paused monitor
        // reserves its slot first and takes execution custody only to commit.
        // The starting flag excludes retirement and reuse throughout startup.
        let mut work;
        let cell = match cell {
            Some(cell) => cell,
            None => {
                work = lock(&self.work);
                &mut work.sources.cells[index]
            }
        };
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                // This exact production factory failed before the native
                // constructor was invoked. No instance was ever started.
                cell.error = Some(error);
                cell.canonical_state = None;
                cell.disposal = Some(PreparationDisposal::NoInstance);
                cell.pending = false;
                let mut bank = lock(&self.bank);
                let slot = &mut bank.sources.slots[index];
                slot.starting = false;
                slot.retiring = true;
                slot.phase = Phase::Complete;
                return;
            }
        };
        let facts = match result {
            Ok(Ok(owner)) => {
                let facts = owner.facts();
                cell.owner = Some(Owner::Pending(Box::new(owner)));
                Some(facts)
            }
            Ok(Err(owner)) => {
                cell.constructor_refused = true;
                cell.owner = Some(Owner::Refused(owner));
                None
            }
            Err(payload) => {
                cell.first_panic = Some(payload);
                self.fail_native_source(index);
                return;
            }
        };
        cell.pending = false;
        let mut bank = lock(&self.bank);
        let closing = bank.closing;
        let slot = &mut bank.sources.slots[index];
        slot.starting = false;
        slot.facts = facts;
        slot.retiring |= closing || facts.is_none();
        slot.phase = if facts.is_some() {
            Phase::Accepted
        } else {
            Phase::Cleaning
        };
    }

    pub(in crate::candidate_custody) fn native_source_progress(
        &self,
        binding: Binding,
    ) -> Option<NativeSourcePreparationProgress> {
        let bank = self.bank.try_lock().ok()?;
        let slot = &bank.sources.slots[bank.sources.index(binding)?];
        Some(match slot.phase {
            Phase::Failed => NativeSourcePreparationProgress::Failed,
            Phase::Complete => NativeSourcePreparationProgress::Complete,
            _ if slot.retiring => NativeSourcePreparationProgress::Retiring,
            _ if slot.starting => NativeSourcePreparationProgress::Preparing,
            _ if slot.processor.is_some() => NativeSourcePreparationProgress::Effect {
                prepared: slot.processor?,
            },
            _ if slot.presentation.is_some() => NativeSourcePreparationProgress::Prepared {
                facts: slot.facts?,
                presentation: slot.presentation?.0,
            },
            Phase::Reserved => NativeSourcePreparationProgress::Preparing,
            _ => NativeSourcePreparationProgress::Facts(slot.facts?),
        })
    }
    pub(in crate::candidate_custody) fn retire_native_source(&self, binding: Binding) -> bool {
        // The original Work guard also spans graph preflight/split/commit.
        // A busy control request refuses without requesting endpoint return.
        let Ok(_work) = self.work.try_lock() else {
            return false;
        };
        let (cancellation, warm_eviction) = {
            let mut bank = lock(&self.bank);
            let Some(index) = bank.sources.index(binding) else {
                return false;
            };
            let referenced = bank.publication.references_native_source(index);
            let slot = &mut bank.sources.slots[index];
            if matches!(slot.phase, Phase::Complete | Phase::Failed) {
                return false;
            }
            slot.warm_scratch = None;
            slot.retiring = true;
            if !referenced
                && let Some(signal) = &slot.endpoint_return
                && !signal.runtime_required.load(Ordering::Acquire)
            {
                signal.request_return();
            }
            let own_cancel = if slot.processor.is_none() {
                slot.request_cancellation()
            } else {
                None
            };
            let warm_eviction = bank.sources.evict_warm_scratch_for_original(binding);
            (own_cancel, warm_eviction)
        };
        if let Some(cancellation) = cancellation {
            cancellation.cancel_on_control();
        }
        if let Some(cancellation) = warm_eviction {
            cancellation.cancel_on_control();
        }
        true
    }
    pub(in crate::candidate_custody) fn native_source_error(
        &self,
        binding: Binding,
    ) -> Option<String> {
        self.try_native_source_error(binding).ok().flatten()
    }
    pub(in crate::candidate_custody) fn try_native_source_error(
        &self,
        binding: Binding,
    ) -> Result<Option<String>, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        let work = self
            .work
            .try_lock()
            .map_err(|_| NativeControlError::PreparationBusy)?;
        let bank = self
            .bank
            .try_lock()
            .map_err(|_| NativeControlError::PreparationBusy)?;
        let index = bank
            .sources
            .index(binding)
            .ok_or_else(|| NativeControlError::failed("native source differs"))?;
        let cell = work
            .sources
            .cells
            .get(index)
            .ok_or_else(|| NativeControlError::failed("native source cell unavailable"))?;
        Ok(match (cell.cause(), &cell.cleanup_error) {
            (Some(error), Some(cleanup)) => Some(format!("{error} · cleanup: {cleanup}")),
            (Some(error), None) | (None, Some(error)) => Some(error.to_string()),
            (None, None) => None,
        })
    }

    pub(in crate::candidate_custody::eligible) fn advance_native_sources(
        &self,
        work: &mut Work,
        abandoned: bool,
    ) {
        // Ordinary tails can release their last runtime requirement after the
        // introducing graph has already returned. Re-observe that callback
        // frontier on this existing control pump, not only on constructor-slot
        // release or the original retirement request.
        {
            let bank = lock(&self.bank);
            bank.sources.request_unreferenced_returns(&bank.publication);
        }
        for index in 0..work.cells.len() {
            self.advance_retiring_edits_on_shutdown(work, index);
        }
        for (index, cell) in work.cells.iter_mut().enumerate() {
            let abandoned_reservation = {
                let bank = lock(&self.bank);
                let slot = &bank.sources.slots[index];
                slot.retiring_edit_reserved
                    && slot.retiring
                    && !self.retiring_edit_alive[index].load(Ordering::Acquire)
            };
            if abandoned_reservation {
                if cell.cleanup_error.is_none() {
                    cell.cleanup_error = Some(hex_plugin_host::Error::Protocol(
                        "native retiring edit consumer abandoned custody",
                    ));
                }
                self.fail_native_source(index);
                continue;
            }
            let (eligible, release_instrument_gates) = {
                let bank = lock(&self.bank);
                let slot = &bank.sources.slots[index];
                (
                    !slot.starting
                        && !bank.publication.references_native_source(index)
                        && !slot.endpoint_loaned
                        && !slot.retiring_edit_reserved
                        && slot.retiring
                        && slot.phase != Phase::Vacant
                        && slot.phase != Phase::Complete
                        && slot.phase != Phase::Failed,
                    slot.release_instrument_gates,
                )
            };
            if eligible && !cell.pending && cell.first_panic.is_none() {
                cell.pending = true;
                let result = catch_unwind(AssertUnwindSafe(|| {
                    // The approved cut has returned this exact graph and its
                    // endpoint. The original helper releases its accepted
                    // note ledger off callback before its lease is reaped.
                    if release_instrument_gates
                        && let Some(Owner::Effect(_)) = cell.owner.as_ref()
                        && let Some(Owner::Effect(owner)) = cell.owner.take()
                    {
                        cell.owner = Some(match owner.into_quiescent_on_control() {
                            Ok((owner, _)) => Owner::Quiescent(owner),
                            Err(owner) => {
                                cell.constructor_refused = true;
                                Owner::WorkerRefused(owner)
                            }
                        });
                    }
                    if let Some(Owner::Pending(_)) = cell.owner.as_ref()
                        && let Some(Owner::Pending(owner)) = cell.owner.take()
                    {
                        cell.owner = Some(Owner::Refused(owner.cancel_retained_on_control()));
                    }
                    if let Some(Owner::Prepared(_)) = cell.owner.as_ref()
                        && let Some(Owner::Prepared(owner)) = cell.owner.take()
                    {
                        cell.owner = Some(Owner::Refused(owner.cancel_retained_on_control()));
                    }
                    if let Some(Owner::Quiescent(_)) = cell.owner.as_ref()
                        && let Some(Owner::Quiescent(owner)) = cell.owner.take()
                    {
                        cell.owner = Some(Owner::Refused(owner.cancel_retained_on_control()));
                    }
                    let disposed = match cell.owner.as_mut() {
                        Some(Owner::Clap(effect)) if !effect.loaned() => {
                            let status = effect.worker.retire_on_control().ok_or(
                                hex_plugin_host::Error::Protocol("missing clap helper exit status"),
                            )?;
                            Some(PreparationDisposal::Reaped(native::Retirement {
                                status,
                                terminal: None,
                            }))
                        }
                        Some(Owner::Refused(owner)) => owner.poll_disposal_on_control()?,
                        Some(Owner::WorkerRefused(owner)) => owner.poll_disposal_on_control()?,
                        Some(Owner::Effect(owner)) => {
                            let retired = owner.retire_on_control()?;
                            if let Some(error) = retired.failure {
                                cell.error = Some(error);
                            }
                            Some(PreparationDisposal::Reaped(retired.native))
                        }
                        _ => {
                            return Err(hex_plugin_host::Error::Protocol(
                                "native preparation owner missing",
                            ));
                        }
                    };
                    if disposed.is_some() {
                        let cancellation =
                            lock(&self.bank).sources.slots[index].cancellation.take();
                        // Preserve the actual diagnostic before any owner or
                        // cancellation destruction can unwind. No new backing
                        // is allocated and disposal custody stays in the owner.
                        cell.take_constructor_cause();
                        drop(cell.owner.take());
                        cell.renewal = None;
                        cell.canonical_state = None;
                        drop(cancellation);
                    }
                    Ok(disposed)
                }));
                cell.pending = false;
                match result {
                    Ok(Ok(Some(disposal))) => {
                        cell.disposal = Some(disposal);
                        lock(&self.bank).sources.slots[index].phase = Phase::Complete;
                    }
                    Ok(Ok(None)) => {}
                    Ok(Err(error)) => {
                        let timed_out = matches!(error, hex_plugin_host::Error::Timeout);
                        if cell.cleanup_error.is_none() {
                            cell.cleanup_error = Some(error);
                        }
                        if !timed_out {
                            self.fail_native_source(index);
                        }
                    }
                    Err(payload) => {
                        cell.first_panic = Some(payload);
                        cell.pending = true;
                        self.fail_native_source(index);
                    }
                }
            }
            let auto_recover = {
                let bank = lock(&self.bank);
                let slot = &bank.sources.slots[index];
                (abandoned || slot.auto_reap) && slot.phase == Phase::Complete
            };
            if auto_recover && !cell.pending && cell.first_panic.is_none() {
                let cancellation = lock(&self.bank).sources.slots[index].cancellation.take();
                cell.pending = true;
                let result = catch_unwind(AssertUnwindSafe(|| {
                    drop(cancellation);
                    drop(cell.error.take());
                    drop(cell.cleanup_error.take());
                }));
                match result {
                    Ok(()) => {
                        cell.disposal = None;
                        cell.canonical_state = None;
                        cell.constructor_refused = false;
                        cell.pending = false;
                        lock(&self.bank).sources.slots[index] = Slot::vacant();
                    }
                    Err(payload) => {
                        cell.first_panic = Some(payload);
                        self.fail_native_source(index);
                    }
                }
            }
        }
    }
    pub(super) fn fail_native_source(&self, index: usize) {
        {
            let mut bank = lock(&self.bank);
            bank.sources.slots[index].phase = Phase::Failed;
            self.mark_closing(&mut bank);
        }
        self.close(); // Cancel other actual sources outside the ordinary lock.
    }
    pub(in crate::candidate_custody) fn recover_native_source(
        &self,
        binding: Binding,
    ) -> Option<NativeSourcePreparationReturn> {
        let mut work = self.work.try_lock().ok()?;
        let mut bank = lock(&self.bank);
        let index = bank.sources.index(binding)?;
        if bank.publication.references_native_source(index)
            || bank.sources.slots[index].phase != Phase::Complete
        {
            return None;
        }
        let cell = &mut work.sources.cells[index];
        if cell.pending || cell.owner.is_some() || cell.first_panic.is_some() {
            return None;
        }
        cell.constructor_refused = false;
        cell.canonical_state = None;
        let result = NativeSourcePreparationReturn {
            binding,
            disposal: cell.disposal.take()?,
            error: cell.error.take(),
            cleanup_error: cell.cleanup_error.take(),
        };
        let cancellation = bank.sources.slots[index].cancellation.take();
        bank.sources.slots[index] = Slot::vacant();
        drop(bank);
        drop(cancellation);
        Some(result)
    }
}

impl CandidateRoot {
    pub(crate) fn begin_paused_source(
        &self,
        mut request: NativeSourcePreparationRequest<'_>,
        after_reservation: impl FnOnce() + Send + 'static,
    ) -> Result<Binding, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        self.require_native_source_control_open()?;
        if request.timings.is_some() {
            return Err(NativeControlError::failed(
                "paused preparation cannot borrow startup timings",
            ));
        }
        let custody = &self.0.eligible;
        let work = custody
            .work
            .try_lock()
            .map_err(|_| NativeControlError::PreparationBusy)?;
        let index = custody.reserve_source(&work.sources, &mut request, None)?;
        let NativeSourcePreparationRequest {
            identity,
            graph,
            build,
            source,
            preparation,
            restore,
            trust,
            ..
        } = request;
        let binding = preparation.binding;
        let build = build.clone();
        let root = self.clone();
        // One in-flight binding per monitor. The session can cancel it as soon
        // as we return, including before the cancellation pair is installed.
        std::thread::Builder::new()
            .name("hex-paused-vst3".into())
            .spawn(move || {
                let request = NativeSourcePreparationRequest {
                    identity,
                    graph,
                    build: &build,
                    source,
                    preparation,
                    restore,
                    trust,
                    timings: None,
                };
                root.0.eligible.construct_source(
                    index,
                    None,
                    request,
                    native::PreparationCancellation::new_on_control,
                    after_reservation,
                );
                crate::lifecycle::request_candidate_cleanup(&root);
            })
            .map_err(|error| {
                lock(&custody.bank).sources.slots[index] = Slot::vacant();
                NativeControlError::failed(format!(
                    "could not start paused effect preparation: {error}"
                ))
            })?;
        drop(work);
        Ok(binding)
    }
}
