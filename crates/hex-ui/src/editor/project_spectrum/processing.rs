//! Display-side spectral slope tilt, Gaussian/ERB smoothing, curve mapping, and label formatting.
use super::*;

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
/// octave / ERB psychoacoustic smoothing over the 192 calibrated log-spaced bands.
pub(super) fn process_display_bands(
    raw_dbfs: &[f32; SPECTRUM_BANDS],
    sample_rate_hz: u32,
    slope: SlopePreset,
    smoothing: SmoothingPreset,
) -> [f32; SPECTRUM_BANDS] {
    let slope_delta = slope.db_per_octave() - KERNEL_SLOPE_DB_PER_OCT;
    let mut tilted = [FLOOR_DBFS; SPECTRUM_BANDS];
    let mut centers = [MIN_PLOT_HZ; SPECTRUM_BANDS];
    for i in 0..SPECTRUM_BANDS {
        let hz = band_center_hz(sample_rate_hz, i).unwrap_or(MIN_PLOT_HZ);
        centers[i] = hz;
        let db = raw_dbfs[i];
        if db <= FLOOR_DBFS + 0.01 || !db.is_finite() {
            tilted[i] = FLOOR_DBFS;
        } else if slope_delta.abs() < 1e-4 {
            tilted[i] = db;
        } else {
            let octaves = (hz / SLOPE_PIVOT_HZ).log2();
            tilted[i] = (db + slope_delta * octaves).max(FLOOR_DBFS);
        }
    }
    if smoothing == SmoothingPreset::Fine {
        return tilted;
    }

    // Smooth power-domain Gaussian smoothing (avoiding rectangular boxcar flat
    // tops) followed by a gentle dB-domain corner polish so peaks roll smoothly
    // into neighboring troughs without sharp V-notches or cliffs.
    let max_hz = 20_000.0_f32.min(sample_rate_hz as f32 * 0.49);
    let total_octaves = (max_hz / MIN_PLOT_HZ).log2().max(1.0);
    let bands_per_octave = SPECTRUM_BANDS as f32 / total_octaves;
    let mut power = [0.0_f64; SPECTRUM_BANDS];
    let mut any_signal = false;
    for i in 0..SPECTRUM_BANDS {
        if tilted[i] > FLOOR_DBFS + 0.01 {
            power[i] = 10.0_f64.powf(f64::from(tilted[i]) * 0.1);
            any_signal = true;
        }
    }
    if !any_signal {
        return [FLOOR_DBFS; SPECTRUM_BANDS];
    }

    let mut gaussian_db = [FLOOR_DBFS; SPECTRUM_BANDS];
    for i in 0..SPECTRUM_BANDS {
        let oct_width = match smoothing {
            SmoothingPreset::Fine => 0.0,
            SmoothingPreset::Sixth => 1.0 / 6.0,
            SmoothingPreset::Third => 1.0 / 3.0,
            SmoothingPreset::Human => {
                // Prism-inspired ERB/Bark-like perceptual curve: keep sub-bass
                // tight (<100 Hz) and widen smoothly through mids and highs.
                let hz = centers[i];
                let t =
                    ((hz / 100.0).max(1.0).log2() / (8_000.0_f32 / 100.0).log2()).clamp(0.0, 1.0);
                (1.0 / 14.0) + t * (1.0 / 3.0 - 1.0 / 14.0)
            }
        };
        // Full-width at half-maximum ≈ oct_width => sigma ≈ oct_width / 2.355.
        let sigma = (oct_width * bands_per_octave / 2.355).max(0.65);
        let radius = ((sigma * 3.5).ceil() as usize).clamp(2, 18);
        let inv_two_sigma2 = 0.5 / (f64::from(sigma) * f64::from(sigma));
        let lo = i.saturating_sub(radius);
        let hi = (i + radius).min(SPECTRUM_BANDS - 1);
        let mut weighted_sum = 0.0_f64;
        let mut weight_total = 0.0_f64;
        for (j, &pj) in power[lo..=hi].iter().enumerate() {
            let d = (lo + j) as f64 - i as f64;
            let w = (-d * d * inv_two_sigma2).exp();
            weighted_sum += pj * w;
            weight_total += w;
        }
        let mean_power = if weight_total > 0.0 {
            weighted_sum / weight_total
        } else {
            0.0
        };
        if mean_power > 1.0e-12 {
            gaussian_db[i] = (10.0 * mean_power.log10() as f32).max(FLOOR_DBFS);
        }
    }

    // Gentle 5-tap dB-domain corner polish: preserves flat levels exactly while
    // rounding sharp shoulder transitions where peaks meet troughs.
    const POLISH: [f32; 5] = [0.08, 0.22, 0.40, 0.22, 0.08];
    let mut out = [FLOOR_DBFS; SPECTRUM_BANDS];
    for i in 0..SPECTRUM_BANDS {
        let mut sum = 0.0_f32;
        let mut w_sum = 0.0_f32;
        for (tap, &w) in POLISH.iter().enumerate() {
            let offset = tap as isize - 2;
            let idx = (i as isize + offset).clamp(0, (SPECTRUM_BANDS - 1) as isize) as usize;
            let v = gaussian_db[idx];
            if v > FLOOR_DBFS + 0.01 {
                sum += v * w;
                w_sum += w;
            }
        }
        if w_sum > 0.0 && gaussian_db[i] > FLOOR_DBFS + 0.01 {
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
    let upper = 20_000.0_f32.min(sample_rate_hz as f32 * 0.5);
    let span_x = (upper / MIN_PLOT_HZ).ln();
    let (min_db, max_db) = range.bounds_dbfs();
    let span_y = max_db - min_db;
    let mut curve = Vec::with_capacity(SPECTRUM_BANDS);
    for (index, &dbfs) in bands_dbfs.iter().enumerate() {
        let Some(hz) = band_center_hz(sample_rate_hz, index) else {
            continue;
        };
        let x = (hz / MIN_PLOT_HZ).ln() / span_x;
        if x.is_finite() {
            let y = ((dbfs - min_db) / span_y).clamp(0.0, 1.0);
            curve.push([x.clamp(0.0, 1.0), y]);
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
                SlopePreset::Prism,
                SmoothingPreset::Human,
            ),
            [FLOOR_DBFS; SPECTRUM_BANDS]
        );
        assert_eq!(truncate_label("bassline", 12), "bassline");
        assert_eq!(truncate_label("verylongtrackname", 4), "very…");
    }
}
