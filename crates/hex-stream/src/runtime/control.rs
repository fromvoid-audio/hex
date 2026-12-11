//! `StreamControl`, `StreamCallbackPages`, and `MediaPages` trait implementations.
use super::*;

impl StreamControl {
    /// Waits for verified descriptor opens and complete finite-signal admission.
    /// Call on a control thread, never from `StreamCallbackPages` rendering.
    pub fn wait_until_ready(&mut self, timeout: Duration) -> Result<(), StreamRuntimeError> {
        let mut state = lock_unpoisoned(&self.owner.catalog_state);
        if let Some(result) = state.result.as_ref() {
            return result
                .as_ref()
                .map(|_| ())
                .map_err(|error| StreamRuntimeError::CatalogFailed(*error));
        }
        match state.receiver.recv_timeout(timeout) {
            Ok(result) => {
                state.result = Some(result.map(Arc::new));
                state
                    .result
                    .as_ref()
                    .ok_or(StreamRuntimeError::WorkerUnavailable)?
                    .as_ref()
                    .map(|_| ())
                    .map_err(|error| StreamRuntimeError::CatalogFailed(*error))
            }
            Err(RecvTimeoutError::Timeout) => Err(StreamRuntimeError::CatalogNotReady),
            Err(RecvTimeoutError::Disconnected) => Err(StreamRuntimeError::WorkerUnavailable),
        }
    }

    pub fn catalog_ready(&self) -> bool {
        matches!(
            lock_unpoisoned(&self.owner.catalog_state).result.as_ref(),
            Some(Ok(_))
        )
    }

    pub fn catalog_footprint(&self) -> Option<CatalogFootprint> {
        lock_unpoisoned(&self.owner.catalog_state)
            .result
            .as_ref()
            .and_then(|result| result.as_ref().ok())
            .map(|catalog| catalog.footprint)
    }

    /// Retain this exact verified catalog generation for a prepared graph.
    /// Catalog leases can only be created after complete worker admission.
    pub fn catalog_lease(&self) -> Result<CatalogLease, StreamRuntimeError> {
        let state = lock_unpoisoned(&self.owner.catalog_state);
        let catalog = match state.result.as_ref() {
            Some(Ok(catalog)) => Arc::clone(catalog),
            Some(Err(error)) => return Err(StreamRuntimeError::CatalogFailed(*error)),
            None => return Err(StreamRuntimeError::CatalogNotReady),
        };
        Ok(CatalogLease {
            owner: Arc::clone(&self.owner),
            catalog,
            pair_id: Arc::clone(&self.pair_id),
        })
    }

    /// Explicit worker wake for setup, preparation and shutdown paths.
    pub fn wake_worker(&self) {
        self.owner.stop.wake();
        self.owner.worker_wake.unpark();
    }

    /// Park (`idle == true`) or resume (`idle == false`) the stream I/O worker
    /// via its event condvar when transport is stopped, eliminating idle timer
    /// wakeups. Control-side only.
    pub fn set_idle(&self, idle: bool) {
        self.owner.stop.set_idle_park(idle);
        if !idle {
            self.owner.worker_wake.unpark();
        }
    }

    /// True when control has marked this stream worker eligible to park
    /// indefinitely on its condvar once in-flight requests drain.
    pub fn is_idle_parked(&self) -> bool {
        self.owner.stop.is_idle_parked()
    }

    /// Stop and reclaim a matching callback page endpoint. Pair validation is
    /// performed before cached pages, queues or worker state are mutated.
    pub fn shutdown(self, mut pages: StreamCallbackPages) -> Result<PagePoolReport, ShutdownError> {
        if !Arc::ptr_eq(&self.pair_id, &pages.pair_id) {
            return Err(ShutdownError::PairMismatch(Box::new(StreamPairMismatch {
                control: self,
                pages,
            })));
        }
        // Exactly two references belong to this pair: control and pages. No
        // Weak references are exposed, and cloning a lease already requires
        // an external strong reference, so any other strong reference makes
        // shutdown Busy without a separate clone gate.
        let references = Arc::strong_count(&self.owner);
        if references > 2 {
            return Err(ShutdownError::Busy(Box::new(StreamBusy {
                control: self,
                pages,
                external_references: references - 2,
            })));
        }
        let cached_pages_returned = pages.endpoint.return_cached_pages();
        self.owner.stop.request_stop();
        self.wake_worker();
        let (worker_pages, worker_joined) = {
            let mut worker_slot = lock_unpoisoned(&self.owner.worker);
            if let Some(worker) = worker_slot.take() {
                let pages = worker
                    .join()
                    .map_err(|_| ShutdownError::Runtime(StreamRuntimeError::WorkerJoinFailed))?
                    .map_err(ShutdownError::Runtime)?;
                (pages, true)
            } else {
                (Vec::new(), false)
            }
        };
        let queued_pages_reclaimed = pages.endpoint.drain_ready_after_join();
        let held_return_pages_reclaimed = pages.endpoint.drop_held_returns_after_join();
        let worker_pages_reclaimed = worker_pages.len();
        drop(worker_pages);
        let accounted = queued_pages_reclaimed
            .saturating_add(held_return_pages_reclaimed)
            .saturating_add(worker_pages_reclaimed);
        let accounting_complete = accounted == self.owner.config.page_buffers;
        let report = PagePoolReport {
            page_buffers: self.owner.config.page_buffers,
            page_bytes: self
                .owner
                .transport_data
                .pcm_boxes
                .saturating_add(self.owner.transport_data.scalar_boxes)
                .saturating_add(self.owner.transport_data.scalar_coverage_boxes),
            cached_pages_returned,
            queued_pages_reclaimed,
            held_return_pages_reclaimed,
            worker_pages_reclaimed,
            worker_joined,
            accounting_complete,
        };
        if !accounting_complete {
            return Err(ShutdownError::Runtime(StreamRuntimeError::PoolAccounting));
        }
        Ok(report)
    }
}

impl StreamCallbackPages {
    /// Pair a retained real catalog lease with this endpoint without cloning
    /// owners or upgrading metadata equality into allocation identity.
    pub fn matches_catalog(&self, lease: &CatalogLease) -> bool {
        Arc::ptr_eq(&self.pair_id, &lease.pair_id) && Arc::ptr_eq(&self._owner, &lease.owner)
    }
    /// Drain a bounded number of completed pages into the preallocated cache.
    pub fn pump_ready(&mut self, limit: usize) -> usize {
        self.endpoint
            .pump_ready(limit.min(self.max_ready_pages_per_pump))
    }

    pub fn take_failures(&mut self, output: &mut [StreamFailure]) -> usize {
        self.endpoint.take_failures(output)
    }

    pub fn stats(&self) -> crate::endpoint::EndpointStats {
        self.endpoint.stats()
    }

    pub fn pin_pages(&mut self, keys: &[crate::PageKey]) -> bool {
        self.endpoint.pin_pages(keys)
    }

    pub fn request_pages_bounded(&mut self, keys: &[crate::PageKey]) -> bool {
        self.endpoint.request_pages_bounded(keys)
    }

    pub fn unpin_all(&mut self) {
        self.endpoint.unpin_all();
    }
}

impl MediaPages for StreamCallbackPages {
    fn page(
        &mut self,
        key: StreamSourceKey,
        page_index: u64,
    ) -> Option<hex_engine::BorrowedMediaPage<'_>> {
        self.endpoint.page(key, page_index)
    }

    fn request_page(&mut self, key: StreamSourceKey, page_index: u64) {
        self.endpoint.request_page(key, page_index);
    }

    fn prefetch_page(&mut self, key: StreamSourceKey, page_index: u64) {
        self.endpoint.prefetch_page(key, page_index);
    }
    fn scalar_page(
        &mut self,
        key: hex_engine::ScalarSourceKey,
        page_index: u64,
    ) -> Option<hex_engine::BorrowedScalarPage<'_>> {
        self.endpoint.scalar_page(key, page_index)
    }
    fn request_scalar_page(&mut self, key: hex_engine::ScalarSourceKey, page_index: u64) {
        self.endpoint.request_scalar_page(key, page_index);
    }
}

impl MediaPages for StreamRuntime {
    fn page(
        &mut self,
        key: StreamSourceKey,
        page_index: u64,
    ) -> Option<hex_engine::BorrowedMediaPage<'_>> {
        self.pages.as_mut()?.page(key, page_index)
    }

    fn request_page(&mut self, key: StreamSourceKey, page_index: u64) {
        if let Some(pages) = self.pages.as_mut() {
            pages.request_page(key, page_index);
        }
    }

    fn prefetch_page(&mut self, key: StreamSourceKey, page_index: u64) {
        if let Some(pages) = self.pages.as_mut() {
            pages.prefetch_page(key, page_index);
        }
    }
    fn scalar_page(
        &mut self,
        key: hex_engine::ScalarSourceKey,
        page_index: u64,
    ) -> Option<hex_engine::BorrowedScalarPage<'_>> {
        self.pages.as_mut()?.scalar_page(key, page_index)
    }
    fn request_scalar_page(&mut self, key: hex_engine::ScalarSourceKey, page_index: u64) {
        if let Some(pages) = self.pages.as_mut() {
            pages.request_scalar_page(key, page_index);
        }
    }
}
