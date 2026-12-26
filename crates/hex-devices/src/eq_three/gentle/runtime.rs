//! Prepared filters and steady or bypassed processing for this shape.

use super::{
    PARAMETERS, SMOOTHING_MS,
    filter_bank::{FilterBank, db_to_linear},
    kernels::{
        ChannelState, HpfLowStageParams, SPEC_CHUNK_FRAMES, frames_all_safe_nonzero,
        process_frame_split, run_hpf_low_spec_leaf, run_mid_high_spec_leaf,
    },
    settings::Settings,
};
use hex_dsp::{OnePoleSmoother, flush_quiet};
use hex_lattice::StereoFrame;
use hex_lattice_contract::DeviceContractError;

impl PreparedGentle {
    /// `admitted` follows this core's binding order.
    pub(in crate::eq_three) fn new(
        settings: Settings,
        sample_rate: u32,
        admitted: [bool; PARAMETERS],
    ) -> Result<Self, DeviceContractError> {
        let smoothing = hex_dsp::one_pole_coefficient(sample_rate, SMOOTHING_MS * 0.001)
            .map_err(|_| DeviceContractError::InvalidParameterValue)?;
        let make_smoother = |initial: f64| -> Result<OnePoleSmoother, DeviceContractError> {
            OnePoleSmoother::from_coefficient(initial, smoothing)
                .and_then(|s| s.with_snap_epsilon(1.0e-6))
                .map_err(|_| DeviceContractError::InvalidParameterValue)
        };
        let filters = FilterBank::compute(
            f64::from(settings.low_gain_db),
            f64::from(settings.mid_gain_db),
            f64::from(settings.mid_freq_hz),
            f64::from(settings.high_gain_db),
            f64::from(settings.output_gain_db),
            sample_rate,
        );
        Ok(Self {
            settings,
            sample_rate,
            admitted,
            hpf_mix: make_smoother(if settings.high_pass { 1.0 } else { 0.0 })?,
            low_db: make_smoother(f64::from(settings.low_gain_db))?,
            mid_db: make_smoother(f64::from(settings.mid_gain_db))?,
            mid_hz: make_smoother(f64::from(settings.mid_freq_hz))?,
            high_db: make_smoother(f64::from(settings.high_gain_db))?,
            output_db: make_smoother(f64::from(settings.output_gain_db))?,
            filters,
            silence_frames: sample_rate / 2,
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub(in crate::eq_three) struct PreparedGentle {
    pub(super) settings: Settings,
    pub(super) sample_rate: u32,
    pub(super) admitted: [bool; PARAMETERS],
    pub(super) hpf_mix: OnePoleSmoother,
    pub(super) low_db: OnePoleSmoother,
    pub(super) mid_db: OnePoleSmoother,
    pub(super) mid_hz: OnePoleSmoother,
    pub(super) high_db: OnePoleSmoother,
    pub(super) output_db: OnePoleSmoother,
    pub(super) filters: FilterBank,
    pub(super) silence_frames: u32,
}

impl PreparedGentle {
    pub(in crate::eq_three) fn create_runtime(&self) -> GentleRuntime {
        GentleRuntime {
            base: *self,
            controls: crate::parameter_binding::Controls::new(self.settings, self.admitted),
            hpf_mix: self.hpf_mix,
            low_db: self.low_db,
            mid_db: self.mid_db,
            mid_hz: self.mid_hz,
            high_db: self.high_db,
            output_db: self.output_db,
            filters: self.filters,
            channels: [ChannelState::default(); 2],
            silent_frames: 0,
            history_clear: true,
        }
    }

    pub(in crate::eq_three) fn magnitude_at_hz(&self, frequency_hz: f64) -> f64 {
        self.filters
            .magnitude_at_hz(frequency_hz, self.sample_rate, self.settings.high_pass)
    }
}

#[derive(Clone, Copy, Debug)]
pub(in crate::eq_three) struct GentleRuntime {
    pub(super) base: PreparedGentle,
    pub(super) controls: crate::parameter_binding::Controls<Settings, PARAMETERS>,
    pub(super) hpf_mix: OnePoleSmoother,
    pub(super) low_db: OnePoleSmoother,
    pub(super) mid_db: OnePoleSmoother,
    pub(super) mid_hz: OnePoleSmoother,
    pub(super) high_db: OnePoleSmoother,
    pub(super) output_db: OnePoleSmoother,
    pub(super) filters: FilterBank,
    pub(super) channels: [ChannelState; 2],
    pub(super) silent_frames: u32,
    pub(super) history_clear: bool,
}

impl GentleRuntime {
    pub(super) fn apply_targets(&mut self, settings: Settings) {
        self.hpf_mix
            .set_target(if settings.high_pass { 1.0 } else { 0.0 });
        self.low_db.set_target(f64::from(settings.low_gain_db));
        self.mid_db.set_target(f64::from(settings.mid_gain_db));
        self.mid_hz.set_target(f64::from(settings.mid_freq_hz));
        self.high_db.set_target(f64::from(settings.high_gain_db));
        self.output_db
            .set_target(f64::from(settings.output_gain_db));
    }

    pub(super) fn apply_single_target(&mut self, slot: usize, settings: Settings) {
        match slot {
            0 => self.low_db.set_target(f64::from(settings.low_gain_db)),
            1 => self.mid_db.set_target(f64::from(settings.mid_gain_db)),
            2 => self.high_db.set_target(f64::from(settings.high_gain_db)),
            3 => self
                .hpf_mix
                .set_target(if settings.high_pass { 1.0 } else { 0.0 }),
            4 => self.mid_hz.set_target(f64::from(settings.mid_freq_hz)),
            _ => self
                .output_db
                .set_target(f64::from(settings.output_gain_db)),
        }
    }

    pub(in crate::eq_three) fn all_smoothers_settled(&self) -> bool {
        self.hpf_mix.is_settled()
            && self.low_db.is_settled()
            && self.mid_db.is_settled()
            && self.mid_hz.is_settled()
            && self.high_db.is_settled()
            && self.output_db.is_settled()
    }

    #[inline]
    pub(super) fn advance_parameters(&mut self, rate: f64, max_hz: f64) -> f64 {
        let hpf_mix = self.hpf_mix.advance();
        if !self.low_db.is_settled() {
            let low_db = self.low_db.advance();
            self.filters.low = FilterBank::compute_low(low_db, rate, max_hz);
        }
        if !self.mid_db.is_settled() || !self.mid_hz.is_settled() {
            let mid_db = self.mid_db.advance();
            let mid_hz = self.mid_hz.advance();
            self.filters.update_mid(mid_db, mid_hz, rate, max_hz);
        }
        if !self.high_db.is_settled() {
            let high_db = self.high_db.advance();
            self.filters.high = FilterBank::compute_high(high_db, rate, max_hz);
        }
        if !self.output_db.is_settled() {
            let output_db = self.output_db.advance();
            self.filters.output_gain = db_to_linear(output_db);
        }
        hpf_mix
    }

    #[inline]
    pub(super) fn process_frame(
        &mut self,
        frame: &mut StereoFrame,
        bypassed: bool,
        rate: f64,
        max_hz: f64,
    ) {
        let hpf_mix = self.advance_parameters(rate, max_hz);
        let silence_limit = self.base.silence_frames;
        if bypassed {
            process_frame_split::<true>(
                &mut self.channels,
                &mut self.silent_frames,
                &mut self.history_clear,
                silence_limit,
                &self.filters,
                hpf_mix,
                frame,
            );
        } else {
            process_frame_split::<false>(
                &mut self.channels,
                &mut self.silent_frames,
                &mut self.history_clear,
                silence_limit,
                &self.filters,
                hpf_mix,
                frame,
            );
        }
    }

    pub(super) fn process_steady_finite_nonzero<const BYPASSED: bool>(
        &mut self,
        frames: &mut [StereoFrame],
        hpf_mix: f64,
    ) {
        let hpf = self.filters.hpf;
        let low = self.filters.low;
        let mid = self.filters.mid;
        let high = self.filters.high;
        let output_gain = self.filters.output_gain;
        let silence_limit = self.base.silence_frames;
        let mut work_buf = [[0.0_f64; 2]; SPEC_CHUNK_FRAMES];
        for chunk in frames.chunks_mut(SPEC_CHUNK_FRAMES) {
            let n = chunk.len();
            let mut ch = self.channels;
            let ok0 = run_hpf_low_spec_leaf(
                chunk,
                &mut work_buf[..n],
                HpfLowStageParams { hpf, low, hpf_mix },
                &mut ch,
            );
            let [ch_l, ch_r] = &mut ch;
            let ok1 = run_mid_high_spec_leaf(
                &mut work_buf[..n],
                mid,
                high,
                &mut ch_l.mid,
                &mut ch_r.mid,
                &mut ch_l.high,
                &mut ch_r.high,
            );
            if ok0 && ok1 {
                self.channels = ch;
                self.silent_frames = 0;
                self.history_clear = false;
                if !BYPASSED {
                    for (dst, &src) in chunk.iter_mut().zip(work_buf[..n].iter()) {
                        *dst = [
                            flush_quiet(src[0] * output_gain) as f32,
                            flush_quiet(src[1] * output_gain) as f32,
                        ];
                    }
                }
            } else {
                for frame in chunk.iter_mut() {
                    process_frame_split::<BYPASSED>(
                        &mut self.channels,
                        &mut self.silent_frames,
                        &mut self.history_clear,
                        silence_limit,
                        &self.filters,
                        hpf_mix,
                        frame,
                    );
                }
            }
        }
    }

    pub(in crate::eq_three) fn process_frames(
        &mut self,
        frames: &mut [StereoFrame],
        bypassed: bool,
    ) {
        if frames.is_empty() {
            return;
        }
        if !self.all_smoothers_settled() {
            let rate = f64::from(self.base.sample_rate);
            let max_hz = (rate * 0.45).max(100.0);
            for frame in frames {
                self.process_frame(frame, bypassed, rate, max_hz);
            }
            return;
        }
        if self.history_clear
            && self.silent_frames == self.base.silence_frames
            && frames.iter().all(|&f| f == [0.0; 2])
        {
            return;
        }
        let hpf_mix = self.hpf_mix.value();
        if frames_all_safe_nonzero(frames) {
            if bypassed {
                self.process_steady_finite_nonzero::<true>(frames, hpf_mix);
            } else {
                self.process_steady_finite_nonzero::<false>(frames, hpf_mix);
            }
            return;
        }
        let silence_limit = self.base.silence_frames;
        if bypassed {
            for frame in frames {
                process_frame_split::<true>(
                    &mut self.channels,
                    &mut self.silent_frames,
                    &mut self.history_clear,
                    silence_limit,
                    &self.filters,
                    hpf_mix,
                    frame,
                );
            }
        } else {
            for frame in frames {
                process_frame_split::<false>(
                    &mut self.channels,
                    &mut self.silent_frames,
                    &mut self.history_clear,
                    silence_limit,
                    &self.filters,
                    hpf_mix,
                    frame,
                );
            }
        }
    }
}

impl GentleRuntime {
    pub(in crate::eq_three) fn reset(&mut self) {
        self.controls.reset();
        self.hpf_mix = self.base.hpf_mix;
        self.low_db = self.base.low_db;
        self.mid_db = self.base.mid_db;
        self.mid_hz = self.base.mid_hz;
        self.high_db = self.base.high_db;
        self.output_db = self.base.output_db;
        self.filters = self.base.filters;
        self.channels = [ChannelState::default(); 2];
        self.silent_frames = 0;
        self.history_clear = true;
    }
    pub(in crate::eq_three) fn clear_history(&mut self) {
        if !self.history_clear {
            self.channels = [ChannelState::default(); 2];
            self.silent_frames = 0;
            self.history_clear = true;
        }
    }
    pub(in crate::eq_three) fn is_quiescent(&self) -> bool {
        self.history_clear || self.channels.iter().all(ChannelState::is_clear)
    }
    /// Both runtimes must use the same sample rate.
    pub(in crate::eq_three) fn copy_history_from(&mut self, previous: &Self) {
        self.channels = previous.channels;
        self.silent_frames = previous.silent_frames;
        self.history_clear =
            previous.history_clear && self.channels.iter().all(ChannelState::is_clear);
        self.hpf_mix.inherit_value(&previous.hpf_mix);
        self.low_db.inherit_value(&previous.low_db);
        self.mid_db.inherit_value(&previous.mid_db);
        self.mid_hz.inherit_value(&previous.mid_hz);
        self.high_db.inherit_value(&previous.high_db);
        self.output_db.inherit_value(&previous.output_db);
        self.filters = FilterBank::compute(
            self.low_db.value(),
            self.mid_db.value(),
            self.mid_hz.value(),
            self.high_db.value(),
            self.output_db.value(),
            self.base.sample_rate,
        );
        if self.base.admitted == previous.base.admitted && self.base.admitted.iter().any(|&a| a) {
            self.controls.inherit(&previous.controls);
            self.hpf_mix.set_target(previous.hpf_mix.target());
            self.low_db.set_target(previous.low_db.target());
            self.mid_db.set_target(previous.mid_db.target());
            self.mid_hz.set_target(previous.mid_hz.target());
            self.high_db.set_target(previous.high_db.target());
            self.output_db.set_target(previous.output_db.target());
        }
    }
}
