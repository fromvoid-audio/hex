//! Fixed-storage mutable runtime, voice pools, MIDI expression, and block renderer.

use super::definition::PreparedWavetableInstrumentRuntime;
use super::state::{
    ATTACK, DESCRIPTORS, GAIN, INTERPOLATION, MAX_WAVETABLE_EVENTS, MAX_WAVETABLE_VOICES, RELEASE,
    TABLE_POSITION, interp_from_u8, interp_to_u8,
};
use super::tables::{DirectTables, PrecomputedCubic, SustainRenderParams, TableSampleSlice};
use crate::wavetable::{TWO_POW_64, table_indices};
use hex_lattice::{
    DeviceResources, InstrumentParameterRuntime, MutableInstrumentRuntime, NativeInstrumentClock,
    NativeInstrumentEvent, NativeInstrumentExpression, NativeInstrumentOccurrenceGain,
    NativeInstrumentRuntimeError, NativeParameterAutomation, StereoFrame,
};
use hex_lattice_contract::{ParameterDescriptor, ParameterValue};
use std::any::Any;

mod mixer;
mod motion;
mod voice_controls;
mod voices;
pub use motion::lfo_wave;
pub use voice_controls::supports_voice_modulation;
use voice_controls::{VoiceControls, VoiceLanes, VoiceMix};
mod render;
use super::state::{OscillatorMix, TARGET_COUNT};

#[derive(Clone, Copy)]
struct VoiceChunkContext<'a> {
    voice_controls: Option<VoiceControls<'a>>,
    beats: &'a [Option<f64>],
    matrix: &'a motion::Matrix,
    midi: MidiState,
    prepared: &'a PreparedWavetableInstrumentRuntime,
    tables: &'a DirectTables<'a>,
    slice: TableSampleSlice,
    morphing: bool,
    precomputed: PrecomputedCubic<'a>,
    midi_gain: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MidiState {
    channel_pitch_bend: i16,
    wheel: u8,
    cc_volume: u8,
    cc_expression: u8,
    sustain_pedal: bool,
}

impl Default for MidiState {
    fn default() -> Self {
        Self {
            channel_pitch_bend: 0,
            wheel: 0,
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
        const MAX_PHASE_STEP: u64 = (1_u64 << 63) - 1;
        let ratio = 2.0_f64.powf((f64::from(voice_pitch_offset_cents) + channel_cents) / 1200.0);
        let scaled = (base_step as f64) * ratio;
        if !scaled.is_finite() || scaled <= 1.0 {
            return 1;
        }
        if scaled >= (1_u64 << 63) as f64 {
            return MAX_PHASE_STEP;
        }
        (scaled.round() as u64).clamp(1, MAX_PHASE_STEP)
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
    lead: voices::Lead,
    stack_a: [u64; 7],
    stack_b: [u64; 7],
    pitch: u8,
    filters: super::filters::History,
    occurrence_id: u64,
    velocity: u8,
    phase: u64,
    phase_b: u64,
    sub_phase: u64,
    base_step: u64,
    effective_step: u64,
    age: u64,
    modulation_clock: hex_lattice::VoiceModulationClock,
    gate_age: Option<u64>,
    release_start_env: f64,
    motion_release: [f64; 2],
    pitch_offset_cents: i16,
    timbre: u8,
    pressure: u8,
    pedal_held: bool,
}

impl ActiveVoice {
    #[inline]
    fn pressure_gain(&self) -> f64 {
        if self.pressure == 0 {
            1.0
        } else {
            1.0 + 0.5 * (f64::from(self.pressure) / 127.0)
        }
    }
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
    last_targets: [ParameterValue; TARGET_COUNT],
}

impl WavetableInstrumentRuntime {
    pub(super) fn base_targets(
        prepared: &PreparedWavetableInstrumentRuntime,
    ) -> [ParameterValue; TARGET_COUNT] {
        let sr = f64::from(prepared.output_sample_rate);
        let mut values = [ParameterValue::Float(0.); TARGET_COUNT];
        values[..5].copy_from_slice(&[
            ParameterValue::Float(prepared.table_position as f32),
            ParameterValue::Float(prepared.master_gain as f32),
            ParameterValue::Float((prepared.attack_frames as f64 / sr) as f32),
            ParameterValue::Float((prepared.release_frames as f64 / sr) as f32),
            ParameterValue::Choice(u32::from(interp_to_u8(prepared.interpolation))),
        ]);
        for (i, target) in values[5..].iter_mut().enumerate() {
            *target = prepared.mix.value(i);
        }
        values
    }

    pub(super) fn new(prepared: PreparedWavetableInstrumentRuntime) -> Self {
        let last_targets = Self::base_targets(&prepared);
        Self {
            prepared,
            active: [None; MAX_WAVETABLE_VOICES],
            fading: [None; MAX_WAVETABLE_VOICES],
            midi: MidiState::default(),
            last_targets,
        }
    }

    #[inline]
    fn envelope_level_for(
        prepared: &PreparedWavetableInstrumentRuntime,
        voice: &ActiveVoice,
    ) -> f64 {
        prepared
            .contour(0)
            .level(voice.age, voice.gate_age, voice.release_start_env)
    }

    fn begin_release(prepared: &PreparedWavetableInstrumentRuntime, voice: &mut ActiveVoice) {
        if voice.gate_age.is_none() {
            voice.release_start_env = Self::envelope_level_for(prepared, voice);
            voice.motion_release = [1, 2].map(|i| prepared.contour(i).held(voice.age));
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
                    1 => midi.wheel = value,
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
                        voice.effective_step = midi.effective_step(voice.base_step, cents);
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
                let order = active
                    .iter()
                    .flatten()
                    .map(|v| v.lead.order)
                    .max()
                    .unwrap_or_default()
                    .saturating_add(1);
                if let Some(slot) = active[..prepared.voice_limit]
                    .iter_mut()
                    .find(|entry| entry.is_none())
                {
                    let effective_step = midi.effective_step(base_step, 0);
                    *slot = Some(ActiveVoice {
                        lead: voices::Lead::new(order),
                        stack_a: [0; 7],
                        stack_b: [0; 7],
                        pitch,
                        filters: Default::default(),
                        occurrence_id,
                        velocity,
                        phase: 0,
                        phase_b: 0,
                        sub_phase: 0,
                        base_step,
                        effective_step,
                        age: 0,
                        modulation_clock: Default::default(),
                        gate_age: None,
                        release_start_env: 1.0,
                        motion_release: [0.; 2],
                        pitch_offset_cents: 0,
                        timbre: 0,
                        pressure: 0,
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
}

#[cfg(test)]
mod phase_step_tests {
    use super::*;

    #[test]
    fn effective_step_clamps_strictly_below_nyquist_in_u64_space() {
        let midi = MidiState {
            channel_pitch_bend: 8191,
            ..MidiState::default()
        };
        let base_step = (1_u64 << 63) - 10_000;
        let step = midi.effective_step(base_step, 4800);
        assert!(
            step < (1_u64 << 63),
            "effective_step must stay strictly below Nyquist, got {step:#x}"
        );
        assert_eq!(step, (1_u64 << 63) - 1);
    }
}
