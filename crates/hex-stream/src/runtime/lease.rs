//! Catalog lease queries and control-side catalog owner teardown.
use super::*;

impl Clone for CatalogLease {
    fn clone(&self) -> Self {
        Self {
            owner: Arc::clone(&self.owner),
            catalog: Arc::clone(&self.catalog),
            pair_id: Arc::clone(&self.pair_id),
        }
    }
}

impl CatalogLease {
    /// True only when the complete verified metadata value, including
    /// generation and fingerprint, is present in this catalog.
    pub fn covers_source(&self, source: &hex_engine::StreamedSourceMetadata) -> bool {
        self.catalog
            .sources
            .binary_search_by_key(&source.key(), hex_engine::StreamedSourceMetadata::key)
            .ok()
            .and_then(|index| self.catalog.sources.get(index))
            .is_some_and(|member| member == source)
    }

    /// Exact verified scalar facts, including content and projection identity.
    pub fn covers_scalar_source(&self, source: &hex_engine::ScalarSourceMetadata) -> bool {
        self.catalog
            .scalar_sources
            .binary_search_by_key(&source.key(), hex_engine::ScalarSourceMetadata::key)
            .ok()
            .and_then(|index| self.catalog.scalar_sources.get(index))
            .is_some_and(|actual| actual == source)
    }
    pub fn scalar_sources(&self) -> &[hex_engine::ScalarSourceMetadata] {
        &self.catalog.scalar_sources
    }
    pub fn scalar_shared_data(&self) -> &[crate::ScalarSharedData] {
        &self.catalog.scalar_shared_data
    }

    /// Key membership for ambiguity checks after complete fact admission.
    pub fn covers_resource_key(&self, key: hex_engine::StreamResourceKey) -> bool {
        match key {
            hex_engine::StreamResourceKey::Audio(key) => self
                .catalog
                .sources
                .binary_search_by_key(&key, hex_engine::StreamedSourceMetadata::key)
                .is_ok(),
            hex_engine::StreamResourceKey::Scalar(key) => self
                .catalog
                .scalar_sources
                .binary_search_by_key(&key, hex_engine::ScalarSourceMetadata::key)
                .is_ok(),
        }
    }
    /// Distinguishes actual catalogs even when all source facts are identical.
    pub fn same_catalog(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.owner, &other.owner) && Arc::ptr_eq(&self.pair_id, &other.pair_id)
    }

    pub fn footprint(&self) -> CatalogFootprint {
        self.catalog.footprint
    }
}

impl Drop for CatalogOwner {
    fn drop(&mut self) {
        self.stop.request_stop();
        self.worker_wake.unpark();
        let worker_slot = match self.worker.get_mut() {
            Ok(slot) => slot,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(worker) = worker_slot.take() {
            let _ = worker.join();
        }
    }
}
