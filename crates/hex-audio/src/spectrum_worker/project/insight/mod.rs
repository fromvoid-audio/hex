//! Off-callback Main-output multiband waveform history and stereo field analysis.
//!
//! Runs exclusively inside `ProjectWorker` on the already-captured contiguous
//! Master stereo (`[L, R]`) stream, keeping the audio callback untouched and
//! allocation-free. All ring buffers are fixed-size and preallocated at worker
//! construction so `ingest` performs zero heap allocations.

use super::super::SpectrumWorkerError;
use crate::spectrum::{FLOOR_DBFS, SPECTRUM_BANDS};
use hex_engine::Frame;

/// Rolling multiband waveform history capacity (~4.27 s at 120 columns/sec).
pub const MAIN_WAVEFORM_COLUMNS: usize = 512;
/// Target scrolling column cadence in columns per second (independent of sample rate).
pub const MAIN_WAVEFORM_COLUMNS_PER_SEC: u32 = 120;
/// Number of recent L/R sample pairs published for the compact stereometer scope.
pub const MAIN_STEREO_SCOPE_POINTS: usize = 256;

const LOW_CROSSOVER_HZ: f32 = 250.0;
const HIGH_CROSSOVER_HZ: f32 = 2_500.0;
/// Decimate stereo scope input so 256 points span ~1024 samples (~21 ms at 48 kHz).
const SCOPE_DECIMATION: usize = 4;
const CORRELATION_TIME_CONSTANT_SEC: f32 = 0.14;
const PEAK_DECAY_PER_SEC_DB: f32 = 24.0;
const DENORMAL_FLUSH: f32 = 1.0e-20;
/// Allow both the maximum compensation path and a retained Main pass delay.
const MAX_DELAY: usize = hex_engine::compensation::MAX_COMPENSATION_FRAMES as usize
    + hex_lattice::MAX_MAIN_PASS_DELAY_FRAMES as usize;
const DELAY_SLOTS: usize = MAX_DELAY + 1;
const MIN_COLUMN_FRAMES: usize =
    (hex_lattice_contract::MIN_DEVICE_SAMPLE_RATE / MAIN_WAVEFORM_COLUMNS_PER_SEC) as usize;
const OVERLAY_COLUMNS: usize = MAX_DELAY.div_ceil(MIN_COLUMN_FRAMES) + 1;

#[derive(Clone, Copy, Default)]
struct OverlayColumn {
    selected_peak_l: f32,
    selected_peak_r: f32,
    selected_sum_sq: f32,
    pre_peak_l: f32,
    pre_peak_r: f32,
    pre_sum_sq: f32,
    diff_sum_sq: f32,
    pre_valid_frames: usize,
}

/// One time-slice of Main stereo amplitude and 3-band spectral energy.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MainWaveformColumn {
    /// Linear peak magnitude of the left channel in this slice (`>= 0`).
    pub peak_l: f32,
    /// Linear peak magnitude of the right channel in this slice (`>= 0`).
    pub peak_r: f32,
    /// Combined stereo RMS magnitude in this slice (`>= 0`).
    pub rms: f32,
    /// Low-band (`< 250 Hz`) stereo RMS energy (`>= 0`).
    pub low: f32,
    /// Mid-band (`250 Hz – 2.5 kHz`) stereo RMS energy (`>= 0`).
    pub mid: f32,
    /// High-band (`> 2.5 kHz`) stereo RMS energy (`>= 0`).
    pub high: f32,
    /// Combined linear peak magnitude of selected track(s) left channel (`>= 0`).
    pub selected_peak_l: f32,
    /// Combined linear peak magnitude of selected track(s) right channel (`>= 0`).
    pub selected_peak_r: f32,
    /// Combined stereo RMS magnitude of selected track(s) (`>= 0`).
    pub selected_rms: f32,
}

/// Published snapshot of Main multiband waveform history and stereo metering.
#[derive(Clone, Debug, PartialEq)]
pub struct MainInsight {
    /// Last completed low-frequency analysis, absent during window warmup.
    pub bass: Option<crate::spectrum::BassProfile>,
    pub sample_rate_hz: u32,
    /// Five-second exponential RMS per raw spectrum band, in the same scale as SpectrumFrame.
    pub rms_dbfs: [f32; SPECTRUM_BANDS],
    /// Chronological rolling columns (indices `..waveform_len as usize`, oldest -> newest).
    pub waveform: [MainWaveformColumn; MAIN_WAVEFORM_COLUMNS],
    /// Number of valid columns currently in `waveform` (`0..=MAIN_WAVEFORM_COLUMNS`).
    pub waveform_len: u16,
    /// Monotonic count of committed columns since analyzer reset, anchoring
    /// scrolling groups in world-space so peaks never shimmer across buckets.
    pub column_cursor: u64,
    /// Fractional progress (`0.0..1.0`) into the next uncommitted column for
    /// continuous sub-pixel horizontal scrolling.
    pub sub_column_phase: f32,
    /// Recent Main stereo `[L, R]` pairs for the goniometer/stereometer (`..scope_len as usize`).
    pub scope_points: [[f32; 2]; MAIN_STEREO_SCOPE_POINTS],
    /// Number of valid pairs currently in `scope_points` (`0..=MAIN_STEREO_SCOPE_POINTS`).
    pub scope_len: u16,
    /// Smoothed L/R phase correlation in `-1.0..=1.0` (`0.0` when silent).
    pub correlation: f32,
    /// Smoothed stereo L/R balance in `-1.0..=1.0` (`-1` = left, `+1` = right, `0` = center).
    pub balance: f32,
    /// Ballistic linear peak magnitude of left channel (`>= 0`).
    pub peak_l: f32,
    /// Ballistic linear peak magnitude of right channel (`>= 0`).
    pub peak_r: f32,
    /// Smoothed linear RMS magnitude of left channel (`>= 0`).
    pub rms_l: f32,
    /// Smoothed linear RMS magnitude of right channel (`>= 0`).
    pub rms_r: f32,
    /// ITU-R BS.1770-4 K-weighted sliding short-term loudness of the Main mix
    /// in LUFS (3.0 s window with 400 ms minimum onset; `None` when silent).
    pub short_term_lufs: Option<f32>,
}

impl Default for MainInsight {
    fn default() -> Self {
        Self {
            bass: None,
            sample_rate_hz: 48_000,
            rms_dbfs: [FLOOR_DBFS; SPECTRUM_BANDS],
            waveform: [MainWaveformColumn::default(); MAIN_WAVEFORM_COLUMNS],
            waveform_len: 0,
            column_cursor: 0,
            sub_column_phase: 0.0,
            scope_points: [[0.0; 2]; MAIN_STEREO_SCOPE_POINTS],
            scope_len: 0,
            correlation: 0.0,
            balance: 0.0,
            peak_l: 0.0,
            peak_r: 0.0,
            rms_l: 0.0,
            rms_r: 0.0,
            short_term_lufs: None,
        }
    }
}

impl MainInsight {
    pub fn waveform_columns(&self) -> &[MainWaveformColumn] {
        let len = usize::from(self.waveform_len).min(MAIN_WAVEFORM_COLUMNS);
        &self.waveform[..len]
    }

    pub fn scope(&self) -> &[[f32; 2]] {
        let len = usize::from(self.scope_len).min(MAIN_STEREO_SCOPE_POINTS);
        &self.scope_points[..len]
    }
}

/// 2-pole Butterworth TPT state-variable low-pass filter (zero-delay feedback).
#[derive(Clone, Copy, Debug)]
struct SvfLowpass {
    a1: f32,
    a2: f32,
    a3: f32,
    ic1: f32,
    ic2: f32,
}

impl SvfLowpass {
    fn new(cutoff_hz: f32, sample_rate: u32) -> Self {
        let fs = sample_rate.max(hex_lattice_contract::MIN_DEVICE_SAMPLE_RATE) as f32;
        let fc = cutoff_hz.clamp(10.0, fs * 0.42);
        let g = (std::f32::consts::PI * fc / fs).tan();
        let k = std::f32::consts::SQRT_2;
        let a1 = 1.0 / (1.0 + g * (g + k));
        let a2 = g * a1;
        let a3 = g * a2;
        Self {
            a1,
            a2,
            a3,
            ic1: 0.0,
            ic2: 0.0,
        }
    }

    fn reset(&mut self) {
        self.ic1 = 0.0;
        self.ic2 = 0.0;
    }

    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        let v3 = x - self.ic2;
        let v1 = self.a1 * self.ic1 + self.a2 * v3;
        let v2 = self.ic2 + self.a2 * self.ic1 + self.a3 * v3;
        let ic1 = 2.0 * v1 - self.ic1;
        let ic2 = 2.0 * v2 - self.ic2;
        self.ic1 = if ic1.abs() < DENORMAL_FLUSH || !ic1.is_finite() {
            0.0
        } else {
            ic1
        };
        self.ic2 = if ic2.abs() < DENORMAL_FLUSH || !ic2.is_finite() {
            0.0
        } else {
            ic2
        };
        if v2.is_finite() { v2 } else { 0.0 }
    }
}

/// Complementary 3-band crossover (`low + mid + high == x`) for one stereo pair.
#[derive(Clone, Copy, Debug)]
struct StereoThreeBand {
    low_l: SvfLowpass,
    low_r: SvfLowpass,
    mid_l: SvfLowpass,
    mid_r: SvfLowpass,
}

impl StereoThreeBand {
    fn new(sample_rate: u32) -> Self {
        Self {
            low_l: SvfLowpass::new(LOW_CROSSOVER_HZ, sample_rate),
            low_r: SvfLowpass::new(LOW_CROSSOVER_HZ, sample_rate),
            mid_l: SvfLowpass::new(HIGH_CROSSOVER_HZ, sample_rate),
            mid_r: SvfLowpass::new(HIGH_CROSSOVER_HZ, sample_rate),
        }
    }

    fn reset(&mut self) {
        self.low_l.reset();
        self.low_r.reset();
        self.mid_l.reset();
        self.mid_r.reset();
    }

    /// Returns `(low_sq, mid_sq, high_sq)` summed across L and R so anti-phase
    /// stereo content preserves accurate spectral energy.
    #[inline]
    fn process_energy(&mut self, l: f32, r: f32) -> (f32, f32, f32) {
        let lo_l = self.low_l.process(l);
        let lo_r = self.low_r.process(r);
        let hi250_l = l - lo_l;
        let hi250_r = r - lo_r;
        let mi_l = self.mid_l.process(hi250_l);
        let mi_r = self.mid_r.process(hi250_r);
        let hi_l = hi250_l - mi_l;
        let hi_r = hi250_r - mi_r;
        (
            lo_l * lo_l + lo_r * lo_r,
            mi_l * mi_l + mi_r * mi_r,
            hi_l * hi_l + hi_r * hi_r,
        )
    }
}

/// Preallocated worker-side analyzer for Main multiband waveform + stereometer.
mod analyzer;
mod lufs;

use lufs::ShortTermLufsMeter;

pub(super) use analyzer::{InsightBlock, MainInsightAnalyzer};

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_block(
        rate: u32,
        freq_hz: f32,
        start: usize,
        len: usize,
        l_gain: f32,
        r_gain: f32,
    ) -> Vec<Frame> {
        (0..len)
            .map(|i| {
                let phase = std::f32::consts::TAU * freq_hz * (start + i) as f32 / rate as f32;
                let s = phase.sin();
                [s * l_gain, s * r_gain]
            })
            .collect()
    }

    fn ingest_master(analyzer: &mut MainInsightAnalyzer, generation: u64, block: &[Frame]) -> bool {
        analyzer.ingest(InsightBlock {
            generation,
            samples: block,
            layer_count: 1,
            route_delays: &[0; 0],
            frames: block.len(),
            layer_stride: block.len(),
            pre_main: None,
            main_latency_frames: 0,
        })
    }

    #[test]
    fn tonal_balance_averages_power_by_audio_time_and_resets_with_source() {
        let mut analyzer = MainInsightAnalyzer::new(48_000).unwrap();
        let block = [[0.0; 2]; 480];
        assert!(ingest_master(&mut analyzer, 1, &block));
        analyzer.observe_spectrum(&[-10.0; SPECTRUM_BANDS]);
        assert!((analyzer.snapshot().rms_dbfs[0] + 10.0).abs() < 0.001);
        assert!(ingest_master(&mut analyzer, 1, &block));
        analyzer.observe_spectrum(&[-30.0; SPECTRUM_BANDS]);
        // Equal durations at -10 and -30 dB average near -13 dB in power.
        let average = analyzer.snapshot().rms_dbfs[0];
        assert!((average + 12.97).abs() < 0.02);
        analyzer.observe_spectrum(&[0.0; SPECTRUM_BANDS]);
        assert_eq!(analyzer.snapshot().rms_dbfs[0], average);
        assert!(ingest_master(&mut analyzer, 2, &block));
        assert_eq!(analyzer.snapshot().rms_dbfs, [FLOOR_DBFS; SPECTRUM_BANDS]);
    }

    #[test]
    fn three_band_crossover_separates_low_mid_and_high_tones() {
        let rate = 48_000;
        for (freq, dominant) in [(60.0, 0), (1_000.0, 1), (7_321.0, 2)] {
            let mut analyzer = MainInsightAnalyzer::new(rate).unwrap();
            let block = sine_block(rate, freq, 0, 4_800, 0.5, 0.5);
            assert!(ingest_master(&mut analyzer, 1, &block));
            let snap = analyzer.snapshot();
            let last = snap.waveform_columns().last().copied().unwrap();
            let bands = [last.low, last.mid, last.high];
            let max_idx = bands
                .iter()
                .enumerate()
                .max_by(|(_, a), (_, b)| a.total_cmp(b))
                .unwrap()
                .0;
            assert_eq!(max_idx, dominant, "freq {freq} Hz produced bands {bands:?}");
            assert!((last.peak_l - 0.5).abs() < 0.05);
            assert!((last.peak_r - 0.5).abs() < 0.05);
            assert_eq!(last.selected_peak_l, 0.0);
            assert_eq!(last.selected_peak_r, 0.0);
            assert_eq!(last.selected_rms, 0.0);
        }
    }

    #[test]
    fn stereo_correlation_and_balance_distinguish_mono_antiphase_and_panned() {
        let rate = 48_000;
        let len = 12_000; // 250 ms
        // Mono in-phase -> correlation ~ +1.0, balance ~ 0.0
        let mut mono = MainInsightAnalyzer::new(rate).unwrap();
        ingest_master(&mut mono, 1, &sine_block(rate, 440.0, 0, len, 0.5, 0.5));
        let s = mono.snapshot();
        assert!(s.correlation > 0.98, "mono corr={}", s.correlation);
        assert!(s.balance.abs() < 0.02, "mono bal={}", s.balance);
        assert_eq!(s.scope().len(), MAIN_STEREO_SCOPE_POINTS);

        // Anti-phase -> correlation ~ -1.0, balance ~ 0.0, retains band energy
        let mut anti = MainInsightAnalyzer::new(rate).unwrap();
        ingest_master(&mut anti, 1, &sine_block(rate, 1_000.0, 0, len, 0.5, -0.5));
        let s = anti.snapshot();
        assert!(s.correlation < -0.98, "anti corr={}", s.correlation);
        assert!(s.waveform_columns().last().unwrap().mid > 0.2);

        // Hard left -> balance ~ -1.0, peak_l > 0, peak_r == 0
        let mut left = MainInsightAnalyzer::new(rate).unwrap();
        ingest_master(&mut left, 1, &sine_block(rate, 440.0, 0, len, 0.6, 0.0));
        let s = left.snapshot();
        assert!(s.balance < -0.98, "left bal={}", s.balance);
        assert!(s.peak_l > 0.5 && s.peak_r == 0.0);
    }

    #[test]
    fn nonfinite_input_and_generation_switch_reset_waveform_and_stereo_state() {
        let mut analyzer = MainInsightAnalyzer::new(48_000).unwrap();
        ingest_master(
            &mut analyzer,
            1,
            &sine_block(48_000, 440.0, 0, 2_000, 0.5, 0.5),
        );
        assert!(analyzer.snapshot().waveform_columns().len() > 2);

        // Switching generation clears prior project history
        ingest_master(&mut analyzer, 2, &[[0.0; 2]; 256]);
        assert!(analyzer.snapshot().waveform_columns().is_empty());

        // Non-finite sample resets cleanly
        ingest_master(
            &mut analyzer,
            2,
            &sine_block(48_000, 440.0, 0, 2_000, 0.5, 0.5),
        );
        assert!(!analyzer.snapshot().waveform_columns().is_empty());
        assert!(!ingest_master(&mut analyzer, 2, &[[f32::NAN, 0.0]]));
        let snap = analyzer.snapshot();
        assert!(snap.waveform_columns().is_empty());
        assert!(snap.scope().is_empty());
        assert_eq!(snap.correlation, 0.0);
        assert_eq!(snap.peak_l, 0.0);
    }

    #[test]
    fn selected_layers_sum_into_overlay_and_clear_without_resetting_main_history() {
        let rate = 48_000;
        let stride = 2_000;
        let master = sine_block(rate, 220.0, 0, stride, 0.8, 0.8);
        let track_a = sine_block(rate, 220.0, 0, stride, 0.25, 0.15);
        let track_b = sine_block(rate, 220.0, 0, stride, 0.20, 0.10);
        let mut packed = Vec::with_capacity(stride * 3);
        packed.extend_from_slice(&master);
        packed.extend_from_slice(&track_a);
        packed.extend_from_slice(&track_b);

        let mut analyzer = MainInsightAnalyzer::new(rate).unwrap();
        assert!(analyzer.ingest(InsightBlock {
            generation: 1,
            samples: &packed,
            layer_count: 3,
            route_delays: &[0; 2],
            frames: stride,
            layer_stride: stride,
            pre_main: None,
            main_latency_frames: 0,
        }));
        let snap = analyzer.snapshot();
        let last = snap.waveform_columns().last().copied().unwrap();
        assert!((last.peak_l - 0.8).abs() < 0.05);
        assert!((last.selected_peak_l - 0.45).abs() < 0.05);
        assert!((last.selected_peak_r - 0.25).abs() < 0.05);
        assert!(last.selected_rms > 0.2);

        // Selection switch clears only the selected overlay while preserving Main columns.
        let before_len = snap.waveform_columns().len();
        let before_cursor = snap.column_cursor;
        analyzer.clear_selected();
        let cleared = analyzer.snapshot();
        assert_eq!(cleared.waveform_columns().len(), before_len);
        assert_eq!(cleared.column_cursor, before_cursor);
        assert!((cleared.waveform_columns().last().unwrap().peak_l - 0.8).abs() < 0.05);
        assert!(
            cleared
                .waveform_columns()
                .iter()
                .all(|c| c.selected_peak_l == 0.0
                    && c.selected_peak_r == 0.0
                    && c.selected_rms == 0.0)
        );

        // Non-finite sample in a selected track layer resets cleanly.
        packed[stride] = [f32::NAN, 0.0];
        assert!(!analyzer.ingest(InsightBlock {
            generation: 1,
            samples: &packed,
            layer_count: 3,
            route_delays: &[0; 2],
            frames: stride,
            layer_stride: stride,
            pre_main: None,
            main_latency_frames: 0,
        }));
        assert!(analyzer.snapshot().waveform_columns().is_empty());
    }

    #[test]
    fn selected_transient_crosses_the_same_column_boundary_as_main() {
        let mut analyzer = MainInsightAnalyzer::new(48_000).unwrap();
        let mut samples = vec![[0.0; 2]; 1600];
        let mut pre = vec![[0.1; 2]; 800];
        samples[..800].fill([0.1; 2]);
        samples[800 + 399] = [0.6; 2];
        pre[399] = [0.7; 2];
        samples[400] = [0.7; 2];
        assert!(analyzer.ingest(InsightBlock {
            generation: 1,
            samples: &samples,
            layer_count: 2,
            route_delays: &[0; 1],
            frames: 800,
            layer_stride: 800,
            pre_main: Some(&pre),
            main_latency_frames: 1,
        }));
        let snapshot = analyzer.snapshot();
        let cols = snapshot.waveform_columns();
        assert_eq!(cols[0].selected_peak_l, 0.);
        assert!((cols[1].selected_peak_l - 0.6).abs() < 1e-5);
    }

    #[test]
    fn selected_overlay_accounts_for_main_processing_and_serial_latency() {
        let rate = 48_000;
        let latency = 800usize; // 2 columns of serial Main plugin latency
        let total = 4_000usize;

        // 1. Single playing track through Main (+6 dB gain + 800-sample delay):
        //    Selected waveform must match post-Main waveform identically in both
        //    timing and amplitude (no left-shift, no smaller inner-only shape).
        let mut pre_track = vec![[0.0_f32; 2]; total];
        let burst = sine_block(rate, 220.0, 0, 1_200, 0.35, 0.30);
        pre_track[400..1_600].copy_from_slice(&burst);
        let mut master = vec![[0.0_f32; 2]; total];
        for i in latency..total {
            // Simulate +6 dB Main processing (2.0x gain + soft clip) delayed by `latency`.
            master[i] = [
                (pre_track[i - latency][0] * 2.0).clamp(-0.9, 0.9),
                (pre_track[i - latency][1] * 2.0).clamp(-0.9, 0.9),
            ];
        }
        let mut packed = Vec::with_capacity(total * 2);
        packed.extend_from_slice(&master);
        packed.extend_from_slice(&pre_track);

        let mut solo = MainInsightAnalyzer::new(rate).unwrap();
        assert!(solo.ingest(InsightBlock {
            generation: 1,
            samples: &packed,
            layer_count: 2,
            route_delays: &[0; 1],
            frames: total,
            layer_stride: total,
            pre_main: Some(&pre_track),
            main_latency_frames: latency as u32,
        }));
        let cols = solo.snapshot();
        for col in cols.waveform_columns() {
            assert_eq!(col.selected_peak_l, col.peak_l);
            assert_eq!(col.selected_peak_r, col.peak_r);
            assert_eq!(col.selected_rms, col.rms);
        }
        // Before latency elapses (columns 0..3), both Master and selected are silent.
        assert_eq!(cols.waveform_columns()[1].selected_peak_l, 0.0);
        // Once the delayed burst arrives, both reach ~0.70 (2x 0.35).
        let peak_col = cols
            .waveform_columns()
            .iter()
            .copied()
            .max_by(|a, b| a.peak_l.total_cmp(&b.peak_l))
            .unwrap();
        assert!((peak_col.selected_peak_l - 0.70).abs() < 0.05);

        // 2. Multi-track mix (selected track = 0.2, unselected track = 0.3) through
        //    Main (+6 dB gain = 2.0x, 800-sample delay):
        //    Selected overlay should reflect 0.2 * 2.0 = 0.4, NOT full master (1.0).
        let sel_track = sine_block(rate, 220.0, 0, total, 0.20, 0.20);
        let other_track = sine_block(rate, 220.0, 0, total, 0.30, 0.30);
        let pre_mix: Vec<Frame> = sel_track
            .iter()
            .zip(&other_track)
            .map(|(a, b)| [a[0] + b[0], a[1] + b[1]])
            .collect();
        let mut mix_master = vec![[0.0_f32; 2]; total];
        for i in latency..total {
            mix_master[i] = [pre_mix[i - latency][0] * 2.0, pre_mix[i - latency][1] * 2.0];
        }
        let mut mix_packed = Vec::with_capacity(total * 2);
        mix_packed.extend_from_slice(&mix_master);
        mix_packed.extend_from_slice(&sel_track);

        let mut mix = MainInsightAnalyzer::new(rate).unwrap();
        assert!(mix.ingest(InsightBlock {
            generation: 1,
            samples: &mix_packed,
            layer_count: 2,
            route_delays: &[0; 1],
            frames: total,
            layer_stride: total,
            pre_main: Some(&pre_mix),
            main_latency_frames: latency as u32,
        }));
        let last = mix.snapshot().waveform_columns().last().copied().unwrap();
        assert!((last.peak_l - 1.0).abs() < 0.05);
        assert!((last.selected_peak_l - 0.40).abs() < 0.05);
        assert!((last.selected_peak_r - 0.40).abs() < 0.05);
    }
}
