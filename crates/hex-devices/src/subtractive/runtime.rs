//! Bounded 64-voice real-time subtractive synthesizer runtime, smoothers, and envelopes.

use super::*;

mod render;

#[derive(Clone, Copy, Default)]
pub(super) struct Voice {
    pub(super) id: u64,
    pub(super) pitch: u8,
    pub(super) age: u64,
    pub(super) gate: Option<u64>,
    pub(super) release_ceiling: u64,
    pub(super) release_start_amp: f64,
    pub(super) vel_norm: f64,
    pub(super) phases: [u64; 2],
    pub(super) steps: [u64; 2],
    pub(super) caps: [u8; 2],
    pub(super) pitch_offset_cents: i16,
    pub(super) timbre: u8,
    pub(super) pressure: u8,
    pub(super) filter: [SvfSection; 2],
}

impl Voice {
    #[inline]
    pub(super) fn has_expression(&self) -> bool {
        self.timbre != 0 || self.pressure != 0
    }

    #[inline]
    pub(super) fn filter_coeffs(
        &self,
        sample_rate: u32,
        base_cutoff_hz: f64,
        resonance_pct: f64,
        base_fc: FilterCoeffs,
    ) -> FilterCoeffs {
        if self.timbre == 0 {
            return base_fc;
        }
        let semitones = 36.0 * (f64::from(self.timbre) / 127.0);
        let cutoff = (base_cutoff_hz * 2.0_f64.powf(semitones / 12.0)).clamp(20.0, 20_000.0);
        FilterCoeffs::compute(sample_rate, cutoff, resonance_pct)
    }

    #[inline]
    pub(super) fn pressure_gain(&self) -> f64 {
        if self.pressure == 0 {
            1.0
        } else {
            1.0 + 0.5 * (f64::from(self.pressure) / 127.0)
        }
    }
    pub(super) fn advance_metadata(&mut self, frames: u64) {
        if self.id == 0 {
            return;
        }
        self.age = self.age.saturating_add(frames);
        if self
            .gate
            .is_some_and(|gate| self.age.saturating_sub(gate) >= self.release_ceiling)
        {
            *self = Self::default();
        }
    }

    pub(super) fn retarget_steps(&mut self, base: KeyPitch, channel_pitch_bend: i16) {
        let (steps, caps) =
            bent_steps_and_caps(base.steps, self.pitch_offset_cents, channel_pitch_bend);
        self.steps = steps;
        self.caps = caps;
    }
}

#[derive(Clone, Copy)]
pub(super) struct SmoothParam {
    pub(super) current: f64,
    pub(super) target: f64,
    pub(super) remaining: u32,
}

impl SmoothParam {
    pub(super) const fn settled(value: f64) -> Self {
        Self {
            current: value,
            target: value,
            remaining: 0,
        }
    }

    pub(super) fn retarget(&mut self, target: f64, frames: u32) {
        if (self.current - target).abs() <= f64::EPSILON {
            self.current = target;
            self.target = target;
            self.remaining = 0;
        } else {
            self.target = target;
            self.remaining = frames.max(1);
        }
    }

    #[inline]
    pub(super) fn step(&mut self) -> f64 {
        if self.remaining != 0 {
            self.current += (self.target - self.current) / f64::from(self.remaining);
            self.remaining -= 1;
            if self.remaining == 0 {
                self.current = self.target;
            }
        }
        self.current
    }
}

pub(super) struct Runtime {
    pub(super) config: Config,
    pub(super) voices: [Voice; VOICES],
    pub(super) channel_pitch_bend: i16,
    pub(super) levels: [SmoothParam; 2],
    pub(super) cutoff_hz: SmoothParam,
    pub(super) resonance_pct: SmoothParam,
    pub(super) active_filter: FilterCoeffs,
    pub(super) active_waves: [Waveform; 2],
    pub(super) active_semitones: [f32; 2],
    pub(super) active_detune: [f32; 2],
    pub(super) active_envelope: PreparedAdsr,
    pub(super) last_targets: [ParameterValue; FIELD_COUNT],
}

static SILENT_TABLE: [f32; operator_waveform::TABLE_LEN] = [0.0; operator_waveform::TABLE_LEN];

#[inline]
fn resolve_osc_table(
    config: &Config,
    osc_index: usize,
    step: u64,
    cap: u8,
) -> &'static [f32; operator_waveform::TABLE_LEN] {
    if step == 0 {
        return &SILENT_TABLE;
    }
    match config.waves[osc_index] {
        Waveform::Sine => config.sine.samples(),
        wave => config
            .bank
            .table_slice(wave.operator_waveform(), cap)
            .unwrap_or(&SILENT_TABLE),
    }
}

#[inline(always)]
fn sample_table(table: &[f32; operator_waveform::TABLE_LEN], phase: u64) -> f64 {
    let index = (phase >> 53) as usize;
    let fraction = (((phase >> 29) & 0x00ff_ffff) as u32 as f32) * (1.0 / 16_777_216.0);
    let first = table[index];
    let second = table[index + 1];
    f64::from(first + (second - first) * fraction)
}

#[derive(Clone, Copy)]
struct VoiceTables {
    t0: &'static [f32; operator_waveform::TABLE_LEN],
    t1: &'static [f32; operator_waveform::TABLE_LEN],
}

#[derive(Clone, Copy)]
struct SpanMixParams {
    level0: f64,
    level1: f64,
    fc: FilterCoeffs,
}

#[derive(Clone, Copy)]
struct VoiceStepState {
    tables: VoiceTables,
    phases: [u64; 2],
    steps: [u64; 2],
    filter: [SvfSection; 2],
}

#[inline(always)]
fn step_voice_filter(voice: &mut VoiceStepState, mix: SpanMixParams) -> f64 {
    let s0 = sample_table(voice.tables.t0, voice.phases[0]);
    let s1 = sample_table(voice.tables.t1, voice.phases[1]);
    voice.phases[0] = voice.phases[0].wrapping_add(voice.steps[0]);
    voice.phases[1] = voice.phases[1].wrapping_add(voice.steps[1]);
    let dry = s0 * mix.level0 + s1 * mix.level1;
    let stage1 = voice.filter[0]
        .process_outputs_precomputed(dry, mix.fc.g, mix.fc.k, mix.fc.norm)
        .low;
    voice.filter[1]
        .process_outputs_precomputed(stage1, mix.fc.g, mix.fc.k, mix.fc.norm)
        .low
}

#[inline(always)]
fn step_pair_filter(
    dry: [f64; 2],
    s1_0: &mut [f64; 2],
    s2_0: &mut [f64; 2],
    s1_1: &mut [f64; 2],
    s2_1: &mut [f64; 2],
    fc: FilterCoeffs,
) -> [f64; 2] {
    let (stage1, _, _) =
        SvfSection::step_stereo_outputs_precomputed(dry, s1_0, s2_0, fc.g, fc.k, fc.norm);
    let (filtered, _, _) =
        SvfSection::step_stereo_outputs_precomputed(stage1, s1_1, s2_1, fc.g, fc.k, fc.norm);
    filtered
}

#[derive(Clone, Copy)]
struct SustainPair {
    t0: [&'static [f32; operator_waveform::TABLE_LEN]; 2],
    t1: [&'static [f32; operator_waveform::TABLE_LEN]; 2],
    p0: [u64; 2],
    p1: [u64; 2],
    s0: [u64; 2],
    s1: [u64; 2],
    s1_0: [f64; 2],
    s2_0: [f64; 2],
    s1_1: [f64; 2],
    s2_1: [f64; 2],
    vel: [f64; 2],
}

impl SustainPair {
    const EMPTY: Self = Self {
        t0: [&SILENT_TABLE; 2],
        t1: [&SILENT_TABLE; 2],
        p0: [0; 2],
        p1: [0; 2],
        s0: [0; 2],
        s1: [0; 2],
        s1_0: [0.0; 2],
        s2_0: [0.0; 2],
        s1_1: [0.0; 2],
        s2_1: [0.0; 2],
        vel: [0.0; 2],
    };
}

#[derive(Clone, Copy)]
struct ReleasePair {
    sustain: SustainPair,
    rs: [f64; 2],
    rc: [f64; 2],
    ra: [u64; 2],
}

impl ReleasePair {
    const EMPTY: Self = Self {
        sustain: SustainPair::EMPTY,
        rs: [0.0; 2],
        rc: [1.0; 2],
        ra: [0; 2],
    };
}

impl Runtime {
    fn render_sustain_span(
        voices: &mut [Voice; VOICES],
        active_indices: &[usize],
        voice_tables: &[VoiceTables],
        mix: SpanMixParams,
        sustain: f64,
        frames: &mut [StereoFrame],
    ) {
        let pair_count = active_indices.len() / 2;
        if pair_count <= 2 {
            Self::render_sustain_span_cap::<2>(
                voices,
                active_indices,
                voice_tables,
                mix,
                sustain,
                frames,
            );
        } else if pair_count <= 8 {
            Self::render_sustain_span_cap::<8>(
                voices,
                active_indices,
                voice_tables,
                mix,
                sustain,
                frames,
            );
        } else {
            Self::render_sustain_span_cap::<{ VOICES / 2 }>(
                voices,
                active_indices,
                voice_tables,
                mix,
                sustain,
                frames,
            );
        }
    }

    #[inline(never)]
    fn render_sustain_span_cap<const CAP: usize>(
        voices: &mut [Voice; VOICES],
        active_indices: &[usize],
        voice_tables: &[VoiceTables],
        mix: SpanMixParams,
        sustain: f64,
        frames: &mut [StereoFrame],
    ) {
        let pair_count = active_indices.len() / 2;
        let has_odd = active_indices.len() % 2 == 1;
        let mut pairs = [SustainPair::EMPTY; CAP];
        for p in 0..pair_count {
            let i0 = active_indices[p * 2];
            let i1 = active_indices[p * 2 + 1];
            let v0 = &voices[i0];
            let v1 = &voices[i1];
            let [f0a_s1, f0a_s2] = v0.filter[0].state();
            let [f0b_s1, f0b_s2] = v0.filter[1].state();
            let [f1a_s1, f1a_s2] = v1.filter[0].state();
            let [f1b_s1, f1b_s2] = v1.filter[1].state();
            pairs[p] = SustainPair {
                t0: [voice_tables[p * 2].t0, voice_tables[p * 2 + 1].t0],
                t1: [voice_tables[p * 2].t1, voice_tables[p * 2 + 1].t1],
                p0: [v0.phases[0], v1.phases[0]],
                p1: [v0.phases[1], v1.phases[1]],
                s0: [v0.steps[0], v1.steps[0]],
                s1: [v0.steps[1], v1.steps[1]],
                s1_0: [f0a_s1, f1a_s1],
                s2_0: [f0a_s2, f1a_s2],
                s1_1: [f0b_s1, f1b_s1],
                s2_1: [f0b_s2, f1b_s2],
                vel: [v0.vel_norm, v1.vel_norm],
            };
        }
        let mut odd = if has_odd {
            let k = active_indices.len() - 1;
            let v = &voices[active_indices[k]];
            Some((
                VoiceStepState {
                    tables: voice_tables[k],
                    phases: v.phases,
                    steps: v.steps,
                    filter: v.filter,
                },
                v.vel_norm,
            ))
        } else {
            None
        };

        let active_pairs = &mut pairs[..pair_count];
        for slot in frames.iter_mut() {
            let mut sum = 0.0_f64;
            for pair in active_pairs.iter_mut() {
                let dry = [
                    sample_table(pair.t0[0], pair.p0[0]) * mix.level0
                        + sample_table(pair.t1[0], pair.p1[0]) * mix.level1,
                    sample_table(pair.t0[1], pair.p0[1]) * mix.level0
                        + sample_table(pair.t1[1], pair.p1[1]) * mix.level1,
                ];
                pair.p0[0] = pair.p0[0].wrapping_add(pair.s0[0]);
                pair.p0[1] = pair.p0[1].wrapping_add(pair.s0[1]);
                pair.p1[0] = pair.p1[0].wrapping_add(pair.s1[0]);
                pair.p1[1] = pair.p1[1].wrapping_add(pair.s1[1]);
                let y = step_pair_filter(
                    dry,
                    &mut pair.s1_0,
                    &mut pair.s2_0,
                    &mut pair.s1_1,
                    &mut pair.s2_1,
                    mix.fc,
                );
                let o0 = 0.5 * y[0] * sustain * pair.vel[0];
                let o1 = 0.5 * y[1] * sustain * pair.vel[1];
                sum = (sum + o0) + o1;
            }
            if let Some((odd_voice, vel)) = &mut odd {
                let y = step_voice_filter(odd_voice, mix);
                sum += 0.5 * y * sustain * *vel;
            }
            let out = if sum.is_finite() { sum as f32 } else { 0.0 };
            slot[0] += out;
            slot[1] += out;
        }

        let n = frames.len() as u64;
        for (p, pair) in active_pairs.iter().enumerate() {
            let i0 = active_indices[p * 2];
            let i1 = active_indices[p * 2 + 1];
            voices[i0].phases = [pair.p0[0], pair.p1[0]];
            voices[i0].filter[0].set_state([pair.s1_0[0], pair.s2_0[0]]);
            voices[i0].filter[1].set_state([pair.s1_1[0], pair.s2_1[0]]);
            voices[i0].age = voices[i0].age.saturating_add(n);
            voices[i1].phases = [pair.p0[1], pair.p1[1]];
            voices[i1].filter[0].set_state([pair.s1_0[1], pair.s2_0[1]]);
            voices[i1].filter[1].set_state([pair.s1_1[1], pair.s2_1[1]]);
            voices[i1].age = voices[i1].age.saturating_add(n);
        }
        if let Some((odd_voice, _)) = odd {
            let idx = active_indices[active_indices.len() - 1];
            voices[idx].phases = odd_voice.phases;
            voices[idx].filter = odd_voice.filter;
            voices[idx].age = voices[idx].age.saturating_add(n);
        }
    }

    fn render_release_span(
        voices: &mut [Voice; VOICES],
        active_indices: &[usize],
        voice_tables: &[VoiceTables],
        mix: SpanMixParams,
        frames: &mut [StereoFrame],
    ) {
        let pair_count = active_indices.len() / 2;
        if pair_count <= 2 {
            Self::render_release_span_cap::<2>(voices, active_indices, voice_tables, mix, frames);
        } else if pair_count <= 8 {
            Self::render_release_span_cap::<8>(voices, active_indices, voice_tables, mix, frames);
        } else {
            Self::render_release_span_cap::<{ VOICES / 2 }>(
                voices,
                active_indices,
                voice_tables,
                mix,
                frames,
            );
        }
    }

    #[inline(never)]
    fn render_release_span_cap<const CAP: usize>(
        voices: &mut [Voice; VOICES],
        active_indices: &[usize],
        voice_tables: &[VoiceTables],
        mix: SpanMixParams,
        frames: &mut [StereoFrame],
    ) {
        let pair_count = active_indices.len() / 2;
        let has_odd = active_indices.len() % 2 == 1;
        let mut pairs = [ReleasePair::EMPTY; CAP];
        for p in 0..pair_count {
            let i0 = active_indices[p * 2];
            let i1 = active_indices[p * 2 + 1];
            let v0 = &voices[i0];
            let v1 = &voices[i1];
            let [f0a_s1, f0a_s2] = v0.filter[0].state();
            let [f0b_s1, f0b_s2] = v0.filter[1].state();
            let [f1a_s1, f1a_s2] = v1.filter[0].state();
            let [f1b_s1, f1b_s2] = v1.filter[1].state();
            pairs[p] = ReleasePair {
                sustain: SustainPair {
                    t0: [voice_tables[p * 2].t0, voice_tables[p * 2 + 1].t0],
                    t1: [voice_tables[p * 2].t1, voice_tables[p * 2 + 1].t1],
                    p0: [v0.phases[0], v1.phases[0]],
                    p1: [v0.phases[1], v1.phases[1]],
                    s0: [v0.steps[0], v1.steps[0]],
                    s1: [v0.steps[1], v1.steps[1]],
                    s1_0: [f0a_s1, f1a_s1],
                    s2_0: [f0a_s2, f1a_s2],
                    s1_1: [f0b_s1, f1b_s1],
                    s2_1: [f0b_s2, f1b_s2],
                    vel: [v0.vel_norm, v1.vel_norm],
                },
                rs: [v0.release_start_amp, v1.release_start_amp],
                rc: [v0.release_ceiling as f64, v1.release_ceiling as f64],
                ra: [
                    v0.age.saturating_sub(v0.gate.unwrap_or(0)),
                    v1.age.saturating_sub(v1.gate.unwrap_or(0)),
                ],
            };
        }
        let mut odd = if has_odd {
            let k = active_indices.len() - 1;
            let v = &voices[active_indices[k]];
            Some((
                VoiceStepState {
                    tables: voice_tables[k],
                    phases: v.phases,
                    steps: v.steps,
                    filter: v.filter,
                },
                v.vel_norm,
                v.release_start_amp,
                v.release_ceiling as f64,
                v.age.saturating_sub(v.gate.unwrap_or(0)),
            ))
        } else {
            None
        };

        let active_pairs = &mut pairs[..pair_count];
        for slot in frames.iter_mut() {
            let mut sum = 0.0_f64;
            for rp in active_pairs.iter_mut() {
                let a0 = rp.rs[0] * (1.0 - rp.ra[0] as f64 / rp.rc[0]);
                let a1 = rp.rs[1] * (1.0 - rp.ra[1] as f64 / rp.rc[1]);
                rp.ra[0] += 1;
                rp.ra[1] += 1;
                let pair = &mut rp.sustain;
                let dry = [
                    sample_table(pair.t0[0], pair.p0[0]) * mix.level0
                        + sample_table(pair.t1[0], pair.p1[0]) * mix.level1,
                    sample_table(pair.t0[1], pair.p0[1]) * mix.level0
                        + sample_table(pair.t1[1], pair.p1[1]) * mix.level1,
                ];
                pair.p0[0] = pair.p0[0].wrapping_add(pair.s0[0]);
                pair.p0[1] = pair.p0[1].wrapping_add(pair.s0[1]);
                pair.p1[0] = pair.p1[0].wrapping_add(pair.s1[0]);
                pair.p1[1] = pair.p1[1].wrapping_add(pair.s1[1]);
                let y = step_pair_filter(
                    dry,
                    &mut pair.s1_0,
                    &mut pair.s2_0,
                    &mut pair.s1_1,
                    &mut pair.s2_1,
                    mix.fc,
                );
                let o0 = 0.5 * y[0] * a0 * pair.vel[0];
                let o1 = 0.5 * y[1] * a1 * pair.vel[1];
                sum = (sum + o0) + o1;
            }
            if let Some((odd_voice, vel, rs, rc, ra)) = &mut odd {
                let amp = *rs * (1.0 - *ra as f64 / *rc);
                *ra += 1;
                let y = step_voice_filter(odd_voice, mix);
                sum += 0.5 * y * amp * *vel;
            }
            let out = if sum.is_finite() { sum as f32 } else { 0.0 };
            slot[0] += out;
            slot[1] += out;
        }

        let n = frames.len() as u64;
        for (p, rp) in active_pairs.iter().enumerate() {
            let pair = &rp.sustain;
            let i0 = active_indices[p * 2];
            let i1 = active_indices[p * 2 + 1];
            voices[i0].phases = [pair.p0[0], pair.p1[0]];
            voices[i0].filter[0].set_state([pair.s1_0[0], pair.s2_0[0]]);
            voices[i0].filter[1].set_state([pair.s1_1[0], pair.s2_1[0]]);
            voices[i0].advance_metadata(n);
            voices[i1].phases = [pair.p0[1], pair.p1[1]];
            voices[i1].filter[0].set_state([pair.s1_0[1], pair.s2_0[1]]);
            voices[i1].filter[1].set_state([pair.s1_1[1], pair.s2_1[1]]);
            voices[i1].advance_metadata(n);
        }
        if let Some((odd_voice, _, _, _, _)) = odd {
            let idx = active_indices[active_indices.len() - 1];
            voices[idx].phases = odd_voice.phases;
            voices[idx].filter = odd_voice.filter;
            voices[idx].advance_metadata(n);
        }
    }
}
