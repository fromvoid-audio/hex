//! Scalar runtime state, block settings, and timing/gain math helpers for Delay.
use super::*;

#[derive(Clone, Copy, Debug)]
pub(super) struct Scalar {
    pub(super) controls:
        crate::parameter_binding::Controls<automation::ControlValues, { automation::COUNT }>,
    pub(super) next: usize,
    pub(super) valid: usize,
    pub(super) nonzero: usize,
    pub(super) timing: automation::TimingControls,
    pub(super) times: [f64; 2],
    pub(super) old_times: [f64; 2],
    pub(super) fade_left: u32,
    pub(super) feedback: f64,
    pub(super) mix: f64,
    pub(super) dry_gain: f64,
    pub(super) wet_gain: f64,
    pub(super) filter_mix: f64,
    pub(super) frequency: f64,
    pub(super) width: f64,
    pub(super) ramps_left: [u32; 5],
    pub(super) tempo: u32,
    pub(super) filters: [BandPass; 2],
    pub(super) tuned_frequency: f64,
    pub(super) tuned_width: f64,
    pub(super) filter_tick: u32,
    pub(super) stale_slots: bool,
    pub(super) lfo: Lfo,
}

impl Scalar {
    pub(super) fn new(
        s: Settings,
        rate: u32,
        admitted: [bool; automation::COUNT],
        max_delay_frames: f64,
    ) -> Self {
        let timing = automation::TimingControls::new(s);
        let times = timing_times(timing, rate, 120_000_000, max_delay_frames);
        let mix = f64::from(s.value(DRY_WET));
        let (dry_gain, wet_gain) = mix_gains(mix, s.flag(EQUAL_LOUDNESS));
        let frequency = f64::from(s.value(FREQUENCY));
        let width = f64::from(s.value(WIDTH));
        let mut filters = [BandPass::default(); 2];
        for f in &mut filters {
            f.tune(frequency, width, rate);
        }
        Self {
            controls: crate::parameter_binding::Controls::new(
                automation::ControlValues::new(s),
                admitted,
            ),
            next: 0,
            valid: 0,
            nonzero: 0,
            timing,
            times,
            old_times: times,
            fade_left: 0,
            feedback: f64::from(s.value(FEEDBACK)),
            mix,
            dry_gain,
            wet_gain,
            filter_mix: f64::from(s.flag(FILTER)),
            frequency,
            width,
            ramps_left: [0; 5],
            tempo: 120_000_000,
            filters,
            tuned_frequency: frequency,
            tuned_width: width,
            filter_tick: 0,
            stale_slots: false,
            lfo: Lfo::default(),
        }
    }

    pub(super) fn quiet(self, freeze: bool) -> bool {
        self.nonzero == 0 && (freeze || self.filters.iter().all(|f| f.quiet()))
    }

    pub(super) fn retime_changed(
        &mut self,
        old: &automation::ControlValues,
        new: &automation::ControlValues,
        immediate: automation::ImmediateControls,
        ramp_frames: u32,
    ) {
        if !immediate.feedback && old.feedback != new.feedback {
            self.ramps_left[0] = ramp_frames;
        }
        if !immediate.mix && old.mix != new.mix {
            self.ramps_left[1] = ramp_frames;
        }
        if old.flags.filter != new.flags.filter {
            self.ramps_left[2] = ramp_frames;
        }
        if old.frequency != new.frequency {
            self.ramps_left[3] = ramp_frames;
        }
        if old.width != new.width {
            self.ramps_left[4] = ramp_frames;
        }
    }

    pub(super) fn retime_all_mismatched(&mut self, ramp_frames: u32) {
        let targets = *self.controls.effective_ref();
        if self.feedback != f64::from(targets.feedback) {
            self.ramps_left[0] = ramp_frames;
        }
        if self.mix != f64::from(targets.mix) {
            self.ramps_left[1] = ramp_frames;
        }
        if self.filter_mix != f64::from(targets.flags.filter) {
            self.ramps_left[2] = ramp_frames;
        }
        if self.frequency != f64::from(targets.frequency) {
            self.ramps_left[3] = ramp_frames;
        }
        if self.width != f64::from(targets.width) {
            self.ramps_left[4] = ramp_frames;
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct BlockSettings {
    pub(super) immediate: automation::ImmediateControls,
    pub(super) freeze: bool,
    pub(super) hq: bool,
    pub(super) alpha: f64,
    pub(super) fade_frames: u32,
}

pub(super) fn mix_gains(mix: f64, equal_loudness: bool) -> (f64, f64) {
    if equal_loudness {
        let (wet, dry) = (mix * std::f64::consts::FRAC_PI_2).sin_cos();
        (dry, wet)
    } else {
        (1.0 - mix, mix)
    }
}

pub(super) fn timing_times(
    s: automation::TimingControls,
    rate: u32,
    tempo: u32,
    max_delay_frames: f64,
) -> [f64; 2] {
    let divisions = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 8.0, 16.0];
    std::array::from_fn(|i| {
        let seconds = if s.sync[i] {
            60_000_000.0 / f64::from(tempo.max(1)) * divisions[s.division[i] as usize] / 4.0
                * (1.0 + f64::from(s.offset[i]) / 100.0)
        } else {
            f64::from(s.time[i]) / 1000.0
        };
        (seconds * f64::from(rate)).clamp(f64::from(rate) / 1000.0, max_delay_frames)
    })
}

pub(super) fn lfo_increment(s: automation::LfoControls, rate: u32, tempo: u32) -> f64 {
    let mode = s.mode;
    let hz = match mode {
        0 => f64::from(s.rate),
        1 => 1000.0 / f64::from(s.time),
        _ => {
            let quarters = [
                0.0625, 0.125, 0.25, 0.5, 1.0, 2.0, 4.0, 8.0, 16.0, 32.0, 64.0,
            ][s.division as usize];
            let period = quarters
                * match mode {
                    3 => 2.0 / 3.0,
                    4 => 1.5,
                    5 => 0.25,
                    _ => 1.0,
                };
            f64::from(tempo) / 60_000_000.0 / period
        }
    };
    hz / f64::from(rate)
}

pub(super) fn time_alpha(rate: u32, hq: bool) -> f64 {
    1.0 - (-1.0 / (f64::from(rate) * if hq { 0.02 } else { 0.01 })).exp()
}

pub(super) fn finite(v: f64) -> f32 {
    v.clamp(-f64::from(f32::MAX), f64::from(f32::MAX)) as f32
}
