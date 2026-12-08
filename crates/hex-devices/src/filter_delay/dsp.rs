use super::{
    MIN_DB, SMOOTHING_MS, STATE_WORDS,
    settings::{Settings, TapSettings},
};
use hex_dsp::{BiquadCoefficients, Decibels, OnePoleSmoother, flush_quiet};
use hex_lattice_contract::DeviceContractError;

#[inline]
pub(super) fn level_linear(db: f32, enabled: bool) -> f64 {
    if !enabled || db <= MIN_DB {
        return 0.0;
    }
    Decibels::new(f64::from(db))
        .and_then(Decibels::linear_amplitude)
        .map_or(1.0, hex_dsp::LinearAmplitude::value)
}

#[inline]
pub(super) fn pan_gains(pan: f64) -> (f64, f64) {
    let angle = (pan.clamp(-1.0, 1.0) + 1.0) * std::f64::consts::FRAC_PI_4;
    (angle.cos(), angle.sin())
}

#[inline]
pub(super) fn tap_bandpass(freq_hz: f64, width: f64, sample_rate: u32) -> BiquadCoefficients {
    let sr = f64::from(sample_rate);
    let cutoff = freq_hz.clamp(20.0, sr * 0.45);
    let q = width.clamp(0.2, 4.0);
    BiquadCoefficients::band_pass_peak(cutoff, sr, q).unwrap_or(BiquadCoefficients::IDENTITY)
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct BiquadState {
    z1: f64,
    z2: f64,
}

impl BiquadState {
    #[inline(always)]
    pub(super) fn process(&mut self, input: f64, c: BiquadCoefficients) -> f64 {
        let out = c.b0 * input + self.z1;
        self.z1 = c.b1 * input - c.a1 * out + self.z2;
        self.z2 = c.b2 * input - c.a2 * out;
        out
    }
    #[inline]
    pub(super) fn flush(&mut self) {
        self.z1 = flush_quiet(self.z1);
        self.z2 = flush_quiet(self.z2);
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct TapScalar {
    pub(super) time_ms: OnePoleSmoother,
    pub(super) feedback: OnePoleSmoother,
    pub(super) freq_hz: OnePoleSmoother,
    pub(super) width: OnePoleSmoother,
    pub(super) volume: OnePoleSmoother,
    pub(super) pan: OnePoleSmoother,
    pub(super) pan_l: f64,
    pub(super) pan_r: f64,
    pub(super) bp: BiquadCoefficients,
    pub(super) filter: BiquadState,
}

impl TapScalar {
    pub(super) fn new(
        tap: TapSettings,
        rate: u32,
        smoothing: f64,
    ) -> Result<Self, DeviceContractError> {
        let mk = |v: f64| -> Result<OnePoleSmoother, DeviceContractError> {
            OnePoleSmoother::from_coefficient(v, smoothing)
                .and_then(|s| s.with_snap_epsilon(1.0e-6))
                .map_err(|_| DeviceContractError::InvalidParameterValue)
        };
        let (pan_l, pan_r) = pan_gains(f64::from(tap.pan));
        Ok(Self {
            time_ms: mk(f64::from(tap.time_ms))?,
            feedback: mk(f64::from(tap.feedback))?,
            freq_hz: mk(f64::from(tap.filter_freq_hz))?,
            width: mk(f64::from(tap.filter_width))?,
            volume: mk(level_linear(tap.volume_db, tap.on))?,
            pan: mk(f64::from(tap.pan))?,
            pan_l,
            pan_r,
            bp: tap_bandpass(
                f64::from(tap.filter_freq_hz),
                f64::from(tap.filter_width),
                rate,
            ),
            filter: BiquadState::default(),
        })
    }

    pub(super) fn retarget(&mut self, tap: TapSettings) {
        self.time_ms.set_target(f64::from(tap.time_ms));
        self.feedback.set_target(f64::from(tap.feedback));
        self.freq_hz.set_target(f64::from(tap.filter_freq_hz));
        self.width.set_target(f64::from(tap.filter_width));
        self.volume.set_target(level_linear(tap.volume_db, tap.on));
        self.pan.set_target(f64::from(tap.pan));
    }

    pub(super) fn all_smoothers_settled(&self) -> bool {
        self.time_ms.is_settled()
            && self.feedback.is_settled()
            && self.freq_hz.is_settled()
            && self.width.is_settled()
            && self.volume.is_settled()
            && self.pan.is_settled()
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct FilterDelayScalar {
    pub(super) controls: crate::parameter_binding::Controls<Settings, STATE_WORDS>,
    pub(super) dry_gain: OnePoleSmoother,
    pub(super) taps: [TapScalar; 3],
    pub(super) next: usize,
    pub(super) valid: usize,
    pub(super) silent_frames: u32,
    pub(super) stale_slots: bool,
}

impl FilterDelayScalar {
    pub(super) fn new(
        settings: Settings,
        rate: u32,
        admitted: [bool; STATE_WORDS],
    ) -> Result<Self, DeviceContractError> {
        let smoothing = hex_dsp::one_pole_coefficient(rate, SMOOTHING_MS * 0.001)
            .map_err(|_| DeviceContractError::InvalidParameterValue)?;
        let dry_gain =
            OnePoleSmoother::from_coefficient(level_linear(settings.dry_db, true), smoothing)
                .and_then(|s| s.with_snap_epsilon(1.0e-6))
                .map_err(|_| DeviceContractError::InvalidParameterValue)?;
        Ok(Self {
            controls: crate::parameter_binding::Controls::new(settings, admitted),
            dry_gain,
            taps: [
                TapScalar::new(settings.taps[0], rate, smoothing)?,
                TapScalar::new(settings.taps[1], rate, smoothing)?,
                TapScalar::new(settings.taps[2], rate, smoothing)?,
            ],
            next: 0,
            valid: 0,
            silent_frames: 0,
            stale_slots: false,
        })
    }

    pub(super) fn retarget(&mut self, next: Settings) {
        self.dry_gain.set_target(level_linear(next.dry_db, true));
        for (dst, &src) in self.taps.iter_mut().zip(&next.taps) {
            dst.retarget(src);
        }
    }

    pub(super) fn is_quiescent(&self, tail_limit: u32) -> bool {
        self.valid == 0 || self.silent_frames >= tail_limit
    }

    pub(super) fn all_smoothers_settled(&self) -> bool {
        self.dry_gain.is_settled() && self.taps.iter().all(TapScalar::all_smoothers_settled)
    }
}
