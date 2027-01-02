//! Borrowed output, delay and modulation controls. Authored values bypass
//! canonical edit ramps; room controls use the existing tank evaluation rate.
//! Input filter and shelf-frequency conversions are cached. Boolean overrides
//! switch existing paths without resetting their history or oscillator phase;
//! decay shaping uses the effective mode in the fixed feedback cache. Ring
//! capacity stays fixed. Freeze input requires control-side admission of an
//! unbounded output tail before publication.
use super::*;
#[cfg(test)]
mod benchmark;
mod bindings;
mod settings;
#[cfg(test)]
mod tests;

use bindings::BINDINGS;
pub(super) use bindings::{FREEZE_INDEX, SMOOTH_INDEX};
pub(in crate::reverb) use bindings::{semantics, supports, validate_ids};
pub(super) use settings::AutomatedSettings;

#[derive(Clone, Copy, Default)]
pub(super) struct AutomatedValues {
    pub lo_cut: Option<f32>,
    pub hi_cut: Option<f32>,
    pub spin: Option<f32>,
    pub high: Option<f32>,
    pub low: Option<f32>,
    pub chorus: Option<f32>,
    pub freeze: Option<f32>,
    pub flat: Option<f32>,
    pub cut: Option<f32>,
    pub decay: Option<f32>,
    pub dry_wet: Option<f32>,
    pub lo_g: Option<f32>,
    pub hi_g: Option<f32>,
    pub predelay: Option<f32>,
    pub spin_amount: Option<f32>,
    pub spin_rate: Option<f32>,
    pub shape: Option<f32>,
    pub high_alpha: Option<f32>,
    pub high_ratio: Option<f32>,
    pub low_alpha: Option<f32>,
    pub low_ratio: Option<f32>,
    pub diffusion: Option<f32>,
    pub scale: Option<f32>,
    pub size: Option<f32>,
    pub chorus_amount: Option<f32>,
    pub chorus_rate: Option<f32>,
    pub smooth: Option<u32>,
    pub density: Option<f32>,
    pub stereo: Option<f32>,
    pub reflect: Option<f32>,
    pub diffuse: Option<f32>,
    pub lo_damping: Option<f32>,
    pub hi_damping: Option<f32>,
}
impl AutomatedValues {
    pub(super) fn check_inline(&self) {
        let Self {
            lo_cut,
            hi_cut,
            spin,
            high,
            low,
            chorus,
            freeze,
            flat,
            cut,
            decay,
            dry_wet,
            lo_g,
            hi_g,
            predelay,
            spin_amount,
            spin_rate,
            shape,
            high_alpha,
            high_ratio,
            low_alpha,
            low_ratio,
            diffusion,
            scale,
            size,
            chorus_amount,
            chorus_rate,
            smooth,
            density,
            stereo,
            reflect,
            diffuse,
            lo_damping,
            hi_damping,
        } = self;
        let _: &Option<u32> = smooth;
        let _: [&Option<f32>; 32] = [
            lo_cut,
            hi_cut,
            spin,
            high,
            low,
            chorus,
            freeze,
            flat,
            cut,
            decay,
            dry_wet,
            lo_g,
            hi_g,
            predelay,
            spin_amount,
            spin_rate,
            shape,
            high_alpha,
            high_ratio,
            low_alpha,
            low_ratio,
            diffusion,
            scale,
            size,
            chorus_amount,
            chorus_rate,
            density,
            stereo,
            reflect,
            diffuse,
            lo_damping,
            hi_damping,
        ];
    }
}
// Held authored values reuse their conversions. Missing components deliberately
// remain absent so mixed canonical filter ramps keep their existing law.
fn converted(
    present: bool,
    value: f32,
    old: f32,
    previous: Option<f32>,
    convert: impl FnOnce(f32) -> f32,
) -> Option<f32> {
    present.then(|| {
        if value == old {
            previous.unwrap_or_else(|| convert(value))
        } else {
            convert(value)
        }
    })
}
impl ReverbRuntime {
    pub(super) fn process_automation(
        &mut self,
        frames: &mut [StereoFrame],
        values: &dyn NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), DeviceContractError> {
        if !self.open {
            self.begin_block();
        }
        let mut resolved =
            self.speculative
                .automation_controls
                .resolve_block(&BINDINGS, values, frames.len())?;
        if !self.tail_controls_frozen && resolved.has_no_overrides() {
            // Use the canonical ramp and history path, including the first
            // block after an authored value disappears.
            self.process(frames, bypassed);
            return Ok(());
        }
        self.block_touched_controls = true;
        for (offset, frame) in frames.iter_mut().enumerate() {
            if let Some(next) = self.speculative.automation_controls.sample(
                &BINDINGS,
                &mut resolved,
                values,
                offset,
            )? {
                let settings = next.effective();
                let old = self.speculative.automation_controls.effective();
                // Installed presence distinguishes authored values from the
                // canonical ramp fallback without another producer query.
                self.speculative.automation_controls.install(next);
                let present = |index| self.speculative.automation_controls.has_value(index);
                let g = |hz: f32| {
                    (std::f32::consts::PI * hz.min(self.tank_rate * 0.45) / self.tank_rate).tan()
                };
                let output = AutomatedValues {
                    lo_cut: present(2).then_some(f32::from(settings.lo_cut)),
                    hi_cut: present(4).then_some(f32::from(settings.hi_cut)),
                    spin: present(7).then_some(f32::from(settings.spin)),
                    high: present(11).then_some(f32::from(settings.high)),
                    low: present(14).then_some(f32::from(settings.low)),
                    chorus: present(20).then_some(f32::from(settings.chorus)),
                    freeze: present(25).then_some(f32::from(settings.freeze)),
                    flat: present(26).then_some(f32::from(settings.flat)),
                    cut: present(27).then_some(f32::from(settings.cut)),
                    decay: present(0).then_some(settings.decay),
                    dry_wet: present(1).then_some(settings.dry_wet),
                    lo_g: converted(
                        present(3),
                        settings.lo_freq,
                        old.lo_freq,
                        self.speculative.automated_values.lo_g,
                        g,
                    ),
                    hi_g: converted(
                        present(5),
                        settings.hi_freq,
                        old.hi_freq,
                        self.speculative.automated_values.hi_g,
                        g,
                    ),
                    predelay: present(6).then_some(settings.predelay),
                    spin_amount: present(8).then_some(settings.spin_amount),
                    spin_rate: present(9).then_some(settings.spin_rate),
                    shape: present(10).then_some(settings.shape),
                    high_alpha: converted(
                        present(12),
                        settings.high_freq,
                        old.high_freq,
                        self.speculative.automated_values.high_alpha,
                        |v| alpha(v, self.tank_rate),
                    ),
                    high_ratio: present(13).then_some(settings.high_ratio),
                    low_alpha: converted(
                        present(15),
                        settings.low_freq,
                        old.low_freq,
                        self.speculative.automated_values.low_alpha,
                        |v| alpha(v, self.tank_rate),
                    ),
                    low_ratio: present(16).then_some(settings.low_ratio),
                    diffusion: present(17).then_some(settings.diffusion),
                    scale: present(18).then_some(settings.scale),
                    size: present(19).then_some(settings.size),
                    chorus_amount: present(21).then_some(settings.chorus_amount),
                    chorus_rate: present(22).then_some(settings.chorus_rate),
                    smooth: present(SMOOTH_INDEX).then_some(settings.smooth),
                    density: present(24).then_some(settings.density as f32),
                    stereo: present(28).then_some(settings.stereo),
                    reflect: converted(
                        present(29),
                        settings.reflect,
                        old.reflect,
                        self.speculative.automated_values.reflect,
                        db_to_linear,
                    ),
                    diffuse: converted(
                        present(30),
                        settings.diffuse,
                        old.diffuse,
                        self.speculative.automated_values.diffuse,
                        db_to_linear,
                    ),
                    lo_damping: converted(
                        present(31),
                        settings.lo_q,
                        old.lo_q,
                        self.speculative.automated_values.lo_damping,
                        |v| 1.0 / v,
                    ),
                    hi_damping: converted(
                        present(32),
                        settings.hi_q,
                        old.hi_q,
                        self.speculative.automated_values.hi_damping,
                        |v| 1.0 / v,
                    ),
                };
                let canonical_mode = self.settings.get(p::SMOOTH) as u32;
                let mode = output.smooth.unwrap_or(canonical_mode);
                if mode
                    != self
                        .speculative
                        .automated_values
                        .smooth
                        .unwrap_or(canonical_mode)
                {
                    self.speculative.retime_canonical_ramps(self.rate, mode);
                }
                self.speculative.silence_limit = silence_deadline_frames(
                    self.rate,
                    output.decay.unwrap_or(self.settings.get(p::DECAY)),
                );
                self.speculative.automated_values = output;
                self.speculative.automation_dirty = true;
            }
            let dry = *frame;
            self.frame_outputs(frame, self.speculative.automated_values);
            if bypassed {
                *frame = dry;
            }
        }
        Ok(())
    }
}
