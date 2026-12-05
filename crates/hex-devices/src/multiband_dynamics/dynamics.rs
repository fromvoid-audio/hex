use super::{MAX_UPWARD_BOOST_DB, SILENCE_FLOOR_DB, settings::BandSettings};
use hex_dsp::{Decibels, flush_quiet};

#[inline]
pub(super) fn db_to_linear(db: f64) -> f64 {
    Decibels::new(db)
        .and_then(Decibels::linear_amplitude)
        .map_or(1.0, hex_dsp::LinearAmplitude::value)
}

#[inline]
pub(super) fn linear_to_db(amp: f64) -> f64 {
    if !amp.is_finite() || amp <= 1.0e-6 {
        return SILENCE_FLOOR_DB;
    }
    (20.0 * amp.log10()).max(SILENCE_FLOOR_DB)
}

#[inline]
pub(super) fn envelope_coeff(ms: f64, sample_rate: u32) -> f64 {
    let seconds = (ms * 0.001).clamp(1.0e-5, 20.0);
    (-1.0 / (seconds * f64::from(sample_rate))).exp()
}

/// Static dual-zone gain law (dB) for a band detector level in dBFS.
pub(super) fn band_target_gain_db(level_db: f64, band: BandSettings, amount: f64) -> f64 {
    if !level_db.is_finite() || level_db <= SILENCE_FLOOR_DB || amount <= 0.0 {
        return 0.0;
    }
    let above_thresh = f64::from(band.above_thresh_db);
    let above_ratio = f64::from(band.above_ratio).max(1.0);
    let below_thresh = f64::from(band.below_thresh_db).min(above_thresh);
    let below_ratio = f64::from(band.below_ratio).max(1.0);

    let delta_db = if level_db > above_thresh && above_ratio > 1.0 {
        // Downward compression above upper threshold.
        -((level_db - above_thresh) * (1.0 - 1.0 / above_ratio))
    } else if level_db < below_thresh && below_ratio > 1.0 {
        // Upward compression below lower threshold, bounded so noise floor never blows up.
        ((below_thresh - level_db) * (1.0 - 1.0 / below_ratio)).min(MAX_UPWARD_BOOST_DB)
    } else {
        0.0
    };
    delta_db * amount.clamp(0.0, 1.0)
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct BandDetectorState {
    pub(super) rms_sq: f64,
    pub(super) gain_db: f64,
}

impl BandDetectorState {
    pub(super) fn flush(&mut self) {
        self.rms_sq = flush_quiet(self.rms_sq);
        self.gain_db = flush_quiet(self.gain_db);
    }
    pub(super) fn is_clear(&self) -> bool {
        self.rms_sq == 0.0 && self.gain_db == 0.0
    }
}
