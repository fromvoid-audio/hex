//! Per-voice phase accumulators. Choose the anti-alias band after tuning
//! and pitch expression, separately for each oscillator and control span.
use super::super::{
    A_AMOUNT, A_COARSE, A_FINE, A_LEVEL, A_PAN, B_AMOUNT, B_COARSE, B_FINE, B_LEVEL, B_PAN,
    B_POSITION, SUB_LEVEL,
};
use super::super::{DETUNE, STACK_COUNT, Strand, UNISON, VOICE_MODE, WIDTH, stack};
use super::super::{FILTER_DEPTH, SCAN_DEPTH, filters::Pair};
use super::*;
use crate::wavetable::Warp;
use crate::wavetable::{WavetableInterpolation, instrument::bank::Tables};

impl ActiveVoice {
    // Preserve phase when a later automation span brings B or the sub into the mix.
    pub(super) fn advance_muted_phases(&mut self, frames: u64) {
        self.filters = Default::default();
        self.phase_b = self
            .phase_b
            .wrapping_add(self.effective_step.wrapping_mul(frames));
        self.sub_phase = self
            .sub_phase
            .wrapping_add((self.effective_step / 2).wrapping_mul(frames));
    }
}

struct Oscillator<'a> {
    smooth: bool,
    warp: Warp,
    tables: DirectTables<'a>,
    slice: TableSampleSlice,
    step: u64,
    gains: [f64; 2],
}

impl<'a> Oscillator<'a> {
    fn tuned_step(base: u64, coarse: f32, fine: f32) -> u64 {
        let semitones = f64::from(coarse) + f64::from(fine) * 0.01;
        if semitones == 0. {
            base
        } else {
            ((base as f64 * (semitones / 12.).exp2()).round() as u64).clamp(1, i64::MAX as u64)
        }
    }

    fn gains(level: f32, pan: f32) -> [f64; 2] {
        let level = f64::from(level);
        let pan = f64::from(pan);
        [level * (1. - pan.max(0.)), level * (1. + pan.min(0.))]
    }

    fn new(
        source: Tables<'a>,
        base: u64,
        position: f64,
        [level, pan, coarse, fine]: [f32; 4],
        bank: f32,
        warp: Warp,
        mode: f32,
    ) -> Self {
        let (size, count) = source.geometry();
        let step = Self::tuned_step(base, coarse, fine);
        let (a, b, morph) = table_indices(count, position);
        let slice = TableSampleSlice {
            base_a: source.offset(a),
            base_b: source.offset(b),
            morph,
            frame_size: size,
            mask: size - 1,
            phase_scale: size as f64 / TWO_POW_64,
        };
        Self {
            warp,
            smooth: matches!(source, Tables::Sample(..)) && mode == 1.,
            tables: DirectTables::from_pcm(source.pcm(step, bank as usize), slice),
            slice,
            step,
            gains: Self::gains(level, pan),
        }
    }
    fn tune(&mut self, source: Tables<'a>, bank: f32, base: u64, ratio: f64) {
        let step = ((base as f64 * ratio).round() as u64).clamp(1, i64::MAX as u64);
        if step != self.step {
            self.step = step;
            self.tables = DirectTables::from_pcm(source.pcm(step, bank as usize), self.slice);
        }
    }

    fn scan(&mut self, source: Tables<'a>, bank: f32, position: f64) {
        let (_, count) = source.geometry();
        let (a, b, morph) = table_indices(count, position);
        let (base_a, base_b) = (source.offset(a), source.offset(b));
        if self.slice.base_a != base_a || self.slice.base_b != base_b {
            self.slice.base_a = base_a;
            self.slice.base_b = base_b;
            self.tables = DirectTables::from_pcm(source.pcm(self.step, bank as usize), self.slice);
        }
        self.slice.morph = morph;
    }
    fn stacked(
        &mut self,
        source: Tables<'a>,
        bank: f32,
        phases: (&mut u64, &mut [u64; 7]),
        mode: WavetableInterpolation,
        strands: &[Strand],
    ) -> [f64; 2] {
        let (main, extra) = phases;
        if strands.len() == 1 {
            return self.next(main, mode);
        }
        let base = self.step;
        let mut sum = [0.; 2];
        for (strand, phase) in strands
            .iter()
            .zip(std::iter::once(main).chain(extra.iter_mut()))
        {
            self.tune(source, bank, base, strand.ratio);
            let sample = self.next(phase, mode);
            sum[0] += sample[0] * (1. - strand.pan);
            sum[1] += sample[1] * (1. + strand.pan);
        }
        self.tune(source, bank, base, 1.);
        sum.map(|v| v / strands.len() as f64)
    }
    fn next(&self, phase: &mut u64, mode: WavetableInterpolation) -> [f64; 2] {
        let cycle = *phase;
        *phase = phase.wrapping_add(self.step);
        if self.gains == [0.; 2] {
            return [0.; 2];
        }
        let scaled = self.warp.phase(cycle as f64 / TWO_POW_64) * self.slice.frame_size as f64;
        let floor = scaled.floor();
        let sample = self.tables.sample(
            self.slice,
            (floor as usize) & self.slice.mask,
            scaled - floor,
            mode,
            self.slice.morph != 0.,
            PrecomputedCubic::None,
        );
        // Taper the outer eighths of each window with a smoothstep.
        let sample = if self.smooth {
            let t = scaled / self.slice.frame_size as f64;
            let x = (8. * t.min(1. - t)).clamp(0., 1.);
            sample.map(|s| s * x * x * (3. - 2. * x))
        } else {
            sample
        };
        [
            self.warp.shape(sample[0]) * self.gains[0],
            self.warp.shape(sample[1]) * self.gains[1],
        ]
    }
}

pub(super) enum Gain<'a> {
    Held(Option<&'a NativeInstrumentOccurrenceGain>, usize),
    Stolen(u64, f64),
}

impl WavetableInstrumentRuntime {
    pub(super) fn render_mix(
        ctx: &VoiceChunkContext<'_>,
        source: Tables<'_>,
        voice: &mut ActiveVoice,
        gain: Gain<'_>,
        acc: &mut [[f64; 2]],
    ) -> bool {
        let p = ctx.prepared;
        let [
            a_level,
            a_pan,
            a_coarse,
            a_fine,
            b_position,
            b_level,
            b_pan,
            b_coarse,
            b_fine,
            _,
            a_bank,
            b_bank,
            a_warp,
            b_warp,
            a_amount,
            b_amount,
            ..,
        ] = p.mix.0;
        let timbre = 0.5 * f64::from(voice.timbre) / 127.;
        let mode_a = p.mix.setting(super::super::A_SOURCE);
        let mode_b = p.mix.setting(super::super::B_SOURCE);
        let source_a = source.input(mode_a);
        let source_b = source.input(mode_b);
        let mut a = Oscillator::new(
            source_a,
            voice.effective_step,
            (p.table_position + timbre).min(1.),
            [a_level, a_pan, a_coarse, a_fine],
            a_bank,
            Warp {
                mode: a_warp as u32,
                amount: f64::from(a_amount),
            },
            mode_a,
        );
        let mut b = Oscillator::new(
            source_b,
            voice.effective_step,
            (f64::from(b_position) + timbre).min(1.),
            [b_level, b_pan, b_coarse, b_fine],
            b_bank,
            Warp {
                mode: b_warp as u32,
                amount: f64::from(b_amount),
            },
            mode_b,
        );
        let [amp, scan, cutoff] = [0, 1, 2].map(|i| p.contour(i));
        let scan_depth = f64::from(p.mix.setting(SCAN_DEPTH));
        let filter_depth = f64::from(p.mix.setting(FILTER_DEPTH));
        let filters = Pair::new(p.output_sample_rate, &p.mix, 1.);
        let matrix = ctx.matrix;
        let mut steps = [a.step, b.step];
        let shared_mix = VoiceMix::new(p);
        let mono = p.mix.setting(VOICE_MODE) != 0.;
        let (lanes, count) = stack(
            p.mix.setting(UNISON) as u32,
            p.mix.setting(STACK_COUNT) as usize + 2,
            f64::from(p.mix.setting(DETUNE)),
            f64::from(p.mix.setting(WIDTH)),
        );
        let strands = &lanes[..count];
        let velocity = f64::from(voice.velocity) / 127.;
        let pressure = voice.pressure_gain();
        let scale_for = |gain| velocity * gain * ctx.midi_gain * pressure;
        let mut scale = scale_for(p.master_gain);
        for (i, dst) in acc.iter_mut().enumerate() {
            let mix = if let Some(controls) = ctx.voice_controls {
                let local = shared_mix.at(controls, voice, i);
                a.gains = Oscillator::gains(local.setting(A_LEVEL), local.setting(A_PAN));
                b.gains = Oscillator::gains(local.setting(B_LEVEL), local.setting(B_PAN));
                steps = [
                    Oscillator::tuned_step(
                        voice.effective_step,
                        local.setting(A_COARSE),
                        local.setting(A_FINE),
                    ),
                    Oscillator::tuned_step(
                        voice.effective_step,
                        local.setting(B_COARSE),
                        local.setting(B_FINE),
                    ),
                ];
                scale = scale_for(local.gain);
                local
            } else {
                shared_mix
            };
            let b_position = mix.setting(B_POSITION);
            let sub_level = mix.setting(SUB_LEVEL);
            let a_amount = mix.setting(A_AMOUNT);
            let b_amount = mix.setting(B_AMOUNT);
            let extra = match gain {
                Gain::Held(entry, start) => {
                    entry.map_or(1., |entry| entry.value_at_offset((start + i) as u64))
                }
                Gain::Stolen(start, frozen) => {
                    frozen
                        * (1. - voice.age.saturating_sub(start) as f64 / p.steal_fade_frames as f64)
                }
            };
            let amp_level = amp.level(voice.age, voice.gate_age, voice.release_start_env);
            let scan_level = scan.level(voice.age, voice.gate_age, voice.motion_release[0]);
            let filter_level = cutoff.level(voice.age, voice.gate_age, voice.motion_release[1]);
            let m = matrix.sample(ctx, voice, i, [amp_level, scan_level, filter_level]);
            let (audible, slide) = if mono {
                voice.lead.advance(p.output_sample_rate)
            } else {
                (1., 0.)
            };
            let level = scale * extra * amp_level * (1. + m.gain) * audible;
            let shift = scan_depth * scan_level;
            if ctx.voice_controls.is_some() || scan_depth != 0. || matrix.active() {
                a.scan(source_a, a_bank, mix.position + timbre + shift + m.scan_a);
                b.scan(
                    source_b,
                    b_bank,
                    f64::from(b_position) + timbre + shift + m.scan_b,
                );
            }
            let pitch = m.pitch + slide;
            let ratio = if pitch == 0. { 1. } else { pitch.exp2() };
            if ctx.voice_controls.is_some() || mono || matrix.active() {
                a.tune(source_a, a_bank, steps[0], ratio);
                b.tune(source_b, b_bank, steps[1], ratio);
                a.warp.amount = (f64::from(a_amount) + m.warp_a).clamp(0., 1.);
                b.warp.amount = (f64::from(b_amount) + m.warp_b).clamp(0., 1.);
            }
            let dynamic;
            let shift = (filter_depth * filter_level + m.cutoff).clamp(-1., 1.);
            let response = if shift != 0. {
                dynamic = Pair::new(p.output_sample_rate, &p.mix, (8. * shift).exp2() as f32);
                &dynamic
            } else {
                &filters
            };
            let sample_a = a.stacked(
                source_a,
                a_bank,
                (&mut voice.phase, &mut voice.stack_a),
                p.interpolation,
                strands,
            );
            let sample_b = b.stacked(
                source_b,
                b_bank,
                (&mut voice.phase_b, &mut voice.stack_b),
                p.interpolation,
                strands,
            );
            let sub = if sub_level > 0. {
                f64::from(sub_level)
                    * (voice.sub_phase as f64 * (std::f64::consts::TAU / TWO_POW_64)).sin()
            } else {
                0.
            };
            voice.sub_phase = voice.sub_phase.wrapping_add(if ratio == 1. {
                voice.effective_step / 2
            } else {
                (voice.effective_step as f64 * 0.5 * ratio) as u64
            });
            let pair = response.process(
                &mut voice.filters,
                sample_a.map(|s| s * (1. + m.level_a)),
                sample_b.map(|s| s * (1. + m.level_b)),
                sub,
            );
            let pan = [1. - m.pan.max(0.), 1. + m.pan.min(0.)];
            for channel in 0..2 {
                dst[channel] += pair[channel] * level * pan[channel];
            }
            voice.age = voice.age.saturating_add(1);
            if voice
                .gate_age
                .is_some_and(|gate| voice.age.saturating_sub(gate) >= p.release_frames)
                || matches!(gain,Gain::Stolen(start,_) if voice.age.saturating_sub(start)>=p.steal_fade_frames)
            {
                return false;
            }
        }
        true
    }
}
