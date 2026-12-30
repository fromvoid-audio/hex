//! Lock-free peak handoff. Positive finite floats preserve bit ordering.
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
mod modulation;
pub use modulation::{ModulationOutputMeter, ModulationPosition, ModulationReading};
mod render_work;
pub use render_work::{BlockRenderWork, RenderWorkMeter, RenderWorkSample};

/// Provider-reported attenuation, in positive dB, for its two working lanes.
/// Lane meaning follows the device's active routing. Only committed processing
/// publishes readings; no signal-ratio estimate or speculative history is used.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DynamicsMeter {
    pub reduction_db: [f32; 2],
    pub clipped: bool,
    /// Peak level at the processor's metered input, in linear amplitude.
    /// Limiter reports its post-input-gain peak. Compressor reports its
    /// detector envelope peak, which may follow an external sidechain.
    pub post_input_peak: f32,
}

/// Linked detector amplitude and simultaneous signed dynamics gain, before trim.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BandReading {
    pub level: f32,
    pub gain_db: f32,
}

/// Sample peaks drained from one [`DeviceMeter`], as linear amplitude.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DevicePeaks {
    /// Device input, after host input gain, as the larger of both channels.
    pub input: f32,
    /// Device output after host output gain, left then right.
    pub output: [f32; 2],
}

/// Maximum simultaneous sample playheads tracked per [`DeviceMeter`].
pub const PLAYHEAD_SLOTS: usize = 8;

/// Insert `head` into a bounded youngest-first `SamplePlayhead` slice (`out[..*written]`)
/// without allocating. Drops entries older than the oldest retained slot when full.
pub fn insert_playhead_youngest(
    out: &mut [crate::SamplePlayhead],
    written: &mut usize,
    head: crate::SamplePlayhead,
) {
    if out.is_empty() {
        return;
    }
    if *written < out.len() {
        let pos = out[..*written]
            .iter()
            .position(|existing| head.age < existing.age)
            .unwrap_or(*written);
        out.copy_within(pos..*written, pos + 1);
        out[pos] = head;
        *written += 1;
    } else if head.age < out[out.len() - 1].age {
        let last = out.len() - 1;
        let pos = out
            .iter()
            .position(|existing| head.age < existing.age)
            .unwrap_or(last);
        out.copy_within(pos..last, pos + 1);
        out[pos] = head;
    }
}

/// Scalar endpoint retained by charged playback observations. On 64-bit hosts,
/// align its payload with the Arc counter header so payload-plus-header storage
/// declarations include all trailing allocation padding as fields are added.
#[cfg_attr(target_pointer_width = "64", repr(align(8)))]
#[derive(Debug, Default)]
pub struct DeviceMeter {
    modulation: modulation::ModulationMeter,
    playheads: [AtomicU64; PLAYHEAD_SLOTS],
    playhead_epoch: AtomicU32,
    active_voices: AtomicU32,
    input: AtomicU32,
    /// Post-device left/right sample peaks for the passive inter-device meter.
    output: [AtomicU32; 2],
    track_output: [AtomicU32; 2],
    reduction: [AtomicU32; 2],
    multiband: [AtomicU64; 3],
    stereo_sweep: AtomicU64,
    wave_bank: [AtomicU64; 4],
    clipped: AtomicU32,
    post_input_peak: AtomicU32,
    render_work: RenderWorkMeter,
    instrument_work: RenderWorkMeter,
}
impl DeviceMeter {
    /// One audio writer. Each word carries four stereo pairs at seven-bit
    /// resolution and the same nonzero frame tag. A reader racing a publish
    /// can skip a torn frame without retrying or blocking the audio writer.
    pub fn observe_wave_bank(&self, levels: Option<[f32; 32]>) {
        let Some(levels) = levels else {
            for word in &self.wave_bank {
                word.store(0, Relaxed);
            }
            return;
        };
        let tag = ((self.wave_bank[0].load(Relaxed) >> 56) % 255 + 1) << 56;
        for (word, group) in self.wave_bank.iter().zip(levels.chunks_exact(8)) {
            let mut packed = tag;
            for (i, &value) in group.iter().enumerate() {
                let level = (value.clamp(0., 1.) * 127.).round() as u64;
                packed |= level << (7 * i);
            }
            word.store(packed, Relaxed);
        }
    }

    /// Retain the latest committed low-to-high stereo band gains across reads.
    pub fn wave_bank(&self) -> Option<[f32; 32]> {
        let words = self.wave_bank.each_ref().map(|w| w.load(Relaxed));
        let tag = words[0] >> 56;
        if tag == 0 || words.iter().any(|w| w >> 56 != tag) {
            return None;
        }
        Some(std::array::from_fn(|i| {
            ((words[i / 8] >> (7 * (i % 8))) & 127) as f32 / 127.
        }))
    }

    /// Last committed stereo center frequency (or comb spacing for zero notches).
    /// Both channels and the notch count travel together, even across a mode change.
    /// Two 28-bit, 1/256 Hz fields cover frequencies up to 1 MHz.
    pub fn observe_stereo_sweep(&self, hz: [f32; 2], notches: u8) {
        let [left, right] = hz.map(|value| u64::from((value * 256.) as u32));
        let word = if left > 0 && right > 0 && left < 1 << 28 && right < 1 << 28 {
            (u64::from(notches) << 56) | (left << 28) | right
        } else {
            0
        };
        self.stereo_sweep.store(word, Relaxed);
    }

    /// Read without draining so a remounted display sees the current position.
    pub fn stereo_sweep(&self) -> Option<([f32; 2], u8)> {
        let word = self.stereo_sweep.load(Relaxed);
        let hz = |n: u64| (n & ((1 << 28) - 1)) as f32 / 256.;
        (word != 0).then(|| ([hz(word >> 28), hz(word)], (word >> 56) as u8))
    }

    /// Hold each band's strongest detector sample until the display drains it.
    /// Packing the gain in the low word keeps the pair coherent across blocks.
    pub fn observe_multiband(&self, bands: [BandReading; 3]) {
        for (slot, band) in self.multiband.iter().zip(bands) {
            if band.level > 0. && band.level.is_finite() && band.gain_db.is_finite() {
                let pair =
                    (u64::from(band.level.to_bits()) << 32) | u64::from(band.gain_db.to_bits());
                slot.fetch_max(pair, Relaxed);
            }
        }
    }

    /// Drain low, mid and high independently of the stereo output meter.
    pub fn take_multiband(&self) -> [BandReading; 3] {
        self.multiband.each_ref().map(|slot| {
            let pair = slot.swap(0, Relaxed);
            BandReading {
                level: f32::from_bits((pair >> 32) as u32),
                gain_db: f32::from_bits(pair as u32),
            }
        })
    }

    // One coherent scalar per slot: 16-bit refresh counter, 8-bit pad (zero for
    // a standalone sampler), 40-bit source frame + 1 (zero for silence).
    const FRAME_MASK: u64 = (1 << 40) - 1;

    /// Publish one playhead per committed block. Never truncate an oversized position.
    pub fn observe_sample_playhead(&self, head: Option<crate::SamplePlayhead>) {
        match head {
            Some(head) => self.observe_sample_playheads(&[head], 1),
            None => self.observe_sample_playheads(&[], 0),
        }
    }

    /// Publish up to [`PLAYHEAD_SLOTS`] youngest-first playheads and the total
    /// active voice count once per committed block. Lock-free and allocation-free.
    pub fn observe_sample_playheads(&self, heads: &[crate::SamplePlayhead], active_voices: u32) {
        let mut written = 0_usize;
        let stamp = if heads.is_empty() {
            0
        } else {
            u64::from((self.playhead_epoch.fetch_add(1, Relaxed).wrapping_add(1)) & 0xffff)
        };
        for head in heads {
            if written >= PLAYHEAD_SLOTS {
                break;
            }
            if head.frame >= Self::FRAME_MASK {
                continue;
            }
            let pad = head.pad_note.map_or(0, |note| u64::from(note) + 1);
            let word = (stamp << 48) | (pad << 40) | (head.frame + 1);
            self.playheads[written].store(word, Relaxed);
            written += 1;
        }
        for slot in &self.playheads[written..] {
            if slot.load(Relaxed) != 0 {
                slot.store(0, Relaxed);
            }
        }
        let voices = if written == 0 { 0 } else { active_voices };
        if self.active_voices.load(Relaxed) != voices {
            self.active_voices.store(voices, Relaxed);
        }
    }

    /// Non-destructive youngest `(source frame, refresh counter)` for the visible sample.
    pub fn sample_playhead(&self, pad_note: Option<u8>) -> Option<(u64, u16)> {
        let pad = pad_note.map_or(0, |note| u64::from(note) + 1);
        for slot in &self.playheads {
            let word = slot.load(Relaxed);
            if word == 0 {
                continue;
            }
            if ((word >> 40) & 255) != pad {
                continue;
            }
            if let Some(frame) = (word & Self::FRAME_MASK).checked_sub(1) {
                return Some((frame, (word >> 48) as u16));
            }
        }
        None
    }

    /// Non-destructive polyphonic `(source frame, refresh counter)` list for the
    /// visible sample (standalone `None` or a specific Drum Rack pad note).
    /// Returns the number of entries written into `out`.
    pub fn sample_playheads(&self, pad_note: Option<u8>, out: &mut [(u64, u16)]) -> usize {
        if out.is_empty() {
            return 0;
        }
        let pad = pad_note.map_or(0, |note| u64::from(note) + 1);
        let mut count = 0_usize;
        for slot in &self.playheads {
            if count >= out.len() {
                break;
            }
            let word = slot.load(Relaxed);
            if word == 0 || ((word >> 40) & 255) != pad {
                continue;
            }
            if let Some(frame) = (word & Self::FRAME_MASK).checked_sub(1) {
                out[count] = (frame, (word >> 48) as u16);
                count += 1;
            }
        }
        count
    }

    /// Non-destructive active voice count published by the most recent committed block.
    pub fn active_voice_count(&self) -> u32 {
        self.active_voices.load(Relaxed)
    }

    /// CONTROL ONLY: complete exclusive payload declaration for this value.
    /// The containing Arc allocation/header and each owning handle are separate.
    /// No heap/shared/Weak children exist; new fields require owning-module audit.
    pub fn control_storage_declaration(&self) -> crate::PreparedStorageDeclaration {
        let Self {
            modulation: _,
            playheads: _,
            playhead_epoch: _,
            active_voices: _,
            input: _,
            output: _,
            track_output: _,
            reduction: _,
            multiband: _,
            stereo_sweep: _,
            wave_bank: _,
            clipped: _,
            post_input_peak: _,
            render_work: _,
            instrument_work: _,
        } = self;
        crate::PreparedStorageDeclaration::ExclusiveOnly {
            bytes: std::mem::size_of::<Self>(),
        }
    }

    /// Independent host-owner timing lane. Track/Return output endpoints use
    /// this lane; signal peaks and device DSP never synthesize timing data.
    pub fn render_work(&self) -> &RenderWorkMeter {
        &self.render_work
    }

    /// The generator shares this endpoint with its track, but never its timing lane.
    pub fn instrument_work(&self) -> &RenderWorkMeter {
        &self.instrument_work
    }

    /// Accumulate every block until the UI drains it, retaining short transients.
    pub fn observe_input(&self, frames: &[[f32; 2]]) {
        Self::observe(&self.input, frames);
    }
    /// Foreign providers receive untrimmed frames for aligned dry history.
    /// Meter their actual wet input without changing that borrowed signal.
    pub(crate) fn observe_input_with_gain(&self, frames: &[[f32; 2]], gain: f32) {
        Self::observe_with_gain(&self.input, frames, gain);
    }
    /// Accumulate left and right independently for the stereo output meter.
    pub fn observe_output(&self, frames: &[[f32; 2]]) {
        Self::observe_stereo(&self.output, frames);
    }
    fn observe_stereo(output: &[AtomicU32; 2], frames: &[[f32; 2]]) {
        const EXP_MASK: u32 = 0x7f80_0000;
        let mut peaks = [0_u32; 2];
        for frame in frames {
            let l = frame[0].to_bits() & 0x7fff_ffff;
            let r = frame[1].to_bits() & 0x7fff_ffff;
            peaks[0] = peaks[0].max(if l < EXP_MASK { l } else { 0 });
            peaks[1] = peaks[1].max(if r < EXP_MASK { r } else { 0 });
        }
        Self::publish_output_bits(output, peaks);
    }
    fn publish_output_bits(output: &[AtomicU32; 2], peaks: [u32; 2]) {
        for (target, bits) in output.iter().zip(peaks) {
            if bits != 0 {
                target.fetch_max(bits, Relaxed);
            }
        }
    }
    fn publish_output(output: &[AtomicU32; 2], peaks: [f32; 2]) {
        Self::publish_output_bits(output, [peaks[0].to_bits(), peaks[1].to_bits()]);
    }
    /// Accumulate the containing track's post-fader output independently of
    /// the instrument's own input and output taps.
    pub fn observe_track_output(&self, frames: &[[f32; 2]]) {
        Self::observe_stereo(&self.track_output, frames);
    }
    /// Drain the aggregate track-output peak for the legacy single display consumer.
    /// This consumes both channels, just like [`Self::take_track_output_stereo`].
    pub fn take_track_output(&self) -> f32 {
        let [left, right] = self.take_track_output_stereo();
        left.max(right)
    }
    /// Drain independent post-fader peaks, left then right. There is one display
    /// consumer; choose this or the aggregate drain, not both. Each channel
    /// accumulates independently between drains, not at one synchronous instant.
    pub fn take_track_output_stereo(&self) -> [f32; 2] {
        self.track_output
            .each_ref()
            .map(|peak| f32::from_bits(peak.swap(0, Relaxed)))
    }
    /// Recover a device tap from an analytic source's already mixed lanes.
    /// Unity lanes are exact; fader normalization carries f32 rounding only.
    /// Muted/zero-gain lanes contribute no measured signal.
    pub fn observe_mixed(&self, frames: &[[f32; 2]], gains: [f32; 2], input: bool) {
        let mut raw_peaks = [0.0_f32; 2];
        for frame in frames {
            let l = frame[0].abs();
            if l.is_finite() {
                raw_peaks[0] = raw_peaks[0].max(l);
            }
            let r = frame[1].abs();
            if r.is_finite() {
                raw_peaks[1] = raw_peaks[1].max(r);
            }
        }
        let mut peaks = [0.0_f32; 2];
        for channel in 0..2 {
            if gains[channel] > 0.0 && raw_peaks[channel] > 0.0 {
                let value = raw_peaks[channel] / gains[channel];
                if value.is_finite() {
                    peaks[channel] = value;
                }
            }
        }
        if input {
            let bits = peaks[0].max(peaks[1]).to_bits();
            if bits != 0 {
                self.input.fetch_max(bits, Relaxed);
            }
        } else {
            Self::publish_output(&self.output, peaks);
        }
    }
    fn observe(peak: &AtomicU32, frames: &[[f32; 2]]) {
        const EXP_MASK: u32 = 0x7f80_0000;
        let mut max_bits = 0_u32;
        for frame in frames {
            let l = frame[0].to_bits() & 0x7fff_ffff;
            let r = frame[1].to_bits() & 0x7fff_ffff;
            let fl = if l < EXP_MASK { l } else { 0 };
            let fr = if r < EXP_MASK { r } else { 0 };
            max_bits = max_bits.max(fl).max(fr);
        }
        if max_bits != 0 {
            peak.fetch_max(max_bits, Relaxed);
        }
    }
    fn observe_with_gain(peak: &AtomicU32, frames: &[[f32; 2]], gain: f32) {
        if gain == 1.0 {
            Self::observe(peak, frames);
            return;
        }
        const EXP_MASK: u32 = 0x7f80_0000;
        let mut max_bits = 0_u32;
        for frame in frames {
            let l = (frame[0] * gain).to_bits() & 0x7fff_ffff;
            let r = (frame[1] * gain).to_bits() & 0x7fff_ffff;
            let fl = if l < EXP_MASK { l } else { 0 };
            let fr = if r < EXP_MASK { r } else { 0 };
            max_bits = max_bits.max(fl).max(fr);
        }
        if max_bits != 0 {
            peak.fetch_max(max_bits, Relaxed);
        }
    }
    /// One UI consumer drains the maxima since its last refresh: the
    /// channel-combined input peak and the post-device left/right peaks.
    pub fn take_peaks(&self) -> DevicePeaks {
        DevicePeaks {
            input: f32::from_bits(self.input.swap(0, Relaxed)),
            output: self
                .output
                .each_ref()
                .map(|peak| f32::from_bits(peak.swap(0, Relaxed))),
        }
    }
    pub(crate) fn observe_dynamics(&self, reading: DynamicsMeter) {
        if reading.post_input_peak.is_finite() && reading.post_input_peak > 0.0 {
            self.post_input_peak
                .fetch_max(reading.post_input_peak.to_bits(), Relaxed);
        }
        for (target, value) in self.reduction.iter().zip(reading.reduction_db) {
            // Both signs of zero mean no attenuation. The -0 bit pattern
            // would otherwise outrank every positive finite reading.
            if value.is_finite() && value > 0.0 {
                target.fetch_max(value.to_bits(), Relaxed);
            }
        }
        if reading.clipped {
            self.clipped.store(1, Relaxed);
        }
    }
    /// One UI consumer drains independently of the input/output sample peaks.
    pub fn take_dynamics(&self) -> DynamicsMeter {
        DynamicsMeter {
            reduction_db: std::array::from_fn(|i| {
                f32::from_bits(self.reduction[i].swap(0, Relaxed))
            }),
            clipped: self.clipped.swap(0, Relaxed) != 0,
            post_input_peak: f32::from_bits(self.post_input_peak.swap(0, Relaxed)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wave_bank_keeps_all_stereo_pairs_rejects_torn_frames_and_wraps() {
        let meter = DeviceMeter::default();
        assert_eq!(meter.wave_bank(), None);
        let levels = std::array::from_fn(|i| i as f32 / 31.);
        for _ in 0..256 {
            meter.observe_wave_bank(Some(levels));
        }
        let current = meter.wave_bank().unwrap();
        assert_eq!(meter.wave_bank(), Some(current));
        for (read, written) in current.into_iter().zip(levels) {
            assert!((read - written).abs() <= 0.5 / 127.);
        }
        let old = meter.wave_bank[2].load(Relaxed);
        meter.observe_wave_bank(Some([0.; 32]));
        assert_eq!(meter.wave_bank(), Some([0.; 32]));
        meter.wave_bank[2].store(old, Relaxed);
        assert!(meter.wave_bank().is_none());
        meter.observe_wave_bank(None);
        assert!(meter.wave_bank().is_none());
    }
    #[test]
    fn multiband_peaks_keep_each_gain_paired_with_its_own_detector_sample() {
        let meter = DeviceMeter::default();
        let reading = |level, gain_db| BandReading { level, gain_db };
        meter.observe_multiband([reading(0.9, -4.), reading(0.1, 8.), reading(f32::NAN, 2.)]);
        meter.observe_multiband([
            reading(0.2, 12.),
            reading(0.2, -1.),
            reading(1., f32::INFINITY),
        ]);
        assert_eq!(
            meter.take_multiband(),
            [reading(0.9, -4.), reading(0.2, -1.), BandReading::default()]
        );
        assert_eq!(meter.take_multiband(), [BandReading::default(); 3]);
    }

    #[test]
    fn polyphonic_and_multi_pad_playheads_coexist_without_clobbering() {
        let meter = DeviceMeter::default();
        assert_eq!(meter.active_voice_count(), 0);
        // Simultaneous Drum Rack pads 36 and 38 both stay readable with fresh stamps.
        let pad_a = crate::SamplePlayhead {
            frame: 120,
            age: 4,
            pad_note: Some(36),
        };
        let pad_b = crate::SamplePlayhead {
            frame: 640,
            age: 16,
            pad_note: Some(38),
        };
        meter.observe_sample_playheads(&[pad_a, pad_b], 3);
        assert_eq!(meter.active_voice_count(), 3);
        let a1 = meter.sample_playhead(Some(36)).unwrap();
        let b1 = meter.sample_playhead(Some(38)).unwrap();
        assert_eq!(a1.0, 120);
        assert_eq!(b1.0, 640);
        assert_eq!(meter.sample_playhead(None), None);
        // Reordering pads on the next block still refreshes both stamps cleanly.
        meter.observe_sample_playheads(&[pad_b, pad_a], 2);
        assert_eq!(meter.active_voice_count(), 2);
        let a2 = meter.sample_playhead(Some(36)).unwrap();
        let b2 = meter.sample_playhead(Some(38)).unwrap();
        assert_ne!(a2.1, a1.1);
        assert_ne!(b2.1, b1.1);

        // Standalone polyphonic voices return youngest-first in `sample_playheads`.
        let voices = [
            crate::SamplePlayhead {
                frame: 10,
                age: 2,
                pad_note: None,
            },
            crate::SamplePlayhead {
                frame: 200,
                age: 50,
                pad_note: None,
            },
            crate::SamplePlayhead {
                frame: 500,
                age: 100,
                pad_note: None,
            },
        ];
        meter.observe_sample_playheads(&voices, 5);
        assert_eq!(meter.active_voice_count(), 5);
        let mut out = [(0_u64, 0_u16); PLAYHEAD_SLOTS];
        let count = meter.sample_playheads(None, &mut out);
        assert_eq!(count, 3);
        assert_eq!([out[0].0, out[1].0, out[2].0], [10, 200, 500]);
        assert_eq!(meter.sample_playhead(None).unwrap().0, 10);

        // Silence clears all slots and voice count.
        meter.observe_sample_playheads(&[], 0);
        assert_eq!(meter.active_voice_count(), 0);
        assert_eq!(meter.sample_playheads(None, &mut out), 0);
    }

    #[test]
    fn playhead_is_pad_specific_and_refreshes_even_at_the_same_loop_position() {
        let meter = DeviceMeter::default();
        let head = crate::SamplePlayhead {
            frame: 0,
            age: 8,
            pad_note: Some(127),
        };
        meter.observe_sample_playhead(Some(head));
        let first = meter.sample_playhead(Some(127)).unwrap();
        assert_eq!(first.0, 0);
        assert_eq!(meter.sample_playhead(None), None);
        assert_eq!(meter.sample_playhead(Some(0)), None);
        meter.observe_sample_playhead(Some(head));
        assert_ne!(meter.sample_playhead(Some(127)).unwrap().1, first.1);
        meter.observe_sample_playhead(None);
        assert_eq!(meter.sample_playhead(Some(127)), None);
    }

    #[test]
    fn endpoint_payload_plus_counter_header_accounts_for_arc_tail_padding() {
        use std::{mem::size_of, sync::atomic::AtomicUsize};
        // The pinned native ArcInner is repr(C): strong, weak, then data.
        #[repr(C)]
        struct ArcInnerLayout {
            strong: AtomicUsize,
            weak: AtomicUsize,
            data: DeviceMeter,
        }
        assert_eq!(
            size_of::<DeviceMeter>() + 2 * size_of::<usize>(),
            size_of::<ArcInnerLayout>(),
        );
    }

    #[test]
    fn short_transients_survive_quiet_blocks_and_invalid_samples() {
        let meter = DeviceMeter::default();
        meter.observe_input(&[[0.1, -1.2]]);
        meter.observe_output(&[[0.4, -0.8]]);
        meter.observe_track_output(&[[0.3, -0.6]]);
        for _ in 0..10 {
            meter.observe_input(&[[0.01; 2]]);
        }
        meter.observe_output(&[[f32::NAN, f32::INFINITY]]);
        assert_eq!(
            meter.take_peaks(),
            DevicePeaks {
                input: 1.2,
                output: [0.4, 0.8],
            }
        );
        assert_eq!(meter.take_track_output(), 0.6);
        assert_eq!(meter.take_track_output(), 0.0);
        assert_eq!(meter.take_peaks(), DevicePeaks::default());
    }

    #[test]
    fn output_channels_stay_independent_for_direct_and_mixed_taps() {
        let meter = DeviceMeter::default();
        meter.observe_output(&[[0.5, 0.0], [-0.25, f32::NAN]]);
        meter.observe_output(&[[0.0, -0.125]]);
        assert_eq!(meter.take_peaks().output, [0.5, 0.125]);
        // A muted lane contributes no evidence; the other lane is normalized.
        meter.observe_mixed(&[[0.5, 0.3]], [0.5, 0.0], false);
        meter.observe_mixed(&[[0.2, 0.6]], [0.5, 0.5], true);
        assert_eq!(
            meter.take_peaks(),
            DevicePeaks {
                input: 1.2,
                output: [1.0, 0.0],
            }
        );
    }

    #[test]
    fn track_channels_retain_transients_independently_and_legacy_drain_consumes_both() {
        let meter = DeviceMeter::default();
        meter.observe_output(&[[0.125, 0.25]]);
        meter.observe_track_output(&[[0.5, -0.125], [f32::NAN, -2.0]]);
        meter.observe_track_output(&[[0.001, f32::INFINITY], [-0.0, 0.0]]);
        meter.observe_track_output(&[]);
        assert_eq!(
            meter.take_peaks().output,
            [0.125, 0.25],
            "device output is independent of track output"
        );
        assert_eq!(meter.take_track_output_stereo(), [0.5, 2.0]);
        assert_eq!(meter.take_track_output_stereo(), [0.0; 2]);
        meter.observe_track_output(&[[-0.75, 0.25]]);
        assert_eq!(meter.take_track_output(), 0.75);
        assert_eq!(meter.take_track_output_stereo(), [0.0; 2]);
        meter.observe_track_output(&[[0.0, -0.875]]);
        assert_eq!(meter.take_track_output(), 0.875);
        assert_eq!(meter.take_track_output(), 0.0);
        assert_eq!(
            meter.control_storage_declaration(),
            crate::PreparedStorageDeclaration::ExclusiveOnly {
                bytes: std::mem::size_of::<DeviceMeter>()
            }
        );
    }

    #[test]
    fn negative_zero_does_not_hide_later_attenuation() {
        let meter = DeviceMeter::default();
        meter.observe_dynamics(DynamicsMeter {
            reduction_db: [-0.0, 0.0],
            clipped: false,
            post_input_peak: 0.0,
        });
        meter.observe_dynamics(DynamicsMeter {
            reduction_db: [6.0, 3.0],
            clipped: false,
            post_input_peak: 0.0,
        });
        assert_eq!(meter.take_dynamics().reduction_db, [6.0, 3.0]);
    }

    #[test]
    fn dynamics_peaks_are_independent_and_ignore_invalid_readings() {
        let meter = DeviceMeter::default();
        meter.observe_input(&[[0.25, -0.5]]);
        meter.observe_output(&[[0.75, -1.0]]);
        meter.observe_dynamics(DynamicsMeter {
            reduction_db: [3.0, 5.5],
            clipped: false,
            post_input_peak: 1.25,
        });
        meter.observe_dynamics(DynamicsMeter {
            reduction_db: [f32::NAN, f32::INFINITY],
            clipped: true,
            post_input_peak: f32::INFINITY,
        });
        meter.observe_dynamics(DynamicsMeter {
            reduction_db: [-2.0, f32::NEG_INFINITY],
            clipped: false,
            post_input_peak: 0.0,
        });

        assert_eq!(
            meter.take_peaks(),
            DevicePeaks {
                input: 0.5,
                output: [0.75, 1.0],
            }
        );
        assert_eq!(
            meter.take_dynamics(),
            DynamicsMeter {
                reduction_db: [3.0, 5.5],
                clipped: true,
                post_input_peak: 1.25,
            }
        );
        assert_eq!(meter.take_dynamics(), DynamicsMeter::default());
        assert_eq!(meter.take_peaks(), DevicePeaks::default());
        assert_eq!(
            meter.control_storage_declaration(),
            crate::PreparedStorageDeclaration::ExclusiveOnly {
                bytes: std::mem::size_of::<DeviceMeter>(),
            }
        );
    }
}
