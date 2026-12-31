//! Event-free sub-block rendering entry points and shared sub-block state.
mod non_uniform;
mod operator_controls;
use operator_controls::{VoiceControls, operator_controls};
mod subblock;
mod voice;

use super::*;
use voice::{VoiceRenderContext, VoiceSampleParams, render_voice_sample_dispatch};

#[cfg(test)]
thread_local! {
    pub(super) static GENERAL_VOICE_FRAMES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Maximum event-free sub-block size for voice-outer / sample-inner rendering.
const SUB_BLOCK: usize = 64;

/// Automated filter coefficient update cadence (in frames). Updates sample 0 of
/// every sub-block and every 16 frames thereafter, cutting per-sample `tan()`
/// computations by 16x while keeping static and stepped changes exact.
const AUTOMATED_FILTER_STRIDE: usize = 16;

#[derive(Clone, Copy)]
struct SubBlockSample {
    beat: Option<u64>,
    voice_tempo: Option<u32>,
    running: Option<bool>,
    spectrum_amount: Option<f64>,
    parameters: [f64; 12],
    pitch_mod: Option<([f64; OPERATORS], [f64; OPERATORS])>,
    automated_filter_triplet: Option<[f32; 3]>,
    automated_filter_frame: Option<crate::operator_filter::Frame>,
    filter_frame: Option<crate::operator_filter::Frame>,
    phase: (f64, u64),
    lfo_amount: f64,
    delta: f64,
    time_scale: f64,
    tone_alpha: Option<f64>,
    volume_gain: f32,
    transpose_st: f64,
    spread_pct: f64,
    glide_decay: f64,
    pitch_env_amount_pct: f64,
    filter_env_amount_st: f64,
    shaper_drive_pct: f64,
    shaper_wet_pct: f64,
    filter_drive_linear: f64,
    pan_override: Option<f32>,
    base_filter_triplet: [f32; 3],
}

impl Default for SubBlockSample {
    fn default() -> Self {
        Self {
            beat: None,
            voice_tempo: None,
            running: None,
            spectrum_amount: None,
            parameters: [0.0; 12],
            pitch_mod: None,
            automated_filter_triplet: None,
            automated_filter_frame: None,
            filter_frame: None,
            phase: (0.0, 0),
            lfo_amount: 0.0,
            delta: 0.0,
            time_scale: 1.0,
            tone_alpha: None,
            volume_gain: 1.0,
            transpose_st: 0.0,
            spread_pct: 0.0,
            glide_decay: 0.0,
            pitch_env_amount_pct: 0.0,
            filter_env_amount_st: 0.0,
            shaper_drive_pct: 0.0,
            shaper_wet_pct: 100.0,
            filter_drive_linear: 1.0,
            pan_override: None,
            base_filter_triplet: [1000.0, 0.0, 0.0],
        }
    }
}

#[inline]
fn channel_pitch_bend_cents(channel_pitch_bend: i16) -> f64 {
    if channel_pitch_bend == 0 {
        0.0
    } else {
        f64::from(channel_pitch_bend)
            / if channel_pitch_bend < 0 {
                8192.0
            } else {
                8191.0
            }
            * 200.0
    }
}

#[inline]
fn voice_completion_frame(voice: &Voice, factory: &Factory) -> Option<u64> {
    let gate = voice.envelope_gate?;
    let (relative, absolute) = if factory.companion_active {
        voice
            .machines
            .iter()
            .try_fold((0_u64, 0_u64), |(relative, absolute), machine| {
                let (r, a) = machine.as_ref()?.completion_bounds();
                Some((relative.max(r), absolute.max(a)))
            })?
    } else {
        (
            voice.release_frames(factory.configuration.release_frames()),
            0,
        )
    };
    Some(gate.saturating_add(relative).max(absolute))
}

#[derive(Clone, Copy)]
enum SubBlockSamples<'a> {
    Uniform(&'a SubBlockSample),
    PerSample(&'a [SubBlockSample]),
}

impl<'a> SubBlockSamples<'a> {
    #[inline(always)]
    fn at(self, local: usize) -> &'a SubBlockSample {
        match self {
            Self::Uniform(sample) => sample,
            Self::PerSample(slice) => &slice[local],
        }
    }
}

#[derive(Clone, Copy)]
struct SubBlockRenderFlags {
    quality: bool,
    companion_active: bool,
    pitch_env_active: bool,
    filter_env_active: bool,
    lfo_env_active: bool,
    has_modulation: bool,
    output_stage_active: bool,
    has_gains: bool,
    release_frames: u64,
    effective_filter_rate: u32,
}

#[derive(Clone, Copy)]
struct SubBlockSliceParams<'a> {
    voice_controls: Option<VoiceControls<'a>>,
    envelopes: &'a [EnvelopeFrame],
    sub_start: usize,
    gains: &'a [hex_lattice::NativeInstrumentOccurrenceGain],
    voices_changed: bool,
    flags: SubBlockRenderFlags,
}

#[derive(Clone, Copy)]
struct SubBlockVoiceState {
    voice_end: usize,
    has_fading: bool,
}

#[derive(Clone, Copy)]
struct NonUniformInputs<'a> {
    clock: Option<&'a dyn NativeInstrumentClock>,
    values: Option<Controls<'a>>,
    mask: automation::TargetMask,
    base: &'a NonUniformBase,
}

#[derive(Clone, Copy)]
struct NonUniformBase {
    base_time_scale: f64,
    base_tone_alpha: Option<f64>,
    base_volume_gain: f32,
    base_transpose_st: f64,
    base_spread_pct: f64,
    base_glide_decay: f64,
    base_pitch_env_amount_pct: f64,
    base_filter_env_amount_st: f64,
    base_shaper_drive_pct: f64,
    base_shaper_wet_pct: f64,
    base_filter_drive_linear: f64,
    rate_f64: f64,
    step_per_hz: f64,
    needs_companion_beat: bool,
    needs_companion_transport: bool,
    base_targets: [f32; automation::TARGET_COUNT],
    base_filter_triplet: [f32; 3],
}

#[inline]
fn voice_is_finished(
    voice: &Voice,
    quality: bool,
    companion_active: bool,
    release_frames: u64,
) -> bool {
    if voice.gate.is_none() {
        return false;
    }
    if quality {
        voice.drain >= quality::TAIL as u32
    } else if companion_active {
        voice.machines.iter().all(|machine| {
            machine
                .as_ref()
                .is_some_and(|machine| machine.finished(voice.age))
        })
    } else {
        voice
            .gate
            .is_some_and(|gate| voice.age >= gate.saturating_add(release_frames))
    }
}

// Group order matches the private target catalog. Only a mapped patch
// needs these values, shared across every voice at a given sample.
#[derive(Clone, Copy, Default)]
struct EnvelopeFrame([[f32; automation::GROUP_WIDTH]; 7]);

impl EnvelopeFrame {
    fn read(
        groups: u8,
        values: Option<Controls<'_>>,
        mask: automation::TargetMask,
        offset: usize,
        base: &[f32; automation::TARGET_COUNT],
    ) -> Self {
        let mut frame = Self::default();
        for (group, adsr) in frame.0.iter_mut().enumerate() {
            if groups & (1 << group) == 0 {
                continue;
            }
            for (field, value) in adsr.iter_mut().enumerate() {
                let index = automation::CORE_COUNT + group * automation::GROUP_WIDTH + field;
                *value = Runtime::read_target(values, mask, index, offset).unwrap_or(base[index]);
            }
        }
        frame
    }

    fn apply(&self, voice: &mut Voice, factory: &Factory) {
        let groups = factory.envelope_groups;
        for (i, machine) in voice.machines.iter_mut().enumerate() {
            if groups & (1 << i) != 0
                && let Some(machine) = machine
            {
                machine.set_envelope(self.0[i], factory.rate);
            }
        }
        for (i, machine) in [
            &mut voice.pitch_env,
            &mut voice.filter_env,
            &mut voice.lfo_env,
        ]
        .into_iter()
        .enumerate()
        {
            if groups & (1 << (i + OPERATORS)) != 0
                && let Some(machine) = machine
            {
                machine.set_envelope(self.0[i + OPERATORS], factory.rate);
            }
        }
    }
}

impl Runtime {
    fn advance_constant_lfo(&mut self, delta: f64, frames: usize) {
        if delta == 0.0 {
            return;
        }
        // Keep the same rounding and wrap points across block partitions.
        for _ in 0..frames {
            let next = self.phase.0 + delta;
            self.phase.1 = self.phase.1.wrapping_add(next.floor() as u64);
            self.phase.0 = next.fract();
        }
    }

    pub(super) fn read_target(
        values: Option<Controls<'_>>,
        mask: automation::TargetMask,
        index: usize,
        offset: usize,
    ) -> Option<f32> {
        if (mask & (1_u128 << index)) == 0 {
            return None;
        }
        values?.sample(index, offset, None)
    }

    pub(super) fn process_inner(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        gains: &[hex_lattice::NativeInstrumentOccurrenceGain],
        values: Option<&dyn NativeParameterAutomation>,
        mask: automation::TargetMask,
    ) {
        if frames.is_empty() {
            return;
        }
        let base_targets = automation::base_target_values(&self.factory.settings);
        self.edits
            .begin(values, &self.last_targets, &base_targets, self.factory.rate);
        // A preview set before note-on owns the attack from its first sample.
        if self.edits.moving != 0 && self.is_quiescent() {
            self.edits.settle();
        }
        let edits = self.edits;
        self.edits.advance(frames.len());
        let supplied = mask;
        let mask = mask | edits.moving;
        let raw = values;
        let values = (raw.is_some() || edits.moving != 0).then_some(Controls {
            source: raw,
            supplied,
            edits: &edits,
            base: &base_targets,
        });
        const TONE_MASK: automation::TargetMask = 1 << automation::TONE_IDX;
        const VOLUME_MASK: automation::TargetMask = 1 << automation::VOLUME_IDX;
        const SPREAD_MASK: automation::TargetMask = 1 << automation::SPREAD_IDX;
        let base_time_scale = self.factory.settings.performance.time_rate();
        let base_tone_alpha = performance::tone_alpha_for(
            f64::from(self.factory.settings.performance.tone),
            self.factory.rate,
        );
        let base_volume_gain =
            performance::volume_gain_for(f64::from(self.factory.settings.performance.volume));
        let base_transpose_st = f64::from(self.factory.settings.pitch_perf.transpose);
        let base_spread_pct = f64::from(self.factory.settings.pitch_perf.spread);
        let base_glide_decay = pitch_perf::glide_decay_coeff(
            f64::from(self.factory.settings.pitch_perf.glide_time),
            self.factory.rate,
        );
        let base_pitch_env_amount_pct = f64::from(self.factory.settings.pitch_env.amount());
        let base_filter_env_amount_st = f64::from(self.factory.settings.filter_env.amount());
        let base_shaper_drive_pct = f64::from(self.factory.settings.filter_shaper.shaper_drive);
        let base_shaper_wet_pct = f64::from(self.factory.settings.filter_shaper.shaper_dry_wet);
        let base_filter_drive_linear = filter_shaper::filter_drive_linear(f64::from(
            self.factory.settings.filter_shaper.filter_drive,
        ));
        let pitch_env_active = self.factory.settings.pitch_env.enabled();
        let filter_env_active = self.factory.settings.filter.armed;
        let lfo_env_active =
            self.factory.settings.lfo.active() && self.factory.settings.lfo_ext.env_enabled();
        let output_stage_active = base_tone_alpha.is_some()
            || base_volume_gain != 1.0
            || base_spread_pct > 0.0
            || !self.spread_stage.is_quiescent()
            || !self.tone_filter.is_quiescent()
            || (mask & (TONE_MASK | VOLUME_MASK | SPREAD_MASK)) != 0;

        let mut cursor = 0;
        let mut voice_state = SubBlockVoiceState {
            voice_end: self
                .voices
                .iter()
                .take(self.voice_scan_end)
                .rposition(|voice| voice.id != 0)
                .map_or(0, |i| i + 1),
            has_fading: self.fading.iter().any(|fade| fade.remaining > 0),
        };
        let law = self.factory.settings.lfo;
        let rate_f64 = f64::from(self.factory.rate);
        let ext = self.factory.settings.lfo_ext;
        let constant_lfo = !law.active() || (!law.sync() && !ext.is_sync() && !ext.is_high());
        let delta = if law.active() && constant_lfo {
            law.rate() / rate_f64
        } else {
            0.0
        };
        if events.is_empty()
            && voice_state.voice_end == 0
            && !voice_state.has_fading
            && mask == 0
            && constant_lfo
            && !output_stage_active
            && self.elapsed >= self.frames
            && self.parameters.is_none()
            && self.filter.is_settled()
        {
            if self.factory.settings.global.active {
                self.voice_scan_end = 0;
            }
            self.advance_constant_lfo(delta, frames.len());
            self.filter.advance_by(frames.len() as u32);
            self.local_frame = self.local_frame.saturating_add(frames.len() as u64);
            self.last_targets = base_targets;
            return;
        }
        let companion = self.factory.settings.companion;
        let companion_active = self.factory.companion_active;
        let needs_companion_beat = companion.needs_clock()
            || self.factory.settings.pitch_env.needs_clock()
            || self
                .factory
                .settings
                .filter_env
                .needs_clock(self.factory.settings.filter.armed)
            || self
                .factory
                .settings
                .lfo_ext
                .needs_clock(self.factory.settings.lfo.active());
        let has_modulation = self.factory.configuration.has_modulation();
        let needs_companion_transport = companion.needs_running()
            || self.factory.settings.pitch_env.needs_running()
            || self
                .factory
                .settings
                .filter_env
                .needs_running(self.factory.settings.filter.armed)
            || self
                .factory
                .settings
                .lfo_ext
                .needs_running(self.factory.settings.lfo.active());
        let step_per_hz = (u64::MAX as f64 + 1.0) / rate_f64;
        let quality = self.factory.settings.global.active;
        let release_frames = self.factory.configuration.release_frames();
        let effective_filter_rate = if quality {
            self.factory.rate.saturating_mul(2)
        } else {
            self.factory.rate
        };
        let has_gains = !gains.is_empty();
        let base_filter_triplet = [
            base_targets[automation::FILTER_FREQ_IDX],
            base_targets[automation::FILTER_RES_IDX],
            base_targets[automation::FILTER_MORPH_IDX],
        ];
        let mut cached_filter: Option<([f32; 3], crate::operator_filter::Frame)> = None;
        let render_flags = SubBlockRenderFlags {
            quality,
            companion_active,
            pitch_env_active,
            filter_env_active,
            lfo_env_active,
            has_modulation,
            output_stage_active,
            has_gains,
            release_frames,
            effective_filter_rate,
        };
        let non_uniform_base = NonUniformBase {
            base_time_scale,
            base_tone_alpha,
            base_volume_gain,
            base_transpose_st,
            base_spread_pct,
            base_glide_decay,
            base_pitch_env_amount_pct,
            base_filter_env_amount_st,
            base_shaper_drive_pct,
            base_shaper_wet_pct,
            base_filter_drive_linear,
            rate_f64,
            step_per_hz,
            needs_companion_beat,
            needs_companion_transport,
            base_targets,
            base_filter_triplet,
        };

        let voice_controls = values
            .filter(|values| {
                mask & automation::VOICE_MASK != 0
                    && values.source.is_some_and(|v| v.has_voice_modulation())
            })
            .map(|values| VoiceControls {
                values,
                mask,
                base: &non_uniform_base,
            });
        let mut sub_start = 0;
        while sub_start < frames.len() {
            // Apply all MIDI events arriving at `sub_start` at their exact offset.
            let mut voices_changed = false;
            if events
                .get(cursor)
                .is_some_and(|event| event.frame_offset() == sub_start)
            {
                let beat = if needs_companion_beat {
                    clock.and_then(|clock| clock.beat_at_offset(sub_start))
                } else {
                    None
                };
                let running = if needs_companion_transport {
                    clock.and_then(|clock| clock.transport_is_running())
                } else {
                    None
                };
                if companion_active || pitch_env_active || filter_env_active || lfo_env_active {
                    let envelopes = (self.factory.envelope_groups != 0).then(|| {
                        EnvelopeFrame::read(
                            self.factory.envelope_groups,
                            values,
                            mask,
                            sub_start,
                            &base_targets,
                        )
                    });
                    for voice in self.voices.iter_mut().take(voice_state.voice_end) {
                        if voice.id != 0 {
                            if let Some(frame) = &envelopes {
                                frame.apply(voice, &self.factory);
                            }
                            let obs_age = if quality {
                                voice.envelope_age as u64
                            } else {
                                voice.age
                            };
                            if companion_active {
                                for machine in voice.machines.iter_mut().flatten() {
                                    let _ = machine.observe(obs_age, beat, running);
                                }
                            }
                            if let Some(pe) = &mut voice.pitch_env {
                                let _ = pe.observe(obs_age, beat, running);
                            }
                            if let Some(fe) = &mut voice.filter_env {
                                let _ = fe.observe(obs_age, beat, running);
                            }
                            if let Some(le) = &mut voice.lfo_env {
                                let _ = le.observe(obs_age, beat, running);
                            }
                        }
                    }
                }
                while let Some(event) = events.get(cursor) {
                    if event.frame_offset() != sub_start {
                        break;
                    }
                    let origin = clock
                        .and_then(|clock| clock.performance_frame_at_offset(sub_start))
                        .unwrap_or(self.local_frame);
                    let _ = self.apply(*event, origin, beat, running);
                    voices_changed = true;
                    cursor += 1;
                }
                if voices_changed {
                    voice_state.voice_end = self
                        .voices
                        .iter()
                        .rposition(|voice| voice.id != 0)
                        .map_or(0, |i| i + 1);
                    voice_state.has_fading = self.fading.iter().any(|fade| fade.remaining > 0);
                }
            }

            let next_event = events
                .get(cursor)
                .map_or(frames.len(), |event| event.frame_offset());
            let sub_end = next_event.min(sub_start + SUB_BLOCK).min(frames.len());
            if sub_end <= sub_start {
                break;
            }
            let sub_len = sub_end - sub_start;

            let uniform_subblock = mask == 0
                && self.factory.envelope_groups == 0
                // Only voice-local LFOs can share a single context. Legacy
                // free-running voices read the global phase at each sample.
                && constant_lfo
                && (!law.active() || quality || law.retrigger())
                && !needs_companion_beat
                && !needs_companion_transport
                && self.elapsed >= self.frames
                && self.parameters.is_none()
                && self.filter.is_settled();

            let slice_params = SubBlockSliceParams {
                voice_controls,
                envelopes: &[],
                sub_start,
                gains,
                voices_changed,
                flags: render_flags,
            };

            if uniform_subblock {
                let uniform_ctx = SubBlockSample {
                    beat: None,
                    voice_tempo: None,
                    running: None,
                    spectrum_amount: None,
                    parameters: self.factory.parameters(),
                    pitch_mod: None,
                    automated_filter_triplet: None,
                    automated_filter_frame: None,
                    filter_frame: self.filter.armed.then(|| self.filter.frame()),
                    phase: self.phase,
                    lfo_amount: law.amount(),
                    delta,
                    time_scale: base_time_scale,
                    tone_alpha: base_tone_alpha,
                    volume_gain: base_volume_gain,
                    transpose_st: base_transpose_st,
                    spread_pct: base_spread_pct,
                    glide_decay: base_glide_decay,
                    pitch_env_amount_pct: base_pitch_env_amount_pct,
                    filter_env_amount_st: base_filter_env_amount_st,
                    shaper_drive_pct: base_shaper_drive_pct,
                    shaper_wet_pct: base_shaper_wet_pct,
                    filter_drive_linear: base_filter_drive_linear,
                    pan_override: None,
                    base_filter_triplet,
                };
                self.advance_constant_lfo(delta, sub_len);
                self.filter.advance_by(sub_len as u32);
                self.local_frame = self.local_frame.saturating_add(sub_len as u64);
                self.render_subblock_slice(
                    &mut frames[sub_start..sub_end],
                    slice_params,
                    SubBlockSamples::Uniform(&uniform_ctx),
                    &mut voice_state,
                );
            } else {
                self.render_non_uniform_subblock(
                    &mut frames[sub_start..sub_end],
                    slice_params,
                    NonUniformInputs {
                        clock,
                        values,
                        mask,
                        base: &non_uniform_base,
                    },
                    &mut cached_filter,
                    &mut voice_state,
                );
            }

            sub_start = sub_end;
        }

        if quality {
            self.voice_scan_end = voice_state.voice_end;
        }
        // A frozen tail needs targets, not the interpolated audio values.
        self.last_targets = base_targets;
        if let Some(raw) = raw {
            for &id in raw.parameter_ids() {
                if let Some(index) = automation::target_index(id)
                    && let Some(ParameterValue::Float(target)) = raw.value_at(id, frames.len() - 1)
                    && target.is_finite()
                {
                    self.last_targets[index] = target;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sub_block_sample_stays_compact_without_inline_spectrum() {
        assert!(
            std::mem::size_of::<SubBlockSample>() <= 640,
            "SubBlockSample grew to {} bytes; keep Spectrum out of the per-sample array",
            std::mem::size_of::<SubBlockSample>()
        );
    }
}
