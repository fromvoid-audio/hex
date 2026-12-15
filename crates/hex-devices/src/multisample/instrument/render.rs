//! Block/chunk voice rendering and linear PCM interpolation for
//! [`super::MultisampleInstrumentRuntime`].

use super::MAX_VOICES;
use super::runtime::{ActiveVoice, FadingVoice, MultisampleInstrumentRuntime};
use hex_lattice::{
    DeviceResourcePcm, DeviceResources, MutableInstrumentRuntime, NativeInstrumentEvent,
    NativeInstrumentOccurrenceGain, StereoFrame,
};

const RENDER_CHUNK_FRAMES: usize = 256;

#[derive(Clone, Copy)]
struct VoiceChunkGains {
    master_gain: f64,
    midi_gain: f64,
}

#[inline]
fn interpolate_stereo(pcm: &[[f32; 2]], position: f64) -> [f64; 2] {
    let floor = position.floor();
    let idx = floor as usize;
    let frac = position - floor;
    let a = pcm.get(idx).copied().unwrap_or([0.0; 2]);
    let b = pcm.get(idx + 1).copied().unwrap_or([0.0; 2]);
    [
        f64::from(a[0]) + (f64::from(b[0]) - f64::from(a[0])) * frac,
        f64::from(a[1]) + (f64::from(b[1]) - f64::from(a[1])) * frac,
    ]
}

#[inline]
fn interpolate_mono(pcm: &[f32], position: f64) -> [f64; 2] {
    let floor = position.floor();
    let idx = floor as usize;
    let frac = position - floor;
    let a = f64::from(pcm.get(idx).copied().unwrap_or(0.0));
    let b = f64::from(pcm.get(idx + 1).copied().unwrap_or(0.0));
    let v = a + (b - a) * frac;
    [v, v]
}

impl MultisampleInstrumentRuntime {
    #[inline]
    fn occurrence_gain_at(
        gains: &[NativeInstrumentOccurrenceGain],
        occurrence_id: u64,
        frame_offset: usize,
    ) -> f64 {
        if gains.is_empty() {
            return 1.0;
        }
        gains
            .binary_search_by_key(&occurrence_id, |g| g.occurrence_id())
            .ok()
            .map_or(1.0, |idx| gains[idx].value_at_offset(frame_offset as u64))
    }

    #[inline]
    fn voice_env(voice: &ActiveVoice) -> f64 {
        match voice.gate_age {
            None => 1.0,
            Some(gate) => {
                let rel = voice.age.saturating_sub(gate);
                if voice.release_frames == 0 || rel >= voice.release_frames {
                    0.0
                } else {
                    1.0 - (rel as f64 / voice.release_frames as f64)
                }
            }
        }
    }

    #[inline]
    fn render_active_voice_chunk(
        voice: &mut ActiveVoice,
        pcm: DeviceResourcePcm<'_>,
        gains: VoiceChunkGains,
        gain_entry: Option<&NativeInstrumentOccurrenceGain>,
        chunk_start: usize,
        acc: &mut [[f64; 2]],
    ) -> bool {
        let VoiceChunkGains {
            master_gain,
            midi_gain,
        } = gains;
        let midi_gain = midi_gain * voice.expression_gain();
        let vel = f64::from(voice.velocity) / 127.0;
        let zone_gain = voice.zone_gain;
        let step = voice.effective_step;
        let source_frames_f64 = voice.source_frames as f64;
        let release_frames = voice.release_frames;

        if voice.gate_age.is_none() && gain_entry.is_none() && !acc.is_empty() {
            let scale = ((zone_gain * vel) * master_gain) * midi_gain;
            let n = acc.len();
            let start_pos = voice.position;
            let last_pos = start_pos + step * ((n - 1) as f64);
            let next_pos = start_pos + step * (n as f64);
            match pcm {
                DeviceResourcePcm::Stereo(stereo)
                    if start_pos >= 0.0
                        && step >= 0.0
                        && next_pos < source_frames_f64
                        && last_pos < (stereo.len().saturating_sub(1)) as f64 =>
                {
                    let max_idx = (last_pos.floor() as usize).min(stereo.len().saturating_sub(2));
                    let slice = &stereo[..max_idx + 2];
                    let mut frame_index = 0_usize;
                    let mut chunks = acc.chunks_exact_mut(4);
                    for chunk in &mut chunks {
                        let p0 = start_pos + step * (frame_index as f64);
                        let p1 = start_pos + step * ((frame_index + 1) as f64);
                        let p2 = start_pos + step * ((frame_index + 2) as f64);
                        let p3 = start_pos + step * ((frame_index + 3) as f64);
                        frame_index += 4;

                        let f0 = p0.floor();
                        let f1 = p1.floor();
                        let f2 = p2.floor();
                        let f3 = p3.floor();

                        let i0 = (f0 as usize).min(max_idx);
                        let i1 = (f1 as usize).min(max_idx);
                        let i2 = (f2 as usize).min(max_idx);
                        let i3 = (f3 as usize).min(max_idx);

                        let r0 = p0 - f0;
                        let r1 = p1 - f1;
                        let r2 = p2 - f2;
                        let r3 = p3 - f3;

                        let a0 = slice[i0];
                        let b0 = slice[i0 + 1];
                        let a1 = slice[i1];
                        let b1 = slice[i1 + 1];
                        let a2 = slice[i2];
                        let b2 = slice[i2 + 1];
                        let a3 = slice[i3];
                        let b3 = slice[i3 + 1];

                        chunk[0][0] +=
                            (f64::from(a0[0]) + (f64::from(b0[0]) - f64::from(a0[0])) * r0) * scale;
                        chunk[0][1] +=
                            (f64::from(a0[1]) + (f64::from(b0[1]) - f64::from(a0[1])) * r0) * scale;
                        chunk[1][0] +=
                            (f64::from(a1[0]) + (f64::from(b1[0]) - f64::from(a1[0])) * r1) * scale;
                        chunk[1][1] +=
                            (f64::from(a1[1]) + (f64::from(b1[1]) - f64::from(a1[1])) * r1) * scale;
                        chunk[2][0] +=
                            (f64::from(a2[0]) + (f64::from(b2[0]) - f64::from(a2[0])) * r2) * scale;
                        chunk[2][1] +=
                            (f64::from(a2[1]) + (f64::from(b2[1]) - f64::from(a2[1])) * r2) * scale;
                        chunk[3][0] +=
                            (f64::from(a3[0]) + (f64::from(b3[0]) - f64::from(a3[0])) * r3) * scale;
                        chunk[3][1] +=
                            (f64::from(a3[1]) + (f64::from(b3[1]) - f64::from(a3[1])) * r3) * scale;
                    }
                    for dst in chunks.into_remainder() {
                        let pos = start_pos + step * (frame_index as f64);
                        frame_index += 1;
                        let floor = pos.floor();
                        let idx = (floor as usize).min(max_idx);
                        let frac = pos - floor;
                        let a = slice[idx];
                        let b = slice[idx + 1];
                        let s0 = f64::from(a[0]) + (f64::from(b[0]) - f64::from(a[0])) * frac;
                        let s1 = f64::from(a[1]) + (f64::from(b[1]) - f64::from(a[1])) * frac;
                        dst[0] += s0 * scale;
                        dst[1] += s1 * scale;
                    }
                    voice.position = next_pos;
                    voice.age = voice.age.saturating_add(n as u64);
                    return voice.position < source_frames_f64;
                }
                DeviceResourcePcm::Mono(mono)
                    if start_pos >= 0.0
                        && step >= 0.0
                        && next_pos < source_frames_f64
                        && last_pos < (mono.len().saturating_sub(1)) as f64 =>
                {
                    let max_idx = (last_pos.floor() as usize).min(mono.len().saturating_sub(2));
                    let slice = &mono[..max_idx + 2];
                    let mut frame_index = 0_usize;
                    let mut chunks = acc.chunks_exact_mut(4);
                    for chunk in &mut chunks {
                        let p0 = start_pos + step * (frame_index as f64);
                        let p1 = start_pos + step * ((frame_index + 1) as f64);
                        let p2 = start_pos + step * ((frame_index + 2) as f64);
                        let p3 = start_pos + step * ((frame_index + 3) as f64);
                        frame_index += 4;

                        let f0 = p0.floor();
                        let f1 = p1.floor();
                        let f2 = p2.floor();
                        let f3 = p3.floor();

                        let i0 = (f0 as usize).min(max_idx);
                        let i1 = (f1 as usize).min(max_idx);
                        let i2 = (f2 as usize).min(max_idx);
                        let i3 = (f3 as usize).min(max_idx);

                        let r0 = p0 - f0;
                        let r1 = p1 - f1;
                        let r2 = p2 - f2;
                        let r3 = p3 - f3;

                        let a0 = f64::from(slice[i0]);
                        let b0 = f64::from(slice[i0 + 1]);
                        let a1 = f64::from(slice[i1]);
                        let b1 = f64::from(slice[i1 + 1]);
                        let a2 = f64::from(slice[i2]);
                        let b2 = f64::from(slice[i2 + 1]);
                        let a3 = f64::from(slice[i3]);
                        let b3 = f64::from(slice[i3 + 1]);

                        let o0 = (a0 + (b0 - a0) * r0) * scale;
                        let o1 = (a1 + (b1 - a1) * r1) * scale;
                        let o2 = (a2 + (b2 - a2) * r2) * scale;
                        let o3 = (a3 + (b3 - a3) * r3) * scale;

                        chunk[0][0] += o0;
                        chunk[0][1] += o0;
                        chunk[1][0] += o1;
                        chunk[1][1] += o1;
                        chunk[2][0] += o2;
                        chunk[2][1] += o2;
                        chunk[3][0] += o3;
                        chunk[3][1] += o3;
                    }
                    for dst in chunks.into_remainder() {
                        let pos = start_pos + step * (frame_index as f64);
                        frame_index += 1;
                        let floor = pos.floor();
                        let idx = (floor as usize).min(max_idx);
                        let frac = pos - floor;
                        let a = f64::from(slice[idx]);
                        let b = f64::from(slice[idx + 1]);
                        let out = (a + (b - a) * frac) * scale;
                        dst[0] += out;
                        dst[1] += out;
                    }
                    voice.position = next_pos;
                    voice.age = voice.age.saturating_add(n as u64);
                    return voice.position < source_frames_f64;
                }
                _ => {}
            }
        }

        let start_pos = voice.position;
        match pcm {
            DeviceResourcePcm::Stereo(stereo) => {
                for (i, dst) in acc.iter_mut().enumerate() {
                    let pos = start_pos + step * (i as f64);
                    let env = Self::voice_env(voice);
                    if env > 0.0 && pos < source_frames_f64 {
                        let sample = interpolate_stereo(stereo, pos);
                        let extra_gain = gain_entry
                            .map_or(1.0, |entry| entry.value_at_offset((chunk_start + i) as u64));
                        let scale = env * zone_gain * vel * master_gain * midi_gain * extra_gain;
                        dst[0] += sample[0] * scale;
                        dst[1] += sample[1] * scale;
                    }
                    voice.age = voice.age.saturating_add(1);
                    voice.position = start_pos + step * ((i + 1) as f64);
                    if voice.position >= source_frames_f64
                        || voice
                            .gate_age
                            .is_some_and(|gate| voice.age.saturating_sub(gate) >= release_frames)
                    {
                        return false;
                    }
                }
            }
            DeviceResourcePcm::Mono(mono) => {
                for (i, dst) in acc.iter_mut().enumerate() {
                    let pos = start_pos + step * (i as f64);
                    let env = Self::voice_env(voice);
                    if env > 0.0 && pos < source_frames_f64 {
                        let sample = interpolate_mono(mono, pos);
                        let extra_gain = gain_entry
                            .map_or(1.0, |entry| entry.value_at_offset((chunk_start + i) as u64));
                        let scale = env * zone_gain * vel * master_gain * midi_gain * extra_gain;
                        dst[0] += sample[0] * scale;
                        dst[1] += sample[1] * scale;
                    }
                    voice.age = voice.age.saturating_add(1);
                    voice.position = start_pos + step * ((i + 1) as f64);
                    if voice.position >= source_frames_f64
                        || voice
                            .gate_age
                            .is_some_and(|gate| voice.age.saturating_sub(gate) >= release_frames)
                    {
                        return false;
                    }
                }
            }
        }
        true
    }

    #[inline]
    fn render_fading_voice_chunk(
        fading: &mut FadingVoice,
        pcm: DeviceResourcePcm<'_>,
        gains: VoiceChunkGains,
        fade_len: u64,
        acc: &mut [[f64; 2]],
    ) -> bool {
        let VoiceChunkGains {
            master_gain,
            midi_gain,
        } = gains;
        let midi_gain = midi_gain * fading.voice.expression_gain();
        let vel = f64::from(fading.voice.velocity) / 127.0;
        let zone_gain = fading.voice.zone_gain;
        let step = fading.voice.effective_step;
        let source_frames_f64 = fading.voice.source_frames as f64;
        let release_frames = fading.voice.release_frames;

        let start_pos = fading.voice.position;
        match pcm {
            DeviceResourcePcm::Stereo(stereo) => {
                for (i, dst) in acc.iter_mut().enumerate() {
                    let pos = start_pos + step * (i as f64);
                    let elapsed = fading.voice.age.saturating_sub(fading.fade_start_age);
                    if elapsed < fade_len {
                        let env = Self::voice_env(&fading.voice);
                        if env > 0.0 && pos < source_frames_f64 {
                            let declick = 1.0 - (elapsed as f64 / fade_len as f64);
                            let sample = interpolate_stereo(stereo, pos);
                            let extra_gain = fading.frozen_occurrence_gain * declick;
                            let scale =
                                env * zone_gain * vel * master_gain * midi_gain * extra_gain;
                            dst[0] += sample[0] * scale;
                            dst[1] += sample[1] * scale;
                        }
                    }
                    fading.voice.age = fading.voice.age.saturating_add(1);
                    let next_pos = start_pos + step * ((i + 1) as f64);
                    fading.voice.position = next_pos;
                    if next_pos >= source_frames_f64
                        || fading.voice.gate_age.is_some_and(|gate| {
                            fading.voice.age.saturating_sub(gate) >= release_frames
                        })
                        || fading.voice.age.saturating_sub(fading.fade_start_age) >= fade_len
                    {
                        return false;
                    }
                }
            }
            DeviceResourcePcm::Mono(mono) => {
                for (i, dst) in acc.iter_mut().enumerate() {
                    let pos = start_pos + step * (i as f64);
                    let elapsed = fading.voice.age.saturating_sub(fading.fade_start_age);
                    if elapsed < fade_len {
                        let env = Self::voice_env(&fading.voice);
                        if env > 0.0 && pos < source_frames_f64 {
                            let declick = 1.0 - (elapsed as f64 / fade_len as f64);
                            let sample = interpolate_mono(mono, pos);
                            let extra_gain = fading.frozen_occurrence_gain * declick;
                            let scale =
                                env * zone_gain * vel * master_gain * midi_gain * extra_gain;
                            dst[0] += sample[0] * scale;
                            dst[1] += sample[1] * scale;
                        }
                    }
                    fading.voice.age = fading.voice.age.saturating_add(1);
                    let next_pos = start_pos + step * ((i + 1) as f64);
                    fading.voice.position = next_pos;
                    if next_pos >= source_frames_f64
                        || fading.voice.gate_age.is_some_and(|gate| {
                            fading.voice.age.saturating_sub(gate) >= release_frames
                        })
                        || fading.voice.age.saturating_sub(fading.fade_start_age) >= fade_len
                    {
                        return false;
                    }
                }
            }
        }
        true
    }

    pub(super) fn render_block(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        gains: &[NativeInstrumentOccurrenceGain],
        values: Option<&dyn hex_lattice::NativeParameterAutomation>,
        resources: &dyn DeviceResources,
    ) {
        let total_frames = frames.len();
        let has_gain_lane = values.is_some_and(|v| v.parameter_ids().contains(&super::GAIN));
        if total_frames > 0 {
            if let Some(v) = values.filter(|_| has_gain_lane) {
                self.last_gain = match v.value_at(super::GAIN, total_frames - 1) {
                    Some(hex_lattice_contract::ParameterValue::Float(g)) if g.is_finite() => g,
                    _ => self.prepared.master_gain as f32,
                };
            } else {
                self.last_gain = self.prepared.master_gain as f32;
            }
        }
        if events.is_empty() && self.is_quiescent() {
            return;
        }
        let Some(zone_views) = self.prepared.resolve_zone_views(resources) else {
            return;
        };
        let voice_limit = self.prepared.voice_limit;
        let master_gain = if has_gain_lane {
            1.0
        } else {
            self.prepared.master_gain
        };
        let base_master_gain = self.prepared.master_gain;
        let gain_values = values.filter(|_| has_gain_lane);
        let fade_len = self.prepared.steal_fade_frames;
        let mut cursor = 0_usize;
        let mut span_start = 0_usize;
        let mut acc = [[0.0_f64; 2]; RENDER_CHUNK_FRAMES];

        while span_start < total_frames {
            while let Some(&event) = events.get(cursor)
                && event.frame_offset() <= span_start
            {
                let gain_lookup = |occ_id: u64| Self::occurrence_gain_at(gains, occ_id, span_start);
                let _ = Self::apply_event(
                    &self.prepared,
                    &mut self.active,
                    &mut self.fading,
                    &mut self.midi,
                    event,
                    &gain_lookup,
                );
                cursor += 1;
            }

            let span_end = events
                .get(cursor)
                .map_or(total_frames, |event| event.frame_offset().min(total_frames));
            if span_end <= span_start {
                continue;
            }

            let mut active_indices = [0_usize; MAX_VOICES];
            let mut active_len = 0_usize;
            for (idx, entry) in self.active[..voice_limit].iter().enumerate() {
                if entry.is_some() {
                    active_indices[active_len] = idx;
                    active_len += 1;
                }
            }
            let mut fading_indices = [0_usize; MAX_VOICES];
            let mut fading_len = 0_usize;
            for (idx, entry) in self.fading.iter().enumerate() {
                if entry.is_some() {
                    fading_indices[fading_len] = idx;
                    fading_len += 1;
                }
            }
            if active_len == 0 && fading_len == 0 {
                span_start = span_end;
                continue;
            }

            let mut gain_indices = [None; MAX_VOICES];
            if !gains.is_empty() {
                for k in 0..active_len {
                    if let Some(voice) = &self.active[active_indices[k]] {
                        gain_indices[k] = gains
                            .binary_search_by_key(&voice.occurrence_id, |g| g.occurrence_id())
                            .ok();
                    }
                }
            }

            let chunk_gains = VoiceChunkGains {
                master_gain,
                midi_gain: self.midi.gain_multiplier(),
            };
            let mut chunk_start = span_start;
            while chunk_start < span_end {
                let chunk_len = (span_end - chunk_start).min(RENDER_CHUNK_FRAMES);
                let chunk_acc = &mut acc[..chunk_len];
                chunk_acc.fill([0.0; 2]);

                for k in 0..active_len {
                    let slot_idx = active_indices[k];
                    if let Some(mut voice) = self.active[slot_idx] {
                        let alive = if let Some(view) = zone_views[usize::from(voice.zone_index)] {
                            let gain_entry = gain_indices[k].map(|gi| &gains[gi]);
                            Self::render_active_voice_chunk(
                                &mut voice,
                                view.pcm,
                                chunk_gains,
                                gain_entry,
                                chunk_start,
                                chunk_acc,
                            )
                        } else {
                            Self::advance_voice(&mut voice, chunk_len as u64)
                        };
                        self.active[slot_idx] = if alive { Some(voice) } else { None };
                    }
                }
                for &slot_idx in &fading_indices[..fading_len] {
                    if let Some(mut fv) = self.fading[slot_idx] {
                        let alive = if let Some(view) = zone_views[usize::from(fv.voice.zone_index)]
                        {
                            Self::render_fading_voice_chunk(
                                &mut fv,
                                view.pcm,
                                chunk_gains,
                                fade_len,
                                chunk_acc,
                            )
                        } else {
                            Self::advance_voice(&mut fv.voice, chunk_len as u64)
                                && fv.voice.age.saturating_sub(fv.fade_start_age) < fade_len
                        };
                        self.fading[slot_idx] = if alive { Some(fv) } else { None };
                    }
                }

                if let Some(v) = gain_values {
                    for (i, (out_slot, &[l, r])) in frames[chunk_start..chunk_start + chunk_len]
                        .iter_mut()
                        .zip(chunk_acc.iter())
                        .enumerate()
                    {
                        let g = match v.value_at(super::GAIN, chunk_start + i) {
                            Some(hex_lattice_contract::ParameterValue::Float(g))
                                if g.is_finite() =>
                            {
                                f64::from(g)
                            }
                            _ => base_master_gain,
                        };
                        let ls = l * g;
                        let rs = r * g;
                        out_slot[0] += if ls.is_finite() { ls as f32 } else { 0.0 };
                        out_slot[1] += if rs.is_finite() { rs as f32 } else { 0.0 };
                    }
                } else {
                    for (out_slot, &[l, r]) in frames[chunk_start..chunk_start + chunk_len]
                        .iter_mut()
                        .zip(chunk_acc.iter())
                    {
                        out_slot[0] += if l.is_finite() { l as f32 } else { 0.0 };
                        out_slot[1] += if r.is_finite() { r as f32 } else { 0.0 };
                    }
                }
                chunk_start += chunk_len;
            }

            span_start = span_end;
        }
    }
}
