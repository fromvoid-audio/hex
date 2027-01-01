//! `CandidateRoot` control-side forwarding and pool preflight for native sources.
use super::*;

pub(super) fn native_pool_preflight(
    bank: &NativeBank,
    retained_quote: usize,
    peak_quote: usize,
    shared_handles: usize,
) -> Result<(), &'static str> {
    if bank.root == 0 || bank.closing || !bank.sources.slots.is_empty() {
        return Err("native preparation reservation is unavailable");
    }
    if shared_handles
        > publication::remaining_handle_reservation(bank)
            .ok_or("native source handle reservation overflow")?
    {
        return Err("native preparation resource reservation exceeded");
    }
    let data = bank
        .domains
        .iter()
        .try_fold(bank.accounted_base(false)?, |n, d| n.checked_add(d.data))
        .and_then(|n| n.checked_add(bank.publication.retained_bytes()?))
        .and_then(|n| n.checked_add(retained_quote))
        .ok_or("native preparation metadata overflow")?;
    let peak = bank
        .domains
        .iter()
        .try_fold(bank.accounted_base(true)?, |n, d| n.checked_add(d.peak))
        .and_then(|n| n.checked_add(bank.publication.peak_bytes()?))
        .and_then(|n| n.checked_add(peak_quote))
        .ok_or("native preparation metadata overflow")?;
    if data > bank.reservation.max_retained_data_bytes
        || peak > bank.reservation.max_construction_peak_data_bytes
    {
        return Err("native preparation pool reservation exceeded");
    }
    Ok(())
}

crate::include_vst3_sdk_tests! {
    impl CandidateRoot {
        pub(crate) fn begin_native_source_preparation(
            &self,
            request: NativeSourcePreparationRequest<'_>,
        ) -> Result<Binding, crate::prepared::NativeControlError> {
            self.begin_native_source_preparation_with_canonical(request, None)
        }
    }
}

impl CandidateRoot {
    pub(crate) fn has_vacant_native_source_slots(&self, needed: usize) -> bool {
        self.0.eligible.bank.try_lock().is_ok_and(|bank| {
            !bank.closing
                && bank.sources.limits.is_some()
                && bank
                    .sources
                    .slots
                    .iter()
                    .filter(|slot| slot.phase == Phase::Vacant)
                    .take(needed)
                    .count()
                    == needed
        })
    }

    pub(super) fn require_native_source_control_open(
        &self,
    ) -> Result<(), crate::prepared::NativeControlError> {
        let bank = lock(&self.0.bank);
        if bank.closing || bank.retiring {
            return Err(crate::prepared::NativeControlError::failed(
                "native source control is closing",
            ));
        }
        Ok(())
    }
    pub(crate) fn retiring_editor_shutdown_failed(&self) -> bool {
        lock(&self.0.eligible.bank)
            .sources
            .slots
            .iter()
            .any(|slot| slot.phase == Phase::Failed && slot.retiring_edit_shutdown.is_some())
    }

    pub(crate) fn configure_native_source_preparation(
        &self,
        capacity: usize,
        limits: NativeSourceDataReservation,
    ) -> Result<(), crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        self.0.eligible.configure_native_sources(capacity, limits)
    }
    pub(crate) fn begin_native_source_preparation_with_canonical(
        &self,
        request: NativeSourcePreparationRequest<'_>,
        canonical_state: Option<NativeDeviceState>,
    ) -> Result<Binding, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        let result = self
            .0
            .eligible
            .begin_native_source_with_canonical(request, canonical_state);
        // A failed or late-closing construction already belongs to Root. Its
        // disposal must progress even when the preparing caller stops polling.
        crate::lifecycle::request_candidate_cleanup(self);
        result
    }
    pub(crate) fn begin_native_source_pair(
        &self,
        requests: [NativeSourcePreparationRequest<'_>; 2],
    ) -> Result<[Binding; 2], crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        let result = self.0.eligible.begin_source_pair(requests, || {}, || {});
        crate::lifecycle::request_candidate_cleanup(self);
        result
    }

    pub(crate) fn native_source_preparation_progress(
        &self,
        binding: Binding,
    ) -> Option<NativeSourcePreparationProgress> {
        self.0.eligible.native_source_progress(binding)
    }
    /// Distinguish a deferred observation from missing or retiring custody.
    /// This holds no source or graph admission after the query returns.
    pub(crate) fn try_native_source_endpoint_installed(
        &self,
        binding: Binding,
    ) -> Result<Option<bool>, crate::prepared::NativeControlError> {
        let bank = match self.0.eligible.bank.try_lock() {
            Ok(bank) => bank,
            Err(TryLockError::WouldBlock) => {
                return Err(crate::prepared::NativeControlError::PreparationBusy);
            }
            Err(TryLockError::Poisoned(_)) => return Ok(None),
        };
        let Some(slot) = bank
            .sources
            .index(binding)
            .and_then(|index| bank.sources.slots.get(index))
        else {
            return Ok(None);
        };
        if bank.closing
            || slot.phase != Phase::Accepted
            || slot.retiring
            || slot.cancellation_requested
        {
            return Ok(None);
        }
        Ok(Some(
            slot.endpoint_loaned
                && slot
                    .endpoint_return
                    .as_ref()
                    .is_some_and(|signal| signal.installed.load(Ordering::Acquire)),
        ))
    }
    pub(crate) fn try_native_source_endpoint_status(
        &self,
        binding: Binding,
    ) -> Result<(bool, bool), crate::prepared::NativeControlError> {
        self.try_read_active_source(binding, |owner| match owner {
            Owner::Clap(effect) => Ok((effect.loaned(), !effect.worker.is_revoked())),
            Owner::Effect(effect) => Ok((
                false,
                NativeEffectReference::Unsplit(effect).transport_is_live_on_control(),
            )),
            Owner::Loaned(control) => Ok((true, control.transport_is_live_on_control())),
            _ => Err(crate::prepared::NativeControlError::failed(
                "native source is not constructed",
            )),
        })
    }

    pub(crate) fn native_source_revoked_for_stop(&self, binding: Binding) -> bool {
        self.try_read_active_source(binding, |owner| {
            Ok(match owner {
                Owner::Clap(effect) => effect.loaned() && effect.worker.revoked_for_stop(),
                Owner::Loaned(control) => {
                    NativeEffectReference::Loaned(control).revoked_for_stop_on_control()
                }
                _ => false,
            })
        })
        .unwrap_or(false)
    }

    pub(crate) fn take_native_source_editor_shortcut(
        &self,
        binding: Binding,
    ) -> Option<hex_plugin_host::EditorShortcut> {
        let cancellation = {
            let Ok(bank) = self.0.eligible.bank.try_lock() else {
                return None;
            };
            let Some(slot) = bank
                .sources
                .index(binding)
                .and_then(|i| bank.sources.slots.get(i))
            else {
                return None;
            };
            if bank.closing
                || slot.phase != Phase::Accepted
                || slot.retiring
                || slot.cancellation_requested
            {
                return None;
            }
            slot.cancellation.clone()
        };
        cancellation.and_then(|token| token.take_editor_shortcut_on_control())
    }

    pub(crate) fn take_native_source_failure_diagnostic(&self, binding: Binding) -> Option<String> {
        self.with_native_source_endpoint(binding, |_, endpoint| {
            endpoint.take_failure_diagnostic_on_control()
        })?
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) fn take_native_source_slow_exchange(
        &self,
        binding: Binding,
    ) -> Option<crate::plugin_worker::SlowPluginExchange> {
        self.with_native_source_endpoint(binding, |_, endpoint| {
            endpoint.take_slow_exchange_on_control()
        })?
    }
    pub(crate) fn take_native_source_concealed_output(
        &self,
        binding: Binding,
    ) -> Option<hex_plugin_host::transport::ConcealedOutput> {
        self.with_native_source_endpoint(binding, |_, endpoint| {
            endpoint.take_concealed_output_on_control()
        })?
    }
    pub(super) fn with_native_source_endpoint<T>(
        &self,
        binding: Binding,
        read: impl FnOnce(bool, NativeEffectReference<'_>) -> T,
    ) -> Option<T> {
        self.try_with_native_source_endpoint(binding, read).ok()
    }
    pub(super) fn try_with_native_source_endpoint<T>(
        &self,
        binding: Binding,
        read: impl FnOnce(bool, NativeEffectReference<'_>) -> T,
    ) -> Result<T, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        self.try_read_active_source(binding, |owner| match owner {
            Owner::Effect(effect) => Ok(read(false, NativeEffectReference::Unsplit(effect))),
            Owner::Loaned(control) => Ok(read(true, NativeEffectReference::Loaned(control))),
            _ => Err(NativeControlError::failed(
                "native source is not a constructed vst3 effect",
            )),
        })
    }

    pub(crate) fn capture_clap_on_control(
        &self,
        binding: Binding,
    ) -> Result<NativeDeviceState, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        let reply = self.try_read_active_source(binding, |owner| {
            let Owner::Clap(effect) = owner else {
                return Err(NativeControlError::failed("clap capture source differs"));
            };
            effect
                .worker
                .request_capture()
                .map_err(|_| NativeControlError::failed("clap capture unavailable"))
        })?;
        // Never hold Work or the bank across helper I/O. Only this request owns
        // its reply, and the original binding must still be active afterwards.
        let state = reply
            .recv_timeout(std::time::Duration::from_secs(6))
            .map_err(|_| NativeControlError::failed("clap state unavailable · retry save"))?
            .map_err(NativeControlError::failed)?;
        self.try_read_active_source(binding, |_| Ok(state))
    }

    pub(crate) fn clap_editor_on_control(
        &self,
        binding: Binding,
        visible: Option<bool>,
    ) -> Result<crate::plugin_worker::ClapEditorStatus, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        self.try_read_active_source(binding, |owner| {
            let Owner::Clap(effect) = owner else {
                return Err(NativeControlError::failed("clap editor source differs"));
            };
            if let Some(visible) = visible {
                effect
                    .worker
                    .request_editor(visible)
                    .map_err(|_| NativeControlError::failed("clap editor request refused"))?;
            }
            Ok(effect.worker.editor_status())
        })
    }

    fn try_read_active_source<T>(
        &self,
        binding: Binding,
        read: impl FnOnce(&Owner) -> Result<T, crate::prepared::NativeControlError>,
    ) -> Result<T, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        let work = self
            .0
            .eligible
            .work
            .try_lock()
            .map_err(|_| NativeControlError::PreparationBusy)?;
        let bank = self
            .0
            .eligible
            .bank
            .try_lock()
            .map_err(|_| NativeControlError::SourceBusy)?;
        let index = bank
            .sources
            .index(binding)
            .ok_or_else(|| NativeControlError::failed("native source differs"))?;
        let slot = bank
            .sources
            .slots
            .get(index)
            .ok_or_else(|| NativeControlError::failed("native source differs"))?;
        if bank.closing
            || slot.phase != Phase::Accepted
            || slot.retiring
            || slot.starting
            || slot.cancellation_requested
        {
            return Err(NativeControlError::failed("native source is not active"));
        }
        let owner = work.sources.cells[index]
            .owner
            .as_ref()
            .ok_or_else(|| NativeControlError::failed("native source is not constructed"))?;
        let (actual, identity) = match owner {
            Owner::Effect(effect) => (effect.binding(), effect.identity()),
            Owner::Loaned(control) => (control.binding(), control.identity()),
            Owner::Clap(effect) => (effect.binding(), effect.identity()),
            _ => {
                return Err(NativeControlError::failed(
                    "native source is not constructed",
                ));
            }
        };
        if actual != binding || slot.identity != Some(identity) {
            return Err(NativeControlError::failed("native source binding differs"));
        }
        drop(bank);
        read(owner)
    }
    #[cfg(feature = "allocation-probe")]
    pub(crate) fn native_source_completed_blocks(&self, binding: Binding) -> Option<u64> {
        let work = self.0.eligible.work.try_lock().ok()?;
        let bank = self.0.eligible.bank.try_lock().ok()?;
        let index = bank.sources.index(binding)?;
        match work.sources.cells.get(index)?.owner.as_ref()? {
            Owner::Effect(effect) => {
                Some(NativeEffectReference::Unsplit(effect).completed_blocks_on_control())
            }
            Owner::Loaned(control) => {
                Some(NativeEffectReference::Loaned(control).completed_blocks_on_control())
            }
            _ => None,
        }
    }
    /// Headless control fixture only: retain the actual Work exclusion while
    /// another control request observes contention. This runs outside a callback
    /// entry and changes no slot, source, native state or acknowledgement.
    #[cfg(feature = "allocation-probe")]
    pub(crate) fn with_native_source_work_held_on_control<R>(
        &self,
        run: impl FnOnce() -> R,
    ) -> Option<R> {
        let _work = self.0.eligible.work.lock().ok()?;
        Some(run())
    }
    pub(crate) fn retire_native_source_preparation(&self, binding: Binding) -> bool {
        let accepted = self.0.eligible.retire_native_source(binding);
        crate::lifecycle::request_candidate_cleanup(self);
        accepted
    }
    pub(crate) fn native_source_preparation_error(&self, binding: Binding) -> Option<String> {
        self.0.eligible.native_source_error(binding)
    }
    pub(crate) fn try_native_source_preparation_error(
        &self,
        binding: Binding,
    ) -> Result<Option<String>, crate::prepared::NativeControlError> {
        self.0.eligible.try_native_source_error(binding)
    }
    pub(crate) fn recover_native_source_preparation(
        &self,
        binding: Binding,
    ) -> Option<NativeSourcePreparationReturn> {
        self.0.eligible.recover_native_source(binding)
    }
}
