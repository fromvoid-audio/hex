//! Device-pixel column budget and timeline-anchored waveform sampling grid.
use crate::viewport::Viewport;

/// Maximum device-pixel waveform columns painted per viewport; verified equal
/// to `hex_widgets::MAX_WAVEFORM_COLUMNS` at compile time by `hex-ui`.
pub const MAX_WAVEFORM_COLUMNS: usize = 4096;
/// Maximum waveform envelope points painted per clip; verified equal to
/// `hex_widgets::MAX_WAVEFORM_ENVELOPE_POINTS` at compile time by `hex-ui`.
pub const MAX_WAVEFORM_ENVELOPE_POINTS: usize = MAX_WAVEFORM_COLUMNS + 2;

pub fn waveform_column_count(width: f32, scale: f32) -> usize {
    if !width.is_finite() || width <= 0.0 || !scale.is_finite() || scale <= 0.0 {
        return 1;
    }
    ((width * scale).ceil() as usize).clamp(1, MAX_WAVEFORM_COLUMNS)
}

/// A sampling lattice shared by all clips in a timeline viewport. Clip edges
/// select columns from it; they never change its density or horizontal origin.
#[derive(Clone, Copy, Debug)]
pub struct WaveformGrid {
    pub start: u64,
    pub end: u64,
    pub left: f32,
    pub width: f32,
    pub columns: usize,
    /// Coarse bins hold their extrema across the whole interval, so masking a
    /// tiny clip cannot hide a peak whose bin center falls outside the clip.
    pub binned: bool,
}

impl WaveformGrid {
    /// Static arranger detail, measured in seconds per physical pixel. Coarse
    /// views aggregate extrema over wider bins; detailed editors keep their
    /// supplied grids. This never reads capture, playback, idle time or frame
    /// timing, so releasing a gesture cannot change waveform quality.
    pub fn arrangement(
        viewport: Viewport,
        left: f32,
        width: f32,
        scale: f32,
        sample_rate: u32,
    ) -> Option<Self> {
        let end = viewport.end()?;
        if viewport.length == 0
            || sample_rate == 0
            || !left.is_finite()
            || !width.is_finite()
            || width <= 0.0
            || !(left + width).is_finite()
            || !scale.is_finite()
            || scale <= 0.0
        {
            return None;
        }
        let seconds_per_pixel =
            viewport.length as f64 / f64::from(sample_rate) / (f64::from(width) * f64::from(scale));
        let device_columns = waveform_column_count(width, scale);
        let binned = seconds_per_pixel >= 0.001;
        // Keep sub-sample spacing for the continuous sample trace.
        if !binned && viewport.length < device_columns as u64 {
            return Some(Self {
                start: viewport.start,
                end,
                left,
                width,
                columns: device_columns,
                binned: false,
            });
        }
        // One envelope point per binned column (with three padding bins for
        // edge interpolation) fits directly within the shared column cap.
        let max_binned = MAX_WAVEFORM_COLUMNS - 3;
        // Target full native device-pixel density (0.5..=1.0 logical px on 2x
        // Retina, 1.0..=2.0 on 1x) so transients stay razor-sharp and locked
        // to timeline grid lines across zoom levels without phase sliding.
        let target_columns = device_columns.clamp(1, max_binned);
        let mut grid = Self {
            start: viewport.start,
            end,
            left,
            width,
            columns: target_columns,
            binned,
        };
        // A power-of-two frame step anchors bins to the timeline rather than
        // the moving viewport and keeps bin boundaries strictly nested across
        // 2x zoom octaves. Pad with neighboring bins for edge interpolation.
        // At the u64 boundary, keep the same coarse density and full coverage;
        // a span that cannot be padded uses the valid unpadded grid above.
        let raw_step = viewport.length.div_ceil(target_columns as u64).max(1);
        let step = if binned {
            raw_step.checked_next_power_of_two()
        } else {
            // At fine zoom keep native density without letting a fractional pan
            // shift the source frames grouped into each peak.
            let native = viewport.length / target_columns as u64;
            Some(native.max(viewport.length.div_ceil(max_binned as u64)))
        };
        if let Some(step) = step
            && let Ok(actual_columns) = usize::try_from(viewport.length.div_ceil(step))
            && let Some(padded_columns) = actual_columns.clamp(1, max_binned).checked_add(3)
            && let Some(span) = step.checked_mul(padded_columns as u64)
            && let Some(aligned) = (viewport.start / step).checked_mul(step)
            && let Some(padded_end) = aligned
                .saturating_sub(step)
                .min(u64::MAX - span)
                .checked_add(span)
        {
            let start = padded_end - span;
            if start <= viewport.start && padded_end >= end {
                let padded_left = f64::from(left)
                    - (viewport.start - start) as f64 / viewport.length as f64 * f64::from(width);
                let padded_width = span as f64 / viewport.length as f64 * f64::from(width);
                let (padded_left, padded_width) = (padded_left as f32, padded_width as f32);
                if padded_left.is_finite() && padded_width.is_finite() && padded_width > 0.0 {
                    grid = Self {
                        start,
                        end: padded_end,
                        left: padded_left,
                        width: padded_width,
                        columns: padded_columns,
                        binned,
                    };
                }
            }
        }
        Some(grid)
    }

    pub fn key(self) -> [u64; 6] {
        [
            self.start,
            self.end,
            u64::from(self.left.to_bits()),
            u64::from(self.width.to_bits()),
            self.columns as u64,
            self.binned as u64,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waveform_density_tracks_device_pixels_and_stays_bounded() {
        assert_eq!(waveform_column_count(120.0, 1.0), 120);
        assert_eq!(waveform_column_count(120.0, 2.0), 240);
        assert_eq!(waveform_column_count(100_000.0, 2.0), MAX_WAVEFORM_COLUMNS);
        assert_eq!(waveform_column_count(f32::NAN, 2.0), 1);
    }

    #[test]
    fn fine_pan_keeps_the_same_frames_under_each_peak() {
        let peak = 25_072;
        let bin = |start| {
            let view = Viewport {
                start,
                length: 41_300,
            };
            let grid = WaveformGrid::arrangement(view, 12.0, 1000.0, 2.0, 48_000).unwrap();
            let span = grid.end - grid.start;
            let columns = grid.columns as u64;
            let column = ((peak - grid.start + 1) * columns).div_ceil(span) - 1;
            grid.start + column * span / columns..grid.start + (column + 1) * span / columns
        };
        assert_eq!(bin(10_000), bin(10_007));
    }

    #[test]
    fn arranger_detail_preserves_close_zoom_and_anchors_coarse_bins() {
        for sample_rate in [8_000_u32, 44_100, 48_000, 192_000] {
            let close = Viewport {
                start: 123,
                length: u64::from(sample_rate) / 4,
            };
            let grid = WaveformGrid::arrangement(close, 12.0, 1000.0, 2.0, sample_rate).unwrap();
            assert!(!grid.binned);
            assert!(grid.start <= close.start && grid.end >= close.end().unwrap());
            assert!(grid.width / grid.columns as f32 <= 0.501);
            let x = grid.left
                + (close.start - grid.start) as f32 * grid.width / (grid.end - grid.start) as f32;
            assert!((x - 12.0).abs() < 0.001);
            let length = u64::from(sample_rate) * 120;
            let mut step = None;
            for start in [0, 17_123, length / 2] {
                let view = Viewport { start, length };
                let grid = WaveformGrid::arrangement(view, 12.0, 1000.0, 2.0, sample_rate).unwrap();
                assert!(grid.start <= start && grid.end >= view.end().unwrap());
                assert!(grid.binned);
                assert!(grid.columns <= MAX_WAVEFORM_COLUMNS);
                let pitch = grid.width / grid.columns as f32;
                assert!(
                    pitch <= 1.01,
                    "binned pitch should stay <= 1 logical px (<= 2 physical px) on 2x Retina, got {pitch}"
                );
                let current_step = (grid.end - grid.start) / grid.columns as u64;
                assert!(
                    current_step.is_power_of_two(),
                    "coarse step must be a power of two, got {current_step}"
                );
                assert_eq!(grid.start % current_step, 0);
                assert_eq!(grid.end - grid.start, current_step * grid.columns as u64);
                if let Some(previous) = step {
                    assert_eq!(previous, current_step, "pan changed the sampling density");
                }
                step = Some(current_step);
            }
        }
    }

    #[test]
    fn power_of_two_steps_stay_nested_and_sub_pixel_across_continuous_zoom() {
        let sample_rate = 48_000_u32;
        let width = 1000.0_f32;
        let scale = 2.0_f32;
        let mut previous_step: Option<u64> = None;
        // Sweep continuously from 5 minutes down to 50 ms across 24 zoom steps.
        let mut length = u64::from(sample_rate) * 300;
        for _ in 0..24 {
            let view = Viewport {
                start: 19_321,
                length,
            };
            let grid = WaveformGrid::arrangement(view, 12.0, width, scale, sample_rate).unwrap();
            assert!(grid.start <= view.start && grid.end >= view.end().unwrap());
            if grid.binned {
                assert!(grid.columns <= MAX_WAVEFORM_COLUMNS);
                let step = (grid.end - grid.start) / grid.columns as u64;
                assert!(step.is_power_of_two(), "step {step} is not power of two");
                assert_eq!(grid.start % step, 0);
                assert_eq!(grid.end - grid.start, step * grid.columns as u64);
                let pitch = grid.width / grid.columns as f32;
                assert!(
                    pitch <= 1.01,
                    "bin pitch {pitch} logical px exceeded 1.0 logical px on 2x Retina at length {length}"
                );
                if let Some(prev) = previous_step {
                    assert!(
                        prev >= step && prev.is_multiple_of(step),
                        "zoom-in step {step} did not nest cleanly inside previous step {prev}"
                    );
                }
                previous_step = Some(step);
            }
            length = ((length as f64) * 0.68).round().max(2400.0) as u64;
        }
        assert!(previous_step.is_some());
    }

    #[test]
    fn arranger_grid_refuses_invalid_numbers_and_covers_u64_edges() {
        let view = Viewport {
            start: 0,
            length: 1_000_000,
        };
        for (left, width, scale, rate) in [
            (0.0, 0.0, 2.0, 44_100),
            (0.0, f32::NAN, 2.0, 44_100),
            (f32::INFINITY, 1000.0, 2.0, 44_100),
            (f32::MAX, f32::MAX, 2.0, 44_100),
            (0.0, 1000.0, -1.0, 44_100),
            (0.0, 1000.0, 2.0, 0),
        ] {
            assert!(WaveformGrid::arrangement(view, left, width, scale, rate).is_none());
        }
        for view in [
            Viewport {
                start: u64::MAX - 1_000_000,
                length: 1_000_000,
            },
            Viewport {
                start: 0,
                length: u64::MAX,
            },
        ] {
            let grid = WaveformGrid::arrangement(view, 12.0, 1000.0, 2.0, 44_100).unwrap();
            assert!(grid.start <= view.start && grid.end >= view.end().unwrap());
            assert!((1..=MAX_WAVEFORM_COLUMNS).contains(&grid.columns));
            assert!(grid.left.is_finite() && grid.width.is_finite() && grid.width > 0.0);
        }
        assert!(
            WaveformGrid::arrangement(
                Viewport {
                    start: u64::MAX,
                    length: 1
                },
                0.0,
                1000.0,
                2.0,
                44_100
            )
            .is_none()
        );
    }
}
