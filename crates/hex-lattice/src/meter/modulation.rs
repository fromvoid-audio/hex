//! One latest-value mailbox per device. A contended write or torn read is
//! skipped, never retried on the render thread. No endpoint owns source data.
use crate::{MAX_MODULATION_SOURCES, ModulationSourceBank};
use hex_lattice_contract::{ModulationOutputId, ModulationSourceId};
use std::sync::atomic::{
    AtomicU32, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
    fence,
};

#[derive(Default, Debug)]
struct Output {
    source: AtomicU64,
    output: AtomicU32,
    sample: AtomicU32,
}

#[derive(Default, Debug)]
pub(super) struct ModulationMeter {
    sequence: AtomicU64,
    count: AtomicU32,
    outputs: [Output; MAX_MODULATION_SOURCES],
}

impl super::DeviceMeter {
    pub(crate) fn observe_modulation(&self, bank: &ModulationSourceBank) {
        let meter = &self.modulation;
        let sequence = meter.sequence.load(Relaxed);
        if sequence & 1 != 0
            || meter
                .sequence
                .compare_exchange_weak(sequence, sequence.wrapping_add(1), Acquire, Relaxed)
                .is_err()
        {
            return;
        }
        // Pair with the reader's acquire fence if it observes a new payload
        // while checking an older sequence. Odd versions are in flight.
        fence(Release);
        let mut count = 0;
        for (index, slot) in meter.outputs.iter().enumerate().take(bank.source_count()) {
            let Some((id, output)) = bank.source_key(index) else {
                break;
            };
            let Some(sample) = bank
                .samples_at_index(index)
                .and_then(|values| values.last())
            else {
                break;
            };
            slot.source.store(id.value(), Relaxed);
            slot.output.store(output.value(), Relaxed);
            slot.sample.store(sample.to_bits(), Relaxed);
            count += 1;
        }
        meter.count.store(count, Relaxed);
        meter.sequence.store(sequence.wrapping_add(2), Release);
    }

    /// Non-consuming display tap for the last sample of a committed block.
    /// Returns None for an absent output or a concurrent publication.
    pub fn modulation_sample(
        &self,
        source: ModulationSourceId,
        output: ModulationOutputId,
    ) -> Option<f32> {
        let meter = &self.modulation;
        let before = meter.sequence.load(Acquire);
        if before & 1 != 0 {
            return None;
        }
        let slot = meter
            .outputs
            .iter()
            .take(meter.count.load(Relaxed) as usize)
            .find(|slot| {
                slot.source.load(Relaxed) == source.value()
                    && slot.output.load(Relaxed) == output.value()
            })?;
        let sample = f32::from_bits(slot.sample.load(Relaxed));
        fence(Acquire);
        (sample.is_finite() && before == meter.sequence.load(Relaxed)).then_some(sample)
    }
}
