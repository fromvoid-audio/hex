use super::*;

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
    pub(super) spin_phase: f32,
    pub(super) chorus_phase: f32,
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
            spin_phase,
            chorus_phase,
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
        inline(spin_phase);
        inline(chorus_phase);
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
        self.spin_phase = 0.0;
        self.chorus_phase = 0.0;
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
        self.spin_phase = other.spin_phase;
        self.chorus_phase = other.chorus_phase;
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
    pub(super) inputs: [RingPair; 2],
    pub(super) lines: [RingPair; 8],
    pub(super) allpasses: [[RingPair; 2]; 2],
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
            inputs,
            lines,
            allpasses,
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
                committed,
                scratch,
                committed_cursor,
                committed_filled,
                cursor,
                filled,
                dirty_start,
                dirty_len,
                cleared_in_block,
                post_clear_writes,
                post_clear_max,
            } = ring;
            inline(committed_cursor);
            inline(committed_filled);
            inline(cursor);
            inline(filled);
            inline(dirty_start);
            inline(dirty_len);
            inline(cleared_in_block);
            inline(post_clear_writes);
            inline(post_clear_max);
            *committed_heap_bytes.get_mut(index)? =
                committed.len().checked_mul(std::mem::size_of::<f32>())?;
            *scratch_heap_bytes.get_mut(index)? =
                scratch.len().checked_mul(std::mem::size_of::<f32>())?;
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
        self.primary.spin_phase = old.spin_phase;
        self.primary.chorus_phase = old.chorus_phase;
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
        let spin_sc = (spin_scale != 0.0).then(|| (std::f32::consts::TAU * s.spin_phase).sin_cos());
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
            let (si, co) = (std::f32::consts::TAU * s.chorus_phase).sin_cos();
            std::array::from_fn(|i| {
                let (tap_sin, tap_cos) = CHORUS_TAP_SIN_COS[i];
                let modulation = (si * tap_cos + co * tap_sin) * depth;
                self.lines[i].read::<MATURE>(tank.line_base[i] + modulation)
            })
        } else {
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
        let next_spin = s.spin_phase + tank.spin_step;
        s.spin_phase = if next_spin >= 1.0 {
            next_spin - 1.0
        } else {
            next_spin
        };
        let next_chorus = s.chorus_phase + tank.chorus_step;
        s.chorus_phase = if next_chorus >= 1.0 {
            next_chorus - 1.0
        } else {
            next_chorus
        };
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
        let spin_sc = (spin_scale != 0.0).then(|| (std::f32::consts::TAU * s.spin_phase).sin_cos());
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
        let chorus_sc = (depth != 0.0).then(|| (std::f32::consts::TAU * s.chorus_phase).sin_cos());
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
        s.spin_phase = (s.spin_phase + spin_rate / self.tank_rate).fract();
        s.chorus_phase = (s.chorus_phase + chorus_rate / self.tank_rate).fract();
    }
    pub(super) fn frame(&mut self, frame: &mut StereoFrame, dry_wet: Option<f32>) {
        self.frame_outputs(
            frame,
            AutomatedValues {
                dry_wet,
                ..AutomatedValues::default()
            },
        );
    }
    pub(super) fn frame_outputs(&mut self, frame: &mut StereoFrame, output: AutomatedValues) {
        if self.speculative.tank_ramp_remaining != 0 {
            self.block_touched_controls = true;
            for ramp in &mut self.speculative.parameters {
                ramp.advance();
            }
            for ramp in &mut self.speculative.coefficients {
                ramp.advance();
            }
            self.speculative.tank_ramp_remaining -= 1;
        }
        let input = frame.map(|v| {
            if v.is_finite() {
                v.clamp(-16.0, 16.0)
            } else {
                0.0
            }
        });
        let freeze = output
            .freeze
            .unwrap_or_else(|| self.speculative.v(p::FREEZE));
        let cut = output.cut.unwrap_or_else(|| self.speculative.v(p::CUT));
        if input != [0.0; 2] && freeze * cut < 1.0 {
            self.speculative.active = true;
            self.speculative.silent_frames = 0;
        } else if self.speculative.active && freeze == 0.0 {
            self.speculative.silent_frames += 1;
            if self.speculative.silent_frames >= self.speculative.silence_limit {
                self.clear_speculative();
            }
        }
        if self.speculative.active {
            for (sum, v) in self.speculative.sum.iter_mut().zip(input) {
                *sum += v;
            }
            self.speculative.phase += 1;
            if self.speculative.phase == self.factor {
                self.speculative.phase = 0;
                let averaged = self.speculative.sum.map(|v| v / self.factor as f32);
                if self.inputs[0].filled {
                    self.tank::<true>(averaged, output);
                } else {
                    self.tank::<false>(averaged, output);
                }
                self.speculative.sum = [0.0; 2];
            }
        }
        let fraction = (self.speculative.phase + 1) as f32 / self.factor as f32;
        let wet = output
            .dry_wet
            .unwrap_or_else(|| self.speculative.v(p::DRY_WET))
            * 0.01;
        for c in 0..2 {
            let room = self.speculative.previous[c]
                + fraction * (self.speculative.next[c] - self.speculative.previous[c]);
            frame[c] = ((1.0 - wet) * input[c] + wet * room).clamp(-16.0, 16.0);
        }
    }
    /// Block-hoisted settled mature tank path for `factor == 1`. Keeps scalar
    /// filter/FDN states and all 14 ring slices/cursors in local variables across
    /// 64-frame chunks, precomputing `spin_sc` and `chorus_sc` per chunk so the
    /// fused tank loop contains zero external `libm` calls (`__sincosf_stret`)
    /// and never spills caller-saved registers across samples, while vectorizing
    /// the 8-wide early-reflection and FDN delay/interpolation math.
    ///
    /// Bit-exact with per-sample `tank_settled`.
    #[inline(never)]
    fn process_settled_mature_block(
        &mut self,
        frames: &mut [StereoFrame],
        dry_gain: f32,
        wet: f32,
    ) {
        const CHUNK: usize = 64;

        #[inline(always)]
        #[allow(clippy::too_many_arguments)]
        fn read_8_modulated(
            buf: &[f32],
            cur: usize,
            in_max: f32,
            si: f32,
            co: f32,
            spin_scale: f32,
            predelay: f32,
            early_base: &[f32; 8],
            weights: &[f32; 8],
        ) -> f32 {
            let mut whole = [0_u32; 8];
            let mut frac = [0.0_f32; 8];
            for i in 0..8 {
                let spin = (si * SPIN_TAP_COS[i] + co * SPIN_TAP_SIN[i]) * spin_scale;
                let d = (predelay + (early_base[i] + spin).max(0.0) + 1.0).clamp(1.0, in_max);
                let wf = d.floor();
                whole[i] = wf as u32;
                frac[i] = d - wf;
            }
            let mut newer = [0.0_f32; 8];
            let mut older = [0.0_f32; 8];
            let len = buf.len();
            for i in 0..8 {
                let w = whole[i] as usize;
                let a = if cur >= w { cur - w } else { cur + len - w };
                if a > 0 {
                    let pair = &buf[a - 1..=a];
                    newer[i] = pair[1];
                    older[i] = pair[0];
                } else {
                    newer[i] = buf[0];
                    older[i] = buf[len - 1];
                }
            }
            let mut terms = [0.0_f32; 8];
            for i in 0..8 {
                terms[i] = (newer[i] + frac[i] * (older[i] - newer[i])) * weights[i];
            }
            ((((((terms[0] + terms[1]) + terms[2]) + terms[3]) + terms[4]) + terms[5]) + terms[6])
                + terms[7]
        }

        let tank = &self.settled_tank;
        let [high_filter, low_filter] = tank.filters;
        let excitation = tank.excitation;
        let lo_cut = tank.lo_cut;
        let hi_cut = tank.hi_cut;
        let predelay = tank.predelay;
        let late_delay_whole = tank.late_delay_whole;
        let late_delay_frac = tank.late_delay_frac;
        let spin_scale = tank.spin_scale;
        let spin_step = tank.spin_step;
        let early_base = tank.early_base;
        let early_weight_signed = tank.early_weight_signed;
        let chorus_depth = tank.chorus_depth;
        let chorus_step = tank.chorus_step;
        let line_base = tank.line_base;
        let rotations = tank.rotations;
        let lo_alpha = tank.lo_alpha;
        let one_minus_lo_alpha = tank.one_minus_lo_alpha;
        let hi_alpha = tank.hi_alpha;
        let one_minus_hi_alpha = tank.one_minus_hi_alpha;
        let fb_mid = tank.fb_mid;
        let fb_low_minus_mid = tank.fb_low_minus_mid;
        let fb_high_ratio = tank.fb_high_ratio;
        let fb_norm = tank.fb_norm;
        let allpass_a = tank.allpass_a;
        let allpass_whole = tank.allpass_whole;
        let allpass_frac = tank.allpass_frac;
        let reflect = tank.reflect;
        let diffuse_gain = tank.diffuse;
        let stereo_scale = tank.stereo;

        let s = &mut self.speculative;
        s.silent_frames = 0;
        let mut input_low = s.input_low;
        let mut input_high = s.input_high;
        let mut feedback_low = s.feedback_low;
        let mut feedback_high = s.feedback_high;
        let mut spin_phase = s.spin_phase;
        let mut chorus_phase = s.chorus_phase;
        let mut previous = s.previous;
        let mut next = s.next;

        let [in0, in1] = &mut self.inputs;
        let (mut in_cur0, mut in_cur1) = (in0.cursor, in1.cursor);
        let in_buf0 = &mut in0.scratch[..];
        let in_buf1 = &mut in1.scratch[..];
        let in_max0 = (in_buf0.len() - 2) as f32;
        let in_max1 = (in_buf1.len() - 2) as f32;

        let [l0, l1, l2, l3, l4, l5, l6, l7] = &mut self.lines;
        let mut line_cur = [
            l0.cursor, l1.cursor, l2.cursor, l3.cursor, l4.cursor, l5.cursor, l6.cursor, l7.cursor,
        ];
        let line_bufs: [&mut [f32]; 8] = [
            &mut l0.scratch[..],
            &mut l1.scratch[..],
            &mut l2.scratch[..],
            &mut l3.scratch[..],
            &mut l4.scratch[..],
            &mut l5.scratch[..],
            &mut l6.scratch[..],
            &mut l7.scratch[..],
        ];
        let line_max: [f32; 8] = std::array::from_fn(|i| (line_bufs[i].len() - 2) as f32);

        let [[ap00, ap01], [ap10, ap11]] = &mut self.allpasses;
        let (mut ap_cur00, mut ap_cur01, mut ap_cur10, mut ap_cur11) =
            (ap00.cursor, ap01.cursor, ap10.cursor, ap11.cursor);
        let ap_buf00 = &mut ap00.scratch[..];
        let ap_buf01 = &mut ap01.scratch[..];
        let ap_buf10 = &mut ap10.scratch[..];
        let ap_buf11 = &mut ap11.scratch[..];

        let has_spin = spin_scale != 0.0;
        let has_chorus = chorus_depth != 0.0;
        let static_early0: [(usize, f32); 8] = if has_spin {
            [(0, 0.0); 8]
        } else {
            std::array::from_fn(|i| {
                let d = (predelay + early_base[i].max(0.0) + 1.0).clamp(1.0, in_max0);
                let wf = d.floor();
                (wf as usize, d - wf)
            })
        };
        let static_early1: [(usize, f32); 8] = if has_spin {
            [(0, 0.0); 8]
        } else {
            std::array::from_fn(|i| {
                let d = (predelay + early_base[i].max(0.0) + 1.0).clamp(1.0, in_max1);
                let wf = d.floor();
                (wf as usize, d - wf)
            })
        };
        let static_line: [(usize, f32); 8] = if has_chorus {
            [(0, 0.0); 8]
        } else {
            std::array::from_fn(|i| {
                let d = line_base[i].clamp(1.0, line_max[i]);
                let wf = d.floor();
                (wf as usize, d - wf)
            })
        };

        let mut spin_sc = [(0.0_f32, 0.0_f32); CHUNK];
        let mut chorus_sc = [(0.0_f32, 0.0_f32); CHUNK];

        for chunk in frames.chunks_mut(CHUNK) {
            let n = chunk.len();
            if has_spin {
                for slot in &mut spin_sc[..n] {
                    *slot = (std::f32::consts::TAU * spin_phase).sin_cos();
                    let next_spin = spin_phase + spin_step;
                    spin_phase = if next_spin >= 1.0 {
                        next_spin - 1.0
                    } else {
                        next_spin
                    };
                }
            } else {
                for _ in 0..n {
                    let next_spin = spin_phase + spin_step;
                    spin_phase = if next_spin >= 1.0 {
                        next_spin - 1.0
                    } else {
                        next_spin
                    };
                }
            }
            if has_chorus {
                for slot in &mut chorus_sc[..n] {
                    *slot = (std::f32::consts::TAU * chorus_phase).sin_cos();
                    let next_chorus = chorus_phase + chorus_step;
                    chorus_phase = if next_chorus >= 1.0 {
                        next_chorus - 1.0
                    } else {
                        next_chorus
                    };
                }
            } else {
                for _ in 0..n {
                    let next_chorus = chorus_phase + chorus_step;
                    chorus_phase = if next_chorus >= 1.0 {
                        next_chorus - 1.0
                    } else {
                        next_chorus
                    };
                }
            }

            for (k, frame) in chunk.iter_mut().enumerate() {
                let input = [frame[0].clamp(-16.0, 16.0), frame[1].clamp(-16.0, 16.0)];

                // Channel 0 input filtering + early reflections
                let mut x0 = input[0] * excitation;
                let high0 = high_filter.apply(&mut input_low[0], x0, true);
                x0 += (high0 - x0) * lo_cut;
                let low0 = low_filter.apply(&mut input_high[0], x0, false);
                x0 += (low0 - x0) * hi_cut;
                ring::push_slice_mature(in_buf0, &mut in_cur0, x0);
                let mut late0 = ring::read_slice_mature_precomputed(
                    in_buf0,
                    in_cur0,
                    late_delay_whole,
                    late_delay_frac,
                );
                let early0 = if has_spin {
                    let (si, co) = spin_sc[k];
                    read_8_modulated(
                        in_buf0,
                        in_cur0,
                        in_max0,
                        si,
                        co,
                        spin_scale,
                        predelay,
                        &early_base,
                        &early_weight_signed,
                    )
                } else {
                    let mut sum = 0.0_f32;
                    for i in 0..8 {
                        let (w, f) = static_early0[i];
                        sum += ring::read_slice_mature_precomputed(in_buf0, in_cur0, w, f)
                            * early_weight_signed[i];
                    }
                    sum
                };
                late0 += early0 * 0.25;

                // Channel 1 input filtering + early reflections
                let mut x1 = input[1] * excitation;
                let high1 = high_filter.apply(&mut input_low[1], x1, true);
                x1 += (high1 - x1) * lo_cut;
                let low1 = low_filter.apply(&mut input_high[1], x1, false);
                x1 += (low1 - x1) * hi_cut;
                ring::push_slice_mature(in_buf1, &mut in_cur1, x1);
                let mut late1 = ring::read_slice_mature_precomputed(
                    in_buf1,
                    in_cur1,
                    late_delay_whole,
                    late_delay_frac,
                );
                let early1 = if has_spin {
                    let (si_raw, co_raw) = spin_sc[k];
                    read_8_modulated(
                        in_buf1,
                        in_cur1,
                        in_max1,
                        co_raw,
                        -si_raw,
                        spin_scale,
                        predelay,
                        &early_base,
                        &early_weight_signed,
                    )
                } else {
                    let mut sum = 0.0_f32;
                    for i in 0..8 {
                        let (w, f) = static_early1[i];
                        sum += ring::read_slice_mature_precomputed(in_buf1, in_cur1, w, f)
                            * early_weight_signed[i];
                    }
                    sum
                };
                late1 += early1 * 0.25;

                // 8 FDN delay line reads
                let delayed: [f32; 8] = if has_chorus {
                    let (si, co) = chorus_sc[k];
                    let mut whole = [0_u32; 8];
                    let mut frac = [0.0_f32; 8];
                    for i in 0..8 {
                        let modulation =
                            (si * CHORUS_TAP_COS[i] + co * CHORUS_TAP_SIN[i]) * chorus_depth;
                        let d = (line_base[i] + modulation).clamp(1.0, line_max[i]);
                        let wf = d.floor();
                        whole[i] = wf as u32;
                        frac[i] = d - wf;
                    }
                    let mut newer = [0.0_f32; 8];
                    let mut older = [0.0_f32; 8];
                    for i in 0..8 {
                        let buf = &line_bufs[i];
                        let len = buf.len();
                        let cur = line_cur[i];
                        let w = whole[i] as usize;
                        let a = if cur >= w { cur - w } else { cur + len - w };
                        if a > 0 {
                            let pair = &buf[a - 1..=a];
                            newer[i] = pair[1];
                            older[i] = pair[0];
                        } else {
                            newer[i] = buf[0];
                            older[i] = buf[len - 1];
                        }
                    }
                    std::array::from_fn(|i| newer[i] + frac[i] * (older[i] - newer[i]))
                } else {
                    std::array::from_fn(|i| {
                        let (w, f) = static_line[i];
                        ring::read_slice_mature_precomputed(line_bufs[i], line_cur[i], w, f)
                    })
                };

                let feedback = scatter(delayed, rotations);
                let exc = [
                    (late0 + late1) * 0.25,
                    (-late0 + late1) * 0.25,
                    (late0 - late1) * 0.25,
                    (-late0 - late1) * 0.25,
                ];
                let mut line_inputs = [0.0_f32; 8];
                for i in 0..8 {
                    let sample = feedback[i];
                    let low_state = clean(lo_alpha * feedback_low[i] + one_minus_lo_alpha * sample);
                    feedback_low[i] = low_state;
                    let low_shaped = sample * fb_mid[i] + low_state * fb_low_minus_mid[i];
                    let high_state =
                        clean(hi_alpha * feedback_high[i] + one_minus_hi_alpha * low_shaped);
                    feedback_high[i] = high_state;
                    let shaped =
                        (high_state + (low_shaped - high_state) * fb_high_ratio[i]) * fb_norm[i];
                    line_inputs[i] = shaped + exc[i & 3];
                }
                for i in 0..8 {
                    ring::push_slice_mature(line_bufs[i], &mut line_cur[i], line_inputs[i]);
                }

                previous = next;
                let mut diff0 =
                    (delayed[0] + delayed[1] - delayed[2] - delayed[3] + delayed[4] + delayed[5]
                        - delayed[6]
                        - delayed[7])
                        * 0.25;
                let old00 = ring::read_slice_mature_precomputed(
                    ap_buf00,
                    ap_cur00,
                    allpass_whole[0],
                    allpass_frac[0],
                );
                let out00 = old00 - allpass_a * diff0;
                ring::push_slice_mature(ap_buf00, &mut ap_cur00, diff0 + allpass_a * out00);
                diff0 = out00;
                let old01 = ring::read_slice_mature_precomputed(
                    ap_buf01,
                    ap_cur01,
                    allpass_whole[1],
                    allpass_frac[1],
                );
                let out01 = old01 - allpass_a * diff0;
                ring::push_slice_mature(ap_buf01, &mut ap_cur01, diff0 + allpass_a * out01);
                let ch0 = early0 * reflect + out01 * diffuse_gain;

                let mut diff1 = (delayed[0] + delayed[1] + delayed[2] + delayed[3]
                    - delayed[4]
                    - delayed[5]
                    - delayed[6]
                    - delayed[7])
                    * 0.25;
                let old10 = ring::read_slice_mature_precomputed(
                    ap_buf10,
                    ap_cur10,
                    allpass_whole[0],
                    allpass_frac[0],
                );
                let out10 = old10 - allpass_a * diff1;
                ring::push_slice_mature(ap_buf10, &mut ap_cur10, diff1 + allpass_a * out10);
                diff1 = out10;
                let old11 = ring::read_slice_mature_precomputed(
                    ap_buf11,
                    ap_cur11,
                    allpass_whole[1],
                    allpass_frac[1],
                );
                let out11 = old11 - allpass_a * diff1;
                ring::push_slice_mature(ap_buf11, &mut ap_cur11, diff1 + allpass_a * out11);
                let ch1 = early1 * reflect + out11 * diffuse_gain;

                let mid = (ch0 + ch1) * 0.5;
                let side = (ch0 - ch1) * 0.5 * stereo_scale * 0.01;
                next = [mid + side, mid - side];

                let room0 = previous[0] + (next[0] - previous[0]);
                let room1 = previous[1] + (next[1] - previous[1]);
                frame[0] = (dry_gain * input[0] + wet * room0).clamp(-16.0, 16.0);
                frame[1] = (dry_gain * input[1] + wet * room1).clamp(-16.0, 16.0);
            }
        }

        in0.cursor = in_cur0;
        in1.cursor = in_cur1;
        l0.cursor = line_cur[0];
        l1.cursor = line_cur[1];
        l2.cursor = line_cur[2];
        l3.cursor = line_cur[3];
        l4.cursor = line_cur[4];
        l5.cursor = line_cur[5];
        l6.cursor = line_cur[6];
        l7.cursor = line_cur[7];
        ap00.cursor = ap_cur00;
        ap01.cursor = ap_cur01;
        ap10.cursor = ap_cur10;
        ap11.cursor = ap_cur11;

        s.input_low = input_low;
        s.input_high = input_high;
        s.feedback_low = feedback_low;
        s.feedback_high = feedback_high;
        s.spin_phase = spin_phase;
        s.chorus_phase = chorus_phase;
        s.previous = previous;
        s.next = next;

        let count = frames.len();
        for ring in self.rings_mut() {
            ring.record_uncleared_writes(count);
        }
    }

    pub(super) fn process(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        if !self.open {
            self.begin_block();
        }
        if !frames.is_empty() && !self.tail_controls_frozen && self.speculative.automation_dirty {
            // This active render has no provider automation view. Discard
            // inherited delivery state without resetting the room; a later
            // tail must freeze canonical controls, and resumed identical
            // authored values must be sampled into a fresh cache.
            self.block_touched_controls = true;
            let canonical_mode = self.settings.get(p::SMOOTH) as u32;
            if self
                .speculative
                .automated_values
                .smooth
                .is_some_and(|mode| mode != canonical_mode)
            {
                self.speculative
                    .retime_canonical_ramps(self.rate, canonical_mode);
            }
            self.speculative.automation_controls.reset();
            self.speculative.automated_values = AutomatedValues::default();
            self.speculative.automation_dirty = false;
            self.speculative.silence_limit =
                silence_deadline_frames(self.rate, self.settings.get(p::DECAY));
        }
        if !self.tail_controls_frozen && self.speculative.tank_ramp_remaining == 0 {
            if !self.speculative.active
                && self.speculative.previous == [0.0; 2]
                && self.speculative.next == [0.0; 2]
                && frames
                    .iter()
                    .all(|frame| (frame[0].to_bits() | frame[1].to_bits()) == 0)
            {
                return;
            }
            let freeze = self.speculative.v(p::FREEZE);
            let cut = self.speculative.v(p::CUT);
            let wet = self.speculative.v(p::DRY_WET) * 0.01;
            let dry_gain = 1.0 - wet;
            let can_excite = freeze * cut < 1.0;
            let can_retire = freeze == 0.0;
            if self.factor == 1 {
                if !bypassed
                    && self.speculative.active
                    && self.inputs[0].filled
                    && can_excite
                    && frames
                        .iter()
                        .all(|f| f[0].is_finite() && f[1].is_finite() && *f != [0.0; 2])
                {
                    self.process_settled_mature_block(frames, dry_gain, wet);
                    return;
                }
                for frame in frames {
                    let dry = *frame;
                    let input = frame.map(|v| {
                        if v.is_finite() {
                            v.clamp(-16.0, 16.0)
                        } else {
                            0.0
                        }
                    });
                    if input != [0.0; 2] && can_excite {
                        self.speculative.active = true;
                        self.speculative.silent_frames = 0;
                    } else if self.speculative.active && can_retire {
                        self.speculative.silent_frames += 1;
                        if self.speculative.silent_frames >= self.speculative.silence_limit {
                            self.clear_speculative();
                        }
                    }
                    if self.speculative.active {
                        if self.inputs[0].filled {
                            self.tank_settled::<true, false>(input);
                        } else {
                            self.tank_settled::<false, false>(input);
                        }
                    }
                    if bypassed {
                        *frame = dry;
                    } else {
                        for c in 0..2 {
                            let room = self.speculative.previous[c]
                                + (self.speculative.next[c] - self.speculative.previous[c]);
                            frame[c] = (dry_gain * input[c] + wet * room).clamp(-16.0, 16.0);
                        }
                    }
                }
                return;
            }
            let factor_f32 = self.factor as f32;
            let inv_factor = if self.factor.is_power_of_two() {
                Some(1.0 / factor_f32)
            } else {
                None
            };
            if !bypassed
                && self.speculative.active
                && self.inputs[0].filled
                && can_excite
                && frames
                    .iter()
                    .all(|f| f[0].is_finite() && f[1].is_finite() && *f != [0.0; 2])
            {
                self.speculative.silent_frames = 0;
                let mut ticks = 0usize;
                for frame in frames.iter_mut() {
                    let input = [frame[0].clamp(-16.0, 16.0), frame[1].clamp(-16.0, 16.0)];
                    self.speculative.sum[0] += input[0];
                    self.speculative.sum[1] += input[1];
                    self.speculative.phase += 1;
                    if self.speculative.phase == self.factor {
                        self.speculative.phase = 0;
                        let averaged = match inv_factor {
                            Some(inv) => self.speculative.sum.map(|v| v * inv),
                            None => self.speculative.sum.map(|v| v / factor_f32),
                        };
                        self.tank_settled::<true, true>(averaged);
                        self.speculative.sum = [0.0; 2];
                        ticks += 1;
                    }
                    let fraction = match inv_factor {
                        Some(inv) => (self.speculative.phase + 1) as f32 * inv,
                        None => (self.speculative.phase + 1) as f32 / factor_f32,
                    };
                    for c in 0..2 {
                        let room = self.speculative.previous[c]
                            + fraction * (self.speculative.next[c] - self.speculative.previous[c]);
                        frame[c] = (dry_gain * input[c] + wet * room).clamp(-16.0, 16.0);
                    }
                }
                if ticks > 0 {
                    for ring in self.rings_mut() {
                        ring.record_uncleared_writes(ticks);
                    }
                }
                return;
            }
            for frame in frames {
                let dry = *frame;
                let input = frame.map(|v| {
                    if v.is_finite() {
                        v.clamp(-16.0, 16.0)
                    } else {
                        0.0
                    }
                });
                if input != [0.0; 2] && can_excite {
                    self.speculative.active = true;
                    self.speculative.silent_frames = 0;
                } else if self.speculative.active && can_retire {
                    self.speculative.silent_frames += 1;
                    if self.speculative.silent_frames >= self.speculative.silence_limit {
                        self.clear_speculative();
                    }
                }
                if self.speculative.active {
                    for (sum, v) in self.speculative.sum.iter_mut().zip(input) {
                        *sum += v;
                    }
                    self.speculative.phase += 1;
                    if self.speculative.phase == self.factor {
                        self.speculative.phase = 0;
                        let averaged = match inv_factor {
                            Some(inv) => self.speculative.sum.map(|v| v * inv),
                            None => self.speculative.sum.map(|v| v / factor_f32),
                        };
                        if self.inputs[0].filled {
                            self.tank_settled::<true, false>(averaged);
                        } else {
                            self.tank_settled::<false, false>(averaged);
                        }
                        self.speculative.sum = [0.0; 2];
                    }
                }
                if bypassed {
                    *frame = dry;
                } else {
                    let fraction = match inv_factor {
                        Some(inv) => (self.speculative.phase + 1) as f32 * inv,
                        None => (self.speculative.phase + 1) as f32 / factor_f32,
                    };
                    for c in 0..2 {
                        let room = self.speculative.previous[c]
                            + fraction * (self.speculative.next[c] - self.speculative.previous[c]);
                        frame[c] = (dry_gain * input[c] + wet * room).clamp(-16.0, 16.0);
                    }
                }
            }
            return;
        }
        for frame in frames {
            let dry = *frame;
            if self.tail_controls_frozen {
                self.frame_outputs(frame, self.speculative.automated_values);
            } else {
                self.frame(frame, None);
            }
            if bypassed {
                *frame = dry;
            }
        }
    }
}
pub(super) fn shaping_gains(low: f32, mid: f32, high: f32) -> FeedbackGains {
    let mid = mid.clamp(1e-8, 1.0);
    let envelope = mid.sqrt();
    let low = low.clamp(0.0, envelope);
    let high = high.clamp(0.0, envelope);
    let high_ratio = high / mid;
    let product = low.max(mid) * high_ratio.max(1.0);
    let normalizer = (mid.max(low).max(high) / product).min(1.0);
    (mid, low, high_ratio, normalizer)
}
pub(super) fn scatter_rotations(amount: f32, stages: f32) -> Rotations {
    std::array::from_fn(|stage| {
        let weight = (stages - stage as f32).clamp(0.0, 1.0);
        (weight != 0.0).then(|| (amount * weight * std::f32::consts::FRAC_PI_4).sin_cos())
    })
}
#[inline(always)]
pub(super) fn scatter(mut x: [f32; 8], rotations: Rotations) -> [f32; 8] {
    if let Some((sin, cos)) = rotations[0] {
        for base in [0, 2, 4, 6] {
            let a = x[base];
            let b = x[base + 1];
            x[base] = a * cos + b * sin;
            x[base + 1] = b * cos - a * sin;
        }
    }
    if let Some((sin, cos)) = rotations[1] {
        for (i, j) in [(0, 2), (1, 3), (4, 6), (5, 7)] {
            let a = x[i];
            let b = x[j];
            x[i] = a * cos + b * sin;
            x[j] = b * cos - a * sin;
        }
    }
    if let Some((sin, cos)) = rotations[2] {
        for i in 0..4 {
            let a = x[i];
            let b = x[i + 4];
            x[i] = a * cos + b * sin;
            x[i + 4] = b * cos - a * sin;
        }
    }
    x
}
impl OwnedProcessorRuntime for ReverbRuntime {
    fn fixed_storage_pair_bytes(&self) -> Option<usize> {
        self.control_storage_bytes()
    }
    fn begin_block(&mut self) {
        if self.open {
            self.rollback_block();
        }
        if self.primary.tank_ramp_remaining != 0 || self.primary.automation_dirty {
            self.speculative = self.primary;
            self.block_touched_controls = true;
        } else {
            self.speculative.copy_scalars_from(&self.primary);
            self.block_touched_controls = false;
        }
        for ring in self.rings_mut() {
            ring.begin_block();
        }
        self.open = true;
    }
    fn process_block(&mut self, frames: &mut [StereoFrame], _: &dyn DeviceResources) {
        self.process(frames, false);
    }
    fn process_bypassed_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        _: Option<&dyn NativeInstrumentClock>,
        _: &dyn DeviceResources,
    ) {
        self.process(frames, true);
    }
    fn commit_block(&mut self) {
        if !self.open {
            return;
        }
        for ring in self.rings_mut() {
            ring.commit();
        }
        if self.block_touched_controls {
            self.primary = self.speculative;
            self.block_touched_controls = false;
        } else {
            self.primary.copy_scalars_from(&self.speculative);
        }
        self.open = false;
    }
    fn rollback_block(&mut self) {
        if !self.open {
            return;
        }
        for ring in self.rings_mut() {
            ring.rollback();
        }
        if self.block_touched_controls {
            self.speculative = self.primary;
            self.block_touched_controls = false;
        } else {
            self.speculative.copy_scalars_from(&self.primary);
        }
        self.open = false;
    }
    fn begin_output_tail(&mut self) {
        self.tail_controls_frozen = true;
    }
    fn supports_parameter_automation(&self, parameter: ParameterId) -> bool {
        automation::supports(parameter)
            && (parameter != p::DECAY || self.primary.automation_controls.admitted(0))
            && (parameter != p::FREEZE
                || self
                    .primary
                    .automation_controls
                    .admitted(automation::FREEZE_INDEX))
            && (parameter != p::SMOOTH
                || self
                    .primary
                    .automation_controls
                    .admitted(automation::SMOOTH_INDEX))
    }
    fn process_block_with_automation(
        &mut self,
        frames: &mut [StereoFrame],
        _: Option<&dyn NativeInstrumentClock>,
        automation: &dyn NativeParameterAutomation,
        _: &dyn DeviceResources,
    ) -> Result<(), DeviceContractError> {
        self.process_automation(frames, automation, false)
    }
    fn process_bypassed_block_with_automation(
        &mut self,
        frames: &mut [StereoFrame],
        _: Option<&dyn NativeInstrumentClock>,
        automation: &dyn NativeParameterAutomation,
        _: &dyn DeviceResources,
    ) -> Result<(), DeviceContractError> {
        self.process_automation(frames, automation, true)
    }
    fn reset(&mut self) {
        if self.open {
            self.rollback_block();
        }
        self.tail_controls_frozen = false;
        for ring in self.rings_mut() {
            ring.reset();
        }
        self.primary.reset(self.rate, self.settings);
        self.speculative = self.primary;
        self.block_touched_controls = false;
        self.open = false;
    }
    fn committed_is_quiescent(&self) -> bool {
        !self.primary.active
    }
    fn speculative_is_quiescent(&self) -> bool {
        if self.open {
            !self.speculative.active
        } else {
            !self.primary.active
        }
    }
    fn can_inherit_from(&self, previous: &dyn OwnedProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|p| !self.open && !p.open && p.rate == self.rate)
    }
    fn can_retarget_parameters_from(&self, previous: &dyn OwnedProcessorRuntime) -> bool {
        self.can_inherit_from(previous)
    }
    fn inherit_from(&mut self, previous: &dyn OwnedProcessorRuntime) {
        if !self.can_inherit_from(previous) {
            return;
        }
        let Some(old) = previous.as_any().downcast_ref::<Self>() else {
            return;
        };
        for (to, from) in self
            .inputs
            .iter_mut()
            .chain(self.lines.iter_mut())
            .chain(self.allpasses.iter_mut().flatten())
            .zip(
                old.inputs
                    .iter()
                    .chain(old.lines.iter())
                    .chain(old.allpasses.iter().flatten()),
            )
        {
            to.copy_committed_from(from);
        }
        self.inherit_scalars(&old.primary, old.settings);
    }
    fn transfer_history_from(&mut self, previous: &mut dyn OwnedProcessorRuntime) {
        if !self.can_inherit_from(previous) {
            return;
        }
        let Some(old) = previous.as_any_mut().and_then(|v| v.downcast_mut::<Self>()) else {
            return;
        };
        for (to, from) in self
            .inputs
            .iter_mut()
            .chain(self.lines.iter_mut())
            .chain(self.allpasses.iter_mut().flatten())
            .zip(
                old.inputs
                    .iter_mut()
                    .chain(old.lines.iter_mut())
                    .chain(old.allpasses.iter_mut().flatten()),
            )
        {
            to.swap_committed_from(from);
        }
        let old_primary = old.primary;
        let old_settings = old.settings;
        self.inherit_scalars(&old_primary, old_settings);
        old.reset();
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn Any> {
        Some(self)
    }
}
