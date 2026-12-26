//! Control-side newest-result cache and freshness filter for analyzed spectra.

use super::{
    NativeSpectrumIdentity, ProjectSelection, PublishedProjectSpectrum, PublishedSpectra,
    PublishedSpectrum, RESULT_QUEUE_CAPACITY, StopSignal, project,
};
use crate::spectrum_target::SpectrumTargets;
use std::{
    sync::{
        Arc,
        mpsc::{Receiver, TryRecvError},
    },
    time::Instant,
};

/// Control-side newest-result cache. It can be polled by the UI without
/// owning or joining the worker thread.
pub struct SpectrumReader {
    pub(super) results: Receiver<PublishedSpectra>,
    pub(super) latest: Option<PublishedSpectra>,
    pub(super) latest_targets: Box<[Option<PublishedSpectra>]>,
    pub(super) native: Option<NativeSpectrumIdentity>,
    pub(super) project: Option<project::ProjectReader>,
    pub(super) stop: Option<Arc<StopSignal>>,
}

impl SpectrumReader {
    pub(crate) fn set_worker_active(&self, active: bool) {
        if let Some(stop) = self.stop.as_ref() {
            stop.set_active(active);
        }
    }

    pub(crate) fn terrain_tap(&self, generation: u64) -> Option<super::TerrainTap> {
        Some(self.project.as_ref()?.terrain_tap(generation))
    }

    pub fn project_available(&self) -> bool {
        self.project.is_some()
    }

    pub fn try_latest_project_at(
        &mut self,
        now: Instant,
        selection: ProjectSelection,
    ) -> Option<PublishedProjectSpectrum> {
        self.project.as_mut()?.latest_at(now, selection)
    }

    /// Fresh independent pairs for exactly the admitted membership. Cache slots
    /// are stable across focus/order changes; removed tokens never reappear.
    pub fn try_latest_pairs_at(
        &mut self,
        now: Instant,
        targets: &SpectrumTargets,
    ) -> Vec<PublishedSpectra> {
        let mut pairs = Vec::new();
        self.try_latest_pairs_into(now, targets, &mut pairs);
        pairs
    }

    /// Like [`Self::try_latest_pairs_at`], but replaces the contents of a
    /// caller-retained buffer. Once `out` has capacity for every target
    /// ([`crate::spectrum_target::MAX_SPECTRUM_TARGETS`]), a call allocates nothing.
    pub fn try_latest_pairs_into(
        &mut self,
        now: Instant,
        targets: &SpectrumTargets,
        out: &mut Vec<PublishedSpectra>,
    ) {
        out.clear();
        for _ in 0..RESULT_QUEUE_CAPACITY {
            let result = match self.results.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            };
            let slot = targets.iter().find_map(|(slot, target)| {
                (target.token == result.output.stamp.target).then_some(slot)
            });
            if let Some(entry) = slot.and_then(|slot| self.latest_targets.get_mut(slot)) {
                *entry = Some(result);
            }
        }
        for (slot, result) in self.latest_targets.iter_mut().enumerate() {
            if result.as_ref().is_some_and(|result| {
                !result.output.is_fresh_at(now)
                    || !targets.get(slot).is_some_and(|target| {
                        target.token == result.output.stamp.target
                            && target.project_generation == result.output.stamp.generation
                            && target.sample_rate_hz == result.output.stamp.sample_rate_hz
                            && result.output.stamp.applied_revision >= target.activation_floor
                    })
            }) {
                *result = None;
            }
        }
        out.extend(self.latest_targets.iter().flatten().cloned());
    }

    /// Return the newest result, clearing cached display data after 100 ms.
    pub fn try_latest(&mut self) -> Option<PublishedSpectrum> {
        self.try_latest_at(Instant::now())
    }

    pub fn try_latest_at(&mut self, now: Instant) -> Option<PublishedSpectrum> {
        self.try_latest_pair_at(now).map(|pair| pair.output)
    }

    /// Return one aligned input/output result through the same freshness cache.
    pub fn try_latest_pair(&mut self) -> Option<PublishedSpectra> {
        self.try_latest_pair_at(Instant::now())
    }

    pub fn try_latest_pair_at(&mut self, now: Instant) -> Option<PublishedSpectra> {
        for _ in 0..RESULT_QUEUE_CAPACITY {
            match self.results.try_recv() {
                Ok(result) => self.latest = Some(result),
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
        if self
            .latest
            .as_ref()
            .is_some_and(|result| !result.output.is_fresh_at(now))
        {
            self.latest = None;
        }
        self.latest.clone()
    }
}
