//! Bounded 64-voice real-time subtractive synthesizer runtime, smoothers, and envelopes.

use super::*;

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
    pub(super) filter: [SvfSection; 2],
}

impl Voice {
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

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn step_voice_filter(
    t0: &[f32; operator_waveform::TABLE_LEN],
    t1: &[f32; operator_waveform::TABLE_LEN],
    p0: &mut u64,
    p1: &mut u64,
    step0: u64,
    step1: u64,
    f0: &mut SvfSection,
    f1: &mut SvfSection,
    level0: f64,
    level1: f64,
    fc: FilterCoeffs,
) -> f64 {
    let s0 = sample_table(t0, *p0);
    let s1 = sample_table(t1, *p1);
    *p0 = p0.wrapping_add(step0);
    *p1 = p1.wrapping_add(step1);
    let dry = s0 * level0 + s1 * level1;
    let stage1 = f0.process_outputs_precomputed(dry, fc.g, fc.k, fc.norm).low;
    f1.process_outputs_precomputed(stage1, fc.g, fc.k, fc.norm)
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
struct VoiceTables {
    t0: &'static [f32; operator_waveform::TABLE_LEN],
    t1: &'static [f32; operator_waveform::TABLE_LEN],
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
    #[allow(clippy::too_many_arguments)]
    fn render_sustain_span(
        voices: &mut [Voice; VOICES],
        active_indices: &[usize],
        voice_tables: &[VoiceTables],
        level0: f64,
        level1: f64,
        fc: FilterCoeffs,
        sustain: f64,
        frames: &mut [StereoFrame],
    ) {
        let pair_count = active_indices.len() / 2;
        if pair_count <= 2 {
            Self::render_sustain_span_cap::<2>(
                voices,
                active_indices,
                voice_tables,
                level0,
                level1,
                fc,
                sustain,
                frames,
            );
        } else if pair_count <= 8 {
            Self::render_sustain_span_cap::<8>(
                voices,
                active_indices,
                voice_tables,
                level0,
                level1,
                fc,
                sustain,
                frames,
            );
        } else {
            Self::render_sustain_span_cap::<{ VOICES / 2 }>(
                voices,
                active_indices,
                voice_tables,
                level0,
                level1,
                fc,
                sustain,
                frames,
            );
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn render_sustain_span_cap<const CAP: usize>(
        voices: &mut [Voice; VOICES],
        active_indices: &[usize],
        voice_tables: &[VoiceTables],
        level0: f64,
        level1: f64,
        fc: FilterCoeffs,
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
                voice_tables[k],
                v.phases[0],
                v.phases[1],
                v.steps[0],
                v.steps[1],
                v.filter[0],
                v.filter[1],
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
                    sample_table(pair.t0[0], pair.p0[0]) * level0
                        + sample_table(pair.t1[0], pair.p1[0]) * level1,
                    sample_table(pair.t0[1], pair.p0[1]) * level0
                        + sample_table(pair.t1[1], pair.p1[1]) * level1,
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
                    fc,
                );
                let o0 = 0.5 * y[0] * sustain * pair.vel[0];
                let o1 = 0.5 * y[1] * sustain * pair.vel[1];
                sum = (sum + o0) + o1;
            }
            if let Some((tbl, p0, p1, s0, s1, f0, f1, vel)) = &mut odd {
                let y =
                    step_voice_filter(tbl.t0, tbl.t1, p0, p1, *s0, *s1, f0, f1, level0, level1, fc);
                sum += 0.5 * y * sustain * *vel;
            }
            let out = if sum.is_finite() { sum as f32 } else { 0.0 };
            *slot = [out, out];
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
        if let Some((_, p0, p1, _, _, f0, f1, _)) = odd {
            let idx = active_indices[active_indices.len() - 1];
            voices[idx].phases = [p0, p1];
            voices[idx].filter = [f0, f1];
            voices[idx].age = voices[idx].age.saturating_add(n);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_release_span(
        voices: &mut [Voice; VOICES],
        active_indices: &[usize],
        voice_tables: &[VoiceTables],
        level0: f64,
        level1: f64,
        fc: FilterCoeffs,
        frames: &mut [StereoFrame],
    ) {
        let pair_count = active_indices.len() / 2;
        if pair_count <= 2 {
            Self::render_release_span_cap::<2>(
                voices,
                active_indices,
                voice_tables,
                level0,
                level1,
                fc,
                frames,
            );
        } else if pair_count <= 8 {
            Self::render_release_span_cap::<8>(
                voices,
                active_indices,
                voice_tables,
                level0,
                level1,
                fc,
                frames,
            );
        } else {
            Self::render_release_span_cap::<{ VOICES / 2 }>(
                voices,
                active_indices,
                voice_tables,
                level0,
                level1,
                fc,
                frames,
            );
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn render_release_span_cap<const CAP: usize>(
        voices: &mut [Voice; VOICES],
        active_indices: &[usize],
        voice_tables: &[VoiceTables],
        level0: f64,
        level1: f64,
        fc: FilterCoeffs,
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
                voice_tables[k],
                v.phases[0],
                v.phases[1],
                v.steps[0],
                v.steps[1],
                v.filter[0],
                v.filter[1],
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
                    sample_table(pair.t0[0], pair.p0[0]) * level0
                        + sample_table(pair.t1[0], pair.p1[0]) * level1,
                    sample_table(pair.t0[1], pair.p0[1]) * level0
                        + sample_table(pair.t1[1], pair.p1[1]) * level1,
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
                    fc,
                );
                let o0 = 0.5 * y[0] * a0 * pair.vel[0];
                let o1 = 0.5 * y[1] * a1 * pair.vel[1];
                sum = (sum + o0) + o1;
            }
            if let Some((tbl, p0, p1, s0, s1, f0, f1, vel, rs, rc, ra)) = &mut odd {
                let amp = *rs * (1.0 - *ra as f64 / *rc);
                *ra += 1;
                let y =
                    step_voice_filter(tbl.t0, tbl.t1, p0, p1, *s0, *s1, f0, f1, level0, level1, fc);
                sum += 0.5 * y * amp * *vel;
            }
            let out = if sum.is_finite() { sum as f32 } else { 0.0 };
            *slot = [out, out];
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
        if let Some((_, p0, p1, _, _, f0, f1, _, _, _, _)) = odd {
            let idx = active_indices[active_indices.len() - 1];
            voices[idx].phases = [p0, p1];
            voices[idx].filter = [f0, f1];
            voices[idx].advance_metadata(n);
        }
    }

    pub(super) fn new(config: Config) -> Self {
        Self {
            voices: [Voice::default(); VOICES],
            channel_pitch_bend: 0,
            levels: [
                SmoothParam::settled(config.levels[0]),
                SmoothParam::settled(config.levels[1]),
            ],
            cutoff_hz: SmoothParam::settled(config.cutoff_hz),
            resonance_pct: SmoothParam::settled(config.resonance_pct),
            active_filter: config.filter,
            config,
        }
    }

    pub(super) fn apply_event(
        config: &Config,
        voices: &mut [Voice; VOICES],
        channel_pitch_bend: &mut i16,
        event: NativeInstrumentEvent,
    ) -> Result<(), RuntimeError> {
        match event {
            NativeInstrumentEvent::NoteOn {
                occurrence_id,
                pitch,
                velocity,
                ..
            } => {
                let Some(key) = config.keys.get(usize::from(pitch)).copied().flatten() else {
                    return Err(RuntimeError::InvalidEventBatch);
                };
                if !(1..=127).contains(&velocity)
                    || occurrence_id == 0
                    || voices.iter().any(|voice| voice.id == occurrence_id)
                {
                    return Err(RuntimeError::InvalidEventBatch);
                }
                let voice = voices
                    .iter_mut()
                    .find(|voice| voice.id == 0)
                    .ok_or(RuntimeError::EventCapacityExceeded)?;
                let (steps, caps) = bent_steps_and_caps(key.steps, 0, *channel_pitch_bend);
                *voice = Voice {
                    id: occurrence_id,
                    pitch,
                    age: 0,
                    gate: None,
                    release_ceiling: config.envelope.release,
                    release_start_amp: 0.0,
                    vel_norm: f64::from(velocity) / 127.0,
                    phases: [0, 0],
                    steps,
                    caps,
                    pitch_offset_cents: 0,
                    filter: [SvfSection::new(), SvfSection::new()],
                };
            }
            NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                if let Some(voice) = voices.iter_mut().find(|voice| voice.id == occurrence_id) {
                    if voice.gate.is_none() {
                        voice.gate = Some(voice.age);
                        voice.release_start_amp = hold_amplitude(config.envelope, voice.age);
                    }
                    voice.advance_metadata(0);
                }
            }
            NativeInstrumentEvent::NotePressure { .. } => {
                return Err(RuntimeError::UnsupportedNotePressure);
            }
            NativeInstrumentEvent::NotePitchBend {
                occurrence_id,
                cents,
                ..
            } => {
                if !(-4_800..=4_800).contains(&cents) {
                    return Err(RuntimeError::InvalidEventBatch);
                }
                if let Some(voice) = voices
                    .iter_mut()
                    .find(|voice| voice.id == occurrence_id.get())
                    && voice.pitch_offset_cents != cents
                {
                    voice.pitch_offset_cents = cents;
                    if let Some(key) = config.keys[usize::from(voice.pitch)] {
                        voice.retarget_steps(key, *channel_pitch_bend);
                    }
                }
            }
            NativeInstrumentEvent::NoteTimbre { value, .. } => {
                if value > 127 {
                    return Err(RuntimeError::InvalidEventBatch);
                }
            }
            NativeInstrumentEvent::ControlChange { cc, value, .. } => {
                if cc > 127 || value > 127 {
                    return Err(RuntimeError::InvalidEventBatch);
                }
                if cc == 121 && *channel_pitch_bend != 0 {
                    *channel_pitch_bend = 0;
                    Self::retarget_all_voices(config, voices, 0);
                }
            }
            NativeInstrumentEvent::PitchBend { value, .. } => {
                if !(-8192..=8191).contains(&value) {
                    return Err(RuntimeError::InvalidEventBatch);
                }
                if *channel_pitch_bend != value {
                    *channel_pitch_bend = value;
                    Self::retarget_all_voices(config, voices, value);
                }
            }
            NativeInstrumentEvent::Expression { expression, .. } => {
                if let NativeInstrumentExpression::PitchBend(value) = expression
                    && *channel_pitch_bend != value
                {
                    *channel_pitch_bend = value;
                    Self::retarget_all_voices(config, voices, value);
                }
            }
        }
        Ok(())
    }

    pub(super) fn retarget_all_voices(config: &Config, voices: &mut [Voice; VOICES], bend: i16) {
        for voice in voices.iter_mut().filter(|voice| voice.id != 0) {
            if let Some(key) = config.keys[usize::from(voice.pitch)] {
                voice.retarget_steps(key, bend);
            }
        }
    }

    #[inline]
    pub(super) fn sample_oscillator(
        config: &Config,
        osc_index: usize,
        phase: u64,
        step: u64,
        cap: u8,
    ) -> f64 {
        if step == 0 {
            return 0.0;
        }
        match config.waves[osc_index] {
            Waveform::Sine => f64::from(config.sine.sample_phase(phase)),
            wave => f64::from(
                config
                    .bank
                    .sample_phase(wave.operator_waveform(), cap, phase),
            ),
        }
    }

    #[inline]
    pub(super) fn smoothers_settled(&self) -> bool {
        self.levels[0].remaining == 0
            && self.levels[1].remaining == 0
            && self.cutoff_hz.remaining == 0
            && self.resonance_pct.remaining == 0
    }

    pub(super) fn advance_smoothers_only(&mut self, count: usize) {
        if self.smoothers_settled() {
            return;
        }
        for _ in 0..count {
            let _ = self.levels[0].step();
            let _ = self.levels[1].step();
            let filter_ramping = self.cutoff_hz.remaining != 0 || self.resonance_pct.remaining != 0;
            let cutoff = self.cutoff_hz.step();
            let resonance = self.resonance_pct.step();
            if filter_ramping {
                self.active_filter =
                    FilterCoeffs::compute(self.config.sample_rate, cutoff, resonance);
            }
        }
    }

    pub(super) fn render(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        gains: &[NativeInstrumentOccurrenceGain],
    ) {
        if events.is_empty() && self.is_quiescent() {
            self.advance_smoothers_only(frames.len());
            frames.fill([0.0; 2]);
            return;
        }
        let total_frames = frames.len();
        let mut cursor = 0_usize;
        let mut span_start = 0_usize;

        while span_start < total_frames {
            while let Some(&event) = events.get(cursor)
                && event.frame_offset() == span_start
            {
                let _ = Self::apply_event(
                    &self.config,
                    &mut self.voices,
                    &mut self.channel_pitch_bend,
                    event,
                );
                cursor += 1;
            }

            let span_end = events
                .get(cursor)
                .map_or(total_frames, |event| event.frame_offset().min(total_frames));
            if span_end <= span_start {
                continue;
            }

            let mut active_indices = [0_usize; VOICES];
            let mut active_len = 0_usize;
            for (idx, voice) in self.voices.iter().enumerate() {
                if voice.id != 0 {
                    active_indices[active_len] = idx;
                    active_len += 1;
                }
            }
            if active_len == 0 {
                self.advance_smoothers_only(span_end - span_start);
                frames[span_start..span_end].fill([0.0; 2]);
                span_start = span_end;
                continue;
            }

            let mut gain_indices = [None; VOICES];
            let has_gains = !gains.is_empty();
            if has_gains {
                for k in 0..active_len {
                    let voice_id = self.voices[active_indices[k]].id;
                    gain_indices[k] = gains
                        .binary_search_by_key(&voice_id, |entry| entry.occurrence_id())
                        .ok();
                }
            }

            if self.smoothers_settled() {
                let level0 = self.levels[0].current;
                let level1 = self.levels[1].current;
                let fc = self.active_filter;
                let env = self.config.envelope;
                let config = &self.config;
                let mut voice_tables = [VoiceTables {
                    t0: &SILENT_TABLE,
                    t1: &SILENT_TABLE,
                }; VOICES];
                for k in 0..active_len {
                    let voice = &self.voices[active_indices[k]];
                    voice_tables[k] = VoiceTables {
                        t0: resolve_osc_table(config, 0, voice.steps[0], voice.caps[0]),
                        t1: resolve_osc_table(config, 1, voice.steps[1], voice.caps[1]),
                    };
                }
                if !has_gains {
                    let sustain_start = env.attack.saturating_add(env.decay);
                    let span_frames = &mut frames[span_start..span_end];
                    let span_u64 = span_frames.len() as u64;
                    let active_slice = &active_indices[..active_len];
                    let tables_slice = &voice_tables[..active_len];
                    let all_sustain = active_slice.iter().all(|&idx| {
                        let v = &self.voices[idx];
                        v.id != 0 && v.gate.is_none() && v.age >= sustain_start
                    });
                    if all_sustain {
                        Self::render_sustain_span(
                            &mut self.voices,
                            active_slice,
                            tables_slice,
                            level0,
                            level1,
                            fc,
                            env.sustain,
                            span_frames,
                        );
                    } else if active_slice.iter().all(|&idx| {
                        let v = &self.voices[idx];
                        v.id != 0
                            && v.release_start_amp > 0.0
                            && v.gate.is_some_and(|gate| {
                                let rel = v.age.saturating_sub(gate);
                                rel.saturating_add(span_u64) <= v.release_ceiling
                            })
                    }) {
                        Self::render_release_span(
                            &mut self.voices,
                            active_slice,
                            tables_slice,
                            level0,
                            level1,
                            fc,
                            span_frames,
                        );
                    } else {
                        for slot in span_frames.iter_mut() {
                            let mut sum = 0.0_f64;
                            for k in 0..active_len {
                                let voice = &mut self.voices[active_indices[k]];
                                if voice.id == 0 {
                                    continue;
                                }
                                let amp = voice_envelope_amplitude(
                                    env,
                                    voice.age,
                                    voice.gate,
                                    voice.release_ceiling,
                                    voice.release_start_amp,
                                );
                                if amp > 0.0 || voice.gate.is_none() {
                                    let tbl = voice_tables[k];
                                    let s0 = sample_table(tbl.t0, voice.phases[0]);
                                    let s1 = sample_table(tbl.t1, voice.phases[1]);
                                    let dry = s0 * level0 + s1 * level1;
                                    let stage1 = voice.filter[0]
                                        .process_outputs_precomputed(dry, fc.g, fc.k, fc.norm)
                                        .low;
                                    let filtered = voice.filter[1]
                                        .process_outputs_precomputed(stage1, fc.g, fc.k, fc.norm)
                                        .low;
                                    sum += 0.5 * filtered * amp * voice.vel_norm;
                                }
                                voice.phases[0] = voice.phases[0].wrapping_add(voice.steps[0]);
                                voice.phases[1] = voice.phases[1].wrapping_add(voice.steps[1]);
                                voice.advance_metadata(1);
                            }
                            let out = if sum.is_finite() { sum as f32 } else { 0.0 };
                            *slot = [out, out];
                        }
                    }
                } else {
                    for (offset, slot) in frames[span_start..span_end].iter_mut().enumerate() {
                        let frame_index = (span_start + offset) as u64;
                        let mut sum = 0.0_f64;
                        for k in 0..active_len {
                            let voice = &mut self.voices[active_indices[k]];
                            if voice.id == 0 {
                                continue;
                            }
                            let amp = voice_envelope_amplitude(
                                env,
                                voice.age,
                                voice.gate,
                                voice.release_ceiling,
                                voice.release_start_amp,
                            );
                            if amp > 0.0 || voice.gate.is_none() {
                                let tbl = voice_tables[k];
                                let s0 = sample_table(tbl.t0, voice.phases[0]);
                                let s1 = sample_table(tbl.t1, voice.phases[1]);
                                let dry = s0 * level0 + s1 * level1;
                                let stage1 = voice.filter[0]
                                    .process_outputs_precomputed(dry, fc.g, fc.k, fc.norm)
                                    .low;
                                let filtered = voice.filter[1]
                                    .process_outputs_precomputed(stage1, fc.g, fc.k, fc.norm)
                                    .low;
                                let occ_gain = gain_indices[k]
                                    .map_or(1.0, |gi| gains[gi].value_at_offset(frame_index));
                                sum += 0.5 * filtered * amp * voice.vel_norm * occ_gain;
                            }
                            voice.phases[0] = voice.phases[0].wrapping_add(voice.steps[0]);
                            voice.phases[1] = voice.phases[1].wrapping_add(voice.steps[1]);
                            voice.advance_metadata(1);
                        }
                        let out = if sum.is_finite() { sum as f32 } else { 0.0 };
                        *slot = [out, out];
                    }
                }
            } else {
                for (offset, slot) in frames[span_start..span_end].iter_mut().enumerate() {
                    let frame_index = (span_start + offset) as u64;
                    let level0 = self.levels[0].step();
                    let level1 = self.levels[1].step();
                    let filter_ramping =
                        self.cutoff_hz.remaining != 0 || self.resonance_pct.remaining != 0;
                    let cutoff = self.cutoff_hz.step();
                    let resonance = self.resonance_pct.step();
                    if filter_ramping {
                        self.active_filter =
                            FilterCoeffs::compute(self.config.sample_rate, cutoff, resonance);
                    }
                    let fc = self.active_filter;

                    let mut sum = 0.0_f64;
                    for k in 0..active_len {
                        let voice = &mut self.voices[active_indices[k]];
                        if voice.id == 0 {
                            continue;
                        }
                        let amp = voice_envelope_amplitude(
                            self.config.envelope,
                            voice.age,
                            voice.gate,
                            voice.release_ceiling,
                            voice.release_start_amp,
                        );
                        if amp > 0.0 || voice.gate.is_none() {
                            let s0 = Self::sample_oscillator(
                                &self.config,
                                0,
                                voice.phases[0],
                                voice.steps[0],
                                voice.caps[0],
                            );
                            let s1 = Self::sample_oscillator(
                                &self.config,
                                1,
                                voice.phases[1],
                                voice.steps[1],
                                voice.caps[1],
                            );
                            let dry = s0 * level0 + s1 * level1;
                            let stage1 = voice.filter[0]
                                .process_outputs_precomputed(dry, fc.g, fc.k, fc.norm)
                                .low;
                            let filtered = voice.filter[1]
                                .process_outputs_precomputed(stage1, fc.g, fc.k, fc.norm)
                                .low;
                            let occ_gain = gain_indices[k]
                                .map_or(1.0, |gi| gains[gi].value_at_offset(frame_index));
                            sum += 0.5 * filtered * amp * voice.vel_norm * occ_gain;
                        }
                        voice.phases[0] = voice.phases[0].wrapping_add(voice.steps[0]);
                        voice.phases[1] = voice.phases[1].wrapping_add(voice.steps[1]);
                        voice.advance_metadata(1);
                    }
                    let out = if sum.is_finite() { sum as f32 } else { 0.0 };
                    *slot = [out, out];
                }
            }

            span_start = span_end;
        }
    }
}

#[inline]
pub(super) fn hold_amplitude(env: PreparedAdsr, age: u64) -> f64 {
    if env.attack == 0 {
        if env.decay == 0 || age >= env.decay {
            env.sustain
        } else {
            1.0 + (env.sustain - 1.0) * (age as f64 / env.decay as f64)
        }
    } else if age < env.attack {
        age as f64 / env.attack as f64
    } else {
        let decay_age = age - env.attack;
        if env.decay == 0 || decay_age >= env.decay {
            env.sustain
        } else {
            1.0 + (env.sustain - 1.0) * (decay_age as f64 / env.decay as f64)
        }
    }
}

#[inline]
pub(super) fn voice_envelope_amplitude(
    env: PreparedAdsr,
    age: u64,
    gate: Option<u64>,
    release_ceiling: u64,
    release_start_amp: f64,
) -> f64 {
    match gate {
        None => hold_amplitude(env, age),
        Some(gate_age) => {
            let rel_age = age.saturating_sub(gate_age);
            if release_ceiling == 0 || rel_age >= release_ceiling {
                0.0
            } else {
                release_start_amp * (1.0 - rel_age as f64 / release_ceiling as f64)
            }
        }
    }
}

impl PreparedMutableInstrumentRuntime for Factory {
    fn supports_active_occurrence_ids(&self) -> bool {
        true
    }

    fn supports_occurrence_gain(&self) -> bool {
        true
    }

    fn resource_factory_inline_bytes(&self) -> Option<usize> {
        Some(std::mem::size_of::<Self>())
    }

    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(0)
    }

    fn runtime_version(&self) -> u32 {
        1
    }

    fn prepare_history_retarget_target(
        &self,
    ) -> Result<InstrumentHistoryRetargetPreparation, DeviceContractError> {
        Ok(InstrumentHistoryRetargetPreparation::Prepared(Box::new(
            Retarget {
                identity: self.config.identity,
                tuning: self.config.tuning,
                sample_rate: self.config.sample_rate,
            },
        )))
    }

    fn declared_twin_bytes(&self) -> usize {
        std::mem::size_of::<Runtime>()
    }

    fn max_events_per_block(&self) -> usize {
        EVENTS
    }

    fn max_active_occurrences(&self) -> usize {
        VOICES
    }

    fn max_release_tail_frames(&self) -> u64 {
        self.config.envelope.release
    }

    fn create_runtime(&self) -> Box<dyn MutableInstrumentRuntime> {
        Box::new(Runtime::new(self.config))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl MutableInstrumentRuntime for Runtime {
    fn supports_active_occurrence_ids(&self) -> bool {
        true
    }

    fn supports_occurrence_gain(&self) -> bool {
        true
    }

    fn active_occurrence_ids(&self, output: &mut [u64]) -> Result<usize, RuntimeError> {
        let count = self.voices.iter().filter(|voice| voice.id != 0).count();
        if count > output.len() {
            return Err(RuntimeError::ActiveOccurrenceCapacityExceeded);
        }
        for (slot, voice) in output
            .iter_mut()
            .zip(self.voices.iter().filter(|voice| voice.id != 0))
        {
            *slot = voice.id;
        }
        output[..count].sort_unstable();
        Ok(count)
    }

    fn preflight_events(
        &self,
        events: &[NativeInstrumentEvent],
        frame_count: usize,
        _: &dyn DeviceResources,
    ) -> Result<(), RuntimeError> {
        if events.is_empty() {
            return Ok(());
        }
        if events.len() > EVENTS {
            return Err(RuntimeError::EventCapacityExceeded);
        }
        let mut voices = self.voices;
        let mut bend = self.channel_pitch_bend;
        let mut previous = 0;
        for &event in events {
            let offset = event.frame_offset();
            if offset < previous || offset >= frame_count {
                return Err(RuntimeError::InvalidEventBatch);
            }
            for voice in &mut voices {
                voice.advance_metadata((offset - previous) as u64);
            }
            Self::apply_event(&self.config, &mut voices, &mut bend, event)?;
            previous = offset;
        }
        Ok(())
    }

    fn preflight_occurrence_gains(
        &self,
        events: &[NativeInstrumentEvent],
        gains: &[NativeInstrumentOccurrenceGain],
    ) -> Result<(), RuntimeError> {
        if gains.iter().any(|gain| {
            !self
                .voices
                .iter()
                .any(|voice| voice.id == gain.occurrence_id())
                && !events.iter().any(|event| {
                    matches!(
                        event,
                        NativeInstrumentEvent::NoteOn { occurrence_id, .. }
                            if *occurrence_id == gain.occurrence_id()
                    )
                })
        }) {
            return Err(RuntimeError::InvalidOccurrenceGain);
        }
        Ok(())
    }

    fn process_block(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        _: &dyn DeviceResources,
    ) {
        self.render(events, frames, &[]);
    }

    fn process_block_with_clock_and_occurrence_gains(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        _: Option<&dyn NativeInstrumentClock>,
        gains: &[NativeInstrumentOccurrenceGain],
        _: &dyn DeviceResources,
    ) {
        self.render(events, frames, gains);
    }

    fn reset(&mut self) {
        *self = Self::new(self.config);
    }

    fn is_quiescent(&self) -> bool {
        self.voices.iter().all(|voice| voice.id == 0)
    }

    fn can_copy_history_from(&self, previous: &dyn MutableInstrumentRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|previous| self.config.same_target(&previous.config))
    }

    fn copy_history_from(&mut self, previous: &dyn MutableInstrumentRuntime) {
        if let Some(previous) = previous.as_any().downcast_ref::<Self>() {
            self.voices = previous.voices;
            self.channel_pitch_bend = previous.channel_pitch_bend;
            self.levels = previous.levels;
            self.cutoff_hz = previous.cutoff_hz;
            self.resonance_pct = previous.resonance_pct;
            self.active_filter = previous.active_filter;
        }
    }

    fn can_retarget_history_from(
        &self,
        previous: &dyn MutableInstrumentRuntime,
        proof: &dyn PreparedInstrumentHistoryRetarget,
    ) -> bool {
        let (Some(previous), Some(proof)) = (
            previous.as_any().downcast_ref::<Self>(),
            proof.as_any().downcast_ref::<Retarget>(),
        ) else {
            return false;
        };
        self.config.identity == proof.identity
            && self.config.tuning == proof.tuning
            && self.config.sample_rate == proof.sample_rate
            && self.config.sample_rate == previous.config.sample_rate
            && previous
                .voices
                .iter()
                .filter(|voice| voice.id != 0)
                .all(|voice| {
                    self.config
                        .keys
                        .get(usize::from(voice.pitch))
                        .is_some_and(Option::is_some)
                })
    }

    fn retarget_history_from(
        &mut self,
        previous: &dyn MutableInstrumentRuntime,
        _: &dyn PreparedInstrumentHistoryRetarget,
    ) {
        if let Some(previous) = previous.as_any().downcast_ref::<Self>() {
            self.voices = previous.voices;
            self.channel_pitch_bend = previous.channel_pitch_bend;
            for voice in self.voices.iter_mut().filter(|voice| voice.id != 0) {
                voice.release_ceiling = voice.release_ceiling.min(self.config.envelope.release);
                voice.advance_metadata(0);
                if voice.id == 0 {
                    continue;
                }
                if let Some(gate_age) = voice.gate {
                    voice.release_start_amp = hold_amplitude(self.config.envelope, gate_age);
                }
                if let Some(key) = self.config.keys[usize::from(voice.pitch)] {
                    voice.retarget_steps(key, self.channel_pitch_bend);
                }
            }
            let frames = self.config.smoothing_frames;
            self.levels = previous.levels;
            self.levels[0].retarget(self.config.levels[0], frames);
            self.levels[1].retarget(self.config.levels[1], frames);
            self.cutoff_hz = previous.cutoff_hz;
            self.cutoff_hz.retarget(self.config.cutoff_hz, frames);
            self.resonance_pct = previous.resonance_pct;
            self.resonance_pct
                .retarget(self.config.resonance_pct, frames);
            self.active_filter = previous.active_filter;
        }
    }

    fn fixed_storage_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
