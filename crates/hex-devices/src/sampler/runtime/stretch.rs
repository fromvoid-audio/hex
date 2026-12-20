//! Two overlapping 40 ms windows keep the note's pitch independent of
//! transport speed. The monotonic source cursor remains the retirement and
//! telemetry clock. Reads share the ordinary reverse, loop and trim laws.
use super::*;

impl v4::PreparedV4 {
    /// Prefer the instantaneous host tempo, then its beat map. Clockless
    /// auditions run at 120 bpm. No project-map construction on the callback.
    pub(super) fn sync_increment(
        &self,
        clock: Option<&dyn NativeInstrumentClock>,
        offset: usize,
    ) -> f64 {
        let rate = f64::from(self.output_rate);
        let beats = clock
            .and_then(|clock| {
                if let Some(bpm) = clock.tempo_micro_bpm_at_offset(offset).filter(|v| *v > 0) {
                    return Some(f64::from(bpm) / (60_000_000. * rate));
                }
                let delta = clock
                    .beat_at_offset(offset + 1)?
                    .checked_sub(clock.beat_at_offset(offset)?)?;
                (delta > 0).then_some(delta as f64 / ONE as f64)
            })
            .unwrap_or(2. / rate);
        beats * ONE as f64 / self.sync_beats
    }
}

impl VoiceCoefficients {
    pub(super) fn sync_step(&self, increment: f64) -> u64 {
        let span = self
            .loop_offsets
            .map_or(self.region.end - self.region.start, |(start, end)| {
                end - start
            });
        (span as f64 * increment).round().max(1.) as u64
    }
}

impl ActiveVoice {
    pub(super) fn stretch(
        &self,
        pitch: u64,
        advance: u64,
        rate: u32,
        read: impl Fn(u128) -> [f64; 2],
    ) -> [f64; 2] {
        if pitch == advance {
            return read(self.position);
        }
        let hop = u64::from(rate / 50).max(1);
        let phase = self.age % hop;
        let delta = i128::from(pitch) - i128::from(advance);
        let a = self
            .position
            .saturating_add_signed(i128::from(phase) * delta);
        let b = self
            .position
            .saturating_add_signed((i128::from(phase) - i128::from(hop)) * delta);
        let t = phase as f64 / hop as f64;
        let weight = t * t * (3. - 2. * t);
        let left = read(a);
        let right = read(b);
        std::array::from_fn(|i| left[i] + weight * (right[i] - left[i]))
    }
}
