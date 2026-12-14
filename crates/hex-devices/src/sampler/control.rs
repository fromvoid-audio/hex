//! Control-only scalar laws over strict current sampler state. Values use f64 linear gain,
//! semitones, whole original-source frames, milliseconds and sustain percent. Patches validate
//! before returning a complete state, preserving host metadata and source references. No resource,
//! project, runtime or publication authority is accepted here. The public state codec remains
//! separate; this module does not privatize every sampler/host interaction.
use hex_lattice_contract::{DeviceContractError, NativeDeviceState};

/// Finite control failures, adapted to host-facing messages by the engine facade.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlError {
    State(DeviceContractError),
    InvalidValue(SamplerParameter),
    RequiresClassic,
    RequiresSlice,
    RequiresGateCapableMode,
    InvalidRegion,
    InvalidSetting,
}

/// Control-side slice marker edits for `AuthoredMode::Slice`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SamplerSliceEdit {
    /// Insert a slice marker strictly inside `(region.start, region.end)`.
    Add { frame: usize },
    /// Move slice marker `index` (`1..starts.len()`) strictly between its neighbors.
    Move { index: usize, frame: usize },
    /// Remove slice marker `index` (`1..starts.len()`).
    Remove { index: usize },
    /// Replace all slice starts (first must equal `region.start`, strictly increasing, `< region.end`).
    Replace {
        starts: Vec<usize>,
        base_note: Option<u8>,
    },
}

/// Closed authored sampler controls. This metadata never registers the device
/// or grants resource/runtime admission.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SamplerParameter {
    Gain,
    Pan,
    Transpose,
    DetuneCents,
    RootNote,
    VelocityAmount,
    Voices,
    Mode,
    Gate,
    Reverse,
    StartFrame,
    EndFrame,
    LoopEnabled,
    LoopStartFrame,
    LoopEndFrame,
    /// Classic loop seam crossfade in source milliseconds; zero is off.
    LoopCrossfadeMs,
    SliceBaseNote,
    AttackMs,
    DecayMs,
    SustainPercent,
    ReleaseMs,
}
impl SamplerParameter {
    pub const fn is_envelope(self) -> bool {
        matches!(
            self,
            Self::AttackMs | Self::DecayMs | Self::SustainPercent | Self::ReleaseMs
        )
    }
    pub const fn is_source_frame(self) -> bool {
        matches!(
            self,
            Self::StartFrame | Self::EndFrame | Self::LoopStartFrame | Self::LoopEndFrame
        )
    }
    pub const fn is_integer(self) -> bool {
        self.is_source_frame()
            || matches!(
                self,
                Self::LoopEnabled
                    | Self::Mode
                    | Self::Gate
                    | Self::Reverse
                    | Self::RootNote
                    | Self::Voices
                    | Self::SliceBaseNote
            )
    }
    pub const fn is_loop(self) -> bool {
        matches!(
            self,
            Self::LoopEnabled | Self::LoopStartFrame | Self::LoopEndFrame
        )
    }
    pub const fn key(self) -> &'static str {
        match self {
            Self::LoopStartFrame => "loop-start",
            Self::LoopEndFrame => "loop-end",
            Self::LoopCrossfadeMs => "loop-crossfade",
            Self::RootNote => "root-note",
            Self::VelocityAmount => "velocity",
            Self::SliceBaseNote => "slice-base-note",
            _ => self.label(),
        }
    }
    pub const fn label(self) -> &'static str {
        match self {
            Self::Gain => "gain",
            Self::Pan => "pan",
            Self::Transpose => "pitch",
            Self::DetuneCents => "detune",
            Self::RootNote => "root",
            Self::VelocityAmount => "vel",
            Self::Voices => "voices",
            Self::Mode => "mode",
            Self::Gate => "gate",
            Self::Reverse => "reverse",
            Self::StartFrame => "start",
            Self::EndFrame => "end",
            Self::LoopEnabled => "loop",
            Self::LoopStartFrame => "loop start",
            Self::LoopEndFrame => "loop end",
            Self::LoopCrossfadeMs => "crossfade",
            Self::SliceBaseNote => "base note",
            Self::AttackMs => "attack",
            Self::DecayMs => "decay",
            Self::SustainPercent => "sustain",
            Self::ReleaseMs => "release",
        }
    }
    pub const fn bounds(self) -> (f64, f64) {
        match self {
            Self::AttackMs | Self::DecayMs | Self::ReleaseMs => (0.0, 60_000.0),
            Self::SustainPercent | Self::VelocityAmount => (0.0, 100.0),
            Self::LoopCrossfadeMs => (0.0, super::MAX_LOOP_CROSSFADE_MS),
            Self::Gain => (0.0, 4.0),
            Self::Pan => (-1.0, 1.0),
            Self::Transpose => (-48.0, 48.0),
            Self::DetuneCents => (-100.0, 100.0),
            Self::RootNote | Self::SliceBaseNote => (0.0, 127.0),
            Self::Voices => (1.0, super::MAX_SAMPLER_RUNTIME_VOICES as f64),
            Self::Mode => (0.0, 2.0),
            Self::LoopEnabled | Self::Gate | Self::Reverse => (0.0, 1.0),
            Self::StartFrame | Self::LoopStartFrame => (0.0, (super::MAX_SAMPLE_FRAMES - 1) as f64),
            Self::EndFrame | Self::LoopEndFrame => (1.0, super::MAX_SAMPLE_FRAMES as f64),
        }
    }
    pub const fn default_value(self) -> f64 {
        match self {
            Self::AttackMs
            | Self::DecayMs
            | Self::ReleaseMs
            | Self::LoopCrossfadeMs
            | Self::Pan
            | Self::Transpose
            | Self::DetuneCents
            | Self::Mode
            | Self::Gate
            | Self::Reverse
            | Self::StartFrame
            | Self::LoopStartFrame
            | Self::LoopEnabled => 0.0,
            Self::SustainPercent | Self::VelocityAmount => 100.0,
            Self::Gain | Self::EndFrame | Self::LoopEndFrame => 1.0,
            Self::RootNote => 60.0,
            Self::Voices => 16.0,
            Self::SliceBaseNote => 36.0,
        }
    }
    pub const fn unit(self) -> Option<&'static str> {
        match self {
            Self::AttackMs | Self::DecayMs | Self::ReleaseMs | Self::LoopCrossfadeMs => Some("ms"),
            Self::SustainPercent | Self::VelocityAmount => Some("%"),
            Self::Gain
            | Self::Pan
            | Self::RootNote
            | Self::Voices
            | Self::Mode
            | Self::Gate
            | Self::Reverse
            | Self::LoopEnabled
            | Self::SliceBaseNote => None,
            Self::Transpose => Some("st"),
            Self::DetuneCents => Some("ct"),
            Self::StartFrame | Self::EndFrame | Self::LoopStartFrame | Self::LoopEndFrame => {
                Some("frames")
            }
        }
    }
}
pub fn sampler_parameter_value_on_control(
    parameter: SamplerParameter,
    state: &NativeDeviceState,
) -> Result<f64, ControlError> {
    let authored = super::state::SamplerState::from_native(state).map_err(ControlError::State)?;
    use super::GateMode;
    use super::state::AuthoredMode::{Classic, OneShot, Slice};
    use SamplerParameter::*;
    Ok(match (parameter, &authored.mode) {
        (AttackMs, _) => authored.envelope.attack_seconds * 1000.0,
        (DecayMs, _) => authored.envelope.decay_seconds * 1000.0,
        (SustainPercent, _) => authored.envelope.sustain * 100.0,
        (ReleaseMs, _) => authored.envelope.release_seconds * 1000.0,
        (Gain, _) => authored.gain,
        (Pan, _) => authored.pan,
        (Transpose, _) => authored.transpose_semitones,
        (DetuneCents, _) => authored.detune_cents,
        (RootNote, _) => f64::from(authored.root_note),
        (VelocityAmount, _) => authored.velocity_amount * 100.0,
        (Voices, _) => f64::from(authored.voices),
        (Mode, Classic { .. }) => 0.0,
        (Mode, OneShot { .. }) => 1.0,
        (Mode, Slice { .. }) => 2.0,
        (Gate, Classic { .. }) => 0.0,
        (Gate, OneShot { gate } | Slice { gate, .. }) => {
            if *gate == GateMode::Trigger {
                1.0
            } else {
                0.0
            }
        }
        (Reverse, _) => {
            if authored.reverse {
                1.0
            } else {
                0.0
            }
        }
        (StartFrame, _) => authored.region.start as f64,
        (EndFrame, _) => authored.region.end as f64,
        (LoopEnabled, Classic { loop_enabled, .. }) => {
            if *loop_enabled {
                1.0
            } else {
                0.0
            }
        }
        (LoopStartFrame, Classic { loop_region, .. }) => loop_region.start as f64,
        (LoopEndFrame, Classic { loop_region, .. }) => loop_region.end as f64,
        (LoopCrossfadeMs, Classic { .. }) => authored.loop_crossfade_ms,
        (LoopEnabled | LoopStartFrame | LoopEndFrame | LoopCrossfadeMs, _) => {
            return Err(ControlError::RequiresClassic);
        }
        (SliceBaseNote, Slice { base_note, .. }) => f64::from(*base_note),
        (SliceBaseNote, _) => return Err(ControlError::RequiresSlice),
    })
}
/// Whether a displayed control affects the current authored gate mode.
/// Values remain readable when inactive; this never converts a mode.
pub fn sampler_parameter_active_on_control(
    parameter: SamplerParameter,
    state: &NativeDeviceState,
) -> Result<bool, ControlError> {
    let authored = super::state::SamplerState::from_native(state).map_err(ControlError::State)?;
    use super::{GateMode, state::AuthoredMode};
    Ok(match parameter {
        SamplerParameter::LoopEnabled
        | SamplerParameter::LoopStartFrame
        | SamplerParameter::LoopEndFrame
        | SamplerParameter::LoopCrossfadeMs => {
            matches!(authored.mode, AuthoredMode::Classic { .. })
        }
        SamplerParameter::Gate => matches!(
            authored.mode,
            AuthoredMode::OneShot { .. } | AuthoredMode::Slice { .. }
        ),
        SamplerParameter::SliceBaseNote => {
            matches!(authored.mode, AuthoredMode::Slice { .. })
        }
        SamplerParameter::RootNote => !matches!(authored.mode, AuthoredMode::Slice { .. }),
        SamplerParameter::ReleaseMs => !matches!(
            authored.mode,
            AuthoredMode::OneShot {
                gate: GateMode::Trigger
            } | AuthoredMode::Slice {
                gate: GateMode::Trigger,
                ..
            }
        ),
        _ => true,
    })
}

pub fn patch_sampler_parameter_on_control(
    parameter: SamplerParameter,
    state: &NativeDeviceState,
    value: f64,
) -> Result<NativeDeviceState, ControlError> {
    let (min, max) = parameter.bounds();
    if !value.is_finite()
        || !(min..=max).contains(&value)
        || (parameter.is_integer() && value.fract() != 0.0)
    {
        return Err(ControlError::InvalidValue(parameter));
    }
    let mut authored =
        super::state::SamplerState::from_native(state).map_err(ControlError::State)?;
    use super::GateMode;
    use super::state::AuthoredMode::{Classic, OneShot, Slice};
    use SamplerParameter::*;
    match (parameter, &mut authored.mode) {
        (AttackMs, _) => authored.envelope.attack_seconds = value / 1000.0,
        (DecayMs, _) => authored.envelope.decay_seconds = value / 1000.0,
        (SustainPercent, _) => authored.envelope.sustain = value / 100.0,
        (ReleaseMs, _) => authored.envelope.release_seconds = value / 1000.0,
        (Gain, _) => authored.gain = value,
        (Pan, _) => authored.pan = value,
        (Transpose, _) => authored.transpose_semitones = value,
        (DetuneCents, _) => authored.detune_cents = value,
        (RootNote, _) => authored.root_note = value as u8,
        (VelocityAmount, _) => authored.velocity_amount = value / 100.0,
        (Voices, _) => authored.voices = value as u8,
        (Reverse, _) => authored.reverse = value == 1.0,
        (Mode, mode) => {
            let current_gate = match mode {
                OneShot { gate } | Slice { gate, .. } => *gate,
                Classic { .. } => GateMode::Trigger,
            };
            match value as u8 {
                0 => {
                    if !matches!(mode, Classic { .. }) {
                        *mode = Classic {
                            loop_enabled: false,
                            loop_region: authored.region,
                        };
                    }
                }
                1 => {
                    if !matches!(mode, OneShot { .. }) {
                        *mode = OneShot { gate: current_gate };
                    }
                }
                2 => {
                    if !matches!(mode, Slice { .. }) {
                        *mode = Slice {
                            starts: vec![authored.region.start],
                            base_note: 36,
                            gate: current_gate,
                        };
                    }
                }
                _ => return Err(ControlError::InvalidValue(Mode)),
            }
        }
        (Gate, OneShot { gate } | Slice { gate, .. }) => {
            *gate = if value == 1.0 {
                GateMode::Trigger
            } else {
                GateMode::Gate
            };
        }
        (Gate, Classic { .. }) => return Err(ControlError::RequiresGateCapableMode),
        (StartFrame, Slice { starts, .. }) => {
            let start = value as usize;
            authored.region.start = start;
            if let Some(first) = starts.first_mut() {
                *first = start;
            }
        }
        (StartFrame, _) => authored.region.start = value as usize,
        (EndFrame, _) => authored.region.end = value as usize,
        (LoopEnabled, Classic { loop_enabled, .. }) => *loop_enabled = value == 1.0,
        (LoopStartFrame, Classic { loop_region, .. }) => loop_region.start = value as usize,
        (LoopEndFrame, Classic { loop_region, .. }) => loop_region.end = value as usize,
        (LoopCrossfadeMs, Classic { .. }) => authored.loop_crossfade_ms = value,
        (LoopEnabled | LoopStartFrame | LoopEndFrame | LoopCrossfadeMs, _) => {
            return Err(ControlError::RequiresClassic);
        }
        (SliceBaseNote, Slice { base_note, .. }) => *base_note = value as u8,
        (SliceBaseNote, _) => return Err(ControlError::RequiresSlice),
    }
    authored.replace_in(state).map_err(|_| {
        if parameter.is_source_frame() || parameter.is_loop() {
            ControlError::InvalidRegion
        } else {
            ControlError::InvalidSetting
        }
    })
}

/// Read `(base_note, starts)` when `state` is in `AuthoredMode::Slice`, or `Ok(None)` otherwise.
pub fn sampler_slices_on_control(
    state: &NativeDeviceState,
) -> Result<Option<(u8, Vec<usize>)>, ControlError> {
    let authored = super::state::SamplerState::from_native(state).map_err(ControlError::State)?;
    Ok(match authored.mode {
        super::state::AuthoredMode::Slice {
            starts, base_note, ..
        } => Some((base_note, starts)),
        _ => None,
    })
}

/// Apply a validated slice-marker edit in `AuthoredMode::Slice`, preserving host
/// metadata and asset references.
pub fn patch_sampler_slices_on_control(
    edit: SamplerSliceEdit,
    state: &NativeDeviceState,
) -> Result<NativeDeviceState, ControlError> {
    let mut authored =
        super::state::SamplerState::from_native(state).map_err(ControlError::State)?;
    let super::state::AuthoredMode::Slice {
        ref mut starts,
        ref mut base_note,
        ..
    } = authored.mode
    else {
        return Err(ControlError::RequiresSlice);
    };
    let region = authored.region;
    match edit {
        SamplerSliceEdit::Add { frame } => {
            if frame <= region.start
                || frame >= region.end
                || starts.len() >= super::MAX_SLICES
                || starts.binary_search(&frame).is_ok()
            {
                return Err(ControlError::InvalidRegion);
            }
            let Err(pos) = starts.binary_search(&frame) else {
                return Err(ControlError::InvalidRegion);
            };
            starts.insert(pos, frame);
            let max_base = (128usize.saturating_sub(starts.len())) as u8;
            if *base_note > max_base {
                *base_note = max_base;
            }
        }
        SamplerSliceEdit::Move { index, frame } => {
            if index == 0 || index >= starts.len() || frame >= region.end {
                return Err(ControlError::InvalidRegion);
            }
            let prev = starts[index - 1];
            let next = starts.get(index + 1).copied().unwrap_or(region.end);
            if frame <= prev || frame >= next {
                return Err(ControlError::InvalidRegion);
            }
            starts[index] = frame;
        }
        SamplerSliceEdit::Remove { index } => {
            if index == 0 || index >= starts.len() {
                return Err(ControlError::InvalidRegion);
            }
            starts.remove(index);
        }
        SamplerSliceEdit::Replace {
            starts: next_starts,
            base_note: next_base,
        } => {
            if next_starts.is_empty() || next_starts.len() > super::MAX_SLICES {
                return Err(ControlError::InvalidRegion);
            }
            *starts = next_starts;
            if let Some(note) = next_base {
                *base_note = note;
            } else {
                let max_base = (128usize.saturating_sub(starts.len())) as u8;
                if *base_note > max_base {
                    *base_note = max_base;
                }
            }
        }
    }
    authored
        .replace_in(state)
        .map_err(|_| ControlError::InvalidRegion)
}

#[cfg(test)]
mod tests;
