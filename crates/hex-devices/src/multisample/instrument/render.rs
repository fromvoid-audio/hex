//! Block/chunk voice rendering and linear PCM interpolation for
//! [`super::MultisampleInstrumentRuntime`].

use super::MAX_VOICES;
use super::runtime::{ActiveVoice, FadingVoice, MultisampleInstrumentRuntime};
use hex_lattice::{
    DeviceResourcePcm, DeviceResources, MutableInstrumentRuntime, NativeInstrumentEvent,
    NativeInstrumentOccurrenceGain, StereoFrame,
};

const RENDER_CHUNK_FRAMES: usize = 256;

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
    #[allow(clippy::too_many_arguments)]
    fn render_active_voice_chunk(
        voice: &mut ActiveVoice,
        pcm: DeviceResourcePcm<'_>,
        master_gain: f64,
        midi_gain: f64,
        gain_entry: Option<&NativeInstrumentOccurrenceGain>,
        chunk_start: usize,
        acc: &mut [[f64; 2]],
    ) -> bool {
        let vel = f64::from(voice.velocity) / 127.0;
        let zone_gain = voice.zone_gain;
        let step = voice.effective_step;
        let source_frames_f64 = voice.source_frames as f64;
        let release_frames = voice.release_frames;

        if voice.gate_age.is_none() && gain_entry.is_none() && !acc.is_empty() {
            let scale = ((zone_gain * vel) * master_gain) * midi_gain;
            let n = acc.len();
            let mut pos = voice.position;
            let last_pos = pos + step * ((n - 1) as f64);
            let next_pos = pos + step * (n as f64);
            match pcm {
                DeviceResourcePcm::Stereo(stereo)
                    if pos >= 0.0
                        && step >= 0.0
                        && next_pos < source_frames_f64
                        && last_pos < (stereo.len().saturating_sub(1)) as f64 =>
                {
                    let limit = ((last_pos.floor() as usize) + 2).min(stereo.len());
                    let slice = &stereo[..limit];
                    for dst in acc.iter_mut() {
                        let floor = pos.floor();
                        let idx = floor as usize;
                        let frac = pos - floor;
                        if let Some(&[a, b]) = slice.get(idx..idx + 2) {
                            let s0 = f64::from(a[0]) + (f64::from(b[0]) - f64::from(a[0])) * frac;
                            let s1 = f64::from(a[1]) + (f64::from(b[1]) - f64::from(a[1])) * frac;
                            dst[0] += s0 * scale;
                            dst[1] += s1 * scale;
                        }
                        pos += step;
                    }
                    voice.position = pos;
                    voice.age = voice.age.saturating_add(n as u64);
                    return true;
                }
                DeviceResourcePcm::Mono(mono)
                    if pos >= 0.0
                        && step >= 0.0
                        && next_pos < source_frames_f64
                        && last_pos < (mono.len().saturating_sub(1)) as f64 =>
                {
                    let limit = ((last_pos.floor() as usize) + 2).min(mono.len());
                    let slice = &mono[..limit];
                    for dst in acc.iter_mut() {
                        let floor = pos.floor();
                        let idx = floor as usize;
                        let frac = pos - floor;
                        if let Some(&[a, b]) = slice.get(idx..idx + 2) {
                            let a = f64::from(a);
                            let b = f64::from(b);
                            let out = (a + (b - a) * frac) * scale;
                            dst[0] += out;
                            dst[1] += out;
                        }
                        pos += step;
                    }
                    voice.position = pos;
                    voice.age = voice.age.saturating_add(n as u64);
                    return true;
                }
                _ => {}
            }
        }

        match pcm {
            DeviceResourcePcm::Stereo(stereo) => {
                for (i, dst) in acc.iter_mut().enumerate() {
                    let env = Self::voice_env(voice);
                    if env > 0.0 && voice.position < source_frames_f64 {
                        let sample = interpolate_stereo(stereo, voice.position);
                        let extra_gain = gain_entry
                            .map_or(1.0, |entry| entry.value_at_offset((chunk_start + i) as u64));
                        let scale = env * zone_gain * vel * master_gain * midi_gain * extra_gain;
                        dst[0] += sample[0] * scale;
                        dst[1] += sample[1] * scale;
                    }
                    voice.age = voice.age.saturating_add(1);
                    voice.position += step;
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
                    let env = Self::voice_env(voice);
                    if env > 0.0 && voice.position < source_frames_f64 {
                        let sample = interpolate_mono(mono, voice.position);
                        let extra_gain = gain_entry
                            .map_or(1.0, |entry| entry.value_at_offset((chunk_start + i) as u64));
                        let scale = env * zone_gain * vel * master_gain * midi_gain * extra_gain;
                        dst[0] += sample[0] * scale;
                        dst[1] += sample[1] * scale;
                    }
                    voice.age = voice.age.saturating_add(1);
                    voice.position += step;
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
    #[allow(clippy::too_many_arguments)]
    fn render_fading_voice_chunk(
        fading: &mut FadingVoice,
        pcm: DeviceResourcePcm<'_>,
        master_gain: f64,
        midi_gain: f64,
        fade_len: u64,
        acc: &mut [[f64; 2]],
    ) -> bool {
        let vel = f64::from(fading.voice.velocity) / 127.0;
        let zone_gain = fading.voice.zone_gain;
        let step = fading.voice.effective_step;
        let source_frames_f64 = fading.voice.source_frames as f64;
        let release_frames = fading.voice.release_frames;

        match pcm {
            DeviceResourcePcm::Stereo(stereo) => {
                for dst in acc.iter_mut() {
                    let elapsed = fading.voice.age.saturating_sub(fading.fade_start_age);
                    if elapsed < fade_len {
                        let env = Self::voice_env(&fading.voice);
                        if env > 0.0 && fading.voice.position < source_frames_f64 {
                            let declick = 1.0 - (elapsed as f64 / fade_len as f64);
                            let sample = interpolate_stereo(stereo, fading.voice.position);
                            let extra_gain = fading.frozen_occurrence_gain * declick;
                            let scale =
                                env * zone_gain * vel * master_gain * midi_gain * extra_gain;
                            dst[0] += sample[0] * scale;
                            dst[1] += sample[1] * scale;
                        }
                    }
                    fading.voice.age = fading.voice.age.saturating_add(1);
                    fading.voice.position += step;
                    if fading.voice.position >= source_frames_f64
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
                for dst in acc.iter_mut() {
                    let elapsed = fading.voice.age.saturating_sub(fading.fade_start_age);
                    if elapsed < fade_len {
                        let env = Self::voice_env(&fading.voice);
                        if env > 0.0 && fading.voice.position < source_frames_f64 {
                            let declick = 1.0 - (elapsed as f64 / fade_len as f64);
                            let sample = interpolate_mono(mono, fading.voice.position);
                            let extra_gain = fading.frozen_occurrence_gain * declick;
                            let scale =
                                env * zone_gain * vel * master_gain * midi_gain * extra_gain;
                            dst[0] += sample[0] * scale;
                            dst[1] += sample[1] * scale;
                        }
                    }
                    fading.voice.age = fading.voice.age.saturating_add(1);
                    fading.voice.position += step;
                    if fading.voice.position >= source_frames_f64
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
        resources: &dyn DeviceResources,
    ) {
        if events.is_empty() && self.is_quiescent() {
            frames.fill([0.0; 2]);
            return;
        }
        let Some(zone_views) = self.prepared.resolve_zone_views(resources) else {
            frames.fill([0.0; 2]);
            return;
        };
        let voice_limit = self.prepared.voice_limit;
        let master_gain = self.prepared.master_gain;
        let fade_len = self.prepared.steal_fade_frames;
        let total_frames = frames.len();
        let mut cursor = 0_usize;
        let mut span_start = 0_usize;
        let mut acc = [[0.0_f64; 2]; RENDER_CHUNK_FRAMES];

        while span_start < total_frames {
            while let Some(&event) = events.get(cursor)
                && event.frame_offset() == span_start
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
                frames[span_start..span_end].fill([0.0; 2]);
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

            let midi_gain = self.midi.gain_multiplier();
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
                                master_gain,
                                midi_gain,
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
                                master_gain,
                                midi_gain,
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

                for (out_slot, &[l, r]) in frames[chunk_start..chunk_start + chunk_len]
                    .iter_mut()
                    .zip(chunk_acc.iter())
                {
                    *out_slot = [
                        if l.is_finite() { l as f32 } else { 0.0 },
                        if r.is_finite() { r as f32 } else { 0.0 },
                    ];
                }
                chunk_start += chunk_len;
            }

            span_start = span_end;
        }
    }
}
