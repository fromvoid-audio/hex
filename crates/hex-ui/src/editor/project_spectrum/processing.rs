//! Display-side spectral slope tilt, Gaussian/ERB smoothing, curve mapping, and label formatting.
//!
//! Static per-(sample_rate, slope, smoothing) geometry and normalized Gaussian
//! kernels are precomputed once in a bounded thread-local LRU cache so live
//! 60–120 Hz updates execute zero `powf`/`exp`/`log2`/`ln` calls in the inner loop.
use super::*;
use std::cell::RefCell;

const MAX_PLAN_CACHE_ENTRIES: usize = 8;
const MAX_KERNEL_LEN: usize = 37; // radius <= 18 => 2 * 18 + 1 = 37 taps
const DB_TO_LOG2: f32 = std::f32::consts::LOG2_10 * 0.1;
const LOG10_2_TIMES_10: f32 = 10.0 * std::f32::consts::LOG10_2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BandPlanKey {
    sample_rate_hz: u32,
    slope: SlopePreset,
    smoothing: SmoothingPreset,
}

#[derive(Clone, Copy)]
struct GaussianKernel {
    lo: u8,
    len: u8,
    weights: [f32; MAX_KERNEL_LEN],
}

struct DisplayBandPlan {
    x_norm: [f32; SPECTRUM_BANDS],
    valid_x: [bool; SPECTRUM_BANDS],
    slope_offset_db: [f32; SPECTRUM_BANDS],
    has_slope_delta: bool,
    kernels: Option<Box<[GaussianKernel; SPECTRUM_BANDS]>>,
}

impl DisplayBandPlan {
    fn build(sample_rate_hz: u32, slope: SlopePreset, smoothing: SmoothingPreset) -> Self {
        let upper = 20_000.0_f32.min(sample_rate_hz as f32 * 0.5);
        let span_x = (upper / MIN_PLOT_HZ).ln();
        let slope_delta = slope.db_per_octave() - KERNEL_SLOPE_DB_PER_OCT;
        let has_slope_delta = slope_delta.abs() >= 1e-4;

        let mut centers = [MIN_PLOT_HZ; SPECTRUM_BANDS];
        let mut x_norm = [0.0_f32; SPECTRUM_BANDS];
        let mut valid_x = [false; SPECTRUM_BANDS];
        let mut slope_offset_db = [0.0_f32; SPECTRUM_BANDS];

        for i in 0..SPECTRUM_BANDS {
            if let Some(hz) = band_center_hz(sample_rate_hz, i) {
                centers[i] = hz;
                let x = (hz / MIN_PLOT_HZ).ln() / span_x;
                if x.is_finite() {
                    x_norm[i] = x.clamp(0.0, 1.0);
                    valid_x[i] = true;
                }
                if has_slope_delta {
                    slope_offset_db[i] = slope_delta * (hz / SLOPE_PIVOT_HZ).log2();
                }
            }
        }

        let kernels = if smoothing == SmoothingPreset::Fine {
            None
        } else {
            let max_hz = 20_000.0_f32.min(sample_rate_hz as f32 * 0.49);
            let total_octaves = (max_hz / MIN_PLOT_HZ).log2().max(1.0);
            let bands_per_octave = SPECTRUM_BANDS as f32 / total_octaves;
            let erb_denom = (8_000.0_f32 / 100.0).log2();
            let mut list = Box::new(
                [GaussianKernel {
                    lo: 0,
                    len: 0,
                    weights: [0.0; MAX_KERNEL_LEN],
                }; SPECTRUM_BANDS],
            );
            for i in 0..SPECTRUM_BANDS {
                let oct_width = match smoothing {
                    SmoothingPreset::Fine => 0.0,
                    SmoothingPreset::Twelfth => 1.0 / 12.0,
                    SmoothingPreset::Sixth => 1.0 / 6.0,
                    SmoothingPreset::Third => 1.0 / 3.0,
                    SmoothingPreset::Human => {
                        let hz = centers[i];
                        let t = ((hz / 100.0).max(1.0).log2() / erb_denom).clamp(0.0, 1.0);
                        (1.0 / 14.0) + t * (1.0 / 3.0 - 1.0 / 14.0)
                    }
                };
                let sigma = (oct_width * bands_per_octave / 2.355).max(0.65);
                let radius = ((sigma * 3.5).ceil() as usize).clamp(2, 18);
                let inv_two_sigma2 = 0.5 / (f64::from(sigma) * f64::from(sigma));
                let lo = i.saturating_sub(radius);
                let hi = (i + radius).min(SPECTRUM_BANDS - 1);
                let len = (hi - lo + 1).min(MAX_KERNEL_LEN);
                let mut raw = [0.0_f64; MAX_KERNEL_LEN];
                let mut weight_total = 0.0_f64;
                for (j, slot) in raw.iter_mut().take(len).enumerate() {
                    let d = (lo + j) as f64 - i as f64;
                    let w = (-d * d * inv_two_sigma2).exp();
                    *slot = w;
                    weight_total += w;
                }
                let mut weights = [0.0_f32; MAX_KERNEL_LEN];
                if weight_total > 0.0 {
                    let inv_total = 1.0 / weight_total;
                    for (dst, &w) in weights.iter_mut().zip(raw.iter()).take(len) {
                        *dst = (w * inv_total) as f32;
                    }
                }
                list[i] = GaussianKernel {
                    lo: lo as u8,
                    len: len as u8,
                    weights,
                };
            }
            Some(list)
        };

        Self {
            x_norm,
            valid_x,
            slope_offset_db,
            has_slope_delta,
            kernels,
        }
    }
}

struct BandPlanCache {
    capacity: usize,
    entries: Vec<(BandPlanKey, Rc<DisplayBandPlan>)>,
}

impl BandPlanCache {
    fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            entries: Vec::with_capacity(capacity.max(1)),
        }
    }

    fn get(&mut self, key: BandPlanKey) -> Rc<DisplayBandPlan> {
        if let Some(pos) = self.entries.iter().position(|(k, _)| *k == key) {
            let entry = self.entries.remove(pos);
            let plan = Rc::clone(&entry.1);
            self.entries.push(entry);
            return plan;
        }
        let plan = Rc::new(DisplayBandPlan::build(
            key.sample_rate_hz,
            key.slope,
            key.smoothing,
        ));
        if self.entries.len() >= self.capacity {
            self.entries.remove(0);
        }
        self.entries.push((key, Rc::clone(&plan)));
        plan
    }
}

thread_local! {
    static BAND_PLAN_CACHE: RefCell<BandPlanCache> =
        RefCell::new(BandPlanCache::new(MAX_PLAN_CACHE_ENTRIES));
}

pub(super) fn sample_normalized_curve(points: &[[f32; 2]], x: f32) -> f32 {
    if points.is_empty() {
        return 0.0;
    }
    if x <= points[0][0] {
        return points[0][1];
    }
    let last = points.len() - 1;
    if x >= points[last][0] {
        return points[last][1];
    }
    let idx = points.partition_point(|p| p[0] < x);
    if idx == 0 {
        return points[0][1];
    }
    let a = points[idx - 1];
    let b = points[idx];
    let dx = b[0] - a[0];
    if dx <= f32::EPSILON {
        b[1]
    } else {
        let t = ((x - a[0]) / dx).clamp(0.0, 1.0);
        a[1] + (b[1] - a[1]) * t
    }
}

/// Apply display-side slope tilt (around 1 kHz) and optional power-domain
/// octave / ERB psychoacoustic smoothing over the calibrated log-spaced bands.
pub(super) fn process_display_bands(
    raw_dbfs: &[f32; SPECTRUM_BANDS],
    sample_rate_hz: u32,
    slope: SlopePreset,
    smoothing: SmoothingPreset,
) -> [f32; SPECTRUM_BANDS] {
    let plan = BAND_PLAN_CACHE.with(|cache| {
        cache.borrow_mut().get(BandPlanKey {
            sample_rate_hz,
            slope,
            smoothing,
        })
    });

    let mut tilted = [FLOOR_DBFS; SPECTRUM_BANDS];
    let mut any_signal = false;
    if plan.has_slope_delta {
        for i in 0..SPECTRUM_BANDS {
            let db = raw_dbfs[i];
            if db > FLOOR_DBFS + 0.01 && db.is_finite() {
                tilted[i] = (db + plan.slope_offset_db[i]).max(FLOOR_DBFS);
                any_signal = true;
            }
        }
    } else {
        for i in 0..SPECTRUM_BANDS {
            let db = raw_dbfs[i];
            if db > FLOOR_DBFS + 0.01 && db.is_finite() {
                tilted[i] = db;
                any_signal = true;
            }
        }
    }

    let Some(kernels) = plan.kernels.as_deref() else {
        return tilted;
    };
    if !any_signal {
        return [FLOOR_DBFS; SPECTRUM_BANDS];
    }

    let mut power = [0.0_f32; SPECTRUM_BANDS];
    for i in 0..SPECTRUM_BANDS {
        let db = tilted[i];
        if db > FLOOR_DBFS + 0.01 {
            power[i] = (db * DB_TO_LOG2).exp2();
        }
    }

    let mut gaussian_db = [FLOOR_DBFS; SPECTRUM_BANDS];
    for (i, kernel) in kernels.iter().enumerate() {
        let lo = usize::from(kernel.lo);
        let len = usize::from(kernel.len);
        let mut mean_power = 0.0_f32;
        for (&pj, &w) in power[lo..lo + len].iter().zip(kernel.weights[..len].iter()) {
            mean_power = pj.mul_add(w, mean_power);
        }
        if mean_power > 1.0e-12 {
            gaussian_db[i] = (LOG10_2_TIMES_10 * mean_power.log2()).max(FLOOR_DBFS);
        }
    }

    // The extra five-point blur would dominate the narrow 1/12-octave kernel.
    if smoothing == SmoothingPreset::Twelfth {
        return gaussian_db;
    }

    // Gentle 5-tap dB-domain corner polish: preserves flat levels exactly while
    // rounding sharp shoulder transitions where peaks meet troughs.
    const POLISH: [f32; 5] = [0.08, 0.22, 0.40, 0.22, 0.08];
    let mut out = [FLOOR_DBFS; SPECTRUM_BANDS];
    for i in 0..SPECTRUM_BANDS {
        if gaussian_db[i] <= FLOOR_DBFS + 0.01 {
            continue;
        }
        let mut sum = 0.0_f32;
        let mut w_sum = 0.0_f32;
        for (tap, &w) in POLISH.iter().enumerate() {
            let offset = tap as isize - 2;
            let idx = (i as isize + offset).clamp(0, (SPECTRUM_BANDS - 1) as isize) as usize;
            let v = gaussian_db[idx];
            if v > FLOOR_DBFS + 0.01 {
                sum = v.mul_add(w, sum);
                w_sum += w;
            }
        }
        if w_sum > 0.0 {
            out[i] = (sum / w_sum).max(FLOOR_DBFS);
        }
    }
    out
}

pub(super) fn map_bands_to_curve(
    bands_dbfs: &[f32; SPECTRUM_BANDS],
    sample_rate_hz: u32,
    range: RangePreset,
) -> Vec<[f32; 2]> {
    let plan = BAND_PLAN_CACHE.with(|cache| {
        cache.borrow_mut().get(BandPlanKey {
            sample_rate_hz,
            slope: SlopePreset::Balanced,
            smoothing: SmoothingPreset::Fine,
        })
    });
    let (min_db, max_db) = range.bounds_dbfs();
    let inv_span_y = 1.0 / (max_db - min_db);
    let mut curve = Vec::with_capacity(SPECTRUM_BANDS);
    for (index, &dbfs) in bands_dbfs.iter().enumerate() {
        if plan.valid_x[index] {
            let y = ((dbfs - min_db) * inv_span_y).clamp(0.0, 1.0);
            curve.push([plan.x_norm[index], y]);
        }
    }
    curve
}

pub(super) fn truncate_label(name: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in name.chars().enumerate() {
        if idx >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_curve_and_processing_handle_empty_floor_and_truncation() {
        assert_eq!(sample_normalized_curve(&[], 0.5), 0.0);
        let pts = [[0.0, 0.2], [0.5, 0.6], [1.0, 1.0]];
        assert!((sample_normalized_curve(&pts, 0.25) - 0.4).abs() < 1e-6);
        assert_eq!(
            process_display_bands(
                &[FLOOR_DBFS; SPECTRUM_BANDS],
                48_000,
                SlopePreset::Balanced,
                SmoothingPreset::Human,
            ),
            [FLOOR_DBFS; SPECTRUM_BANDS]
        );
        assert_eq!(truncate_label("bassline", 12), "bassline");
        assert_eq!(truncate_label("verylongtrackname", 4), "very…");
    }

    #[test]
    #[ignore = "manual release microbenchmark for display band LUT throughput"]
    fn profile_display_band_processing_throughput() {
        let mut raw = [-48.0_f32; SPECTRUM_BANDS];
        for (i, slot) in raw.iter_mut().enumerate() {
            *slot = -36.0 + 18.0 * ((i as f32) * 0.17).sin();
        }
        // Warm up plan cache
        for _ in 0..100 {
            let b = process_display_bands(&raw, 48_000, SlopePreset::Flat, SmoothingPreset::Human);
            std::hint::black_box(map_bands_to_curve(&b, 48_000, RangePreset::Mix78));
        }
        const ITERS: u32 = 10_000;
        let start = std::time::Instant::now();
        for _ in 0..ITERS {
            let b = process_display_bands(&raw, 48_000, SlopePreset::Flat, SmoothingPreset::Human);
            std::hint::black_box(map_bands_to_curve(&b, 48_000, RangePreset::Mix78));
        }
        let elapsed_us = start.elapsed().as_secs_f64() * 1_000_000.0;
        println!(
            "display-band-lut: iters={ITERS} avg_us={:.3} (4_layers_us={:.3})",
            elapsed_us / f64::from(ITERS),
            4.0 * elapsed_us / f64::from(ITERS),
        );
    }
}
