use super::{
    STATE_WORDS,
    crossover::{CrossoverChannelState, Lr4Crossover},
    definition::PreparedMultibandDynamics,
    dynamics::{
        BandDetectorState, band_target_gain_db, db_to_linear, envelope_coeff, linear_to_db,
    },
    settings::{BINDINGS, Settings},
};
use hex_dsp::{LinearRamp, OnePoleSmoother};
use hex_lattice::{BandReading, DeviceMeter, NativeProcessorRuntime, StereoFrame};
use hex_lattice_contract::{DeviceContractError, ParameterId};
use std::any::Any;

// Keep the detector and crossover running while auditioning. A double click,
// automation step or graph handoff can reverse either fade partway through.
#[derive(Clone, Copy, Debug)]
struct BandMix {
    audible: LinearRamp,
    wet: LinearRamp,
}

impl BandMix {
    fn for_settings(settings: &Settings) -> [Self; 3] {
        let solo = settings.bands.iter().any(|b| b.solo);
        settings.bands.map(|b| Self {
            audible: LinearRamp::settled(if !b.mute && (!solo || b.solo) { 1. } else { 0. }),
            wet: LinearRamp::settled(if b.enabled { 1. } else { 0. }),
        })
    }

    fn approach(&mut self, next: Self, frames: u32) {
        if self.audible.target() != next.audible.target() {
            self.audible.retarget(next.audible.target(), frames);
        }
        if self.wet.target() != next.wet.target() {
            self.wet.retarget(next.wet.target(), frames);
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct MultibandDynamicsRuntime {
    base: PreparedMultibandDynamics,
    controls: crate::parameter_binding::Controls<Settings, STATE_WORDS>,
    current: Settings,
    freq_low: OnePoleSmoother,
    freq_high: OnePoleSmoother,
    amount: OnePoleSmoother,
    output_gain: OnePoleSmoother,
    band_gains: [OnePoleSmoother; 3],
    mix: [BandMix; 3],
    crossover: Lr4Crossover,
    channels: [CrossoverChannelState; 2],
    bands: [BandDetectorState; 3],
    readings: [BandReading; 3],
    band_env_coeffs: [(f64, f64); 3],
    band_gain_cache: [(f64, f64); 3],
    silent_frames: u64,
    quiescent: bool,
}

impl MultibandDynamicsRuntime {
    fn compute_band_env_coeffs(settings: &Settings, sample_rate: u32) -> [(f64, f64); 3] {
        let time_scale = f64::from(settings.time).clamp(0.1, 10.0);
        std::array::from_fn(|b| {
            let band = settings.bands[b];
            (
                envelope_coeff(f64::from(band.attack_ms) * time_scale, sample_rate),
                envelope_coeff(f64::from(band.release_ms) * time_scale, sample_rate),
            )
        })
    }

    pub(super) fn from_prepared(
        base: PreparedMultibandDynamics,
        channels: [CrossoverChannelState; 2],
        bands: [BandDetectorState; 3],
    ) -> Self {
        let band_env_coeffs = Self::compute_band_env_coeffs(&base.settings, base.sample_rate);
        Self {
            base,
            controls: crate::parameter_binding::Controls::new(base.settings, base.admitted),
            current: base.settings,
            freq_low: base.freq_low,
            freq_high: base.freq_high,
            amount: base.amount,
            output_gain: base.output_gain,
            band_gains: base.band_gains,
            mix: BandMix::for_settings(&base.settings),
            crossover: base.crossover,
            channels,
            bands,
            readings: Default::default(),
            band_env_coeffs,
            band_gain_cache: [(0.0, 1.0); 3],
            silent_frames: 0,
            quiescent: true,
        }
    }

    fn update_mix(&mut self) {
        for (mix, target) in self
            .mix
            .iter_mut()
            .zip(BandMix::for_settings(&self.current))
        {
            mix.approach(target, self.base.switch_frames);
        }
    }

    fn apply_targets(&mut self, next: Settings) {
        let prev = self.current;
        self.current = next;
        self.update_mix();
        let time_changed = next.time.to_bits() != prev.time.to_bits();
        let time_scale = f64::from(next.time).clamp(0.1, 10.0);
        for b in 0..3 {
            let nb = next.bands[b];
            let pb = prev.bands[b];
            if time_changed
                || nb.attack_ms.to_bits() != pb.attack_ms.to_bits()
                || nb.release_ms.to_bits() != pb.release_ms.to_bits()
            {
                self.band_env_coeffs[b] = (
                    envelope_coeff(f64::from(nb.attack_ms) * time_scale, self.base.sample_rate),
                    envelope_coeff(f64::from(nb.release_ms) * time_scale, self.base.sample_rate),
                );
            }
        }
        self.freq_low.set_target(f64::from(next.freq_low_hz));
        self.freq_high.set_target(f64::from(next.freq_high_hz));
        self.amount.set_target(f64::from(next.amount));
        self.output_gain
            .set_target(db_to_linear(f64::from(next.output_gain_db)));
        for (i, band) in next.bands.iter().enumerate() {
            self.band_gains[i].set_target(db_to_linear(f64::from(band.gain_db)));
        }
    }

    #[inline(always)]
    fn process_frame(&mut self, frame: &mut StereoFrame, bypassed: bool, apply_switches: bool) {
        let freq_moving = !self.freq_low.is_settled() || !self.freq_high.is_settled();
        let freq_low = self.freq_low.advance();
        let freq_high = self.freq_high.advance();
        if freq_moving {
            self.crossover = Lr4Crossover::compute(freq_low, freq_high, self.base.sample_rate);
        }
        let amount = self.amount.advance();
        let out_gain = self.output_gain.advance();
        let band_out_gains = [
            self.band_gains[0].advance(),
            self.band_gains[1].advance(),
            self.band_gains[2].advance(),
        ];

        let silent = frame[0] == 0.0 && frame[1] == 0.0;
        if silent {
            self.silent_frames = self
                .silent_frames
                .saturating_add(1)
                .min(self.base.max_tail_frames);
        } else {
            self.silent_frames = 0;
        }

        let in_l = if frame[0].is_finite() {
            f64::from(frame[0])
        } else {
            0.0
        };
        let in_r = if frame[1].is_finite() {
            f64::from(frame[1])
        } else {
            0.0
        };

        let left_bands = self.channels[0].split(in_l, &self.crossover);
        let right_bands = self.channels[1].split(in_r, &self.crossover);

        let use_rms = self.current.detector == 1;
        let rms_c = self.base.rms_coeff;

        let amount_active = amount > 0.0;
        let mut sum_l = 0.0;
        let mut sum_r = 0.0;
        for b in 0..3 {
            let bl = left_bands[b];
            let br = right_bands[b];
            let linked_sq = 0.5 * (bl * bl + br * br);
            let det = &mut self.bands[b];
            det.rms_sq = rms_c * det.rms_sq + (1.0 - rms_c) * linked_sq;
            let level = if use_rms {
                det.rms_sq.max(0.0).sqrt()
            } else {
                bl.abs().max(br.abs())
            };
            let band_cfg = self.current.bands[b];
            let target_db =
                if amount_active && (band_cfg.above_ratio > 1.0 || band_cfg.below_ratio > 1.0) {
                    band_target_gain_db(linear_to_db(level), band_cfg, amount)
                } else {
                    0.0
                };
            if target_db != 0.0 || det.gain_db != 0.0 {
                let attacking = (target_db < 0.0 && target_db < det.gain_db)
                    || (target_db > 0.0 && target_db > det.gain_db);
                let (attack_c, release_c) = self.band_env_coeffs[b];
                let c = if attacking { attack_c } else { release_c };
                det.gain_db = c * det.gain_db + (1.0 - c) * target_db;
            }
            let (audible, wet) = if apply_switches {
                (self.mix[b].audible.advance(), self.mix[b].wet.advance())
            } else {
                (1., 1.)
            };
            if audible == 0. {
                continue;
            }
            // Report the applied envelope before trim, excluding the audition fade.
            let applied_db = det.gain_db * wet;
            if !bypassed && level as f32 >= self.readings[b].level {
                self.readings[b] = BandReading {
                    level: level as f32,
                    gain_db: applied_db as f32,
                };
            }
            let dyn_linear = if applied_db == 0.0 {
                1.0
            } else if applied_db == self.band_gain_cache[b].0 {
                self.band_gain_cache[b].1
            } else {
                let lin = db_to_linear(applied_db);
                self.band_gain_cache[b] = (applied_db, lin);
                lin
            };
            let trim = if wet == 1. {
                band_out_gains[b]
            } else {
                1. + wet * (band_out_gains[b] - 1.)
            };
            let linear = dyn_linear * trim * audible;
            sum_l += bl * linear;
            sum_r += br * linear;
        }

        if silent && self.silent_frames >= self.base.max_tail_frames {
            self.channels = [CrossoverChannelState::default(); 2];
            self.bands = [BandDetectorState::default(); 3];
            sum_l = 0.0;
            sum_r = 0.0;
        }

        if !bypassed {
            *frame = [(sum_l * out_gain) as f32, (sum_r * out_gain) as f32];
        }
    }

    fn flush_block_state(&mut self) {
        self.channels[0].flush();
        self.channels[1].flush();
        for band in &mut self.bands {
            band.flush();
        }
        self.quiescent = self.channels.iter().all(CrossoverChannelState::is_clear)
            && self.bands.iter().all(BandDetectorState::is_clear);
    }

    fn process_frames(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        if frames.is_empty() {
            return;
        }
        let settled = self
            .mix
            .iter()
            .all(|m| m.wet.is_settled() && m.audible.is_settled());
        if self.quiescent
            && self.freq_low.is_settled()
            && self.freq_high.is_settled()
            && self.amount.is_settled()
            && self.output_gain.is_settled()
            && self.band_gains.iter().all(|s| s.is_settled())
            && settled
            && frames.iter().all(|&f| f == [0.0; 2])
        {
            return;
        }
        self.quiescent = false;
        // Keep six ramp reads and the audition math out of the usual signal path.
        if settled
            && self
                .mix
                .iter()
                .all(|m| m.wet.value() == 1. && m.audible.value() == 1.)
        {
            for frame in frames {
                self.process_frame(frame, bypassed, false);
            }
        } else {
            for frame in frames {
                self.process_frame(frame, bypassed, true);
            }
        }
        self.flush_block_state();
    }

    fn process_automated(
        &mut self,
        frames: &mut [StereoFrame],
        values: &dyn hex_lattice::NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), DeviceContractError> {
        if frames.is_empty() {
            return Ok(());
        }
        let mut resolved = self
            .controls
            .resolve_block(&BINDINGS, values, frames.len())?;
        if resolved.is_constant_block() {
            if let Some(next) = self.controls.sample(&BINDINGS, &mut resolved, values, 0)? {
                self.apply_targets(next.effective());
                self.controls.install(next);
            }
            self.process_frames(frames, bypassed);
            return Ok(());
        }
        self.quiescent = false;
        for (offset, frame) in frames.iter_mut().enumerate() {
            if let Some(next) = self
                .controls
                .sample(&BINDINGS, &mut resolved, values, offset)?
            {
                self.apply_targets(next.effective());
                self.controls.install(next);
            }
            self.process_frame(frame, bypassed, true);
        }
        self.flush_block_state();
        Ok(())
    }
}

impl NativeProcessorRuntime for MultibandDynamicsRuntime {
    fn supports_parameter_automation(&self, parameter: ParameterId) -> bool {
        self.base.supports(parameter)
    }
    crate::parameter_binding::delegate_automated_block_processing!(process_automated);
    fn process_block(&mut self, frames: &mut [StereoFrame], _: &dyn hex_lattice::DeviceResources) {
        self.process_frames(frames, false);
    }
    fn process_bypassed_block(
        &mut self,
        frames: &mut [StereoFrame],
        _: &dyn hex_lattice::DeviceResources,
    ) {
        self.process_frames(frames, true);
    }
    fn publish_meters(&mut self, meter: Option<&DeviceMeter>) {
        let readings = std::mem::take(&mut self.readings);
        if let Some(meter) = meter {
            meter.observe_multiband(readings);
        }
    }
    fn reset(&mut self) {
        self.readings = Default::default();
        self.controls.reset();
        self.current = self.base.settings;
        self.band_env_coeffs = Self::compute_band_env_coeffs(&self.current, self.base.sample_rate);
        self.freq_low = self.base.freq_low;
        self.freq_high = self.base.freq_high;
        self.amount = self.base.amount;
        self.output_gain = self.base.output_gain;
        self.band_gains = self.base.band_gains;
        self.mix = BandMix::for_settings(&self.current);
        self.crossover = self.base.crossover;
        self.channels = [CrossoverChannelState::default(); 2];
        self.bands = [BandDetectorState::default(); 3];
        self.silent_frames = 0;
        self.quiescent = true;
    }
    fn is_quiescent(&self) -> bool {
        self.quiescent
    }
    fn can_copy_history_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|previous| previous.base.sample_rate == self.base.sample_rate)
    }
    fn copy_history_from(&mut self, previous: &dyn NativeProcessorRuntime) {
        let Some(previous) = previous
            .as_any()
            .downcast_ref::<Self>()
            .filter(|previous| previous.base.sample_rate == self.base.sample_rate)
        else {
            return;
        };
        self.channels = previous.channels;
        self.bands = previous.bands;
        self.mix = previous.mix;
        self.readings = Default::default();
        self.silent_frames = previous.silent_frames;
        self.quiescent = previous.quiescent;
        self.freq_low.inherit_value(&previous.freq_low);
        self.freq_high.inherit_value(&previous.freq_high);
        self.amount.inherit_value(&previous.amount);
        self.output_gain.inherit_value(&previous.output_gain);
        for (dst, src) in self.band_gains.iter_mut().zip(&previous.band_gains) {
            dst.inherit_value(src);
        }
        self.crossover = Lr4Crossover::compute(
            self.freq_low.value(),
            self.freq_high.value(),
            self.base.sample_rate,
        );
        if self.base.admitted == previous.base.admitted && self.base.admitted.iter().any(|&a| a) {
            self.controls.inherit(&previous.controls);
            self.current = previous.current;
            self.band_env_coeffs =
                Self::compute_band_env_coeffs(&self.current, self.base.sample_rate);
            self.freq_low.set_target(previous.freq_low.target());
            self.freq_high.set_target(previous.freq_high.target());
            self.amount.set_target(previous.amount.target());
            self.output_gain.set_target(previous.output_gain.target());
            for (dst, src) in self.band_gains.iter_mut().zip(&previous.band_gains) {
                dst.set_target(src.target());
            }
        }
        self.update_mix();
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}
