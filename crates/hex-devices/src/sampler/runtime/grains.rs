//! At most four staggered grains per voice. Each window is determined by
//! note age, so block splits and speculative rollback do not advance a random
//! stream. The DC-normalized window sum stays bounded at every density.
use super::*;

impl v4::PreparedV4 {
    pub(super) fn transport_step(&self, note: &VoiceCoefficients, pitch: u64, sync: f64) -> u64 {
        if sync > 0. {
            note.sync_step(sync)
        } else if self.grains.enabled && note.gate == GateMode::Gate {
            0
        } else {
            pitch
        }
    }
}

/// A reproducible signed offset per launched grain. No dependence on host
/// occurrence ids, which may be different in offline and live playback.
fn scatter(index: u64) -> f64 {
    let mut x = index.wrapping_add(0x9e3779b97f4a7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
    (x ^ (x >> 31)) as i64 as f64 / (i64::MAX as f64)
}

/// Per-voice Q32 read cursors, carried across parameter edits. A position
/// scrub only moves newly launched windows; older reads finish their fades.
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::sampler) struct GrainReads {
    pub(super) heads: [u32; 4],
    positions: [u64; 4],
    length: u64,
    count: u64,
}

impl v4::PreparedV4 {
    pub(super) fn grain_mix(
        &self,
        voice: &ActiveVoice,
        note: &VoiceCoefficients,
        pitch: u64,
        advance: u64,
        read: impl Fn(u128) -> [f64; 2],
    ) -> ([f64; 2], GrainReads) {
        let g = self.grains;
        let count = u64::from(g.density);
        let hop = ((g.size_ms * 0.001 * f64::from(self.output_rate) / count as f64).round() as u64)
            .max(1);
        let length = count * hop;
        let period = (note.region.end - note.region.start) as i128 * ONE as i128;
        let mut output = [0.; 2];
        let mut reads = voice.dsp.grain_reads;
        let reset = reads.length != length || reads.count != count;
        reads.length = length;
        reads.count = count;
        let heads = &mut reads.heads;
        let mut peak = -1.;
        for slot in 0..count {
            let age = voice.age % hop + slot * hop;
            let index = (voice.age / hop).wrapping_sub(slot);
            let phase = age as f64 / length as f64;
            let weight = (1. - (phase * std::f64::consts::TAU).cos()) / count.max(2) as f64;
            let ring = ((voice.age / hop + count - slot) % count) as usize;
            let position = if reset || age == 0 {
                let center = (g.position + scatter(index) * g.spread * 0.5).clamp(0., 1.);
                let offset = (center * (period - ONE as i128) as f64).round() as i128;
                let local = (i128::from(age) - i128::from(length / 2))
                    * (i128::from(pitch) - i128::from(advance));
                let origin = note
                    .wrap_position(voice.position)
                    .map_or(0, |(pos, _)| pos as i128);
                (origin + offset + local).rem_euclid(period) as u128
            } else {
                u128::from(reads.positions[ring]) % period as u128
            };
            // Source frames are bounded by MAX_SAMPLE_FRAMES (2^24).
            reads.positions[ring] = ((position + u128::from(pitch)) % period as u128) as u64;
            let sample = read(position);
            for channel in 0..2 {
                output[channel] += weight * sample[channel];
            }
            heads[slot as usize] = note.source_frame(position).unwrap_or_default() as u32;
            if weight > peak {
                heads.swap(0, slot as usize);
                peak = weight;
            }
        }
        (output, reads)
    }
}
