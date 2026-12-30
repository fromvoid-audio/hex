//! One latest-value mailbox per device. A contended write or torn read is
//! skipped, never retried on the render thread. No endpoint owns source data.
use crate::{MAX_MODULATION_SOURCES, ModulationSourceBank};
use hex_lattice_contract::{ModulationOutputId, ModulationSourceId};
use std::sync::atomic::{
    AtomicU32, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
    fence,
};

/// Position of the frame that produced the observed sample.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ModulationPosition {
    Phase(f32),
    Step(u8),
    Note(u8),
    PreDelay(f32),
    Attack(f32),
    Hold(f32),
    Decay(f32),
    Sustain,
    Release(f32),
}

/// The audible output and its position, from the same committed frame.
/// Level-only sources have no position.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModulationReading {
    pub sample: f32,
    pub position: Option<ModulationPosition>,
}

/// One lock-free output mailbox shared by local and project-wide meters.
/// The exact f32 sample and its playhead must always be observed together.
#[derive(Debug)]
pub struct ModulationOutputMeter(AtomicU64);

impl Default for ModulationOutputMeter {
    fn default() -> Self {
        Self(AtomicU64::new(u64::from(f32::NAN.to_bits())))
    }
}

impl ModulationOutputMeter {
    /// Publish once when the enclosing render transaction succeeds.
    pub fn publish(&self, reading: ModulationReading) {
        use ModulationPosition::*;
        // The upper word holds an 8-bit tag and either an exact index or a
        // fixed-point fraction. Keep 1.0 representable for completed ramps.
        let fraction = |t: f32| (t.clamp(0., 1.) * FRACTION).round() as u32;
        let (tag, data): (u32, u32) = match reading.position {
            None => (0, 0),
            Some(Phase(t)) => (1, fraction(t)),
            Some(Step(index)) => (2, index.into()),
            Some(Note(pitch)) => (3, pitch.into()),
            Some(Attack(t)) => (4, fraction(t)),
            Some(Hold(t)) => (5, fraction(t)),
            Some(Decay(t)) => (6, fraction(t)),
            Some(Sustain) => (7, 0),
            Some(Release(t)) => (8, fraction(t)),
            Some(PreDelay(t)) => (9, fraction(t)),
        };
        let bits = u64::from(tag << 24 | data) << 32 | u64::from(reading.sample.to_bits());
        self.0.store(bits, Relaxed);
    }

    /// No reading is available until the first successful render.
    pub fn read(&self) -> Option<ModulationReading> {
        use ModulationPosition::*;
        let bits = self.0.load(Relaxed);
        let sample = f32::from_bits(bits as u32);
        if !sample.is_finite() {
            return None;
        }
        let data = (bits >> 32) as u32 & 0x00ff_ffff;
        let t = data as f32 / FRACTION;
        let position = match bits >> 56 {
            1 => Some(Phase(t)),
            2 => Some(Step(data as u8)),
            3 => Some(Note(data as u8)),
            4 => Some(Attack(t)),
            5 => Some(Hold(t)),
            6 => Some(Decay(t)),
            7 => Some(Sustain),
            8 => Some(Release(t)),
            9 => Some(PreDelay(t)),
            _ => None,
        };
        Some(ModulationReading { sample, position })
    }
}

const FRACTION: f32 = (1 << 23) as f32;

#[derive(Default, Debug)]
struct Output {
    source: AtomicU64,
    output: AtomicU32,
    reading: ModulationOutputMeter,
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
            let Some(reading) = bank.reading_at_index(index) else {
                break;
            };
            slot.source.store(id.value(), Relaxed);
            slot.output.store(output.value(), Relaxed);
            slot.reading.publish(reading);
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
        Some(self.modulation_reading(source, output)?.sample)
    }

    /// The last committed sample and its position, if published.
    pub fn modulation_reading(
        &self,
        source: ModulationSourceId,
        output: ModulationOutputId,
    ) -> Option<ModulationReading> {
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
        let reading = slot.reading.read()?;
        fence(Acquire);
        (before == meter.sequence.load(Relaxed)).then_some(reading)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_levels_and_positions_share_one_observation() {
        use ModulationPosition::*;
        let meter = ModulationOutputMeter::default();
        assert_eq!(meter.read(), None);
        for position in [
            None,
            Some(Phase(1.)),
            Some(Step(127)),
            Some(Note(127)),
            Some(PreDelay(0.125)),
            Some(Attack(0.25)),
            Some(Hold(0.)),
            Some(Decay(0.5)),
            Some(Sustain),
            Some(Release(0.75)),
        ] {
            let reading = ModulationReading {
                sample: -0.123456,
                position,
            };
            meter.publish(reading);
            assert_eq!(meter.read(), Some(reading));
        }
    }
}
