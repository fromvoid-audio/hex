//! Prepared filters and steady or bypassed processing for this shape.

use super::{
    PARAMETERS, SMOOTHING_MS,
    crossover::{CrossoverPair, band_linear_gain},
    kernels::{
        ChannelState, STEADY_CHUNK_FRAMES, frames_all_safe_nonzero, process_frame_split,
        run_chunk_crossover_spec,
    },
    settings::Settings,
};
use hex_dsp::{BiquadCoefficients, OnePoleSmoother, flush_quiet};
use hex_lattice::StereoFrame;
use hex_lattice_contract::DeviceContractError;

impl PreparedSplit {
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
        let gain_smoothers = [
            make_smoother(band_linear_gain(settings.gain_low_db, settings.kill_low))?,
            make_smoother(band_linear_gain(settings.gain_mid_db, settings.kill_mid))?,
            make_smoother(band_linear_gain(settings.gain_high_db, settings.kill_high))?,
        ];
        let freq_low_smoother = make_smoother(f64::from(settings.freq_low_hz))?;
        let freq_high_smoother = make_smoother(f64::from(settings.freq_high_hz))?;
        let q_48 = [
            BiquadCoefficients::butterworth_section_q(2, 0).unwrap_or(0.541_196_100_146),
            BiquadCoefficients::butterworth_section_q(2, 1).unwrap_or(1.306_562_964_876),
        ];
        let crossover = CrossoverPair::compute(
            f64::from(settings.freq_low_hz),
            f64::from(settings.freq_high_hz),
            settings.slope != 0,
            sample_rate,
            q_48,
        );
        Ok(Self {
            settings,
            sample_rate,
            admitted,
            gain_smoothers,
            freq_low_smoother,
            freq_high_smoother,
            q_48,
            crossover,
            silence_frames: sample_rate / 2,
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub(in crate::eq_three) struct PreparedSplit {
    pub(super) settings: Settings,
    pub(super) sample_rate: u32,
    pub(super) admitted: [bool; PARAMETERS],
    pub(super) gain_smoothers: [OnePoleSmoother; 3],
    pub(super) freq_low_smoother: OnePoleSmoother,
    pub(super) freq_high_smoother: OnePoleSmoother,
    pub(super) q_48: [f64; 2],
    pub(super) crossover: CrossoverPair,
    pub(super) silence_frames: u32,
}

impl PreparedSplit {
    pub(in crate::eq_three) fn create_runtime(&self) -> SplitRuntime {
        SplitRuntime {
            base: *self,
            controls: crate::parameter_binding::Controls::new(self.settings, self.admitted),
            gains: self.gain_smoothers,
            freq_low: self.freq_low_smoother,
            freq_high: self.freq_high_smoother,
            slope_48: self.settings.slope != 0,
            crossover: self.crossover,
            channels: [ChannelState::default(); 2],
            silent_frames: 0,
            history_clear: true,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(in crate::eq_three) struct SplitRuntime {
    pub(super) base: PreparedSplit,
    pub(super) controls: crate::parameter_binding::Controls<Settings, PARAMETERS>,
    pub(super) gains: [OnePoleSmoother; 3],
    pub(super) freq_low: OnePoleSmoother,
    pub(super) freq_high: OnePoleSmoother,
    pub(super) slope_48: bool,
    pub(super) crossover: CrossoverPair,
    pub(super) channels: [ChannelState; 2],
    pub(super) silent_frames: u32,
    pub(super) history_clear: bool,
}

impl SplitRuntime {
    pub(super) fn apply_targets(&mut self, settings: Settings) {
        self.gains[0].set_target(band_linear_gain(settings.gain_low_db, settings.kill_low));
        self.gains[1].set_target(band_linear_gain(settings.gain_mid_db, settings.kill_mid));
        self.gains[2].set_target(band_linear_gain(settings.gain_high_db, settings.kill_high));
        self.freq_low.set_target(f64::from(settings.freq_low_hz));
        self.freq_high.set_target(f64::from(settings.freq_high_hz));
        let next_slope = settings.slope != 0;
        if next_slope != self.slope_48 {
            self.slope_48 = next_slope;
            self.crossover = CrossoverPair::compute(
                self.freq_low.value(),
                self.freq_high.value(),
                self.slope_48,
                self.base.sample_rate,
                self.base.q_48,
            );
        }
    }

    pub(super) fn apply_single_target(&mut self, slot: usize, settings: Settings) {
        match slot {
            0 | 3 => {
                self.gains[0].set_target(band_linear_gain(settings.gain_low_db, settings.kill_low))
            }
            1 | 4 => {
                self.gains[1].set_target(band_linear_gain(settings.gain_mid_db, settings.kill_mid))
            }
            2 | 5 => self.gains[2]
                .set_target(band_linear_gain(settings.gain_high_db, settings.kill_high)),
            6 => self.freq_low.set_target(f64::from(settings.freq_low_hz)),
            7 => self.freq_high.set_target(f64::from(settings.freq_high_hz)),
            _ => {
                let next_slope = settings.slope != 0;
                if next_slope != self.slope_48 {
                    self.slope_48 = next_slope;
                    self.crossover = CrossoverPair::compute(
                        self.freq_low.value(),
                        self.freq_high.value(),
                        self.slope_48,
                        self.base.sample_rate,
                        self.base.q_48,
                    );
                }
            }
        }
    }

    pub(in crate::eq_three) fn all_smoothers_settled(&self) -> bool {
        self.gains[0].is_settled()
            && self.gains[1].is_settled()
            && self.gains[2].is_settled()
            && self.freq_low.is_settled()
            && self.freq_high.is_settled()
    }

    #[inline]
    pub(super) fn advance_parameters(&mut self) -> [f64; 3] {
        let gains = [
            self.gains[0].advance(),
            self.gains[1].advance(),
            self.gains[2].advance(),
        ];
        if !self.freq_low.is_settled() || !self.freq_high.is_settled() {
            let fl = self.freq_low.advance();
            let fh = self.freq_high.advance();
            self.crossover.update_frequencies(
                fl,
                fh,
                self.slope_48,
                self.base.sample_rate,
                self.base.q_48,
            );
        }
        gains
    }

    #[inline]
    pub(super) fn process_frame(&mut self, frame: &mut StereoFrame, bypassed: bool) {
        let gains = self.advance_parameters();
        let silence_limit = self.base.silence_frames;
        match (self.slope_48, bypassed) {
            (false, false) => process_frame_split::<false, false>(
                &mut self.channels,
                &mut self.silent_frames,
                &mut self.history_clear,
                silence_limit,
                &self.crossover,
                gains,
                frame,
            ),
            (true, false) => process_frame_split::<true, false>(
                &mut self.channels,
                &mut self.silent_frames,
                &mut self.history_clear,
                silence_limit,
                &self.crossover,
                gains,
                frame,
            ),
            (false, true) => process_frame_split::<false, true>(
                &mut self.channels,
                &mut self.silent_frames,
                &mut self.history_clear,
                silence_limit,
                &self.crossover,
                gains,
                frame,
            ),
            (true, true) => process_frame_split::<true, true>(
                &mut self.channels,
                &mut self.silent_frames,
                &mut self.history_clear,
                silence_limit,
                &self.crossover,
                gains,
                frame,
            ),
        }
    }

    pub(super) fn process_steady_finite_nonzero<const SLOPE_48: bool, const BYPASSED: bool>(
        &mut self,
        frames: &mut [StereoFrame],
        gains: [f64; 3],
    ) {
        let silence_limit = self.base.silence_frames;
        let mut low_buf = [[0.0_f64; 2]; STEADY_CHUNK_FRAMES];
        let mut upper_buf = [[0.0_f64; 2]; STEADY_CHUNK_FRAMES];
        let mut mid_buf = [[0.0_f64; 2]; STEADY_CHUNK_FRAMES];
        let g0 = gains[0];
        let g1 = gains[1];
        let g2 = gains[2];
        for chunk in frames.chunks_mut(STEADY_CHUNK_FRAMES) {
            let n = chunk.len();
            if run_chunk_crossover_spec::<SLOPE_48>(
                chunk,
                &mut low_buf,
                &mut upper_buf,
                &mut mid_buf,
                &mut self.channels,
                &self.crossover,
            ) {
                self.silent_frames = 0;
                self.history_clear = false;
                if !BYPASSED {
                    for i in 0..n {
                        let l = flush_quiet(
                            low_buf[i][0] * g0 + mid_buf[i][0] * g1 + upper_buf[i][0] * g2,
                        );
                        let r = flush_quiet(
                            low_buf[i][1] * g0 + mid_buf[i][1] * g1 + upper_buf[i][1] * g2,
                        );
                        chunk[i] = [l as f32, r as f32];
                    }
                }
            } else {
                for frame in chunk.iter_mut() {
                    process_frame_split::<SLOPE_48, BYPASSED>(
                        &mut self.channels,
                        &mut self.silent_frames,
                        &mut self.history_clear,
                        silence_limit,
                        &self.crossover,
                        gains,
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
            for frame in frames {
                self.process_frame(frame, bypassed);
            }
            return;
        }
        if self.history_clear
            && self.silent_frames == self.base.silence_frames
            && frames.iter().all(|&f| f == [0.0; 2])
        {
            return;
        }
        let gains = [
            self.gains[0].value(),
            self.gains[1].value(),
            self.gains[2].value(),
        ];
        if frames_all_safe_nonzero(frames) {
            match (self.slope_48, bypassed) {
                (false, false) => self.process_steady_finite_nonzero::<false, false>(frames, gains),
                (true, false) => self.process_steady_finite_nonzero::<true, false>(frames, gains),
                (false, true) => self.process_steady_finite_nonzero::<false, true>(frames, gains),
                (true, true) => self.process_steady_finite_nonzero::<true, true>(frames, gains),
            }
            return;
        }
        let silence_limit = self.base.silence_frames;
        match (self.slope_48, bypassed) {
            (false, false) => {
                for frame in frames {
                    process_frame_split::<false, false>(
                        &mut self.channels,
                        &mut self.silent_frames,
                        &mut self.history_clear,
                        silence_limit,
                        &self.crossover,
                        gains,
                        frame,
                    );
                }
            }
            (true, false) => {
                for frame in frames {
                    process_frame_split::<true, false>(
                        &mut self.channels,
                        &mut self.silent_frames,
                        &mut self.history_clear,
                        silence_limit,
                        &self.crossover,
                        gains,
                        frame,
                    );
                }
            }
            (false, true) => {
                for frame in frames {
                    process_frame_split::<false, true>(
                        &mut self.channels,
                        &mut self.silent_frames,
                        &mut self.history_clear,
                        silence_limit,
                        &self.crossover,
                        gains,
                        frame,
                    );
                }
            }
            (true, true) => {
                for frame in frames {
                    process_frame_split::<true, true>(
                        &mut self.channels,
                        &mut self.silent_frames,
                        &mut self.history_clear,
                        silence_limit,
                        &self.crossover,
                        gains,
                        frame,
                    );
                }
            }
        }
    }
}

impl SplitRuntime {
    pub(in crate::eq_three) fn reset(&mut self) {
        self.controls.reset();
        self.gains = self.base.gain_smoothers;
        self.freq_low = self.base.freq_low_smoother;
        self.freq_high = self.base.freq_high_smoother;
        self.slope_48 = self.base.settings.slope != 0;
        self.crossover = self.base.crossover;
        self.channels = [ChannelState::default(); 2];
        self.silent_frames = 0;
        self.history_clear = true;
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
        for (dst, src) in self.gains.iter_mut().zip(&previous.gains) {
            dst.inherit_value(src);
        }
        self.freq_low.inherit_value(&previous.freq_low);
        self.freq_high.inherit_value(&previous.freq_high);
        if self.base.admitted == previous.base.admitted && self.base.admitted.iter().any(|&a| a) {
            self.controls.inherit(&previous.controls);
            self.slope_48 = previous.slope_48;
            for (dst, src) in self.gains.iter_mut().zip(&previous.gains) {
                dst.set_target(src.target());
            }
            self.freq_low.set_target(previous.freq_low.target());
            self.freq_high.set_target(previous.freq_high.target());
        }
        self.crossover = CrossoverPair::compute(
            self.freq_low.value(),
            self.freq_high.value(),
            self.slope_48,
            self.base.sample_rate,
            self.base.q_48,
        );
    }
}
