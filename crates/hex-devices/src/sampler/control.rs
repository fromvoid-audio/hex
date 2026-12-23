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
    GrainSpread,
    GrainDensity,
    GrainSize,
    GrainPosition,
    GrainEnabled,
    SyncBeats,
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
    LoopMode,
    CrossfadeLaw,
    DownPitchInterp,
    VoiceMode,
    ChokeSelf,
    SustainLoopReleaseTail,
    PitchBendRange,
    SliceBaseNote,
    AttackMs,
    AmpHoldMs,
    DecayMs,
    SustainPercent,
    ReleaseMs,
    AmpCurve,
    FadeInMs,
    FadeOutMs,
    GlideMs,
    FilterMode,
    FilterCutoffHz,
    FilterResonance,
    FilterDriveDb,
    FilterKeytrack,
    FilterVelAmount,
    FilterEnvAmount,
    FilterAttackMs,
    FilterDecayMs,
    FilterSustainPercent,
    FilterReleaseMs,
    PitchEnvSemitones,
    PitchEnvAttackMs,
    PitchEnvDecayMs,
    LfoShape,
    LfoRetrigger,
    LfoRateHz,
    LfoPitchSemitones,
    LfoFilterSemitones,
    LfoAmpDepth,
    LfoPanDepth,
    ModWheelDepth,
}
impl SamplerParameter {
    pub const fn is_envelope(self) -> bool {
        matches!(
            self,
            Self::AttackMs
                | Self::AmpHoldMs
                | Self::DecayMs
                | Self::SustainPercent
                | Self::ReleaseMs
                | Self::FilterAttackMs
                | Self::FilterDecayMs
                | Self::FilterSustainPercent
                | Self::FilterReleaseMs
                | Self::PitchEnvAttackMs
                | Self::PitchEnvDecayMs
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
                Self::GrainEnabled
                    | Self::GrainDensity
                    | Self::LoopEnabled
                    | Self::Mode
                    | Self::Gate
                    | Self::Reverse
                    | Self::RootNote
                    | Self::Voices
                    | Self::SliceBaseNote
                    | Self::LoopMode
                    | Self::CrossfadeLaw
                    | Self::DownPitchInterp
                    | Self::VoiceMode
                    | Self::ChokeSelf
                    | Self::SustainLoopReleaseTail
                    | Self::PitchBendRange
                    | Self::FilterMode
                    | Self::LfoShape
                    | Self::LfoRetrigger
            )
    }
    pub const fn is_loop(self) -> bool {
        matches!(
            self,
            Self::LoopEnabled
                | Self::LoopStartFrame
                | Self::LoopEndFrame
                | Self::LoopMode
                | Self::CrossfadeLaw
                | Self::SustainLoopReleaseTail
        )
    }
    pub const fn control_id(self) -> &'static str {
        match self {
            Self::SyncBeats => "sampler-sync-control",
            Self::GrainEnabled => "sampler-grain-control",
            Self::GrainPosition => "sampler-position-control",
            Self::GrainSize => "sampler-size-control",
            Self::GrainDensity => "sampler-density-control",
            Self::GrainSpread => "sampler-spread-control",
            Self::AttackMs => "sampler-attack-control",
            Self::AmpHoldMs => "sampler-amp-hold-control",
            Self::DecayMs => "sampler-decay-control",
            Self::SustainPercent => "sampler-sustain-control",
            Self::ReleaseMs => "sampler-release-control",
            Self::AmpCurve => "sampler-amp-curve-control",
            Self::Gain => "sampler-gain-control",
            Self::Pan => "sampler-pan-control",
            Self::Transpose => "sampler-pitch-control",
            Self::DetuneCents => "sampler-detune-control",
            Self::RootNote => "sampler-root-note-control",
            Self::VelocityAmount => "sampler-velocity-control",
            Self::Voices => "sampler-voices-control",
            Self::Mode => "sampler-mode-control",
            Self::Gate => "sampler-gate-control",
            Self::Reverse => "sampler-reverse-control",
            Self::StartFrame => "sampler-start-control",
            Self::EndFrame => "sampler-end-control",
            Self::LoopEnabled => "sampler-loop-control",
            Self::LoopStartFrame => "sampler-loop-start-control",
            Self::LoopEndFrame => "sampler-loop-end-control",
            Self::LoopCrossfadeMs => "sampler-loop-crossfade-control",
            Self::LoopMode => "sampler-loop-mode-control",
            Self::CrossfadeLaw => "sampler-crossfade-law-control",
            Self::DownPitchInterp => "sampler-interp-control",
            Self::VoiceMode => "sampler-voice-mode-control",
            Self::ChokeSelf => "sampler-choke-control",
            Self::SustainLoopReleaseTail => "sampler-loop-tail-control",
            Self::PitchBendRange => "sampler-bend-range-control",
            Self::SliceBaseNote => "sampler-slice-base-note-control",
            Self::FadeInMs => "sampler-fade-in-control",
            Self::FadeOutMs => "sampler-fade-out-control",
            Self::GlideMs => "sampler-glide-control",
            Self::FilterMode => "sampler-filter-mode-control",
            Self::FilterCutoffHz => "sampler-filter-cutoff-control",
            Self::FilterResonance => "sampler-filter-res-control",
            Self::FilterDriveDb => "sampler-filter-drive-control",
            Self::FilterKeytrack => "sampler-filter-keytrack-control",
            Self::FilterVelAmount => "sampler-filter-vel-control",
            Self::FilterEnvAmount => "sampler-filter-env-control",
            Self::FilterAttackMs => "sampler-filter-attack-control",
            Self::FilterDecayMs => "sampler-filter-decay-control",
            Self::FilterSustainPercent => "sampler-filter-sustain-control",
            Self::FilterReleaseMs => "sampler-filter-release-control",
            Self::PitchEnvSemitones => "sampler-pitch-env-control",
            Self::PitchEnvAttackMs => "sampler-pitch-attack-control",
            Self::PitchEnvDecayMs => "sampler-pitch-decay-control",
            Self::LfoShape => "sampler-lfo-shape-control",
            Self::LfoRetrigger => "sampler-lfo-retrig-control",
            Self::LfoRateHz => "sampler-lfo-rate-control",
            Self::LfoPitchSemitones => "sampler-lfo-pitch-control",
            Self::LfoFilterSemitones => "sampler-lfo-filter-control",
            Self::LfoAmpDepth => "sampler-lfo-amp-control",
            Self::LfoPanDepth => "sampler-lfo-pan-control",
            Self::ModWheelDepth => "sampler-mod-wheel-control",
        }
    }
    pub const fn key(self) -> &'static str {
        match self {
            Self::LoopStartFrame => "loop-start",
            Self::LoopEndFrame => "loop-end",
            Self::LoopCrossfadeMs => "loop-crossfade",
            Self::LoopMode => "loop-mode",
            Self::CrossfadeLaw => "crossfade-law",
            Self::DownPitchInterp => "interp",
            Self::VoiceMode => "voice-mode",
            Self::ChokeSelf => "choke",
            Self::SustainLoopReleaseTail => "loop-tail",
            Self::PitchBendRange => "bend-range",
            Self::RootNote => "root-note",
            Self::VelocityAmount => "velocity",
            Self::SliceBaseNote => "slice-base-note",
            Self::SyncBeats => "sync",
            Self::GrainEnabled => "grain",
            Self::GrainPosition => "position",
            Self::GrainSize => "size",
            Self::GrainDensity => "density",
            Self::GrainSpread => "spread",
            Self::AmpHoldMs => "amp-hold",
            Self::AmpCurve => "amp-curve",
            Self::FadeInMs => "fade-in",
            Self::FadeOutMs => "fade-out",
            Self::GlideMs => "glide",
            Self::FilterMode => "filter-mode",
            Self::FilterCutoffHz => "filter-cutoff",
            Self::FilterResonance => "filter-res",
            Self::FilterDriveDb => "filter-drive",
            Self::FilterKeytrack => "filter-key",
            Self::FilterVelAmount => "filter-vel",
            Self::FilterEnvAmount => "filter-env",
            Self::FilterAttackMs => "filter-attack",
            Self::FilterDecayMs => "filter-decay",
            Self::FilterSustainPercent => "filter-sustain",
            Self::FilterReleaseMs => "filter-release",
            Self::PitchEnvSemitones => "pitch-env",
            Self::PitchEnvAttackMs => "pitch-attack",
            Self::PitchEnvDecayMs => "pitch-decay",
            Self::LfoShape => "lfo-shape",
            Self::LfoRetrigger => "lfo-retrig",
            Self::LfoRateHz => "lfo-rate",
            Self::LfoPitchSemitones => "lfo-pitch",
            Self::LfoFilterSemitones => "lfo-filter",
            Self::LfoAmpDepth => "lfo-amp",
            Self::LfoPanDepth => "lfo-pan",
            Self::ModWheelDepth => "mod-wheel",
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
            Self::LoopMode => "loop mode",
            Self::CrossfadeLaw => "xfade law",
            Self::DownPitchInterp => "interp",
            Self::VoiceMode => "voice mode",
            Self::ChokeSelf => "choke",
            Self::SustainLoopReleaseTail => "loop tail",
            Self::PitchBendRange => "bend",
            Self::SliceBaseNote => "base note",
            Self::AttackMs => "attack",
            Self::SyncBeats => "sync beats",
            Self::GrainEnabled => "grains",
            Self::GrainPosition => "position",
            Self::GrainSize => "size",
            Self::GrainDensity => "density",
            Self::GrainSpread => "spread",
            Self::AmpHoldMs => "hold",
            Self::DecayMs => "decay",
            Self::SustainPercent => "sustain",
            Self::ReleaseMs => "release",
            Self::AmpCurve => "curve",
            Self::FadeInMs => "fade in",
            Self::FadeOutMs => "fade out",
            Self::GlideMs => "glide",
            Self::FilterMode => "filter",
            Self::FilterCutoffHz => "cutoff",
            Self::FilterResonance => "res",
            Self::FilterDriveDb => "drive",
            Self::FilterKeytrack => "keytrack",
            Self::FilterVelAmount => "f vel",
            Self::FilterEnvAmount => "f env",
            Self::FilterAttackMs => "f atk",
            Self::FilterDecayMs => "f dec",
            Self::FilterSustainPercent => "f sus",
            Self::FilterReleaseMs => "f rel",
            Self::PitchEnvSemitones => "p env",
            Self::PitchEnvAttackMs => "p atk",
            Self::PitchEnvDecayMs => "p dec",
            Self::LfoShape => "lfo",
            Self::LfoRetrigger => "retrig",
            Self::LfoRateHz => "rate",
            Self::LfoPitchSemitones => "lfo pitch",
            Self::LfoFilterSemitones => "lfo filt",
            Self::LfoAmpDepth => "lfo amp",
            Self::LfoPanDepth => "lfo pan",
            Self::ModWheelDepth => "mod wheel",
        }
    }
    pub const fn bounds(self) -> (f64, f64) {
        match self {
            Self::GrainSpread => (0., 100.),
            Self::GrainDensity => (1., 4.),
            Self::GrainSize => (5., 500.),
            Self::GrainPosition => (0., 100.),
            Self::GrainEnabled => (0., 1.),
            Self::SyncBeats => (0., 64.),
            Self::AttackMs
            | Self::AmpHoldMs
            | Self::DecayMs
            | Self::ReleaseMs
            | Self::FilterAttackMs
            | Self::FilterDecayMs
            | Self::FilterReleaseMs
            | Self::PitchEnvAttackMs
            | Self::PitchEnvDecayMs => (0.0, 60_000.0),
            Self::SustainPercent
            | Self::FilterSustainPercent
            | Self::VelocityAmount
            | Self::FilterKeytrack
            | Self::LfoAmpDepth
            | Self::LfoPanDepth
            | Self::ModWheelDepth => (0.0, 100.0),
            Self::FilterVelAmount => (-100.0, 100.0),
            Self::FilterResonance => (0.0, 98.0),
            Self::FilterDriveDb => (0.0, super::v4::MAX_FILTER_DRIVE_DB),
            Self::FilterCutoffHz => (
                super::v4::MIN_FILTER_CUTOFF_HZ,
                super::v4::MAX_FILTER_CUTOFF_HZ,
            ),
            Self::FilterEnvAmount => (-72.0, 72.0),
            Self::LoopCrossfadeMs => (0.0, super::MAX_LOOP_CROSSFADE_MS),
            Self::FadeInMs | Self::FadeOutMs => (0.0, super::v4::MAX_FADE_MS),
            Self::GlideMs => (0.0, super::v4::MAX_GLIDE_MS),
            Self::Gain => (0.0, 4.0),
            Self::Pan | Self::AmpCurve => (-1.0, 1.0),
            Self::Transpose | Self::PitchEnvSemitones => (-48.0, 48.0),
            Self::DetuneCents => (-100.0, 100.0),
            Self::RootNote | Self::SliceBaseNote => (0.0, 127.0),
            Self::Voices => (1.0, super::MAX_SAMPLER_RUNTIME_VOICES as f64),
            Self::PitchBendRange => (1.0, 48.0),
            Self::Mode | Self::VoiceMode => (0.0, 2.0),
            Self::FilterMode => (0.0, 4.0),
            Self::LfoShape => (0.0, 3.0),
            Self::LoopEnabled
            | Self::Gate
            | Self::Reverse
            | Self::LoopMode
            | Self::CrossfadeLaw
            | Self::DownPitchInterp
            | Self::ChokeSelf
            | Self::SustainLoopReleaseTail
            | Self::LfoRetrigger => (0.0, 1.0),
            Self::LfoRateHz => (super::v4::MIN_LFO_RATE_HZ, super::v4::MAX_LFO_RATE_HZ),
            Self::LfoPitchSemitones => (0.0, 24.0),
            Self::LfoFilterSemitones => (0.0, 48.0),
            Self::StartFrame | Self::LoopStartFrame => (0.0, (super::MAX_SAMPLE_FRAMES - 1) as f64),
            Self::EndFrame | Self::LoopEndFrame => (1.0, super::MAX_SAMPLE_FRAMES as f64),
        }
    }
    pub const fn default_value(self) -> f64 {
        match self {
            Self::GrainSpread => 0.,
            Self::GrainDensity => 2.,
            Self::GrainSize => 80.,
            Self::GrainPosition => 0.,
            Self::GrainEnabled => 0.,
            Self::SyncBeats => 0.,
            Self::DecayMs => super::envelope::FIRST_LOAD.decay_seconds * 1000.,
            Self::ReleaseMs => super::envelope::FIRST_LOAD.release_seconds * 1000.,
            Self::Mode | Self::Gate => 1.,
            Self::AttackMs
            | Self::AmpHoldMs
            | Self::AmpCurve
            | Self::LoopCrossfadeMs
            | Self::FadeInMs
            | Self::FadeOutMs
            | Self::GlideMs
            | Self::Pan
            | Self::Transpose
            | Self::DetuneCents
            | Self::Reverse
            | Self::StartFrame
            | Self::LoopStartFrame
            | Self::LoopEnabled
            | Self::LoopMode
            | Self::CrossfadeLaw
            | Self::DownPitchInterp
            | Self::VoiceMode
            | Self::ChokeSelf
            | Self::SustainLoopReleaseTail
            | Self::FilterMode
            | Self::FilterResonance
            | Self::FilterDriveDb
            | Self::FilterKeytrack
            | Self::FilterVelAmount
            | Self::FilterEnvAmount
            | Self::FilterAttackMs
            | Self::FilterSustainPercent
            | Self::PitchEnvSemitones
            | Self::PitchEnvAttackMs
            | Self::LfoShape
            | Self::LfoRetrigger
            | Self::LfoPitchSemitones
            | Self::LfoFilterSemitones
            | Self::LfoAmpDepth
            | Self::LfoPanDepth
            | Self::ModWheelDepth => 0.0,
            Self::SustainPercent | Self::VelocityAmount => 100.0,
            Self::Gain | Self::EndFrame | Self::LoopEndFrame | Self::LfoRateHz => 1.0,
            Self::PitchBendRange => 2.0,
            Self::RootNote => 60.0,
            Self::Voices => 16.0,
            Self::SliceBaseNote => 36.0,
            Self::FilterCutoffHz => super::v4::MAX_FILTER_CUTOFF_HZ,
            Self::FilterDecayMs | Self::FilterReleaseMs => 200.0,
            Self::PitchEnvDecayMs => 50.0,
        }
    }
    pub const fn unit(self) -> Option<&'static str> {
        match self {
            Self::GrainSpread => Some("%"),
            Self::GrainDensity => None,
            Self::GrainSize => Some("ms"),
            Self::GrainPosition => Some("%"),
            Self::GrainEnabled => None,
            Self::SyncBeats => None,
            Self::AttackMs
            | Self::AmpHoldMs
            | Self::DecayMs
            | Self::ReleaseMs
            | Self::LoopCrossfadeMs
            | Self::FadeInMs
            | Self::FadeOutMs
            | Self::GlideMs
            | Self::FilterAttackMs
            | Self::FilterDecayMs
            | Self::FilterReleaseMs
            | Self::PitchEnvAttackMs
            | Self::PitchEnvDecayMs => Some("ms"),
            Self::SustainPercent
            | Self::FilterSustainPercent
            | Self::VelocityAmount
            | Self::FilterResonance
            | Self::FilterKeytrack
            | Self::FilterVelAmount
            | Self::LfoAmpDepth
            | Self::LfoPanDepth
            | Self::ModWheelDepth => Some("%"),
            Self::FilterCutoffHz | Self::LfoRateHz => Some("hz"),
            Self::FilterDriveDb => Some("db"),
            Self::Transpose
            | Self::PitchBendRange
            | Self::FilterEnvAmount
            | Self::PitchEnvSemitones
            | Self::LfoPitchSemitones
            | Self::LfoFilterSemitones => Some("st"),
            Self::DetuneCents => Some("ct"),
            Self::StartFrame | Self::EndFrame | Self::LoopStartFrame | Self::LoopEndFrame => {
                Some("frames")
            }
            Self::Gain
            | Self::Pan
            | Self::AmpCurve
            | Self::RootNote
            | Self::Voices
            | Self::Mode
            | Self::Gate
            | Self::Reverse
            | Self::LoopEnabled
            | Self::LoopMode
            | Self::CrossfadeLaw
            | Self::DownPitchInterp
            | Self::VoiceMode
            | Self::ChokeSelf
            | Self::SustainLoopReleaseTail
            | Self::SliceBaseNote
            | Self::FilterMode
            | Self::LfoShape
            | Self::LfoRetrigger => None,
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
        (SyncBeats, _) => authored.v4.sync_beats,
        (GrainEnabled, _) => authored.v4.grains.enabled as u8 as f64,
        (GrainPosition, _) => authored.v4.grains.position * 100.,
        (GrainSize, _) => authored.v4.grains.size_ms,
        (GrainDensity, _) => authored.v4.grains.density as f64,
        (GrainSpread, _) => authored.v4.grains.spread * 100.,
        (AttackMs, _) => authored.envelope.attack_seconds * 1000.0,
        (AmpHoldMs, _) => authored.v4.amp_hold_seconds * 1000.0,
        (DecayMs, _) => authored.envelope.decay_seconds * 1000.0,
        (SustainPercent, _) => authored.envelope.sustain * 100.0,
        (ReleaseMs, _) => authored.envelope.release_seconds * 1000.0,
        (AmpCurve, _) => authored.v4.amp_curve,
        (FadeInMs, _) => authored.v4.fade_in_ms,
        (FadeOutMs, _) => authored.v4.fade_out_ms,
        (GlideMs, _) => authored.v4.glide_ms,
        (Gain, _) => authored.gain,
        (Pan, _) => authored.pan,
        (Transpose, _) => authored.transpose_semitones,
        (DetuneCents, _) => authored.detune_cents,
        (RootNote, _) => f64::from(authored.root_note),
        (VelocityAmount, _) => authored.velocity_amount * 100.0,
        (Voices, _) => f64::from(authored.voices),
        (PitchBendRange, _) => f64::from(authored.v4.pitch_bend_range),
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
        (Reverse, _) => f64::from(u8::from(authored.reverse)),
        (StartFrame, _) => authored.region.start as f64,
        (EndFrame, _) => authored.region.end as f64,
        (LoopEnabled, Classic { loop_enabled, .. }) => f64::from(u8::from(*loop_enabled)),
        (LoopStartFrame, Classic { loop_region, .. }) => loop_region.start as f64,
        (LoopEndFrame, Classic { loop_region, .. }) => loop_region.end as f64,
        (LoopCrossfadeMs, Classic { .. }) => authored.loop_crossfade_ms,
        (LoopMode, Classic { .. }) => f64::from(authored.v4.loop_mode as u8),
        (CrossfadeLaw, Classic { .. }) => f64::from(authored.v4.crossfade_law as u8),
        (SustainLoopReleaseTail, Classic { .. }) => {
            f64::from(u8::from(authored.v4.sustain_loop_release_tail))
        }
        (
            LoopEnabled
            | LoopStartFrame
            | LoopEndFrame
            | LoopCrossfadeMs
            | LoopMode
            | CrossfadeLaw
            | SustainLoopReleaseTail,
            _,
        ) => {
            return Err(ControlError::RequiresClassic);
        }
        (DownPitchInterp, _) => f64::from(authored.v4.down_pitch_interp as u8),
        (VoiceMode, _) => f64::from(authored.v4.voice_mode as u8),
        (ChokeSelf, _) => f64::from(u8::from(authored.v4.choke_self)),
        (SliceBaseNote, Slice { base_note, .. }) => f64::from(*base_note),
        (SliceBaseNote, _) => return Err(ControlError::RequiresSlice),
        (FilterMode, _) => f64::from(authored.v4.filter_mode as u8),
        (FilterCutoffHz, _) => authored.v4.filter_cutoff_hz,
        (FilterResonance, _) => authored.v4.filter_resonance * 100.0,
        (FilterDriveDb, _) => authored.v4.filter_drive_db,
        (FilterKeytrack, _) => authored.v4.filter_keytrack * 100.0,
        (FilterVelAmount, _) => authored.v4.filter_vel_amount * 100.0,
        (FilterEnvAmount, _) => authored.v4.filter_env_amount,
        (FilterAttackMs, _) => authored.v4.filter_env.attack_seconds * 1000.0,
        (FilterDecayMs, _) => authored.v4.filter_env.decay_seconds * 1000.0,
        (FilterSustainPercent, _) => authored.v4.filter_env.sustain * 100.0,
        (FilterReleaseMs, _) => authored.v4.filter_env.release_seconds * 1000.0,
        (PitchEnvSemitones, _) => authored.v4.pitch_env_semitones,
        (PitchEnvAttackMs, _) => authored.v4.pitch_env_attack_seconds * 1000.0,
        (PitchEnvDecayMs, _) => authored.v4.pitch_env_decay_seconds * 1000.0,
        (LfoShape, _) => f64::from(authored.v4.lfo_shape as u8),
        (LfoRetrigger, _) => f64::from(u8::from(authored.v4.lfo_retrigger)),
        (LfoRateHz, _) => authored.v4.lfo_rate_hz,
        (LfoPitchSemitones, _) => authored.v4.lfo_pitch_semitones,
        (LfoFilterSemitones, _) => authored.v4.lfo_filter_semitones,
        (LfoAmpDepth, _) => authored.v4.lfo_amp_depth * 100.0,
        (LfoPanDepth, _) => authored.v4.lfo_pan_depth * 100.0,
        (ModWheelDepth, _) => authored.v4.mod_wheel_depth * 100.0,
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
        SamplerParameter::GrainPosition
        | SamplerParameter::GrainSize
        | SamplerParameter::GrainSpread
        | SamplerParameter::GrainDensity => authored.v4.grains.enabled,
        SamplerParameter::LoopEnabled
        | SamplerParameter::LoopStartFrame
        | SamplerParameter::LoopEndFrame
        | SamplerParameter::LoopCrossfadeMs
        | SamplerParameter::LoopMode
        | SamplerParameter::CrossfadeLaw
        | SamplerParameter::SustainLoopReleaseTail => {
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
        SamplerParameter::FilterCutoffHz
        | SamplerParameter::FilterResonance
        | SamplerParameter::FilterDriveDb
        | SamplerParameter::FilterKeytrack
        | SamplerParameter::FilterVelAmount
        | SamplerParameter::FilterEnvAmount
        | SamplerParameter::FilterAttackMs
        | SamplerParameter::FilterDecayMs
        | SamplerParameter::FilterSustainPercent
        | SamplerParameter::FilterReleaseMs => {
            authored.v4.filter_mode != super::v4::FilterMode::Off
        }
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
        (SyncBeats, _) => authored.v4.sync_beats = value,
        (GrainEnabled, _) => authored.v4.grains.enabled = value == 1.,
        (GrainPosition, _) => authored.v4.grains.position = value / 100.,
        (GrainSize, _) => authored.v4.grains.size_ms = value,
        (GrainDensity, _) => authored.v4.grains.density = value as u8,
        (GrainSpread, _) => authored.v4.grains.spread = value / 100.,
        (AttackMs, _) => authored.envelope.attack_seconds = value / 1000.0,
        (AmpHoldMs, _) => authored.v4.amp_hold_seconds = value / 1000.0,
        (DecayMs, _) => authored.envelope.decay_seconds = value / 1000.0,
        (SustainPercent, _) => authored.envelope.sustain = value / 100.0,
        (ReleaseMs, _) => authored.envelope.release_seconds = value / 1000.0,
        (AmpCurve, _) => authored.v4.amp_curve = value,
        (FadeInMs, _) => authored.v4.fade_in_ms = value,
        (FadeOutMs, _) => authored.v4.fade_out_ms = value,
        (GlideMs, _) => authored.v4.glide_ms = value,
        (Gain, _) => authored.gain = value,
        (Pan, _) => authored.pan = value,
        (Transpose, _) => authored.transpose_semitones = value,
        (DetuneCents, _) => authored.detune_cents = value,
        (RootNote, _) => authored.root_note = value as u8,
        (VelocityAmount, _) => authored.velocity_amount = value / 100.0,
        (Voices, _) => authored.voices = value as u8,
        (PitchBendRange, _) => authored.v4.pitch_bend_range = value as u8,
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
        (EndFrame, _) => {
            authored.region.end = value as usize;
            if authored.v4.source_frames != 0 && authored.region.end >= authored.v4.source_frames {
                authored.v4.source_frames = 0;
            }
        }
        (LoopEnabled, Classic { loop_enabled, .. }) => *loop_enabled = value == 1.0,
        (LoopStartFrame, Classic { loop_region, .. }) => loop_region.start = value as usize,
        (LoopEndFrame, Classic { loop_region, .. }) => loop_region.end = value as usize,
        (LoopCrossfadeMs, Classic { .. }) => authored.loop_crossfade_ms = value,
        (LoopMode, Classic { .. }) => {
            authored.v4.loop_mode = super::v4::LoopMode::from_u8(value as u8)
                .ok_or(ControlError::InvalidValue(LoopMode))?;
        }
        (CrossfadeLaw, Classic { .. }) => {
            authored.v4.crossfade_law = super::v4::CrossfadeLaw::from_u8(value as u8)
                .ok_or(ControlError::InvalidValue(CrossfadeLaw))?;
        }
        (SustainLoopReleaseTail, Classic { .. }) => {
            authored.v4.sustain_loop_release_tail = value == 1.0;
        }
        (
            LoopEnabled
            | LoopStartFrame
            | LoopEndFrame
            | LoopCrossfadeMs
            | LoopMode
            | CrossfadeLaw
            | SustainLoopReleaseTail,
            _,
        ) => {
            return Err(ControlError::RequiresClassic);
        }
        (DownPitchInterp, _) => {
            authored.v4.down_pitch_interp = super::v4::DownPitchInterpolation::from_u8(value as u8)
                .ok_or(ControlError::InvalidValue(DownPitchInterp))?;
        }
        (VoiceMode, _) => {
            authored.v4.voice_mode = super::v4::VoiceMode::from_u8(value as u8)
                .ok_or(ControlError::InvalidValue(VoiceMode))?;
        }
        (ChokeSelf, _) => authored.v4.choke_self = value == 1.0,
        (SliceBaseNote, Slice { base_note, .. }) => *base_note = value as u8,
        (SliceBaseNote, _) => return Err(ControlError::RequiresSlice),
        (FilterMode, _) => {
            authored.v4.filter_mode = super::v4::FilterMode::from_u8(value as u8)
                .ok_or(ControlError::InvalidValue(FilterMode))?;
        }
        (FilterCutoffHz, _) => authored.v4.filter_cutoff_hz = value,
        (FilterResonance, _) => authored.v4.filter_resonance = value / 100.0,
        (FilterDriveDb, _) => authored.v4.filter_drive_db = value,
        (FilterKeytrack, _) => authored.v4.filter_keytrack = value / 100.0,
        (FilterVelAmount, _) => authored.v4.filter_vel_amount = value / 100.0,
        (FilterEnvAmount, _) => authored.v4.filter_env_amount = value,
        (FilterAttackMs, _) => authored.v4.filter_env.attack_seconds = value / 1000.0,
        (FilterDecayMs, _) => authored.v4.filter_env.decay_seconds = value / 1000.0,
        (FilterSustainPercent, _) => authored.v4.filter_env.sustain = value / 100.0,
        (FilterReleaseMs, _) => authored.v4.filter_env.release_seconds = value / 1000.0,
        (PitchEnvSemitones, _) => authored.v4.pitch_env_semitones = value,
        (PitchEnvAttackMs, _) => authored.v4.pitch_env_attack_seconds = value / 1000.0,
        (PitchEnvDecayMs, _) => authored.v4.pitch_env_decay_seconds = value / 1000.0,
        (LfoShape, _) => {
            authored.v4.lfo_shape = super::v4::LfoShape::from_u8(value as u8)
                .ok_or(ControlError::InvalidValue(LfoShape))?;
        }
        (LfoRetrigger, _) => authored.v4.lfo_retrigger = value == 1.0,
        (LfoRateHz, _) => authored.v4.lfo_rate_hz = value,
        (LfoPitchSemitones, _) => authored.v4.lfo_pitch_semitones = value,
        (LfoFilterSemitones, _) => authored.v4.lfo_filter_semitones = value,
        (LfoAmpDepth, _) => authored.v4.lfo_amp_depth = value / 100.0,
        (LfoPanDepth, _) => authored.v4.lfo_pan_depth = value / 100.0,
        (ModWheelDepth, _) => authored.v4.mod_wheel_depth = value / 100.0,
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
