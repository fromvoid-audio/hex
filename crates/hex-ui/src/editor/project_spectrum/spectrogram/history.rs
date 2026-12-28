//! One fixed-size image on the master waveform clock. Resizing only scales the image.
use super::*;
use hex_audio::spectrum_worker::MAIN_WAVEFORM_COLUMNS_PER_SEC;

pub(super) const SECONDS: u32 = 10;
const STEP: u64 = 3;
const WIDTH: u32 = SECONDS * MAIN_WAVEFORM_COLUMNS_PER_SEC / STEP as u32;

// Dark to light in 15 dB steps. GPUI stores the texture in BGRA order.
pub(super) const SCALE: [u32; 7] = [
    0x0c101b, 0x242456, 0x514599, 0xa051a0, 0xe87673, 0xffb960, 0xfff5c2,
];

fn color(db: f32) -> [u8; 4] {
    let level = ((db + 90.) / 15.).clamp(0., 6.);
    let i = (level as usize).min(SCALE.len() - 2);
    let channel = |shift: u32| {
        let c = |index: usize| ((SCALE[index] >> shift) & 255) as f32;
        (c(i) + (c(i + 1) - c(i)) * (level - i as f32)).round() as u8
    };
    [channel(0), channel(8), channel(16), 255]
}

pub(super) struct History {
    column: Option<u64>,
    pub pixels: image::RgbaImage,
}

impl History {
    pub fn new() -> Self {
        Self {
            column: None,
            pixels: image::RgbaImage::from_pixel(
                WIDTH,
                SPECTRUM_BANDS as u32,
                image::Rgba(color(FLOOR_DBFS)),
            ),
        }
    }

    pub fn push(&mut self, cursor: u64, frame: &SpectrumFrame) -> bool {
        let column = cursor / STEP;
        let delta = match self.column.replace(column) {
            Some(last) if last == column => return false,
            Some(last) if last < column => (column - last).min(u64::from(WIDTH)) as usize,
            // A restarted capture cannot share a time axis with the old stream.
            _ => WIDTH as usize,
        };
        let levels = process_display_bands(
            &frame.bins_dbfs,
            frame.sample_rate_hz,
            SlopePreset::Flat,
            SmoothingPreset::Fine,
        );
        let stride = WIDTH as usize * 4;
        for (row, db) in self.pixels.chunks_exact_mut(stride).rev().zip(levels) {
            row.copy_within(delta * 4.., 0);
            let newest = color(db);
            // Lower-rate publications can span several display columns. Never
            // stretch a single observation over a gap longer than a quarter second.
            let fill = if delta > WIDTH as usize / (4 * SECONDS as usize) {
                color(FLOOR_DBFS)
            } else {
                newest
            };
            for pixel in row[stride - delta * 4..stride - 4].chunks_exact_mut(4) {
                pixel.copy_from_slice(&fill);
            }
            row[stride - 4..].copy_from_slice(&newest);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_clock_scrolls_bass_left_and_places_treble_at_the_top() {
        let mut history = History::new();
        let mut frame = SpectrumFrame::silent(48_000);
        let dark = color(FLOOR_DBFS);
        let tilted = |band, db: f32| {
            db + KERNEL_SLOPE_DB_PER_OCT
                * (band_center_hz(48_000, band).unwrap() / SLOPE_PIVOT_HZ).log2()
        };
        frame.bins_dbfs[0] = tilted(0, -36.);
        assert!(history.push(0, &frame));
        assert_eq!(
            history
                .pixels
                .get_pixel(WIDTH - 1, SPECTRUM_BANDS as u32 - 1)
                .0,
            color(-36.)
        );
        assert_eq!(history.pixels.get_pixel(WIDTH - 1, 0).0, dark);
        frame.bins_dbfs[0] = FLOOR_DBFS;
        frame.bins_dbfs[SPECTRUM_BANDS - 1] = tilted(SPECTRUM_BANDS - 1, -6.);
        assert!(!history.push(0, &frame));
        assert!(history.push(2 * STEP, &frame));
        let bottom = SPECTRUM_BANDS as u32 - 1;
        assert_eq!(history.pixels.get_pixel(WIDTH - 3, bottom).0, color(-36.));
        assert_eq!(history.pixels.get_pixel(WIDTH - 1, bottom).0, dark);
        assert_eq!(history.pixels.get_pixel(WIDTH - 1, 0).0, color(-6.));
        assert!(history.push(u64::MAX, &frame));
        assert_eq!(history.pixels.get_pixel(WIDTH - 2, 0).0, dark);
        assert!(history.push(0, &SpectrumFrame::silent(48_000)));
        assert!(history.pixels.pixels().all(|pixel| pixel.0 == dark));
    }
}
