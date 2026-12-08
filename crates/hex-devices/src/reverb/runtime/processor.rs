use super::*;

mod processing;
pub(super) use processing::{scatter, scatter_rotations, shaping_gains};

pub(super) type Ramp = hex_dsp::LinearRampF32;
/// Original exclusive requested allocations. This scalar observation is not a
/// custody receipt and never adopts arbitrary provider-owned storage.
#[derive(Clone, Copy)]
pub struct ReverbRuntimeStorage {
    pub inline_bytes: usize,
    pub committed_heap_bytes: [usize; RUNTIME_HEAP_ALLOCATIONS],
    pub scratch_heap_bytes: [usize; RUNTIME_HEAP_ALLOCATIONS],
}
pub const RUNTIME_HEAP_ALLOCATIONS: usize = 14;

/// Chunk-seeded `f64` quadrature oscillator shared between settled block chunks
/// (`settled.rs`) and per-frame rendering (`processor.rs`). Re-seeding on a
/// fixed sample cadence (`LFO_RESEED_INTERVAL`) keeps `sin^2 + cos^2 == 1` to
/// `< 1e-13` while preserving 0-ULP parity across scalar, settled, and
/// arbitrarily partitioned block runs.
const LFO_RESEED_INTERVAL: u8 = 64;

#[derive(Clone, Copy, Debug)]
pub(super) struct LfoQuadrature {
    phase: f32,
    sin: f64,
    cos: f64,
    step_sin: f64,
    step_cos: f64,
    cached_step: f32,
    remaining: u8,
}

impl LfoQuadrature {
    pub(super) const fn new() -> Self {
        Self {
            phase: 0.0,
            sin: 0.0,
            cos: 1.0,
            step_sin: 0.0,
            step_cos: 1.0,
            cached_step: f32::NAN,
            remaining: 0,
        }
    }

    #[cold]
    #[inline(never)]
    fn reseed(&mut self, step: f32) {
        let (s, c) = (std::f64::consts::TAU * f64::from(self.phase)).sin_cos();
        self.sin = s;
        self.cos = c;
        if self.cached_step.to_bits() != step.to_bits() {
            let (ds, dc) = (std::f64::consts::TAU * f64::from(step)).sin_cos();
            self.step_sin = ds;
            self.step_cos = dc;
            self.cached_step = step;
        }
        self.remaining = LFO_RESEED_INTERVAL;
    }

    #[inline(always)]
    pub(super) fn sample_and_step(&mut self, step: f32) -> (f32, f32) {
        if self.remaining == 0 || self.cached_step.to_bits() != step.to_bits() {
            self.reseed(step);
        }
        let out = (self.sin as f32, self.cos as f32);
        let next_sin = self.sin * self.step_cos + self.cos * self.step_sin;
        let next_cos = self.cos * self.step_cos - self.sin * self.step_sin;
        self.sin = next_sin;
        self.cos = next_cos;
        self.remaining -= 1;
        let next = self.phase + step;
        self.phase = if next >= 1.0 { next - 1.0 } else { next };
        out
    }

    #[inline(always)]
    pub(super) fn advance_phase_only(&mut self, step: f32) {
        let next = self.phase + step;
        self.phase = if next >= 1.0 { next - 1.0 } else { next };
        self.remaining = 0;
    }

    #[inline(always)]
    pub(super) fn advance_phase_only_n(&mut self, n: usize, step: f32) {
        let mut phase = self.phase;
        for _ in 0..n {
            let next = phase + step;
            phase = if next >= 1.0 { next - 1.0 } else { next };
        }
        self.phase = phase;
        self.remaining = 0;
    }

    #[inline(always)]
    pub(super) fn fill_chunk(
        &mut self,
        n: usize,
        step: f32,
        sin_out: &mut [f32],
        cos_out: &mut [f32],
    ) -> ((f32, f32), (f32, f32)) {
        let mut sin_bounds = (f32::INFINITY, f32::NEG_INFINITY);
        let mut cos_bounds = (f32::INFINITY, f32::NEG_INFINITY);
        let mut k = 0;
        while k < n {
            if self.remaining == 0 || self.cached_step.to_bits() != step.to_bits() {
                self.reseed(step);
            }
            let span = (n - k).min(usize::from(self.remaining));
            let mut s = self.sin;
            let mut c = self.cos;
            let ds = self.step_sin;
            let dc = self.step_cos;
            let mut phase = self.phase;
            for idx in k..(k + span) {
                let si = s as f32;
                let co = c as f32;
                sin_out[idx] = si;
                cos_out[idx] = co;
                sin_bounds.0 = sin_bounds.0.min(si);
                sin_bounds.1 = sin_bounds.1.max(si);
                cos_bounds.0 = cos_bounds.0.min(co);
                cos_bounds.1 = cos_bounds.1.max(co);
                let next_s = s * dc + c * ds;
                let next_c = c * dc - s * ds;
                s = next_s;
                c = next_c;
                let next_p = phase + step;
                phase = if next_p >= 1.0 { next_p - 1.0 } else { next_p };
            }
            self.sin = s;
            self.cos = c;
            self.phase = phase;
            self.remaining -= span as u8;
            k += span;
        }
        (sin_bounds, cos_bounds)
    }
}

#[derive(Clone, Copy)]
pub(super) struct ReverbState {
    pub(super) automation_controls: crate::parameter_binding::Controls<AutomatedSettings, 33>,
    pub(super) automated_values: AutomatedValues,
    pub(super) scatter_cache: ScatterCache,
    pub(super) feedback_cache: FeedbackCache,
    pub(super) parameters: [Ramp; PARAMETER_COUNT],
    pub(super) coefficients: [Ramp; COEFFICIENTS],
    pub(super) tank_ramp_remaining: u32,
    pub(super) automation_dirty: bool,
    pub(super) silence_limit: u64,
    pub(super) silent_frames: u64,
    pub(super) active: bool,
    pub(super) input_low: [StereoFrame; 2],
    pub(super) input_high: [StereoFrame; 2],
    pub(super) feedback_low: [f32; 8],
    pub(super) feedback_high: [f32; 8],
    pub(super) phase: u32,
    pub(super) sum: StereoFrame,
    pub(super) previous: StereoFrame,
    pub(super) next: StereoFrame,
    pub(super) spin_osc: LfoQuadrature,
    pub(super) chorus_osc: LfoQuadrature,
}
impl ReverbState {
    pub(super) fn check_inline(&self) {
        let Self {
            automation_controls,
            automated_values,
            scatter_cache,
            feedback_cache,
            parameters,
            coefficients,
            tank_ramp_remaining,
            automation_dirty,
            silence_limit,
            silent_frames,
            active,
            input_low,
            input_high,
            feedback_low,
            feedback_high,
            phase,
            sum,
            previous,
            next,
            spin_osc,
            chorus_osc,
        } = self;
        fn inline<T: Copy>(_: &T) {}
        automation_controls.check_inline(AutomatedSettings::check_inline);
        automated_values.check_inline();
        scatter_cache.check_inline();
        feedback_cache.check_inline();
        inline(parameters);
        inline(coefficients);
        inline(tank_ramp_remaining);
        inline(automation_dirty);
        inline(silence_limit);
        inline(silent_frames);
        inline(active);
        inline(input_low);
        inline(input_high);
        inline(feedback_low);
        inline(feedback_high);
        inline(phase);
        inline(sum);
        inline(previous);
        inline(next);
        inline(spin_osc);
        inline(chorus_osc);
    }
    pub(super) fn v(&self, id: hex_lattice_contract::ParameterId) -> f32 {
        self.parameters[(id.value() - 1) as usize].value()
    }
    pub(super) fn retime_canonical_ramps(&mut self, rate: u32, mode: u32) {
        if self.tank_ramp_remaining == 0 {
            return;
        }
        let frames = smoothing_frames(rate, mode);
        let mut remaining = 0;
        for ramp in self
            .parameters
            .iter_mut()
            .chain(self.coefficients.iter_mut())
        {
            if ramp.is_active() {
                ramp.retarget(ramp.target(), frames);
                remaining = frames;
            }
        }
        self.tank_ramp_remaining = remaining;
    }
    pub(super) fn clear_scalars(&mut self) {
        self.input_low = [[0.0; 2]; 2];
        self.input_high = [[0.0; 2]; 2];
        self.feedback_low = [0.0; 8];
        self.feedback_high = [0.0; 8];
        self.phase = 0;
        self.sum = [0.0; 2];
        self.previous = [0.0; 2];
        self.next = [0.0; 2];
        self.spin_osc = LfoQuadrature::new();
        self.chorus_osc = LfoQuadrature::new();
        self.silent_frames = 0;
        self.active = false;
    }
    #[inline]
    pub(super) fn copy_scalars_from(&mut self, other: &Self) {
        self.silent_frames = other.silent_frames;
        self.active = other.active;
        self.input_low = other.input_low;
        self.input_high = other.input_high;
        self.feedback_low = other.feedback_low;
        self.feedback_high = other.feedback_high;
        self.phase = other.phase;
        self.sum = other.sum;
        self.previous = other.previous;
        self.next = other.next;
        self.spin_osc = other.spin_osc;
        self.chorus_osc = other.chorus_osc;
    }
    pub(super) fn reset(&mut self, rate: u32, settings: Settings) {
        self.automation_controls.reset();
        self.automated_values = AutomatedValues::default();
        self.scatter_cache = ScatterCache::default();
        self.feedback_cache = FeedbackCache::default();
        self.automation_dirty = false;
        self.silence_limit = silence_deadline_frames(rate, settings.get(p::DECAY));
        self.clear_scalars();
        for v in &mut self.parameters {
            *v = Ramp::settled(v.target());
        }
        for v in &mut self.coefficients {
            *v = Ramp::settled(v.target());
        }
        self.tank_ramp_remaining = 0;
    }
}

pub struct ReverbRuntime {
    pub(super) rate: u32,
    pub(super) factor: u32,
    pub(super) tank_rate: f32,
    pub(super) settled_tank: TankDesign,
    pub(super) settings: Settings,
    pub(super) primary: ReverbState,
    pub(super) speculative: ReverbState,
    pub(super) tail_controls_frozen: bool,
    pub(super) block_touched_controls: bool,
    pub(super) open: bool,
    pub(super) direct_commit: bool,
    pub(super) inputs: [RingPair; 2],
    pub(super) lines: [RingPair; 8],
    pub(super) allpasses: [[RingPair; 2]; 2],
    pub(super) settled_scratch: settled::ReverbSettledScratch,
}
impl ReverbRuntime {
    /// Original exclusive runtime leaf, including every requested Box payload.
    /// A borrowed declaration never transfers native custody. The closed host
    /// constructor must establish origin before using this bounded observation.
    /// Exhaustive destructuring forces an owning-field audit when this changes.
    pub fn control_storage(&self) -> Option<ReverbRuntimeStorage> {
        let Self {
            rate,
            factor,
            tank_rate,
            settled_tank,
            settings,
            primary,
            speculative,
            tail_controls_frozen,
            block_touched_controls,
            open,
            direct_commit,
            inputs,
            lines,
            allpasses,
            settled_scratch,
        } = self;
        fn inline<T: Copy>(_: &T) {}
        inline(rate);
        inline(factor);
        inline(tank_rate);
        inline(settled_tank);
        inline(settings);
        primary.check_inline();
        speculative.check_inline();
        inline(tail_controls_frozen);
        inline(block_touched_controls);
        inline(open);
        inline(direct_commit);
        inline(settled_scratch);
        let mut committed_heap_bytes = [0; RUNTIME_HEAP_ALLOCATIONS];
        let mut scratch_heap_bytes = [0; RUNTIME_HEAP_ALLOCATIONS];
        let mut observed = 0;
        for (index, ring) in inputs
            .iter()
            .chain(lines.iter())
            .chain(allpasses.iter().flatten())
            .enumerate()
        {
            let RingPair {
                ring,
                committed_cursor,
                committed_filled,
                cursor,
                filled,
            } = ring;
            inline(committed_cursor);
            inline(committed_filled);
            inline(cursor);
            inline(filled);
            let [committed_bytes, scratch_bytes] = ring.storage_bytes()?;
            *committed_heap_bytes.get_mut(index)? = committed_bytes;
            *scratch_heap_bytes.get_mut(index)? = scratch_bytes;
            observed += 1;
        }
        if observed != RUNTIME_HEAP_ALLOCATIONS {
            return None;
        }
        Some(ReverbRuntimeStorage {
            inline_bytes: std::mem::size_of::<Self>(),
            committed_heap_bytes,
            scratch_heap_bytes,
        })
    }
    pub fn control_storage_bytes(&self) -> Option<usize> {
        let storage = self.control_storage()?;
        let committed = storage
            .committed_heap_bytes
            .into_iter()
            .try_fold(storage.inline_bytes, usize::checked_add)?;
        storage
            .scratch_heap_bytes
            .into_iter()
            .try_fold(committed, usize::checked_add)
    }
    pub(super) fn rings_mut(&mut self) -> impl Iterator<Item = &mut RingPair> {
        self.inputs
            .iter_mut()
            .chain(self.lines.iter_mut())
            .chain(self.allpasses.iter_mut().flatten())
    }
    pub(super) fn inherit_scalars(&mut self, old: &ReverbState, old_settings: Settings) {
        self.tail_controls_frozen = false;
        self.primary
            .automation_controls
            .inherit(&old.automation_controls);
        self.primary.automated_values = old.automated_values;
        self.primary.scatter_cache = old.scatter_cache;
        self.primary.feedback_cache = old.feedback_cache;
        self.primary.automation_dirty = old.automation_dirty;
        if self.primary.automation_controls.admitted(0) {
            self.primary.silence_limit = silence_deadline_frames(
                self.rate,
                self.primary
                    .automated_values
                    .decay
                    .unwrap_or(self.settings.get(p::DECAY)),
            );
        }
        let canonical_mode = self.settings.get(p::SMOOTH) as u32;
        let mode = if self
            .primary
            .automation_controls
            .admitted(automation::SMOOTH_INDEX)
        {
            old.automated_values.smooth.unwrap_or(canonical_mode)
        } else {
            canonical_mode
        };
        let frames = smoothing_frames(self.rate, mode);
        let mut ramp_remaining = 0;
        for (v, p) in self.primary.parameters.iter_mut().zip(old.parameters) {
            v.inherit(p, frames);
            ramp_remaining = ramp_remaining.max(v.remaining());
        }
        for (v, p) in self.primary.coefficients.iter_mut().zip(old.coefficients) {
            v.inherit(p, frames);
            ramp_remaining = ramp_remaining.max(v.remaining());
        }
        self.primary.tank_ramp_remaining = ramp_remaining;
        self.primary.input_low = old.input_low;
        self.primary.input_high = old.input_high;
        self.primary.feedback_low = old.feedback_low;
        self.primary.feedback_high = old.feedback_high;
        self.primary.phase = old.phase;
        self.primary.sum = old.sum;
        self.primary.previous = old.previous;
        self.primary.next = old.next;
        self.primary.spin_osc = old.spin_osc;
        self.primary.chorus_osc = old.chorus_osc;
        self.primary.active = old.active;
        self.primary.silent_frames = if self.settings.get(p::DECAY) != old_settings.get(p::DECAY)
            || self.settings.on(p::FREEZE) != old_settings.on(p::FREEZE)
        {
            0
        } else {
            old.silent_frames
        };
        self.speculative = self.primary;
        self.block_touched_controls = false;
        self.open = false;
    }
    pub(super) fn clear_speculative(&mut self) {
        for ring in self.rings_mut() {
            ring.clear();
        }
        self.speculative.clear_scalars();
    }
    /// Specialized tank tick for settled canonical parameters without automation
    /// overrides. Uses precomputed `TankDesign` geometry, pre-clamped static
    /// delays, and an 8-wide feedback shelf pass; bit-identical to `tank`.
    /// When `DEFER_DIRTY` is true (requires `MATURE = true`), skips per-sample
    /// ring dirty-length accounting so the block loop updates it once per block.
    #[inline]
    pub(super) fn tank_settled<const MATURE: bool, const DEFER_DIRTY: bool>(
        &mut self,
        input: StereoFrame,
    ) {
        let tank = &self.settled_tank;
        let s = &mut self.speculative;
        let [high_filter, low_filter] = tank.filters;
        let mut late_input = [0.0_f32; 2];
        let mut early = [0.0_f32; 2];
        let spin_scale = tank.spin_scale;
        let spin_sc = if spin_scale != 0.0 {
            Some(s.spin_osc.sample_and_step(tank.spin_step))
        } else {
            s.spin_osc.advance_phase_only(tank.spin_step);
            None
        };
        let predelay = tank.predelay;
        for c in 0..2 {
            let mut x = input[c] * tank.excitation;
            let high = high_filter.apply(&mut s.input_low[c], x, true);
            x += (high - x) * tank.lo_cut;
            let low = low_filter.apply(&mut s.input_high[c], x, false);
            x += (low - x) * tank.hi_cut;
            if DEFER_DIRTY {
                self.inputs[c].push_mature_uncleared(x);
            } else {
                self.inputs[c].push(x);
            }
            late_input[c] = self.inputs[c]
                .read_precomputed::<MATURE>(tank.late_delay_whole, tank.late_delay_frac);
            let mut early_sum = 0.0_f32;
            if let Some((si_raw, co_raw)) = spin_sc {
                let (si, co) = if c == 0 {
                    (si_raw, co_raw)
                } else {
                    (co_raw, -si_raw)
                };
                for (i, &(tap_sin, tap_cos)) in SPIN_TAP_SIN_COS.iter().enumerate() {
                    let spin = (si * tap_cos + co * tap_sin) * spin_scale;
                    let delay = predelay + (tank.early_base[i] + spin).max(0.0) + 1.0;
                    early_sum += self.inputs[c].read::<MATURE>(delay) * tank.early_weight_signed[i];
                }
            } else {
                for i in 0..8 {
                    let delay = predelay + tank.early_base[i].max(0.0) + 1.0;
                    early_sum += self.inputs[c].read::<MATURE>(delay) * tank.early_weight_signed[i];
                }
            }
            early[c] = early_sum;
            late_input[c] += early_sum * 0.25;
        }
        let depth = tank.chorus_depth;
        let delayed: [f32; 8] = if depth != 0.0 {
            let (si, co) = s.chorus_osc.sample_and_step(tank.chorus_step);
            std::array::from_fn(|i| {
                let (tap_sin, tap_cos) = CHORUS_TAP_SIN_COS[i];
                let modulation = (si * tap_cos + co * tap_sin) * depth;
                self.lines[i].read::<MATURE>(tank.line_base[i] + modulation)
            })
        } else {
            s.chorus_osc.advance_phase_only(tank.chorus_step);
            std::array::from_fn(|i| self.lines[i].read::<MATURE>(tank.line_base[i]))
        };
        let feedback = scatter(delayed, tank.rotations);
        let exc = [
            (late_input[0] + late_input[1]) * 0.25,
            (-late_input[0] + late_input[1]) * 0.25,
            (late_input[0] - late_input[1]) * 0.25,
            (-late_input[0] - late_input[1]) * 0.25,
        ];
        let mut line_inputs = [0.0_f32; 8];
        for i in 0..8 {
            let sample = feedback[i];
            let low_state =
                clean(tank.lo_alpha * s.feedback_low[i] + tank.one_minus_lo_alpha * sample);
            s.feedback_low[i] = low_state;
            let low_shaped = sample * tank.fb_mid[i] + low_state * tank.fb_low_minus_mid[i];
            let high_state =
                clean(tank.hi_alpha * s.feedback_high[i] + tank.one_minus_hi_alpha * low_shaped);
            s.feedback_high[i] = high_state;
            let shaped =
                (high_state + (low_shaped - high_state) * tank.fb_high_ratio[i]) * tank.fb_norm[i];
            line_inputs[i] = shaped + exc[i & 3];
        }
        for (line, sample) in self.lines.iter_mut().zip(line_inputs) {
            if DEFER_DIRTY {
                line.push_mature_uncleared(sample);
            } else {
                line.push(sample);
            }
        }
        s.previous = s.next;
        let a = tank.allpass_a;
        let diffuse_l =
            (delayed[0] + delayed[1] - delayed[2] - delayed[3] + delayed[4] + delayed[5]
                - delayed[6]
                - delayed[7])
                * 0.25;
        let diffuse_r = (delayed[0] + delayed[1] + delayed[2] + delayed[3]
            - delayed[4]
            - delayed[5]
            - delayed[6]
            - delayed[7])
            * 0.25;
        let mut diffuse_ch = [diffuse_l, diffuse_r];
        for c in 0..2 {
            let mut diffuse = diffuse_ch[c];
            for i in 0..2 {
                let old = self.allpasses[c][i]
                    .read_precomputed::<MATURE>(tank.allpass_whole[i], tank.allpass_frac[i]);
                let out = old - a * diffuse;
                if DEFER_DIRTY {
                    self.allpasses[c][i].push_mature_uncleared(diffuse + a * out);
                } else {
                    self.allpasses[c][i].push(diffuse + a * out);
                }
                diffuse = out;
            }
            diffuse_ch[c] = early[c] * tank.reflect + diffuse * tank.diffuse;
        }
        let mid = (diffuse_ch[0] + diffuse_ch[1]) * 0.5;
        let side = (diffuse_ch[0] - diffuse_ch[1]) * 0.5 * tank.stereo * 0.01;
        s.next = [mid + side, mid - side];
    }
    pub(super) fn tank<const MATURE: bool>(&mut self, input: StereoFrame, output: AutomatedValues) {
        let s = &mut self.speculative;
        let freeze = output.freeze.unwrap_or_else(|| s.v(p::FREEZE));
        let flat = output.flat.unwrap_or_else(|| s.v(p::FLAT));
        let cut = output.cut.unwrap_or_else(|| s.v(p::CUT));
        let predelay = output.predelay.unwrap_or_else(|| s.v(p::PREDELAY));
        let spin_amount = output.spin_amount.unwrap_or_else(|| s.v(p::SPIN_AMOUNT));
        let spin_rate = output.spin_rate.unwrap_or_else(|| s.v(p::SPIN_RATE));
        let shape = output.shape.unwrap_or_else(|| s.v(p::SHAPE));
        let scale = output.scale.unwrap_or_else(|| s.v(p::SCALE));
        let chorus_amount = output
            .chorus_amount
            .unwrap_or_else(|| s.v(p::CHORUS_AMOUNT));
        let chorus_rate = output.chorus_rate.unwrap_or_else(|| s.v(p::CHORUS_RATE));
        let diffusion = output.diffusion.unwrap_or_else(|| s.v(p::DIFFUSION));
        let density = output.density.unwrap_or_else(|| s.v(p::DENSITY));
        let size = (output.size.unwrap_or_else(|| s.v(p::SIZE)) / 100.0).sqrt();
        let predelay = predelay * 0.001 * self.tank_rate;
        let excitation = 1.0 - freeze * cut;
        let settled = s.tank_ramp_remaining == 0;
        let [high_filter, low_filter] = if settled {
            self.settled_tank.filters
        } else {
            [
                InputFilter::new(s.coefficients[24].value(), s.coefficients[30].value()),
                InputFilter::new(s.coefficients[25].value(), s.coefficients[31].value()),
            ]
        };
        let high_filter = if output.lo_g.is_some() || output.lo_damping.is_some() {
            InputFilter::new(
                output.lo_g.unwrap_or(s.coefficients[24].value()),
                output.lo_damping.unwrap_or(s.coefficients[30].value()),
            )
        } else {
            high_filter
        };
        let low_filter = if output.hi_g.is_some() || output.hi_damping.is_some() {
            InputFilter::new(
                output.hi_g.unwrap_or(s.coefficients[25].value()),
                output.hi_damping.unwrap_or(s.coefficients[31].value()),
            )
        } else {
            low_filter
        };
        let lo_alpha = output.low_alpha.unwrap_or(s.coefficients[26].value());
        let hi_alpha = output.high_alpha.unwrap_or(s.coefficients[27].value());
        let mut late_input = [0.0; 2];
        let mut early = [0.0; 2];
        let spin_scale =
            output.spin.unwrap_or_else(|| s.v(p::SPIN)) * spin_amount * 0.000025 * self.tank_rate;
        let spin_step = spin_rate / self.tank_rate;
        let spin_sc = if spin_scale != 0.0 {
            Some(s.spin_osc.sample_and_step(spin_step))
        } else {
            s.spin_osc.advance_phase_only(spin_step);
            None
        };
        let tap_scale = size * (0.75 + 0.5 * shape) * self.tank_rate;
        let lo_cut = output.lo_cut.unwrap_or_else(|| s.v(p::LO_CUT));
        let hi_cut = output.hi_cut.unwrap_or_else(|| s.v(p::HI_CUT));
        for c in 0..2 {
            let mut x = input[c] * excitation;
            let high = high_filter.apply(&mut s.input_low[c], x, true);
            x += (high - x) * lo_cut;
            let low = low_filter.apply(&mut s.input_high[c], x, false);
            x += (low - x) * hi_cut;
            self.inputs[c].push(x);
            late_input[c] = self.inputs[c].read::<MATURE>(predelay + 1.0);
            // Channel 1 adds +0.25 turns (+pi/2): sin(a + pi/2 + b) = cos(a)cos(b) - sin(a)sin(b).
            let spin_channel = spin_sc.map(|(si, co)| if c == 0 { (si, co) } else { (co, -si) });
            for (i, seconds) in TAPS.into_iter().enumerate() {
                let spin = if let Some((si, co)) = spin_channel {
                    let (tap_sin, tap_cos) = SPIN_TAP_SIN_COS[i];
                    (si * tap_cos + co * tap_sin) * spin_scale
                } else {
                    0.0
                };
                let delay = predelay + (seconds * tap_scale + spin).max(0.0) + 1.0;
                let weight = (1.0 - shape + shape * (i as f32 / 7.0)) * 0.125;
                early[c] += self.inputs[c].read::<MATURE>(delay)
                    * weight
                    * if i % 3 == 2 { -1.0 } else { 1.0 };
            }
            late_input[c] += early[c] * 0.25;
        }
        let depth = output.chorus.unwrap_or_else(|| s.v(p::CHORUS))
            * chorus_amount
            * 0.001
            * self.tank_rate
            * (1.0 - freeze);
        let chorus_step = chorus_rate / self.tank_rate;
        let chorus_sc = if depth != 0.0 {
            Some(s.chorus_osc.sample_and_step(chorus_step))
        } else {
            s.chorus_osc.advance_phase_only(chorus_step);
            None
        };
        let delayed = std::array::from_fn(|i| {
            let modulation = if let Some((si, co)) = chorus_sc {
                let (tap_sin, tap_cos) = CHORUS_TAP_SIN_COS[i];
                (si * tap_cos + co * tap_sin) * depth
            } else {
                0.0
            };
            let base = TIMES[i] * size * self.tank_rate;
            let delay = base + freeze * (base.round() - base);
            self.lines[i].read::<MATURE>(delay + modulation)
        });
        let rotations = if output.diffusion.is_some() || output.density.is_some() {
            s.scatter_cache.resolve(diffusion, density)
        } else if settled {
            self.settled_tank.rotations
        } else {
            scatter_rotations(s.v(p::DIFFUSION) * 0.01, s.v(p::DENSITY) + 1.0)
        };
        let feedback = scatter(delayed, rotations);
        let authored_feedback = if output.decay.is_some()
            || output.size.is_some()
            || output.high_ratio.is_some()
            || output.low_ratio.is_some()
            || output.high.is_some()
            || output.low.is_some()
            || output.freeze.is_some()
            || output.flat.is_some()
        {
            let feedback_parameters = [
                output.decay.unwrap_or_else(|| s.v(p::DECAY)),
                size,
                output.high_ratio.unwrap_or_else(|| s.v(p::HIGH_RATIO)),
                output.low_ratio.unwrap_or_else(|| s.v(p::LOW_RATIO)),
                freeze,
                flat,
                output.low.unwrap_or_else(|| s.v(p::LOW)),
                output.high.unwrap_or_else(|| s.v(p::HIGH)),
            ];
            Some(*s.feedback_cache.resolve(feedback_parameters))
        } else {
            None
        };
        for (i, sample) in feedback.into_iter().enumerate() {
            s.feedback_low[i] = clean(lo_alpha * s.feedback_low[i] + (1.0 - lo_alpha) * sample);
            // Cascaded shelves have a conservative product-gain bound. Keep
            // even crossed cutoffs and in-flight mode/ratio edits passive;
            // ordinary feedback stays below unity, flat freeze reaches unity.
            let (mid, low, high_ratio, normalizer) = if let Some(gains) = authored_feedback {
                gains[i]
            } else if settled {
                self.settled_tank.feedback[i]
            } else {
                shaping_gains(
                    s.coefficients[i * 3].value(),
                    s.coefficients[i * 3 + 1].value(),
                    s.coefficients[i * 3 + 2].value(),
                )
            };
            let low_shaped = sample * mid + s.feedback_low[i] * (low - mid);
            s.feedback_high[i] =
                clean(hi_alpha * s.feedback_high[i] + (1.0 - hi_alpha) * low_shaped);
            let shaped =
                (s.feedback_high[i] + (low_shaped - s.feedback_high[i]) * high_ratio) * normalizer;
            let excitation = (late_input[0] * if i & 1 == 0 { 1.0 } else { -1.0 }
                + late_input[1] * if i & 2 == 0 { 1.0 } else { -1.0 })
                * 0.25;
            self.lines[i].push(shaped + excitation);
        }
        s.previous = s.next;
        for (c, reflection) in early.into_iter().enumerate() {
            let mut diffuse = delayed
                .iter()
                .enumerate()
                .map(|(i, v)| v * if (i >> (c + 1)) & 1 == 0 { 0.25 } else { -0.25 })
                .sum::<f32>();
            for (i, seconds) in [0.005, 0.0017].into_iter().enumerate() {
                let a = diffusion * 0.006;
                let old = self.allpasses[c][i]
                    .read::<MATURE>(seconds * (0.5 + 1.5 * scale * 0.01) * self.tank_rate);
                let out = old - a * diffuse;
                self.allpasses[c][i].push(diffuse + a * out);
                diffuse = out;
            }
            s.next[c] = reflection * output.reflect.unwrap_or(s.coefficients[28].value())
                + diffuse * output.diffuse.unwrap_or(s.coefficients[29].value());
        }
        let mid = (s.next[0] + s.next[1]) * 0.5;
        let side =
            (s.next[0] - s.next[1]) * 0.5 * output.stereo.unwrap_or_else(|| s.v(p::STEREO)) * 0.01;
        s.next = [mid + side, mid - side];
    }
}
