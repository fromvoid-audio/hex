//! Zero-allocation ITU-R BS.1770-4 K-weighted sliding short-term LUFS meter.
//!
//! Runs exclusively off-callback inside `ProjectWorker` on the already-captured
//! Main mix and reference player stereo streams. Uses a fixed 30 × 100 ms ring
//! buffer (3.0 s EBU R128 Short-Term window) with a 400 ms minimum onset so
//! live loudness matching responds quickly while remaining smooth and accurate.

use hex_engine::Frame;
use std::f64::consts::PI;

const SHORT_TERM_HOPS: usize = 30;
const MIN_ONSET_HOPS: usize = 4;
const MIN_SUPPORTED_RATE: u32 = 8_000;
const ABSOLUTE_GATE_LUFS: f64 = -70.0;

#[derive(Clone, Copy, Debug)]
struct StereoBiquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: [f64; 2],
    z2: [f64; 2],
}

impl StereoBiquad {
    fn new(b0: f64, b1: f64, b2: f64, a1: f64, a2: f64) -> Self {
        Self {
            b0,
            b1,
            b2,
            a1,
            a2,
            z1: [0.0; 2],
            z2: [0.0; 2],
        }
    }

    fn reset(&mut self) {
        self.z1 = [0.0; 2];
        self.z2 = [0.0; 2];
    }

    #[inline(always)]
    fn process(&mut self, x: [f64; 2]) -> [f64; 2] {
        let y0 = self.b0 * x[0] + self.z1[0];
        let y1 = self.b0 * x[1] + self.z1[1];
        self.z1[0] = self.b1 * x[0] - self.a1 * y0 + self.z2[0];
        self.z1[1] = self.b1 * x[1] - self.a1 * y1 + self.z2[1];
        self.z2[0] = self.b2 * x[0] - self.a2 * y0;
        self.z2[1] = self.b2 * x[1] - self.a2 * y1;
        [y0, y1]
    }
}

/// ITU-R BS.1770-4 Stage 1 (pre-filter high-shelf) and Stage 2 (RLB high-pass)
/// computed via exact bilinear transform for any supported sample rate.
fn k_weighting_filters(sample_rate: u32) -> (StereoBiquad, StereoBiquad) {
    let fs = f64::from(sample_rate.max(MIN_SUPPORTED_RATE));
    // Stage 1: +3.999843853973347 dB high-shelf at 1681.974450955533 Hz, Q = 0.7071752369554196
    let f0_shelf = 1_681.974_450_955_533_f64;
    let db_shelf = 3.999_843_853_973_347_f64;
    let q_shelf = 0.707_175_236_955_419_6_f64;
    let k = (PI * f0_shelf / fs).tan();
    let vh = 10.0_f64.powf(db_shelf / 20.0);
    let vb = vh.powf(0.499_666_774_154_541_6);
    let a0 = 1.0 + k / q_shelf + k * k;
    let shelf = StereoBiquad::new(
        (vh + vb * k / q_shelf + k * k) / a0,
        2.0 * (k * k - vh) / a0,
        (vh - vb * k / q_shelf + k * k) / a0,
        2.0 * (k * k - 1.0) / a0,
        (1.0 - k / q_shelf + k * k) / a0,
    );

    // Stage 2: RLB high-pass at 38.13547087602444 Hz, Q = 0.5003270373238773
    let f0_hp = 38.135_470_876_024_44_f64;
    let q_hp = 0.500_327_037_323_877_3_f64;
    let k_hp = (PI * f0_hp / fs).tan();
    let a0_hp = 1.0 + k_hp / q_hp + k_hp * k_hp;
    let highpass = StereoBiquad::new(
        1.0 / a0_hp,
        -2.0 / a0_hp,
        1.0 / a0_hp,
        2.0 * (k_hp * k_hp - 1.0) / a0_hp,
        (1.0 - k_hp / q_hp + k_hp * k_hp) / a0_hp,
    );
    (shelf, highpass)
}

#[derive(Clone, Debug)]
pub(in crate::spectrum_worker::project) struct ShortTermLufsMeter {
    enabled: bool,
    shelf: StereoBiquad,
    highpass: StereoBiquad,
    hops: [usize; 10],
    hop_powers: [f64; SHORT_TERM_HOPS],
    hop_frames: [usize; SHORT_TERM_HOPS],
    ring_write: usize,
    ring_len: usize,
    hop_phase: usize,
    acc_power: f64,
    acc_frames: usize,
}

impl ShortTermLufsMeter {
    pub(in crate::spectrum_worker::project) fn new(sample_rate: u32) -> Self {
        let enabled = sample_rate >= MIN_SUPPORTED_RATE;
        let rate = sample_rate.max(MIN_SUPPORTED_RATE);
        let (shelf, highpass) = k_weighting_filters(rate);
        let boundary = |hop: usize| hop as u64 * u64::from(rate) / 10;
        let hops = std::array::from_fn(|i| (boundary(i + 1) - boundary(i)).max(1) as usize);
        Self {
            enabled,
            shelf,
            highpass,
            hops,
            hop_powers: [0.0; SHORT_TERM_HOPS],
            hop_frames: [0; SHORT_TERM_HOPS],
            ring_write: 0,
            ring_len: 0,
            hop_phase: 0,
            acc_power: 0.0,
            acc_frames: 0,
        }
    }

    pub(in crate::spectrum_worker::project) fn reset(&mut self) {
        self.shelf.reset();
        self.highpass.reset();
        self.hop_powers.fill(0.0);
        self.hop_frames.fill(0);
        self.ring_write = 0;
        self.ring_len = 0;
        self.hop_phase = 0;
        self.acc_power = 0.0;
        self.acc_frames = 0;
    }

    /// Ingest a validated stereo slice. Returns `false` and resets if any
    /// sample or filter state becomes non-finite. Zero allocations.
    pub(in crate::spectrum_worker::project) fn ingest(&mut self, samples: &[Frame]) -> bool {
        if !self.enabled {
            return true;
        }
        let mut target_hop = self.hops[self.hop_phase];
        for &[l, r] in samples {
            if !l.is_finite() || !r.is_finite() {
                self.reset();
                return false;
            }
            let k = self
                .highpass
                .process(self.shelf.process([f64::from(l), f64::from(r)]));
            self.acc_power += k[0] * k[0] + k[1] * k[1];
            self.acc_frames += 1;
            if self.acc_frames >= target_hop {
                if !self.acc_power.is_finite() {
                    self.reset();
                    return false;
                }
                self.hop_powers[self.ring_write] = self.acc_power;
                self.hop_frames[self.ring_write] = self.acc_frames;
                self.ring_write = (self.ring_write + 1) % SHORT_TERM_HOPS;
                self.ring_len = (self.ring_len + 1).min(SHORT_TERM_HOPS);
                self.hop_phase = (self.hop_phase + 1) % self.hops.len();
                target_hop = self.hops[self.hop_phase];
                self.acc_power = 0.0;
                self.acc_frames = 0;
            }
        }
        if !self.acc_power.is_finite() {
            self.reset();
            return false;
        }
        true
    }

    /// Current ITU-R BS.1770-4 K-weighted sliding short-term loudness in LUFS,
    /// or `None` before the 400 ms onset or when below the `-70 LUFS` gate.
    pub(in crate::spectrum_worker::project) fn short_term_lufs(&self) -> Option<f32> {
        if !self.enabled || self.ring_len < MIN_ONSET_HOPS {
            return None;
        }
        let mut total_power = 0.0_f64;
        let mut total_frames = 0_usize;
        for i in 0..self.ring_len {
            total_power += self.hop_powers[i];
            total_frames += self.hop_frames[i];
        }
        if total_frames == 0 || total_power <= 0.0 || !total_power.is_finite() {
            return None;
        }
        let mean_power = total_power / total_frames as f64;
        let lufs = -0.691 + 10.0 * mean_power.log10();
        (lufs > ABSOLUTE_GATE_LUFS && lufs.is_finite()).then_some(lufs as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stereo_sine(rate: u32, hz: f64, amplitude: f32, seconds: f64) -> Vec<Frame> {
        let len = (f64::from(rate) * seconds).round() as usize;
        (0..len)
            .map(|i| {
                let s = (2.0 * PI * hz * i as f64 / f64::from(rate)).sin() as f32 * amplitude;
                [s, s]
            })
            .collect()
    }

    #[test]
    fn calibrated_1khz_stereo_sine_matches_bs1770_across_sample_rates() {
        for rate in [44_100_u32, 48_000, 96_000] {
            let mut meter = ShortTermLufsMeter::new(rate);
            // Amplitude 0.1 (-20 dBFS stereo 1 kHz sine) measures ~ -20.04 LUFS.
            let frames = stereo_sine(rate, 1_000.0, 0.1, 3.2);
            assert!(meter.ingest(&frames));
            let lufs = meter.short_term_lufs().expect("valid lufs");
            assert!(
                (f64::from(lufs) - (-20.04)).abs() < 0.15,
                "rate={rate}: expected ~-20.04 LUFS, got {lufs}"
            );
        }
    }

    #[test]
    fn onset_gate_silence_and_non_finite_reset_behave_cleanly() {
        let rate = 48_000_u32;
        let mut meter = ShortTermLufsMeter::new(rate);
        // Before 400 ms onset: None.
        let short = stereo_sine(rate, 1_000.0, 0.25, 0.25);
        assert!(meter.ingest(&short));
        assert_eq!(meter.short_term_lufs(), None);

        // After 500 ms total: valid reading appears.
        assert!(meter.ingest(&short));
        let lufs = meter.short_term_lufs().expect("onset reached");
        assert!((f64::from(lufs) - (-12.08)).abs() < 0.25, "got {lufs}");

        // 3.1 s of silence drops below -70 LUFS -> None.
        let silence = vec![[0.0_f32; 2]; rate as usize * 3 + 5_000];
        assert!(meter.ingest(&silence));
        assert_eq!(meter.short_term_lufs(), None);

        // Non-finite sample resets cleanly and rejects block.
        assert!(meter.ingest(&stereo_sine(rate, 1_000.0, 0.25, 0.6)));
        assert!(meter.short_term_lufs().is_some());
        assert!(!meter.ingest(&[[f32::NAN, 0.0]]));
        assert_eq!(meter.short_term_lufs(), None);
    }
}
