use super::*;

#[inline]
pub(super) fn compute_hpf_pole(hpf_hz: f64, sr: f64) -> f64 {
    hex_dsp::frequency_pole(hpf_hz.clamp(20.0, sr * 0.45), sr).unwrap_or(0.0)
}

#[inline]
pub(super) fn compute_lpf_pole(warmth: f64, sr: f64) -> f64 {
    if warmth <= 0.0 {
        0.0
    } else {
        let cutoff = (20_000.0 * (3_500.0_f64 / 20_000.0).powf(warmth)).min(sr * 0.45);
        hex_dsp::frequency_pole(cutoff, sr).unwrap_or(0.0)
    }
}

#[inline]
pub(super) fn compute_width_rotation(stereo_width: f64) -> (f64, f64) {
    if stereo_width == 0.0 {
        (0.0, 1.0)
    } else if stereo_width == 1.0 {
        (1.0, 0.0)
    } else {
        (TAU * 0.25 * stereo_width).sin_cos()
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ChorusScalar {
    pub(super) controls: crate::parameter_binding::Controls<ChorusSettings, PARAM_COUNT>,
    pub(super) next: usize,
    pub(super) valid: usize,
    pub(super) stale_slots: bool,
    pub(super) phase: f64,
    pub(super) ramps: [hex_dsp::LinearRamp; PARAM_COUNT],
    pub(super) targets: ChorusSettings,
    pub(super) hpf_state: [f64; 2],
    pub(super) warmth_state: [f64; 2],
    pub(super) silent_frames: u32,
    pub(super) cached_hpf_hz: f64,
    pub(super) hpf_pole: f64,
    pub(super) cached_warmth: f64,
    pub(super) lpf_pole: f64,
    pub(super) cached_stereo_width: f64,
    pub(super) width_sin: f64,
    pub(super) width_cos: f64,
}

impl ChorusScalar {
    pub(super) fn new(
        settings: ChorusSettings,
        rate: u32,
        admitted: [bool; PARAM_COUNT],
        tail_limit: u32,
    ) -> Self {
        let sr = f64::from(rate);
        let hpf_hz = f64::from(settings.hpf_hz);
        let warmth = f64::from(settings.warmth);
        let stereo_width = f64::from(settings.stereo_width);
        let (width_sin, width_cos) = compute_width_rotation(stereo_width);
        Self {
            controls: crate::parameter_binding::Controls::new(settings, admitted),
            next: 0,
            valid: 0,
            stale_slots: false,
            phase: 0.0,
            ramps: [
                hex_dsp::LinearRamp::settled(f64::from(settings.rate_hz)),
                hex_dsp::LinearRamp::settled(f64::from(settings.amount)),
                hex_dsp::LinearRamp::settled(f64::from(settings.delay_ms)),
                hex_dsp::LinearRamp::settled(f64::from(settings.feedback)),
                hex_dsp::LinearRamp::settled(stereo_width),
                hex_dsp::LinearRamp::settled(hpf_hz),
                hex_dsp::LinearRamp::settled(warmth),
                hex_dsp::LinearRamp::settled(f64::from(settings.dry_wet)),
            ],
            targets: settings,
            hpf_state: [0.0; 2],
            warmth_state: [0.0; 2],
            silent_frames: tail_limit,
            cached_hpf_hz: hpf_hz,
            hpf_pole: compute_hpf_pole(hpf_hz, sr),
            cached_warmth: warmth,
            lpf_pole: compute_lpf_pole(warmth, sr),
            cached_stereo_width: stereo_width,
            width_sin,
            width_cos,
        }
    }

    #[inline]
    pub(super) fn all_ramps_settled(&self) -> bool {
        self.ramps.iter().all(|ramp| ramp.is_settled())
    }

    #[inline]
    pub(super) fn hpf_pole_for(&mut self, hpf_hz: f64, sr: f64) -> f64 {
        if hpf_hz != self.cached_hpf_hz {
            self.cached_hpf_hz = hpf_hz;
            self.hpf_pole = compute_hpf_pole(hpf_hz, sr);
        }
        self.hpf_pole
    }

    #[inline]
    pub(super) fn lpf_pole_for(&mut self, warmth: f64, sr: f64) -> f64 {
        if warmth != self.cached_warmth {
            self.cached_warmth = warmth;
            self.lpf_pole = compute_lpf_pole(warmth, sr);
        }
        self.lpf_pole
    }

    #[inline]
    pub(super) fn width_rotation_for(&mut self, stereo_width: f64) -> (f64, f64) {
        if stereo_width != self.cached_stereo_width {
            self.cached_stereo_width = stereo_width;
            let (sin_v, cos_v) = compute_width_rotation(stereo_width);
            self.width_sin = sin_v;
            self.width_cos = cos_v;
        }
        (self.width_sin, self.width_cos)
    }

    pub(super) fn is_quiescent(&self, tail_limit: u32) -> bool {
        (self.valid == 0 || self.silent_frames >= tail_limit)
            && self.hpf_state == [0.0; 2]
            && self.warmth_state == [0.0; 2]
    }

    pub(super) fn retarget(&mut self, next: ChorusSettings, ramp_frames: u32) {
        let old = [
            self.targets.rate_hz,
            self.targets.amount,
            self.targets.delay_ms,
            self.targets.feedback,
            self.targets.stereo_width,
            self.targets.hpf_hz,
            self.targets.warmth,
            self.targets.dry_wet,
        ];
        let target = [
            next.rate_hz,
            next.amount,
            next.delay_ms,
            next.feedback,
            next.stereo_width,
            next.hpf_hz,
            next.warmth,
            next.dry_wet,
        ];
        for i in 0..PARAM_COUNT {
            if target[i] != old[i] {
                self.ramps[i].retarget(f64::from(target[i]), ramp_frames);
            }
        }
        self.targets = next;
    }
}
