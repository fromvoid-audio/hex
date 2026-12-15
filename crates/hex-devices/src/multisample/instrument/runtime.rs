//! Fixed-inline mutable runtime state, voice stealing, MIDI expression/event
//! handling, and `MutableInstrumentRuntime` trait implementation.

use super::prepare::PreparedMultisampleInstrumentRuntime;
use super::{MAX_INSTRUMENT_EVENTS, MAX_VOICES};
use hex_lattice::{
    DeviceResources, MutableInstrumentRuntime, NativeInstrumentClock, NativeInstrumentEvent,
    NativeInstrumentExpression, NativeInstrumentOccurrenceGain, NativeInstrumentRuntimeError,
    StereoFrame,
};
use std::any::Any;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct MidiState {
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
    fn pitch_ratio(&self, voice_pitch_offset_cents: i16) -> f64 {
        if voice_pitch_offset_cents == 0 && self.channel_pitch_bend == 0 {
            return 1.0;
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
        2.0_f64.powf((f64::from(voice_pitch_offset_cents) + channel_cents) / 1200.0)
    }

    #[inline]
    pub(super) fn gain_multiplier(&self) -> f64 {
        if self.cc_volume == 127 && self.cc_expression == 127 {
            return 1.0;
        }
        (f64::from(self.cc_volume) / 127.0) * (f64::from(self.cc_expression) / 127.0)
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ActiveVoice {
    pub(super) occurrence_id: u64,
    pub(super) zone_index: u8,
    pub(super) velocity: u8,
    pub(super) position: f64,
    pub(super) base_step: f64,
    pub(super) effective_step: f64,
    pub(super) zone_gain: f64,
    pub(super) age: u64,
    pub(super) gate_age: Option<u64>,
    pub(super) release_frames: u64,
    pub(super) source_frames: usize,
    pub(super) pitch_offset_cents: i16,
    pub(super) timbre: u8,
    pub(super) pressure: u8,
    pub(super) pedal_held: bool,
}

impl ActiveVoice {
    #[inline]
    pub(super) fn expression_gain(&self) -> f64 {
        if self.timbre == 0 && self.pressure == 0 {
            return 1.0;
        }
        let timbre_scale = 1.0 + 0.25 * (f64::from(self.timbre) / 127.0);
        let pressure_scale = 1.0 + 0.5 * (f64::from(self.pressure) / 127.0);
        timbre_scale * pressure_scale
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct FadingVoice {
    pub(super) voice: ActiveVoice,
    pub(super) fade_start_age: u64,
    pub(super) frozen_occurrence_gain: f64,
}

pub(super) type ActivePool = [Option<ActiveVoice>; MAX_VOICES];
pub(super) type FadingPool = [Option<FadingVoice>; MAX_VOICES];

enum StealOutcome {
    Ready,
    AllHeld,
    FadePoolFull,
}

/// Fixed-storage mutable runtime for `hex.instrument.multisample`.
pub struct MultisampleInstrumentRuntime {
    pub(super) prepared: PreparedMultisampleInstrumentRuntime,
    pub(super) active: ActivePool,
    pub(super) fading: FadingPool,
    pub(super) midi: MidiState,
    pub(super) last_gain: f32,
}

impl MultisampleInstrumentRuntime {
    #[inline]
    pub(super) fn advance_voice(voice: &mut ActiveVoice, frames: u64) -> bool {
        voice.age = voice.age.saturating_add(frames);
        voice.position += voice.effective_step * (frames as f64);
        let source_ended = voice.position >= (voice.source_frames as f64);
        let release_ended = voice
            .gate_age
            .is_some_and(|gate| voice.age.saturating_sub(gate) >= voice.release_frames);
        !(source_ended || release_ended)
    }

    fn retarget_pool_steps(
        voice_limit: usize,
        active: &mut ActivePool,
        fading: &mut FadingPool,
        midi: &MidiState,
    ) {
        for voice in active[..voice_limit].iter_mut().flatten() {
            voice.effective_step = voice.base_step * midi.pitch_ratio(voice.pitch_offset_cents);
        }
        for fv in fading.iter_mut().flatten() {
            fv.voice.effective_step =
                fv.voice.base_step * midi.pitch_ratio(fv.voice.pitch_offset_cents);
        }
    }

    pub(super) fn advance_pools(
        prepared: &PreparedMultisampleInstrumentRuntime,
        active: &mut ActivePool,
        fading: &mut FadingPool,
        frames: u64,
    ) {
        for slot in &mut active[..prepared.voice_limit] {
            if let Some(voice) = slot
                && !Self::advance_voice(voice, frames)
            {
                *slot = None;
            }
        }
        let fade_len = prepared.steal_fade_frames;
        for slot in fading.iter_mut() {
            if let Some(fading_voice) = slot
                && (!Self::advance_voice(&mut fading_voice.voice, frames)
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

    /// Ensure at least `needed` slots are free in `active[..voice_limit]` by
    /// stealing oldest releasing voices atomically into `fading`. If atomic
    /// admission fails, both `active` and `fading` remain untouched.
    fn ensure_voice_capacity(
        prepared: &PreparedMultisampleInstrumentRuntime,
        active: &mut ActivePool,
        fading: &mut FadingPool,
        needed: usize,
        gain_at: &dyn Fn(u64) -> f64,
    ) -> StealOutcome {
        if needed > prepared.voice_limit {
            return StealOutcome::AllHeld;
        }
        let free = active[..prepared.voice_limit]
            .iter()
            .filter(|v| v.is_none())
            .count();
        if free >= needed {
            return StealOutcome::Ready;
        }
        let deficits = needed - free;
        let mut trial_active = *active;
        let mut trial_fading = *fading;
        for _ in 0..deficits {
            let mut oldest: Option<(usize, u64)> = None;
            for (index, entry) in trial_active[..prepared.voice_limit].iter().enumerate() {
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
            let Some(fade_idx) = trial_fading.iter().position(Option::is_none) else {
                return StealOutcome::FadePoolFull;
            };
            if let Some(victim) = trial_active[victim_idx].take() {
                trial_fading[fade_idx] = Some(FadingVoice {
                    frozen_occurrence_gain: gain_at(victim.occurrence_id),
                    fade_start_age: victim.age,
                    voice: victim,
                });
            }
        }
        *active = trial_active;
        *fading = trial_fading;
        StealOutcome::Ready
    }

    pub(super) fn apply_event(
        prepared: &PreparedMultisampleInstrumentRuntime,
        active: &mut ActivePool,
        fading: &mut FadingPool,
        midi: &mut MidiState,
        event: NativeInstrumentEvent,
        gain_at: &dyn Fn(u64) -> f64,
    ) -> Result<(), NativeInstrumentRuntimeError> {
        match event {
            NativeInstrumentEvent::NotePressure {
                occurrence_id,
                value,
                ..
            } => {
                if value > 127 {
                    return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                }
                for voice in active[..prepared.voice_limit]
                    .iter_mut()
                    .flatten()
                    .filter(|v| v.occurrence_id == occurrence_id.get())
                {
                    voice.pressure = value;
                }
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
                                    if voice.gate_age.is_none() {
                                        voice.gate_age = Some(voice.age);
                                    }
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
                                    if voice.gate_age.is_none() {
                                        voice.gate_age = Some(voice.age);
                                    }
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
                if !(-9_600..=9_600).contains(&cents) {
                    return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                }
                for voice in active[..prepared.voice_limit]
                    .iter_mut()
                    .flatten()
                    .filter(|v| v.occurrence_id == occurrence_id.get())
                {
                    if voice.pitch_offset_cents != cents {
                        voice.pitch_offset_cents = cents;
                        voice.effective_step = voice.base_step * midi.pitch_ratio(cents);
                    }
                }
            }
            NativeInstrumentEvent::NoteTimbre {
                occurrence_id,
                value,
                ..
            } => {
                if value > 127 {
                    return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                }
                for voice in active[..prepared.voice_limit]
                    .iter_mut()
                    .flatten()
                    .filter(|v| v.occurrence_id == occurrence_id.get())
                {
                    voice.timbre = value;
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
                    } else if voice.gate_age.is_none() {
                        voice.gate_age = Some(voice.age);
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
                let selection = prepared.select_zones(pitch, velocity);
                let selected = selection.as_slice();
                if selected.is_empty() {
                    Self::advance_pools(prepared, active, fading, 0);
                    return Ok(());
                }
                if selected
                    .iter()
                    .any(|&zone_idx| prepared.zones[usize::from(zone_idx)].is_none())
                {
                    return Err(NativeInstrumentRuntimeError::ResourceUnavailable);
                }
                match Self::ensure_voice_capacity(prepared, active, fading, selected.len(), gain_at)
                {
                    StealOutcome::Ready => {}
                    StealOutcome::FadePoolFull => {
                        Self::advance_pools(prepared, active, fading, 0);
                        return Ok(());
                    }
                    StealOutcome::AllHeld => {
                        return Err(NativeInstrumentRuntimeError::EventCapacityExceeded);
                    }
                }
                for &zone_idx in selected {
                    let Some(zone) = prepared.zones[usize::from(zone_idx)] else {
                        return Err(NativeInstrumentRuntimeError::ResourceUnavailable);
                    };
                    let step = prepared.zone_step(usize::from(zone_idx), pitch);
                    let effective_step = step * midi.pitch_ratio(0);
                    if let Some(slot) = active[..prepared.voice_limit]
                        .iter_mut()
                        .find(|entry| entry.is_none())
                    {
                        *slot = Some(ActiveVoice {
                            occurrence_id,
                            zone_index: zone_idx,
                            velocity,
                            position: 0.0,
                            base_step: step,
                            effective_step,
                            zone_gain: zone.gain,
                            age: 0,
                            gate_age: None,
                            release_frames: zone.release_frames,
                            source_frames: zone.source.frames(),
                            pitch_offset_cents: 0,
                            timbre: 0,
                            pressure: 0,
                            pedal_held: false,
                        });
                    }
                }
            }
        }
        let prune_needed = matches!(
            event,
            NativeInstrumentEvent::NoteOff { .. }
                | NativeInstrumentEvent::ControlChange { cc: 64 | 121, .. }
        ) || prepared.steal_fade_frames == 0;
        if prune_needed {
            Self::advance_pools(prepared, active, fading, 0);
        }
        Ok(())
    }
}

impl MutableInstrumentRuntime for MultisampleInstrumentRuntime {
    fn parameter_automation(&mut self) -> Option<&mut dyn hex_lattice::InstrumentParameterRuntime> {
        Some(self)
    }

    fn parameter_automation_readonly(
        &self,
    ) -> Option<&dyn hex_lattice::InstrumentParameterRuntime> {
        Some(self)
    }

    fn supports_active_occurrence_ids(&self) -> bool {
        true
    }

    fn supports_note_pressure(&self) -> bool {
        true
    }

    fn active_occurrence_ids(
        &self,
        output: &mut [u64],
    ) -> Result<usize, NativeInstrumentRuntimeError> {
        let mut ids = [0_u64; MAX_VOICES];
        let mut count = 0_usize;
        for voice in self.active[..self.prepared.voice_limit].iter().flatten() {
            if !ids[..count].contains(&voice.occurrence_id) {
                ids[count] = voice.occurrence_id;
                count += 1;
            }
        }
        if output.len() < count {
            return Err(NativeInstrumentRuntimeError::ActiveOccurrenceCapacityExceeded);
        }
        ids[..count].sort_unstable();
        output[..count].copy_from_slice(&ids[..count]);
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
            || gains.len() > MAX_INSTRUMENT_EVENTS + MAX_VOICES
        {
            return Err(NativeInstrumentRuntimeError::EventCapacityExceeded);
        }
        let mut known = [false; MAX_INSTRUMENT_EVENTS + MAX_VOICES];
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
        if !self.prepared.resources_valid(resources) {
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
        self.render_block(events, frames, &[], None, resources);
    }

    fn process_block_with_clock_and_occurrence_gains(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        _clock: Option<&dyn NativeInstrumentClock>,
        gains: &[NativeInstrumentOccurrenceGain],
        resources: &dyn DeviceResources,
    ) {
        self.render_block(events, frames, gains, None, resources);
    }

    fn reset(&mut self) {
        self.active.fill(None);
        self.fading.fill(None);
        self.midi = MidiState::default();
        self.last_gain = self.prepared.master_gain as f32;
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
            self.last_gain = prev.last_gain;
        }
    }

    fn fixed_storage_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl hex_lattice::InstrumentParameterRuntime for MultisampleInstrumentRuntime {
    fn descriptors(&self) -> &[hex_lattice_contract::ParameterDescriptor] {
        &super::DESCRIPTORS[..1]
    }

    fn parameter_modulation_semantics(
        &self,
        parameter: hex_lattice_contract::ParameterId,
    ) -> Option<hex_lattice_contract::ParameterSemantics> {
        super::prepare::MultisampleDefinition::parameter_semantics(parameter)
    }

    fn copy_targets(
        &self,
        output: &mut [Option<hex_lattice_contract::ParameterValue>],
    ) -> Result<(), NativeInstrumentRuntimeError> {
        if output.len() != 1 {
            return Err(NativeInstrumentRuntimeError::InvalidParameterAutomation);
        }
        output[0] = Some(hex_lattice_contract::ParameterValue::Float(self.last_gain));
        Ok(())
    }

    fn preflight(
        &self,
        events: &[NativeInstrumentEvent],
        frame_count: usize,
        _clock: Option<&dyn NativeInstrumentClock>,
        gains: &[NativeInstrumentOccurrenceGain],
        _values: &dyn hex_lattice::NativeParameterAutomation,
        resources: &dyn DeviceResources,
    ) -> Result<(), NativeInstrumentRuntimeError> {
        self.preflight_events(events, frame_count, resources)?;
        self.preflight_occurrence_gains(events, gains)
    }

    fn process(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        _clock: Option<&dyn NativeInstrumentClock>,
        gains: &[NativeInstrumentOccurrenceGain],
        values: &dyn hex_lattice::NativeParameterAutomation,
        resources: &dyn DeviceResources,
    ) {
        self.render_block(events, frames, gains, Some(values), resources);
    }
}
