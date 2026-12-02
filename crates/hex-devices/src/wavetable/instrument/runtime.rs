//! Fixed-storage mutable runtime, voice pools, MIDI expression, and block renderer.

use super::definition::PreparedWavetableInstrumentRuntime;
use super::state::{MAX_WAVETABLE_EVENTS, MAX_WAVETABLE_VOICES};
use super::tables::{DirectTables, PrecomputedCubic, TableSampleSlice};
use crate::wavetable::{TWO_POW_64, table_indices};
use hex_lattice::{
    DeviceResources, MutableInstrumentRuntime, NativeInstrumentClock, NativeInstrumentEvent,
    NativeInstrumentExpression, NativeInstrumentOccurrenceGain, NativeInstrumentRuntimeError,
    StereoFrame,
};
use std::any::Any;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MidiState {
    channel_pitch_bend: i16,
    cc_volume: u8,
    cc_expression: u8,
    sustain_pedal: bool,
}

impl Default for MidiState {
    fn default() -> Self {
        Self {
            channel_pitch_bend: 0,
            cc_volume: 127,
            cc_expression: 127,
            sustain_pedal: false,
        }
    }
}

impl MidiState {
    #[inline]
    fn effective_step(&self, base_step: u64, voice_pitch_offset_cents: i16) -> u64 {
        if voice_pitch_offset_cents == 0 && self.channel_pitch_bend == 0 {
            return base_step;
        }
        let channel_cents = if self.channel_pitch_bend == 0 {
            0.0
        } else {
            f64::from(self.channel_pitch_bend)
                / if self.channel_pitch_bend < 0 {
                    8192.0
                } else {
                    8191.0
                }
                * 200.0
        };
        let ratio = 2.0_f64.powf((f64::from(voice_pitch_offset_cents) + channel_cents) / 1200.0);
        ((base_step as f64) * ratio)
            .round()
            .clamp(1.0, (1_u64 << 63) as f64 - 1.0) as u64
    }

    #[inline]
    fn gain_multiplier(&self) -> f64 {
        if self.cc_volume == 127 && self.cc_expression == 127 {
            return 1.0;
        }
        (f64::from(self.cc_volume) / 127.0) * (f64::from(self.cc_expression) / 127.0)
    }
}

#[derive(Clone, Copy, Debug)]
struct ActiveVoice {
    occurrence_id: u64,
    velocity: u8,
    phase: u64,
    base_step: u64,
    effective_step: u64,
    age: u64,
    gate_age: Option<u64>,
    release_start_env: f64,
    pitch_offset_cents: i16,
    pedal_held: bool,
}

#[derive(Clone, Copy, Debug)]
struct FadingVoice {
    voice: ActiveVoice,
    fade_start_age: u64,
    frozen_occurrence_gain: f64,
}

type ActivePool = [Option<ActiveVoice>; MAX_WAVETABLE_VOICES];
type FadingPool = [Option<FadingVoice>; MAX_WAVETABLE_VOICES];

const RENDER_CHUNK_FRAMES: usize = 256;

enum StealOutcome {
    Ready,
    AllHeld,
    FadePoolFull,
}

/// Fixed-storage mutable runtime for `hex.instrument.wavetable`.
pub struct WavetableInstrumentRuntime {
    prepared: PreparedWavetableInstrumentRuntime,
    active: ActivePool,
    fading: FadingPool,
    midi: MidiState,
}

impl WavetableInstrumentRuntime {
    pub(super) fn new(prepared: PreparedWavetableInstrumentRuntime) -> Self {
        Self {
            prepared,
            active: [None; MAX_WAVETABLE_VOICES],
            fading: [None; MAX_WAVETABLE_VOICES],
            midi: MidiState::default(),
        }
    }

    #[inline]
    fn envelope_level_for(
        prepared: &PreparedWavetableInstrumentRuntime,
        voice: &ActiveVoice,
    ) -> f64 {
        match voice.gate_age {
            None => {
                if prepared.attack_frames == 0 || voice.age >= prepared.attack_frames {
                    1.0
                } else {
                    (voice.age as f64) / (prepared.attack_frames as f64)
                }
            }
            Some(gate) => {
                let rel = voice.age.saturating_sub(gate);
                if prepared.release_frames == 0 || rel >= prepared.release_frames {
                    0.0
                } else {
                    voice.release_start_env * (1.0 - (rel as f64 / prepared.release_frames as f64))
                }
            }
        }
    }

    fn begin_release(prepared: &PreparedWavetableInstrumentRuntime, voice: &mut ActiveVoice) {
        if voice.gate_age.is_none() {
            voice.release_start_env = Self::envelope_level_for(prepared, voice);
            voice.gate_age = Some(voice.age);
        }
    }

    #[inline]
    fn advance_voice(release_frames: u64, voice: &mut ActiveVoice, frames: u64) -> bool {
        voice.age = voice.age.saturating_add(frames);
        voice.phase = voice
            .phase
            .wrapping_add(voice.effective_step.wrapping_mul(frames));
        let release_ended = voice
            .gate_age
            .is_some_and(|gate| voice.age.saturating_sub(gate) >= release_frames);
        !release_ended
    }

    fn retarget_pool_steps(
        voice_limit: usize,
        active: &mut ActivePool,
        fading: &mut FadingPool,
        midi: &MidiState,
    ) {
        for voice in active[..voice_limit].iter_mut().flatten() {
            voice.effective_step = midi.effective_step(voice.base_step, voice.pitch_offset_cents);
        }
        for fv in fading.iter_mut().flatten() {
            fv.voice.effective_step =
                midi.effective_step(fv.voice.base_step, fv.voice.pitch_offset_cents);
        }
    }

    fn advance_pools(
        prepared: &PreparedWavetableInstrumentRuntime,
        active: &mut ActivePool,
        fading: &mut FadingPool,
        frames: u64,
    ) {
        let release_frames = prepared.release_frames;
        for slot in &mut active[..prepared.voice_limit] {
            if let Some(voice) = slot
                && !Self::advance_voice(release_frames, voice, frames)
            {
                *slot = None;
            }
        }
        let fade_len = prepared.steal_fade_frames;
        for slot in fading.iter_mut() {
            if let Some(fading_voice) = slot
                && (!Self::advance_voice(release_frames, &mut fading_voice.voice, frames)
                    || fading_voice
                        .voice
                        .age
                        .saturating_sub(fading_voice.fade_start_age)
                        >= fade_len)
            {
                *slot = None;
            }
        }
    }

    fn ensure_voice_slot(
        prepared: &PreparedWavetableInstrumentRuntime,
        active: &mut ActivePool,
        fading: &mut FadingPool,
        gain_at: &dyn Fn(u64) -> f64,
    ) -> StealOutcome {
        if active[..prepared.voice_limit].iter().any(Option::is_none) {
            return StealOutcome::Ready;
        }
        let mut oldest: Option<(usize, u64)> = None;
        for (index, entry) in active[..prepared.voice_limit].iter().enumerate() {
            if let Some(voice) = entry
                && voice.gate_age.is_some()
                && oldest.is_none_or(|(_, best_age)| voice.age > best_age)
            {
                oldest = Some((index, voice.age));
            }
        }
        let Some((victim_idx, _)) = oldest else {
            return StealOutcome::AllHeld;
        };
        let Some(fade_idx) = fading.iter().position(Option::is_none) else {
            return StealOutcome::FadePoolFull;
        };
        if let Some(victim) = active[victim_idx].take() {
            fading[fade_idx] = Some(FadingVoice {
                frozen_occurrence_gain: gain_at(victim.occurrence_id),
                fade_start_age: victim.age,
                voice: victim,
            });
        }
        StealOutcome::Ready
    }

    fn apply_event(
        prepared: &PreparedWavetableInstrumentRuntime,
        active: &mut ActivePool,
        fading: &mut FadingPool,
        midi: &mut MidiState,
        event: NativeInstrumentEvent,
        gain_at: &dyn Fn(u64) -> f64,
    ) -> Result<(), NativeInstrumentRuntimeError> {
        match event {
            NativeInstrumentEvent::NotePressure { .. } => {
                return Err(NativeInstrumentRuntimeError::UnsupportedNotePressure);
            }
            NativeInstrumentEvent::ControlChange { cc, value, .. } => {
                if cc > 127 || value > 127 {
                    return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                }
                match cc {
                    7 => midi.cc_volume = value,
                    11 => midi.cc_expression = value,
                    64 => {
                        let down = value >= 64;
                        if midi.sustain_pedal && !down {
                            for voice in active[..prepared.voice_limit].iter_mut().flatten() {
                                if voice.pedal_held {
                                    voice.pedal_held = false;
                                    Self::begin_release(prepared, voice);
                                }
                            }
                        }
                        midi.sustain_pedal = down;
                    }
                    121 => {
                        let was_pedal = midi.sustain_pedal;
                        let bend_changed = midi.channel_pitch_bend != 0;
                        *midi = MidiState::default();
                        if bend_changed {
                            Self::retarget_pool_steps(prepared.voice_limit, active, fading, midi);
                        }
                        if was_pedal {
                            for voice in active[..prepared.voice_limit].iter_mut().flatten() {
                                if voice.pedal_held {
                                    voice.pedal_held = false;
                                    Self::begin_release(prepared, voice);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            NativeInstrumentEvent::PitchBend { value, .. } => {
                if !(-8192..=8191).contains(&value) {
                    return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                }
                if midi.channel_pitch_bend != value {
                    midi.channel_pitch_bend = value;
                    Self::retarget_pool_steps(prepared.voice_limit, active, fading, midi);
                }
            }
            NativeInstrumentEvent::NotePitchBend {
                occurrence_id,
                cents,
                ..
            } => {
                if !(-4_800..=4_800).contains(&cents) {
                    return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                }
                for voice in active[..prepared.voice_limit]
                    .iter_mut()
                    .flatten()
                    .filter(|v| v.occurrence_id == occurrence_id.get())
                {
                    if voice.pitch_offset_cents != cents {
                        voice.pitch_offset_cents = cents;
                        voice.effective_step = midi.effective_step(voice.base_step, cents);
                    }
                }
            }
            NativeInstrumentEvent::NoteTimbre { value, .. } => {
                if value > 127 {
                    return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                }
            }
            NativeInstrumentEvent::Expression { expression, .. } => {
                if !expression.is_valid() {
                    return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                }
                if let NativeInstrumentExpression::PitchBend(value) = expression
                    && midi.channel_pitch_bend != value
                {
                    midi.channel_pitch_bend = value;
                    Self::retarget_pool_steps(prepared.voice_limit, active, fading, midi);
                }
            }
            NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                for voice in active[..prepared.voice_limit]
                    .iter_mut()
                    .flatten()
                    .filter(|v| v.occurrence_id == occurrence_id)
                {
                    if midi.sustain_pedal {
                        if voice.gate_age.is_none() {
                            voice.pedal_held = true;
                        }
                    } else {
                        Self::begin_release(prepared, voice);
                    }
                }
            }
            NativeInstrumentEvent::NoteOn {
                occurrence_id,
                pitch,
                velocity,
                ..
            } => {
                if occurrence_id == 0
                    || pitch > 127
                    || velocity > 127
                    || active[..prepared.voice_limit]
                        .iter()
                        .flatten()
                        .any(|v| v.occurrence_id == occurrence_id)
                {
                    return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                }
                if velocity == 0 {
                    Self::advance_pools(prepared, active, fading, 0);
                    return Ok(());
                }
                let Some(base_step) = prepared.phase_steps[usize::from(pitch)] else {
                    Self::advance_pools(prepared, active, fading, 0);
                    return Ok(());
                };
                match Self::ensure_voice_slot(prepared, active, fading, gain_at) {
                    StealOutcome::Ready => {}
                    StealOutcome::FadePoolFull => {
                        Self::advance_pools(prepared, active, fading, 0);
                        return Ok(());
                    }
                    StealOutcome::AllHeld => {
                        return Err(NativeInstrumentRuntimeError::EventCapacityExceeded);
                    }
                }
                if let Some(slot) = active[..prepared.voice_limit]
                    .iter_mut()
                    .find(|entry| entry.is_none())
                {
                    let effective_step = midi.effective_step(base_step, 0);
                    *slot = Some(ActiveVoice {
                        occurrence_id,
                        velocity,
                        phase: 0,
                        base_step,
                        effective_step,
                        age: 0,
                        gate_age: None,
                        release_start_env: 1.0,
                        pitch_offset_cents: 0,
                        pedal_held: false,
                    });
                }
            }
        }
        if prepared.release_frames == 0 || prepared.steal_fade_frames == 0 {
            Self::advance_pools(prepared, active, fading, 0);
        }
        Ok(())
    }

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
    #[allow(clippy::too_many_arguments)]
    fn render_active_voice_chunk(
        prepared: &PreparedWavetableInstrumentRuntime,
        voice: &mut ActiveVoice,
        tables: &DirectTables<'_>,
        slice: TableSampleSlice,
        morphing: bool,
        precomputed: PrecomputedCubic<'_>,
        midi_gain: f64,
        gain_entry: Option<&NativeInstrumentOccurrenceGain>,
        chunk_start: usize,
        acc: &mut [[f64; 2]],
    ) -> bool {
        let vel_scale = f64::from(voice.velocity) / 127.0;
        let master_gain = prepared.master_gain;
        let mode = prepared.interpolation;
        let release_frames = prepared.release_frames;
        let step = voice.effective_step;
        let phase_scale = slice.phase_scale;
        let mask = slice.mask;

        if voice.gate_age.is_none()
            && gain_entry.is_none()
            && (prepared.attack_frames == 0 || voice.age >= prepared.attack_frames)
        {
            let scale = (vel_scale * master_gain) * midi_gain;
            tables.render_sustain_no_gain(
                slice,
                mode,
                precomputed,
                &mut voice.phase,
                step,
                scale,
                acc,
            );
            voice.age = voice.age.saturating_add(acc.len() as u64);
            return true;
        }

        for (i, dst) in acc.iter_mut().enumerate() {
            let env = Self::envelope_level_for(prepared, voice);
            if env > 0.0 {
                let scaled = (voice.phase as f64) * phase_scale;
                let floor = scaled.floor();
                let idx = (floor as usize) & mask;
                let frac = scaled - floor;
                let sample = tables.sample(slice, idx, frac, mode, morphing, precomputed);
                let extra_gain =
                    gain_entry.map_or(1.0, |entry| entry.value_at_offset((chunk_start + i) as u64));
                let scale = env * vel_scale * master_gain * midi_gain * extra_gain;
                dst[0] += sample[0] * scale;
                dst[1] += sample[1] * scale;
            }
            voice.age = voice.age.saturating_add(1);
            voice.phase = voice.phase.wrapping_add(step);
            if voice
                .gate_age
                .is_some_and(|gate| voice.age.saturating_sub(gate) >= release_frames)
            {
                return false;
            }
        }
        true
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn render_fading_voice_chunk(
        prepared: &PreparedWavetableInstrumentRuntime,
        fading: &mut FadingVoice,
        tables: &DirectTables<'_>,
        slice: TableSampleSlice,
        morphing: bool,
        precomputed: PrecomputedCubic<'_>,
        midi_gain: f64,
        acc: &mut [[f64; 2]],
    ) -> bool {
        let vel_scale = f64::from(fading.voice.velocity) / 127.0;
        let master_gain = prepared.master_gain;
        let mode = prepared.interpolation;
        let release_frames = prepared.release_frames;
        let fade_len = prepared.steal_fade_frames;
        let step = fading.voice.effective_step;
        let phase_scale = slice.phase_scale;
        let mask = slice.mask;

        for dst in acc.iter_mut() {
            let elapsed = fading.voice.age.saturating_sub(fading.fade_start_age);
            if elapsed < fade_len {
                let env = Self::envelope_level_for(prepared, &fading.voice);
                if env > 0.0 {
                    let declick = 1.0 - (elapsed as f64 / fade_len as f64);
                    let scaled = (fading.voice.phase as f64) * phase_scale;
                    let floor = scaled.floor();
                    let idx = (floor as usize) & mask;
                    let frac = scaled - floor;
                    let sample = tables.sample(slice, idx, frac, mode, morphing, precomputed);
                    let extra_gain = fading.frozen_occurrence_gain * declick;
                    let scale = env * vel_scale * master_gain * midi_gain * extra_gain;
                    dst[0] += sample[0] * scale;
                    dst[1] += sample[1] * scale;
                }
            }
            fading.voice.age = fading.voice.age.saturating_add(1);
            fading.voice.phase = fading.voice.phase.wrapping_add(step);
            if fading
                .voice
                .gate_age
                .is_some_and(|gate| fading.voice.age.saturating_sub(gate) >= release_frames)
                || fading.voice.age.saturating_sub(fading.fade_start_age) >= fade_len
            {
                return false;
            }
        }
        true
    }

    fn render_block(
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
        let Some(view) = self.prepared.find_resource(resources) else {
            frames.fill([0.0; 2]);
            return;
        };
        let layout = self.prepared.source.layout();
        let frame_size = layout.frame_size();
        let (table_a, table_b, morph) =
            table_indices(layout.table_count(), self.prepared.table_position);
        let slice = TableSampleSlice {
            base_a: table_a * frame_size,
            base_b: table_b * frame_size,
            morph,
            frame_size,
            mask: frame_size - 1,
            phase_scale: (frame_size as f64) / TWO_POW_64,
        };
        let morphing = slice.base_a != slice.base_b && slice.morph != 0.0;
        let tables = DirectTables::from_pcm(view.pcm, slice);
        let voice_limit = self.prepared.voice_limit;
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

            let mut active_indices = [0_usize; MAX_WAVETABLE_VOICES];
            let mut active_len = 0_usize;
            for (idx, entry) in self.active[..voice_limit].iter().enumerate() {
                if entry.is_some() {
                    active_indices[active_len] = idx;
                    active_len += 1;
                }
            }
            let mut fading_indices = [0_usize; MAX_WAVETABLE_VOICES];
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

            let mut gain_indices = [None; MAX_WAVETABLE_VOICES];
            if !gains.is_empty() {
                for k in 0..active_len {
                    if let Some(voice) = &self.active[active_indices[k]] {
                        gain_indices[k] = gains
                            .binary_search_by_key(&voice.occurrence_id, |g| g.occurrence_id())
                            .ok();
                    }
                }
            }

            let prepared = &self.prepared;
            let midi_gain = self.midi.gain_multiplier();
            let active = &mut self.active;
            let fading = &mut self.fading;
            tables.with_precomputed_cubic(
                prepared.interpolation,
                morphing,
                active_len + fading_len,
                |precomputed| {
                    let mut chunk_start = span_start;
                    while chunk_start < span_end {
                        let chunk_len = (span_end - chunk_start).min(RENDER_CHUNK_FRAMES);
                        let chunk_acc = &mut acc[..chunk_len];
                        chunk_acc.fill([0.0; 2]);

                        for k in 0..active_len {
                            let slot_idx = active_indices[k];
                            if let Some(mut voice) = active[slot_idx] {
                                let gain_entry = gain_indices[k].map(|gi| &gains[gi]);
                                let alive = Self::render_active_voice_chunk(
                                    prepared,
                                    &mut voice,
                                    &tables,
                                    slice,
                                    morphing,
                                    precomputed,
                                    midi_gain,
                                    gain_entry,
                                    chunk_start,
                                    chunk_acc,
                                );
                                active[slot_idx] = if alive { Some(voice) } else { None };
                            }
                        }
                        for &slot_idx in &fading_indices[..fading_len] {
                            if let Some(mut fv) = fading[slot_idx] {
                                let alive = Self::render_fading_voice_chunk(
                                    prepared,
                                    &mut fv,
                                    &tables,
                                    slice,
                                    morphing,
                                    precomputed,
                                    midi_gain,
                                    chunk_acc,
                                );
                                fading[slot_idx] = if alive { Some(fv) } else { None };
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
                },
            );

            span_start = span_end;
        }
    }
}

impl MutableInstrumentRuntime for WavetableInstrumentRuntime {
    fn supports_active_occurrence_ids(&self) -> bool {
        true
    }

    fn active_occurrence_ids(
        &self,
        output: &mut [u64],
    ) -> Result<usize, NativeInstrumentRuntimeError> {
        let count = self.active[..self.prepared.voice_limit]
            .iter()
            .flatten()
            .count();
        if output.len() < count {
            return Err(NativeInstrumentRuntimeError::ActiveOccurrenceCapacityExceeded);
        }
        for (slot, voice) in output[..count]
            .iter_mut()
            .zip(self.active[..self.prepared.voice_limit].iter().flatten())
        {
            *slot = voice.occurrence_id;
        }
        output[..count].sort_unstable();
        Ok(count)
    }

    fn supports_occurrence_gain(&self) -> bool {
        true
    }

    fn preflight_occurrence_gains(
        &self,
        events: &[NativeInstrumentEvent],
        gains: &[NativeInstrumentOccurrenceGain],
    ) -> Result<(), NativeInstrumentRuntimeError> {
        if events.len() > self.prepared.max_events
            || gains.len() > MAX_WAVETABLE_EVENTS + MAX_WAVETABLE_VOICES
        {
            return Err(NativeInstrumentRuntimeError::EventCapacityExceeded);
        }
        let mut known = [false; MAX_WAVETABLE_EVENTS + MAX_WAVETABLE_VOICES];
        let mut mark = |id: u64| {
            if let Ok(idx) = gains.binary_search_by_key(&id, |g| g.occurrence_id()) {
                known[idx] = true;
            }
        };
        for voice in self.active[..self.prepared.voice_limit].iter().flatten() {
            mark(voice.occurrence_id);
        }
        for event in events {
            if let NativeInstrumentEvent::NoteOn { occurrence_id, .. } = event {
                mark(*occurrence_id);
            }
        }
        if !known[..gains.len()].iter().all(|&k| k) {
            return Err(NativeInstrumentRuntimeError::InvalidOccurrenceGain);
        }
        Ok(())
    }

    fn preflight_events(
        &self,
        events: &[NativeInstrumentEvent],
        frames: usize,
        resources: &dyn DeviceResources,
    ) -> Result<(), NativeInstrumentRuntimeError> {
        if events.len() > self.prepared.max_events {
            return Err(NativeInstrumentRuntimeError::EventCapacityExceeded);
        }
        if self.prepared.find_resource(resources).is_none() {
            return Err(NativeInstrumentRuntimeError::ResourceUnavailable);
        }
        if events.is_empty() {
            return Ok(());
        }
        let mut active = self.active;
        let mut fading = self.fading;
        let mut midi = self.midi;
        let mut cursor = 0_usize;
        let unity = |_: u64| 1.0;
        for &event in events {
            let offset = event.frame_offset();
            if offset < cursor || offset >= frames {
                return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
            }
            Self::advance_pools(
                &self.prepared,
                &mut active,
                &mut fading,
                (offset - cursor) as u64,
            );
            Self::apply_event(
                &self.prepared,
                &mut active,
                &mut fading,
                &mut midi,
                event,
                &unity,
            )?;
            cursor = offset;
        }
        Self::advance_pools(
            &self.prepared,
            &mut active,
            &mut fading,
            (frames - cursor) as u64,
        );
        Ok(())
    }

    fn process_block(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        resources: &dyn DeviceResources,
    ) {
        self.render_block(events, frames, &[], resources);
    }

    fn process_block_with_clock_and_occurrence_gains(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        _clock: Option<&dyn NativeInstrumentClock>,
        gains: &[NativeInstrumentOccurrenceGain],
        resources: &dyn DeviceResources,
    ) {
        self.render_block(events, frames, gains, resources);
    }

    fn reset(&mut self) {
        self.active.fill(None);
        self.fading.fill(None);
        self.midi = MidiState::default();
    }

    fn is_quiescent(&self) -> bool {
        self.active[..self.prepared.voice_limit]
            .iter()
            .all(Option::is_none)
            && self.fading.iter().all(Option::is_none)
    }

    fn can_copy_history_from(&self, previous: &dyn MutableInstrumentRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|prev| self.prepared == prev.prepared)
    }

    fn copy_history_from(&mut self, previous: &dyn MutableInstrumentRuntime) {
        if let Some(prev) = previous
            .as_any()
            .downcast_ref::<Self>()
            .filter(|prev| self.prepared == prev.prepared)
        {
            self.active = prev.active;
            self.fading = prev.fading;
            self.midi = prev.midi;
        }
    }

    fn fixed_storage_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
