use super::super::voice::MixSpanParams;
use super::*;

pub(super) const GAIN_PAN_MASK: u32 = (1 << 0) | (1 << 1);
pub(super) const PITCH_MASK: u32 = (1 << 2) | (1 << 3);
pub(super) const REGION_MASK: u32 = (1 << 4) | (1 << 5) | (1 << 6) | (1 << 7);
pub(super) const ENV_MASK: u32 = (1 << 8) | (1 << 9) | (1 << 10) | (1 << 11);
pub(super) const FILTER_MASK: u32 = (1 << 12) | (1 << 13);
pub(super) const LFO_MASK: u32 = (1 << 14) | (1 << 15) | (1 << 16) | (1 << 17);
pub(super) const DYNAMIC_CURSOR_MASK: u32 =
    (1 << 2) | (1 << 3) | (1 << 4) | (1 << 5) | (1 << 6) | (1 << 7) | (1 << 11) | (1 << 15);

#[derive(Clone, Copy)]
pub(super) struct RegionModulation {
    pub(super) sample_start: Option<f32>,
    pub(super) sample_end: Option<f32>,
    pub(super) loop_start: Option<f32>,
    pub(super) loop_length: Option<f32>,
}

// Only controls with a separate signal path on each voice may opt in. Region
// edges, the latched envelope and the shared LFO keep their common values.
pub(in crate::sampler) const VOICE_MASK: u32 = GAIN_PAN_MASK | PITCH_MASK | FILTER_MASK;

struct VoiceValues<'a> {
    values: &'a dyn NativeParameterAutomation,
    voice: hex_lattice::ModulationVoice,
}

impl NativeParameterAutomation for VoiceValues<'_> {
    fn parameter_ids(&self) -> &[ParameterId] {
        self.values.parameter_ids()
    }

    fn value_at(&self, id: ParameterId, offset: usize) -> Option<ParameterValue> {
        self.values.voice_value_at(id, offset, self.voice)
    }
}

/// One clock read per frame, shared by every active and fading voice.
/// Dynamic preflight uses exactly the same lookup on its private cursors.
#[derive(Clone, Copy)]
pub(super) struct VoiceFrame<'a> {
    values: &'a dyn NativeParameterAutomation,
    mask: u32,
    offset: usize,
    tempo: Option<u32>,
}

impl<'a> VoiceFrame<'a> {
    pub(super) fn new(
        values: &'a dyn NativeParameterAutomation,
        mask: u32,
        offset: usize,
        clock: Option<&dyn NativeInstrumentClock>,
    ) -> Self {
        Self {
            values,
            mask: mask & VOICE_MASK,
            offset,
            tempo: clock.and_then(|clock| clock.tempo_micro_bpm_at_offset(offset)),
        }
    }

    fn sample(
        self,
        prepared: &PreparedSamplerRuntime,
        shared: &FrameModulation,
        cursor: &mut ActiveVoice,
    ) -> FrameModulation {
        let local = VoiceValues {
            values: self.values,
            voice: hex_lattice::ModulationVoice {
                occurrence_id: cursor.occurrence,
                age_frames: cursor.age,
                clock: cursor.modulation_clock,
            },
        };
        let controls = FrameModulation::sample(prepared, Some(&local), self.mask, self.offset);
        cursor.modulation_clock.advance(self.tempo);
        FrameModulation {
            gain_pan: controls.gain_pan,
            pitch_factor: controls.pitch_factor,
            filter_cutoff_hz: controls.filter_cutoff_hz,
            filter_resonance: controls.filter_resonance,
            ..*shared
        }
    }
}

/// Shared control values for one frame, optionally specialized for a voice.
#[derive(Clone, Copy, Default)]
pub(super) struct FrameModulation {
    pub(super) sync_increment: f64,
    pub(super) gain_pan: Option<[f64; 2]>,
    pub(super) pitch_factor: Option<f64>,
    pub(super) region: Option<RegionModulation>,
    pub(super) envelope: Option<envelope::PreparedEnvelope>,
    pub(super) filter_cutoff_hz: Option<f64>,
    pub(super) filter_resonance: Option<f64>,
    pub(super) lfo_rate_hz: Option<f64>,
    pub(super) lfo_pitch: Option<f64>,
    pub(super) lfo_filter: Option<f64>,
    pub(super) lfo_amp: Option<f64>,
}

impl FrameModulation {
    /// Share the derived coefficients only when the provider proves all
    /// offsets equivalent. Live inputs and changing lanes keep frame timing.
    pub(super) fn constant(
        prepared: &PreparedSamplerRuntime,
        values: &dyn NativeParameterAutomation,
        mask: u32,
        frames: usize,
    ) -> Option<Self> {
        if frames < 2 {
            return None;
        }
        let mut scratch = [None; PARAMETER_COUNT];
        let slots = scratch.get_mut(..values.parameter_ids().len())?;
        values
            .constant_block_values(frames, slots)
            .ok()?
            .then(|| Self::sample(prepared, Some(values), mask, 0))
    }

    pub(super) fn sample(
        prepared: &PreparedSamplerRuntime,
        values: Option<&dyn NativeParameterAutomation>,
        mask: u32,
        offset: usize,
    ) -> Self {
        let gain_pan = if (mask & GAIN_PAN_MASK) != 0 {
            let gain = SamplerRuntime::read_param(values, mask, GAIN, offset)
                .map_or(prepared.base_gain, |v| f64::from(v).clamp(0.0, 4.0));
            let pan = SamplerRuntime::read_param(values, mask, PAN, offset)
                .map_or(prepared.pan, |v| f64::from(v).clamp(-1.0, 1.0));
            let left = 1.0 - pan.max(0.0);
            let right = 1.0 + pan.min(0.0);
            Some([gain * left, gain * right])
        } else {
            None
        };

        let pitch_factor = if (mask & PITCH_MASK) != 0 {
            let transpose = SamplerRuntime::read_param(values, mask, TRANSPOSE, offset)
                .map_or(prepared.authored_pitch.transpose_semitones, |v| {
                    f64::from(v).clamp(-48.0, 48.0)
                });
            let detune = SamplerRuntime::read_param(values, mask, DETUNE, offset)
                .map_or(prepared.authored_pitch.detune_cents, |v| {
                    f64::from(v).clamp(-100.0, 100.0)
                });
            let delta_semitones = (transpose - prepared.authored_pitch.transpose_semitones)
                + (detune - prepared.authored_pitch.detune_cents) / 100.0;
            Some((delta_semitones / 12.0).exp2())
        } else {
            None
        };

        let region = if (mask & REGION_MASK) != 0 {
            Some(RegionModulation {
                sample_start: SamplerRuntime::read_param(values, mask, SAMPLE_START, offset),
                sample_end: SamplerRuntime::read_param(values, mask, SAMPLE_END, offset),
                loop_start: SamplerRuntime::read_param(values, mask, LOOP_START, offset),
                loop_length: SamplerRuntime::read_param(values, mask, LOOP_LENGTH, offset),
            })
        } else {
            None
        };

        let envelope = if (mask & ENV_MASK) != 0 {
            let env = Envelope {
                attack_seconds: SamplerRuntime::read_param(values, mask, ATTACK, offset)
                    .map_or(prepared.base_envelope.attack_seconds, |v| {
                        f64::from(v).clamp(0.0, 60.0)
                    }),
                decay_seconds: SamplerRuntime::read_param(values, mask, DECAY, offset)
                    .map_or(prepared.base_envelope.decay_seconds, |v| {
                        f64::from(v).clamp(0.0, 60.0)
                    }),
                sustain: SamplerRuntime::read_param(values, mask, SUSTAIN, offset)
                    .map_or(prepared.base_envelope.sustain, |v| {
                        f64::from(v).clamp(0.0, 1.0)
                    }),
                release_seconds: SamplerRuntime::read_param(values, mask, RELEASE, offset)
                    .map_or(prepared.base_envelope.release_seconds, |v| {
                        f64::from(v).clamp(0.0, 60.0)
                    }),
            };
            let hold_seconds =
                prepared.v4.amp_hold_frames as f64 / f64::from(prepared.v4.output_rate);
            env.prepare_with_v4(
                prepared.authored_pitch.output_rate,
                hold_seconds,
                f64::from(prepared.v4.amp_curve),
            )
            .ok()
            .map(|prepared_env| prepared_env.clamp_release_frames(prepared.tail))
        } else {
            None
        };

        let (filter_cutoff_hz, filter_resonance) = if (mask & FILTER_MASK) != 0 {
            (
                SamplerRuntime::read_param(values, mask, FILTER_CUTOFF, offset).map(|v| {
                    f64::from(v).clamp(v4::MIN_FILTER_CUTOFF_HZ, v4::MAX_FILTER_CUTOFF_HZ)
                }),
                SamplerRuntime::read_param(values, mask, FILTER_RESONANCE, offset)
                    .map(|v| f64::from(v).clamp(0.0, v4::MAX_FILTER_RESONANCE)),
            )
        } else {
            (None, None)
        };

        let (lfo_rate_hz, lfo_pitch, lfo_filter, lfo_amp) = if (mask & LFO_MASK) != 0 {
            (
                SamplerRuntime::read_param(values, mask, LFO_RATE, offset)
                    .map(|v| f64::from(v).clamp(v4::MIN_LFO_RATE_HZ, v4::MAX_LFO_RATE_HZ)),
                SamplerRuntime::read_param(values, mask, LFO_PITCH, offset)
                    .map(|v| f64::from(v).clamp(0.0, 24.0)),
                SamplerRuntime::read_param(values, mask, LFO_FILTER, offset)
                    .map(|v| f64::from(v).clamp(0.0, 48.0)),
                SamplerRuntime::read_param(values, mask, LFO_AMP, offset)
                    .map(|v| f64::from(v).clamp(0.0, 1.0)),
            )
        } else {
            (None, None, None, None)
        };

        Self {
            sync_increment: 0.,
            gain_pan,
            pitch_factor,
            region,
            envelope,
            filter_cutoff_hz,
            filter_resonance,
            lfo_rate_hz,
            lfo_pitch,
            lfo_filter,
            lfo_amp,
        }
    }

    pub(super) fn apply_to(
        &self,
        prepared: &PreparedSamplerRuntime,
        base: &VoiceCoefficients,
        velocity_gain: f64,
        base_channel_gain: [f64; 2],
    ) -> VoiceCoefficients {
        let mut note = *base;
        if let Some([left, right]) = self.gain_pan {
            note.channel_gain = [left * velocity_gain, right * velocity_gain];
        } else {
            note.channel_gain = base_channel_gain;
        }
        if let Some(factor) = self.pitch_factor {
            let scaled = (base.step as f64 * factor).round();
            let step = (scaled as u64).max(1);
            if step != note.step {
                note.step = step;
                note.kernel = super::super::interpolation::Kernel::for_rate_with_bank(
                    step as f64 / ONE as f64,
                    prepared.interpolation_bank,
                );
            }
        }
        if !prepared.is_slice_mode
            && let Some(RegionModulation {
                sample_start,
                sample_end,
                loop_start,
                loop_length,
            }) = self.region
        {
            let extent = base.expected_frames.max(1);
            let mut region = base.region;
            if let Some(s) = sample_start {
                region.start = ((f64::from(s).clamp(0.0, 1.0) * extent as f64).round() as usize)
                    .min(extent.saturating_sub(1));
            }
            if let Some(e) = sample_end {
                region.end = ((f64::from(e).clamp(0.0, 1.0) * extent as f64).round() as usize)
                    .clamp(1, extent);
            }
            if region.start >= region.end {
                region.start = region.end.saturating_sub(1);
            }
            note.region = region;
            let region_len = region.end.saturating_sub(region.start).max(1);
            if let Some((base_ls, base_le)) = base.loop_offsets {
                // `base.loop_offsets` is stored in reverse-playback coordinates when
                // `base.reverse` is set; convert back to forward region coordinates
                // before applying loop_start/loop_length modulation, then re-mirror.
                let base_region_len = base.region.end.saturating_sub(base.region.start).max(1);
                let (fwd_base_ls, fwd_base_le) = if base.reverse {
                    (
                        base_region_len.saturating_sub(base_le),
                        base_region_len.saturating_sub(base_ls),
                    )
                } else {
                    (base_ls, base_le)
                };
                let mut ls = fwd_base_ls.min(region_len.saturating_sub(1));
                let mut loop_len = fwd_base_le.saturating_sub(fwd_base_ls).max(1);
                if let Some(s) = loop_start {
                    ls = ((f64::from(s).clamp(0.0, 1.0) * region_len as f64).round() as usize)
                        .min(region_len.saturating_sub(1));
                }
                if let Some(l) = loop_length {
                    loop_len = ((f64::from(l).clamp(0.0, 1.0) * region_len as f64).round()
                        as usize)
                        .max(1);
                }
                let le = ls.saturating_add(loop_len).min(region_len);
                let ls = ls.min(le.saturating_sub(1));
                let le = le.max(ls.saturating_add(1));
                let (out_ls, out_le) = if base.reverse {
                    (region_len.saturating_sub(le), region_len.saturating_sub(ls))
                } else {
                    (ls, le)
                };
                note.loop_offsets = Some((out_ls, out_le));
                note.loop_crossfade = prepared
                    .requested_loop_crossfade
                    .min((out_le - out_ls).min(out_ls));
            }
        }
        if let Some(prepared_env) = self.envelope {
            note.envelope = prepared_env;
        }
        note
    }
}

impl SamplerRuntime {
    pub(super) fn present_mask(values: &dyn NativeParameterAutomation) -> u32 {
        let mut mask: u32 = 0;
        for &id in values.parameter_ids() {
            if let Some(index) = parameter_index(id) {
                mask |= 1_u32 << index;
            }
        }
        mask
    }

    pub(super) fn read_param(
        values: Option<&dyn NativeParameterAutomation>,
        mask: u32,
        id: ParameterId,
        offset: usize,
    ) -> Option<f32> {
        let index = parameter_index(id)?;
        if (mask & (1_u32 << index)) == 0 {
            return None;
        }
        match values?.value_at(id, offset) {
            Some(ParameterValue::Float(v)) if v.is_finite() => Some(v),
            _ => None,
        }
    }

    pub(super) fn voice_retired(
        cursor: &ActiveVoice,
        note: &VoiceCoefficients,
        max_release_tail: u64,
    ) -> bool {
        let looping = note.loop_offsets.is_some() && !cursor.loop_released;
        let source_ended =
            !looping && cursor.position >= (note.region.end - note.region.start) as u128 * ONE;
        let release_ended = cursor.gate.is_some_and(|gate| {
            let limit = match note.gate {
                GateMode::Gate => note.release_frames(),
                GateMode::Trigger => max_release_tail,
            };
            cursor.age.saturating_sub(gate) >= limit
        });
        source_ended || release_ended
    }

    pub(super) fn retire_zero_with_modulation(
        &self,
        active: &mut Active,
        fading: &mut Fading,
        fm: &FrameModulation,
    ) {
        let fade = self.prepared.steal_fade_frames();
        let max_tail = self.prepared.tail;
        for entry in active.iter_mut() {
            let Some(voice) = *entry else { continue };
            let Some(base_note) = voice.coefficients(&self.prepared) else {
                *entry = None;
                continue;
            };
            let note = fm.apply_to(
                &self.prepared,
                &base_note,
                voice.gain,
                base_note.channel_gain,
            );
            if Self::voice_retired(&voice, &note, max_tail) {
                *entry = None;
            }
        }
        for entry in fading.iter_mut() {
            let Some(item) = *entry else { continue };
            let Some(base_note) = item.voice.coefficients(&self.prepared) else {
                *entry = None;
                continue;
            };
            let note = fm.apply_to(
                &self.prepared,
                &base_note,
                item.voice.gain,
                base_note.channel_gain,
            );
            if Self::voice_retired(&item.voice, &note, max_tail)
                || item.voice.age.saturating_sub(item.start) >= fade
            {
                *entry = None;
            }
        }
    }

    pub(super) fn release_voice(
        &self,
        voice: &mut ActiveVoice,
        release_env: envelope::PreparedEnvelope,
    ) {
        if voice.gate.is_none() {
            voice.gate = Some(voice.age);
            voice.released_level = Some(release_env.held(voice.age));
            voice.dsp.filter_released_level = Some(self.prepared.v4.filter_env.held(voice.age));
            if self.prepared.v4.sustain_loop_release_tail
                && let Some(base_note) = voice.coefficients(&self.prepared)
                && base_note.loop_offsets.is_some()
                && let Some((wrapped, _)) = base_note.wrap_position(voice.position)
            {
                voice.position = wrapped;
                voice.loop_released = true;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn event_with_modulation(
        &self,
        active: &mut Active,
        fading: &mut Fading,
        midi: &mut MidiState,
        last_pitch: &mut Option<u8>,
        global_lfo_phase: f64,
        event: NativeInstrumentEvent,
        gain_at: &dyn Fn(u64) -> f64,
        fm: Option<&FrameModulation>,
    ) -> Result<(), Error> {
        let release_env = fm
            .and_then(|frame| frame.envelope)
            .unwrap_or(self.prepared.shared.envelope);
        if self.apply_midi_control(active, midi, event, release_env)? {
            if let Some(fm) = fm {
                self.retire_zero_with_modulation(active, fading, fm);
                return Ok(());
            }
            return self.advance(active, fading, midi, 0);
        }
        match event {
            NativeInstrumentEvent::ControlChange { .. }
            | NativeInstrumentEvent::PitchBend { .. }
            | NativeInstrumentEvent::NotePitchBend { .. }
            | NativeInstrumentEvent::NoteTimbre { .. }
            | NativeInstrumentEvent::NotePressure { .. }
            | NativeInstrumentEvent::Expression { .. } => {}
            NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                for voice in active
                    .iter_mut()
                    .flatten()
                    .filter(|voice| voice.occurrence == occurrence_id)
                {
                    if midi.sustain_pedal {
                        if voice.gate.is_none() {
                            voice.pedal_held = true;
                        }
                    } else {
                        self.release_voice(voice, release_env);
                    }
                }
            }
            NativeInstrumentEvent::NoteOn {
                occurrence_id,
                pitch,
                velocity,
                ..
            } => {
                if pitch > 127
                    || velocity > 127
                    || occurrence_id == 0
                    || active
                        .iter()
                        .flatten()
                        .any(|voice| voice.occurrence == occurrence_id)
                {
                    return Err(Error::InvalidEventBatch);
                }
                if velocity == 0 || !self.prepared.has_note(pitch) {
                    return Ok(());
                }
                // True Legato: glide an existing held voice to the new pitch
                // without retriggering envelopes, filter state, or sample cursor.
                if self.prepared.v4.voice_mode == v4::VoiceMode::Legato
                    && let Some(held) = active[..self.prepared.voices]
                        .iter_mut()
                        .flatten()
                        .find(|v| v.gate.is_none())
                {
                    let old_pitch = held.pitch;
                    held.occurrence = occurrence_id;
                    if self.prepared.is_slice_mode && held.pitch != pitch {
                        held.carried_end = None;
                    }
                    held.pitch = pitch;
                    if self.prepared.v4.glide_coeff > 0.0 {
                        held.dsp.glide_semitones += f32::from(old_pitch) - f32::from(pitch);
                    }
                    *last_pitch = Some(pitch);
                    if let Some(fm) = fm {
                        self.retire_zero_with_modulation(active, fading, fm);
                        return Ok(());
                    }
                    return self.advance(active, fading, midi, 0);
                }
                // Mono / Legato (fresh note) / Choke-self: de-click retire any
                // sounding voices before starting the new voice.
                if self.prepared.v4.steals_held_voices() {
                    for slot in &mut active[..self.prepared.voices] {
                        if let Some(voice) = slot.take() {
                            let target =
                                fading.iter().position(Option::is_none).unwrap_or_else(|| {
                                    fading
                                        .iter()
                                        .enumerate()
                                        .max_by_key(|(_, f)| {
                                            f.map_or(0, |item| {
                                                item.voice.age.saturating_sub(item.start)
                                            })
                                        })
                                        .map_or(0, |(idx, _)| idx)
                                });
                            fading[target] = Some(FadingVoice {
                                voice,
                                start: voice.age,
                                gain: gain_at(voice.occurrence),
                            });
                        }
                    }
                } else if !active[..self.prepared.voices].iter().any(Option::is_none) {
                    match self.steal(active, fading, gain_at) {
                        Steal::Stolen => {}
                        Steal::FadePoolFull => {
                            if let Some(fm) = fm {
                                self.retire_zero_with_modulation(active, fading, fm);
                                return Ok(());
                            }
                            return self.advance(active, fading, midi, 0);
                        }
                        Steal::AllHeld => return Err(Error::EventCapacityExceeded),
                    }
                }
                let entry = active[..self.prepared.voices]
                    .iter_mut()
                    .find(|entry| entry.is_none())
                    .ok_or(Error::EventCapacityExceeded)?;
                let glide_semitones = if self.prepared.v4.glide_coeff > 0.0 {
                    last_pitch.map_or(0.0, |prev| f32::from(prev) - f32::from(pitch))
                } else {
                    0.0
                };
                *last_pitch = Some(pitch);
                *entry = Some(ActiveVoice {
                    carried_end: None,
                    modulation_clock: Default::default(),
                    occurrence: occurrence_id,
                    pitch,
                    gain: 1.0 - self.prepared.velocity_amount
                        + self.prepared.velocity_amount * f64::from(velocity) / 127.0,
                    age: 0,
                    position: 0,
                    gate: None,
                    released_level: None,
                    pitch_offset_cents: 0,
                    timbre: 0,
                    pressure: 0,
                    pedal_held: false,
                    loop_released: false,
                    dsp: v4::VoiceDspState {
                        grain_reads: Default::default(),
                        filter_s1: [0.0; 2],
                        filter_s2: [0.0; 2],
                        filter_released_level: None,
                        glide_semitones,
                        lfo_phase: if self.prepared.v4.lfo_retrigger {
                            0.0
                        } else {
                            global_lfo_phase as f32
                        },
                        velocity_norm: f32::from(velocity) / 127.0,
                    },
                });
            }
        }
        if let Some(fm) = fm {
            self.retire_zero_with_modulation(active, fading, fm);
            Ok(())
        } else {
            self.advance(active, fading, midi, 0)
        }
    }

    pub(super) fn advance_dynamic_frame(
        &self,
        active: &mut Active,
        fading: &mut Fading,
        midi: &MidiState,
        fm: &FrameModulation,
        fade: u64,
        voice_frame: Option<VoiceFrame<'_>>,
    ) {
        let max_tail = self.prepared.tail;
        for entry in active.iter_mut() {
            let Some(mut cursor) = *entry else { continue };
            let Some(base_note) = cursor.coefficients(&self.prepared) else {
                *entry = None;
                continue;
            };
            let local = voice_frame.map(|frame| frame.sample(&self.prepared, fm, &mut cursor));
            let fm = local.as_ref().unwrap_or(fm);
            let note = fm.apply_to(
                &self.prepared,
                &base_note,
                cursor.gain,
                base_note.channel_gain,
            );
            if Self::voice_retired(&cursor, &note, max_tail) {
                *entry = None;
                continue;
            }
            cursor.age = cursor.age.saturating_add(1);
            let step = midi.effective_step(
                note.step,
                cursor.pitch_offset_cents,
                self.prepared.v4.pitch_bend_range,
            );
            let step = self
                .prepared
                .v4
                .transport_step(&note, step, fm.sync_increment);
            cursor.position = cursor.position.saturating_add(u128::from(step));
            *entry = (!Self::voice_retired(&cursor, &note, max_tail)).then_some(cursor);
        }
        for entry in fading.iter_mut() {
            let Some(mut item) = *entry else { continue };
            let Some(base_note) = item.voice.coefficients(&self.prepared) else {
                *entry = None;
                continue;
            };
            let local = voice_frame.map(|frame| frame.sample(&self.prepared, fm, &mut item.voice));
            let fm = local.as_ref().unwrap_or(fm);
            let note = fm.apply_to(
                &self.prepared,
                &base_note,
                item.voice.gain,
                base_note.channel_gain,
            );
            if Self::voice_retired(&item.voice, &note, max_tail)
                || item.voice.age.saturating_sub(item.start) >= fade
            {
                *entry = None;
                continue;
            }
            item.voice.age = item.voice.age.saturating_add(1);
            let step = midi.effective_step(
                note.step,
                item.voice.pitch_offset_cents,
                self.prepared.v4.pitch_bend_range,
            );
            let step = self
                .prepared
                .v4
                .transport_step(&note, step, fm.sync_increment);
            item.voice.position = item.voice.position.saturating_add(u128::from(step));
            *entry = (!Self::voice_retired(&item.voice, &note, max_tail)
                && item.voice.age.saturating_sub(item.start) < fade)
                .then_some(item);
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn mix_v4_voice_frame(
        &self,
        frame: &mut StereoFrame,
        pcm: hex_lattice::DeviceResourcePcm<'_>,
        cursor: &mut ActiveVoice,
        note: &mut VoiceCoefficients,
        midi: &MidiState,
        fm: &FrameModulation,
        gain: f64,
        global_lfo_phase: f64,
        lfo_inc: f64,
    ) -> u64 {
        let v4 = &self.prepared.v4;
        if cursor.loop_released {
            note.loop_offsets = None;
            note.loop_crossfade = 0;
        }
        let lfo_phase = if v4.lfo_retrigger {
            f64::from(cursor.dsp.lfo_phase)
        } else {
            global_lfo_phase
        };
        let lfo_val = v4.lfo_shape.sample(lfo_phase);
        let mw_norm = f64::from(midi.cc_mod_wheel) / 127.0;
        let mw_scale = 1.0 + f64::from(v4.mod_wheel_depth) * mw_norm;
        let eff_lfo_pitch = fm
            .lfo_pitch
            .unwrap_or_else(|| f64::from(v4.lfo_pitch_semitones));
        let eff_lfo_filter = fm
            .lfo_filter
            .unwrap_or_else(|| f64::from(v4.lfo_filter_semitones));
        let eff_lfo_amp = fm.lfo_amp.unwrap_or_else(|| f64::from(v4.lfo_amp_depth));
        let direct_mw_vibrato = if v4.mod_wheel_depth > 0.0
            && eff_lfo_pitch == 0.0
            && eff_lfo_filter == 0.0
            && eff_lfo_amp == 0.0
            && v4.filter_mode == v4::FilterMode::Off
        {
            f64::from(v4.mod_wheel_depth) * mw_norm
        } else {
            0.0
        };
        let extra_semi = v4.pitch_env_at(cursor.age)
            + f64::from(cursor.dsp.glide_semitones)
            + (eff_lfo_pitch * mw_scale + direct_mw_vibrato) * lfo_val;
        let step =
            self.prepared
                .apply_effective_step(note, midi, cursor.pitch_offset_cents, extra_semi);
        let gate = cursor.gate.unwrap_or(u64::MAX);
        let filter_active = v4.filter_mode != v4::FilterMode::Off;
        let midi_gain = midi.gain_multiplier(cursor.timbre, cursor.pressure, filter_active);
        let read = |position| {
            note.sample_f64_at_position_with_release(
                pcm,
                cursor.age,
                gate,
                cursor.released_level,
                position,
            )
        };
        let advance = v4.transport_step(note, step, fm.sync_increment);
        let mut sample = if v4.grains.enabled {
            let (sample, reads) = v4.grain_mix(cursor, note, step, advance, read);
            cursor.dsp.grain_reads = reads;
            sample
        } else if fm.sync_increment > 0. {
            cursor.stretch(step, advance, v4.output_rate, read)
        } else {
            read(cursor.position)
        };
        if filter_active {
            sample = v4.process_filter(
                sample,
                &mut cursor.dsp,
                cursor.pitch,
                cursor.age,
                gate,
                lfo_val,
                fm.filter_cutoff_hz,
                fm.filter_resonance,
                fm.lfo_filter,
                cursor.timbre.max(midi.cc_timbre),
                midi.cc_mod_wheel,
            );
        }
        let amp_depth = (eff_lfo_amp * mw_scale).clamp(0.0, 1.0);
        let lfo_amp = 1.0 - amp_depth * (0.5 - 0.5 * lfo_val);
        let pan_shift = (f64::from(v4.lfo_pan_depth) * lfo_val).clamp(-1.0, 1.0);
        let pan_l = 1.0 - pan_shift.max(0.0);
        let pan_r = 1.0 + pan_shift.min(0.0);
        let scale = gain * midi_gain * lfo_amp;
        let max_f32 = f64::from(f32::MAX);
        if sample[0].is_finite() && sample[1].is_finite() {
            frame[0] =
                (f64::from(frame[0]) + sample[0] * scale * pan_l).clamp(-max_f32, max_f32) as f32;
            frame[1] =
                (f64::from(frame[1]) + sample[1] * scale * pan_r).clamp(-max_f32, max_f32) as f32;
        }
        if v4.glide_coeff > 0.0 && cursor.dsp.glide_semitones != 0.0 {
            cursor.dsp.glide_semitones *= v4.glide_coeff;
            if cursor.dsp.glide_semitones.abs() < 1.0e-4 {
                cursor.dsp.glide_semitones = 0.0;
            }
        }
        if v4.lfo_retrigger {
            cursor.dsp.lfo_phase =
                ((f64::from(cursor.dsp.lfo_phase) + lfo_inc).rem_euclid(1.0)) as f32;
        }
        advance
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn process_with_gains<const MODULATED: bool>(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        gains: &[NativeInstrumentOccurrenceGain],
        resources: &dyn DeviceResources,
        values: Option<&dyn NativeParameterAutomation>,
        mask: u32,
        clock: Option<&dyn NativeInstrumentClock>,
    ) {
        let pcm = (0..resources
            .len()
            .min(hex_lattice_contract::MAX_DEVICE_ASSET_REFERENCES))
            .filter_map(|index| resources.get(index))
            .find(|view| self.prepared.source.matches(*view));
        let Some(view) = pcm else { return };
        if events.is_empty() && self.is_quiescent() {
            if MODULATED && !frames.is_empty() {
                self.record_last_targets(values, mask, frames.len() - 1);
            }
            return;
        }
        let mut active = self.active;
        let mut fading = self.fading;
        let mut midi = self.midi;
        let mut last_pitch = self.last_pitch;
        let mut global_lfo_phase = self.global_lfo_phase;
        let fade_u64 = self.prepared.steal_fade_frames();
        let fade = fade_u64 as f64;
        let mut next = 0;

        let mut last_region = None;
        let use_per_sample = MODULATED || self.prepared.v4.needs_per_sample_v4();
        if use_per_sample {
            // Frame-major modulated / v4 DSP pass: evaluates global parameters
            // and LFO once per sample across all active and steal-fading voices,
            // bounds RELEASE by `max_release_tail_frames()`, and never aborts
            // mid-block on voice limit when modulated.
            let base_lfo_inc = f64::from(self.prepared.v4.lfo_inc);
            let inv_output_rate = 1.0 / f64::from(self.prepared.v4.output_rate);
            let use_v4_mix =
                self.prepared.v4.needs_per_sample_v4() || (mask & (FILTER_MASK | LFO_MASK)) != 0;
            let per_voice = values.filter(|values| values.has_voice_modulation());
            let constant = values.and_then(|values| {
                FrameModulation::constant(&self.prepared, values, mask, frames.len())
            });
            for (offset, frame) in frames.iter_mut().enumerate() {
                let mut fm = if MODULATED {
                    constant.unwrap_or_else(|| {
                        FrameModulation::sample(&self.prepared, values, mask, offset)
                    })
                } else {
                    FrameModulation::default()
                };
                if self.prepared.v4.sync_beats > 0. {
                    fm.sync_increment = self.prepared.v4.sync_increment(clock, offset);
                }
                let voice_frame =
                    per_voice.map(|values| VoiceFrame::new(values, mask, offset, clock));
                last_region = fm.region;
                let lfo_inc = fm
                    .lfo_rate_hz
                    .map_or(base_lfo_inc, |hz| hz * inv_output_rate);
                let gain_at = |occurrence: u64| {
                    gains
                        .binary_search_by_key(&occurrence, |gain| gain.occurrence_id())
                        .ok()
                        .map_or(1.0, |index| gains[index].value_at_offset(offset as u64))
                };
                while events
                    .get(next)
                    .is_some_and(|event| event.frame_offset() == offset)
                {
                    let res = self.event_with_modulation(
                        &mut active,
                        &mut fading,
                        &mut midi,
                        &mut last_pitch,
                        global_lfo_phase,
                        events[next],
                        &gain_at,
                        MODULATED.then_some(&fm),
                    );
                    if !MODULATED && res.is_err() {
                        return;
                    }
                    next += 1;
                }
                let max_tail = self.prepared.tail;
                for entry in &mut active {
                    let Some(mut cursor) = *entry else { continue };
                    let Some(base_note) = cursor.coefficients(&self.prepared) else {
                        *entry = None;
                        continue;
                    };
                    let base_gain = [
                        base_note.channel_gain[0] * cursor.gain,
                        base_note.channel_gain[1] * cursor.gain,
                    ];
                    let local =
                        voice_frame.map(|frame| frame.sample(&self.prepared, &fm, &mut cursor));
                    let fm = local.as_ref().unwrap_or(&fm);
                    let mut note = if MODULATED {
                        fm.apply_to(&self.prepared, &base_note, cursor.gain, base_gain)
                    } else {
                        let mut n = base_note;
                        n.channel_gain = base_gain;
                        n
                    };
                    if Self::voice_retired(&cursor, &note, max_tail) {
                        *entry = None;
                        continue;
                    }
                    let step = if use_v4_mix {
                        let occ_gain = gain_at(cursor.occurrence);
                        self.mix_v4_voice_frame(
                            frame,
                            view.pcm,
                            &mut cursor,
                            &mut note,
                            &midi,
                            fm,
                            occ_gain,
                            global_lfo_phase,
                            lfo_inc,
                        )
                    } else {
                        let step = self.prepared.apply_effective_step(
                            &mut note,
                            &midi,
                            cursor.pitch_offset_cents,
                            0.0,
                        );
                        let gain = gain_at(cursor.occurrence)
                            * midi.gain_multiplier(cursor.timbre, cursor.pressure, false);
                        Self::mix_prepared(frame, view.pcm, &cursor, gain, &note);
                        step
                    };
                    cursor.age = cursor.age.saturating_add(1);
                    cursor.position = cursor.position.saturating_add(u128::from(step));
                    *entry = (!Self::voice_retired(&cursor, &note, max_tail)).then_some(cursor);
                }
                for entry in &mut fading {
                    let Some(mut item) = *entry else { continue };
                    let Some(base_note) = item.voice.coefficients(&self.prepared) else {
                        *entry = None;
                        continue;
                    };
                    let base_gain = [
                        base_note.channel_gain[0] * item.voice.gain,
                        base_note.channel_gain[1] * item.voice.gain,
                    ];
                    let local =
                        voice_frame.map(|frame| frame.sample(&self.prepared, &fm, &mut item.voice));
                    let fm = local.as_ref().unwrap_or(&fm);
                    let mut note = if MODULATED {
                        fm.apply_to(&self.prepared, &base_note, item.voice.gain, base_gain)
                    } else {
                        let mut n = base_note;
                        n.channel_gain = base_gain;
                        n
                    };
                    if Self::voice_retired(&item.voice, &note, max_tail)
                        || item.voice.age.saturating_sub(item.start) >= fade_u64
                    {
                        *entry = None;
                        continue;
                    }
                    let declick = 1.0 - item.voice.age.saturating_sub(item.start) as f64 / fade;
                    let step = if use_v4_mix {
                        self.mix_v4_voice_frame(
                            frame,
                            view.pcm,
                            &mut item.voice,
                            &mut note,
                            &midi,
                            fm,
                            item.gain * declick,
                            global_lfo_phase,
                            lfo_inc,
                        )
                    } else {
                        let step = self.prepared.apply_effective_step(
                            &mut note,
                            &midi,
                            item.voice.pitch_offset_cents,
                            0.0,
                        );
                        let midi_gain =
                            midi.gain_multiplier(item.voice.timbre, item.voice.pressure, false);
                        Self::mix_prepared(
                            frame,
                            view.pcm,
                            &item.voice,
                            item.gain * declick * midi_gain,
                            &note,
                        );
                        step
                    };
                    item.voice.age = item.voice.age.saturating_add(1);
                    item.voice.position = item.voice.position.saturating_add(u128::from(step));
                    *entry = (!Self::voice_retired(&item.voice, &note, max_tail)
                        && item.voice.age.saturating_sub(item.start) < fade_u64)
                        .then_some(item);
                }
                global_lfo_phase = (global_lfo_phase + lfo_inc).rem_euclid(1.0);
            }
        } else {
            let mut offset = 0;
            while offset < frames.len() {
                let gain_at = |occurrence: u64| {
                    gains
                        .binary_search_by_key(&occurrence, |gain| gain.occurrence_id())
                        .ok()
                        .map_or(1.0, |index| gains[index].value_at_offset(offset as u64))
                };
                while events
                    .get(next)
                    .is_some_and(|event| event.frame_offset() == offset)
                {
                    if self
                        .event(
                            &mut active,
                            &mut fading,
                            &mut midi,
                            &mut last_pitch,
                            global_lfo_phase,
                            events[next],
                            &gain_at,
                        )
                        .is_err()
                    {
                        return;
                    }
                    next += 1;
                }
                let end = events
                    .get(next)
                    .map_or(frames.len(), |event| event.frame_offset());
                if end <= offset || end > frames.len() {
                    return;
                }
                let span = end - offset;
                for entry in &mut active {
                    let Some(voice) = *entry else { continue };
                    let Some(base_note) = voice.coefficients(&self.prepared) else {
                        *entry = None;
                        continue;
                    };
                    let mut note = base_note;
                    for channel_gain in &mut note.channel_gain {
                        *channel_gain *= voice.gain;
                    }
                    let effective_step = self.prepared.apply_effective_step(
                        &mut note,
                        &midi,
                        voice.pitch_offset_cents,
                        0.0,
                    );
                    let midi_gain = midi.gain_multiplier(voice.timbre, voice.pressure, false);
                    let gain_index = gains
                        .binary_search_by_key(&voice.occurrence, |gain| gain.occurrence_id())
                        .ok();
                    let Ok(count) = self.sounding_frames(&voice, &midi, span, None) else {
                        return;
                    };
                    let mut final_voice = voice;
                    let Ok(alive) = self.advance_voice(&mut final_voice, &midi, span as u64) else {
                        return;
                    };
                    if let Some(index) = gain_index {
                        let mut cursor = voice;
                        for (relative, frame) in
                            frames[offset..offset + count].iter_mut().enumerate()
                        {
                            let gain = gains[index].value_at_offset((offset + relative) as u64)
                                * midi_gain;
                            Self::mix_prepared(frame, view.pcm, &cursor, gain, &note);
                            cursor.age = cursor.age.wrapping_add(1);
                            cursor.position =
                                cursor.position.wrapping_add(u128::from(effective_step));
                        }
                    } else {
                        note.mix_span_constant_gain(
                            view.pcm,
                            MixSpanParams {
                                start_age: voice.age,
                                gate_frames: voice.gate.unwrap_or(u64::MAX),
                                released_level: voice.released_level,
                                start_position: voice.position,
                                step: effective_step,
                                gain: midi_gain,
                            },
                            &mut frames[offset..offset + count],
                        );
                    }
                    *entry = alive.then_some(final_voice);
                }
                for entry in &mut fading {
                    let Some(item) = *entry else { continue };
                    let Some(base_note) = item.voice.coefficients(&self.prepared) else {
                        *entry = None;
                        continue;
                    };
                    let mut note = base_note;
                    for channel_gain in &mut note.channel_gain {
                        *channel_gain *= item.voice.gain;
                    }
                    let effective_step = self.prepared.apply_effective_step(
                        &mut note,
                        &midi,
                        item.voice.pitch_offset_cents,
                        0.0,
                    );
                    let midi_gain =
                        midi.gain_multiplier(item.voice.timbre, item.voice.pressure, false);
                    let Ok(count) =
                        self.sounding_frames(&item.voice, &midi, span, Some(item.start))
                    else {
                        return;
                    };
                    let mut final_item = item;
                    let Ok(alive) = self.advance_voice(&mut final_item.voice, &midi, span as u64)
                    else {
                        return;
                    };
                    let mut cursor = item.voice;
                    for frame in &mut frames[offset..offset + count] {
                        let declick = 1.0 - cursor.age.saturating_sub(item.start) as f64 / fade;
                        Self::mix_prepared(
                            frame,
                            view.pcm,
                            &cursor,
                            item.gain * declick * midi_gain,
                            &note,
                        );
                        cursor.age = cursor.age.wrapping_add(1);
                        cursor.position = cursor.position.wrapping_add(u128::from(effective_step));
                    }
                    *entry = (alive && final_item.voice.age.saturating_sub(item.start) < fade_u64)
                        .then_some(final_item);
                }
                offset = end;
            }
        }
        self.active = active;
        self.fading = fading;
        self.midi = midi;
        self.last_pitch = last_pitch;
        self.global_lfo_phase = global_lfo_phase;
        if !frames.is_empty() {
            self.last_region = last_region;
            if MODULATED {
                self.record_last_targets(values, mask, frames.len() - 1);
            } else {
                self.last_targets = self.prepared.base_targets();
            }
        }
    }

    pub(super) fn record_last_targets(
        &mut self,
        values: Option<&dyn NativeParameterAutomation>,
        mask: u32,
        last_offset: usize,
    ) {
        let defaults = self.prepared.base_targets();
        for (index, descriptor) in DESCRIPTORS.iter().enumerate() {
            self.last_targets[index] = Self::read_param(values, mask, descriptor.id, last_offset)
                .unwrap_or(defaults[index]);
        }
    }

    #[cfg(test)]
    pub(super) fn mix(
        &self,
        frame: &mut StereoFrame,
        pcm: hex_lattice::DeviceResourcePcm<'_>,
        voice: &ActiveVoice,
        gain: f64,
    ) {
        let Some(mut note) = voice.coefficients(&self.prepared) else {
            return;
        };
        for channel_gain in &mut note.channel_gain {
            *channel_gain *= voice.gain;
        }
        Self::mix_prepared(frame, pcm, voice, gain, &note);
    }

    pub(super) fn mix_prepared(
        frame: &mut StereoFrame,
        pcm: hex_lattice::DeviceResourcePcm<'_>,
        voice: &ActiveVoice,
        gain: f64,
        note: &VoiceCoefficients,
    ) {
        let sample = note.sample_at_position_with_release(
            pcm,
            voice.age,
            voice.gate.unwrap_or(u64::MAX),
            voice.released_level,
            voice.position,
        );
        for channel in 0..2 {
            frame[channel] = (f64::from(frame[channel]) + f64::from(sample[channel]) * gain)
                .clamp(-f64::from(f32::MAX), f64::from(f32::MAX))
                as f32;
        }
    }
}
