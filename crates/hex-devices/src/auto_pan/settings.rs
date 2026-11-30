//! Auto Pan typed settings, mode enums, binary state codec (v1–v3), and DSP targets.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum Waveform {
    Sine = 0,
    Triangle = 1,
    SawUp = 2,
    SawDown = 3,
    Square = 4,
    Random = 5,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(super) enum PanMode {
    Panning = 0,
    Tremolo = 1,
}

impl PanMode {
    pub(super) fn from_choice(value: u32) -> Result<Self, DeviceContractError> {
        match value {
            0 => Ok(Self::Panning),
            1 => Ok(Self::Tremolo),
            _ => Err(DeviceContractError::InvalidParameterValue),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(super) enum RateMode {
    Hz = 0,
    Sync = 1,
}

impl RateMode {
    pub(super) fn from_choice(value: u32) -> Result<Self, DeviceContractError> {
        match value {
            0 => Ok(Self::Hz),
            1 => Ok(Self::Sync),
            _ => Err(DeviceContractError::InvalidParameterValue),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SyncDivision(u8);

impl SyncDivision {
    pub(super) const DEFAULT: Self = Self(9); // 1/4

    pub(super) fn from_choice(value: u32) -> Result<Self, DeviceContractError> {
        if (value as usize) < SYNC_DIVISION_BEATS.len() {
            Ok(Self(value as u8))
        } else {
            Err(DeviceContractError::InvalidParameterValue)
        }
    }

    pub(super) fn to_choice(self) -> u32 {
        u32::from(self.0)
    }

    pub(super) fn beats(self) -> f64 {
        SYNC_DIVISION_BEATS[usize::from(self.0)]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(super) enum StereoMode {
    Phase = 0,
    Spin = 1,
}

impl StereoMode {
    pub(super) fn from_choice(value: u32) -> Result<Self, DeviceContractError> {
        match value {
            0 => Ok(Self::Phase),
            1 => Ok(Self::Spin),
            _ => Err(DeviceContractError::InvalidParameterValue),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(super) enum ModMode {
    Attenuate = 0,
    Modulate = 1,
}

impl ModMode {
    pub(super) fn from_choice(value: u32) -> Result<Self, DeviceContractError> {
        match value {
            0 => Ok(Self::Attenuate),
            1 => Ok(Self::Modulate),
            _ => Err(DeviceContractError::InvalidParameterValue),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct AutoPanSettings {
    pub(super) amount: f32,
    pub(super) rate_hz: f32,
    pub(super) right_phase_degrees: f32,
    pub(super) waveform: Waveform,
    pub(super) mode: PanMode,
    pub(super) rate_mode: RateMode,
    pub(super) sync_division: SyncDivision,
    pub(super) offset_degrees: f32,
    pub(super) shape: f32,
    pub(super) invert: bool,
    pub(super) stereo_mode: StereoMode,
    pub(super) spin: f32,
    pub(super) mod_mode: ModMode,
}

impl Default for AutoPanSettings {
    fn default() -> Self {
        Self {
            amount: 0.5,
            rate_hz: 1.0,
            right_phase_degrees: 180.0,
            waveform: Waveform::Sine,
            mode: PanMode::Panning,
            rate_mode: RateMode::Hz,
            sync_division: SyncDivision::DEFAULT,
            offset_degrees: 0.0,
            shape: 0.0,
            invert: false,
            stereo_mode: StereoMode::Phase,
            spin: 0.0,
            mod_mode: ModMode::Attenuate,
        }
    }
}

pub(super) fn decode(state: &NativeDeviceState) -> Result<AutoPanSettings, DeviceContractError> {
    if state.type_id() != AUTO_PAN_TYPE_ID {
        return Err(DeviceContractError::WrongDeviceType);
    }
    let bytes = state.payload();
    let read_f32 = |offset: usize| -> Result<f32, DeviceContractError> {
        let slice: [u8; 4] = bytes
            .get(offset..offset + 4)
            .ok_or(DeviceContractError::MalformedState)?
            .try_into()
            .map_err(|_| DeviceContractError::MalformedState)?;
        Ok(f32::from_le_bytes(slice))
    };
    let read_u32 = |offset: usize| -> Result<u32, DeviceContractError> {
        let slice: [u8; 4] = bytes
            .get(offset..offset + 4)
            .ok_or(DeviceContractError::MalformedState)?
            .try_into()
            .map_err(|_| DeviceContractError::MalformedState)?;
        Ok(u32::from_le_bytes(slice))
    };
    let settings = match state.state_version() {
        1 => {
            if bytes.len() != STATE_BYTES_V1 {
                return Err(DeviceContractError::MalformedState);
            }
            AutoPanSettings {
                amount: read_f32(0)?,
                rate_hz: read_f32(4)?,
                right_phase_degrees: read_f32(8)?,
                ..AutoPanSettings::default()
            }
        }
        2 => {
            if bytes.len() != STATE_BYTES_V2 {
                return Err(DeviceContractError::MalformedState);
            }
            let wave = read_u32(12)?;
            if wave > 4 {
                return Err(DeviceContractError::InvalidParameterValue);
            }
            AutoPanSettings {
                amount: read_f32(0)?,
                rate_hz: read_f32(4)?,
                right_phase_degrees: read_f32(8)?,
                waveform: Waveform::from_choice(wave)?,
                ..AutoPanSettings::default()
            }
        }
        AUTO_PAN_STATE_VERSION => {
            if bytes.len() != STATE_BYTES {
                return Err(DeviceContractError::MalformedState);
            }
            let invert = match read_u32(40)? {
                0 => false,
                1 => true,
                _ => return Err(DeviceContractError::MalformedState),
            };
            AutoPanSettings {
                amount: read_f32(0)?,
                rate_hz: read_f32(4)?,
                right_phase_degrees: read_f32(8)?,
                offset_degrees: read_f32(12)?,
                shape: read_f32(16)?,
                spin: read_f32(20)?,
                waveform: Waveform::from_choice(read_u32(24)?)?,
                mode: PanMode::from_choice(read_u32(28)?)?,
                rate_mode: RateMode::from_choice(read_u32(32)?)?,
                sync_division: SyncDivision::from_choice(read_u32(36)?)?,
                invert,
                stereo_mode: StereoMode::from_choice(read_u32(44)?)?,
                mod_mode: ModMode::from_choice(read_u32(48)?)?,
            }
        }
        _ => return Err(DeviceContractError::UnsupportedStateVersion),
    };
    validate(settings)?;
    Ok(settings)
}

pub(super) fn validate(settings: AutoPanSettings) -> Result<(), DeviceContractError> {
    for binding in &BINDINGS {
        binding.descriptor.validate(binding.read(&settings))?;
    }
    Ok(())
}

pub(super) fn encode(settings: AutoPanSettings) -> Result<NativeDeviceState, DeviceContractError> {
    validate(settings)?;
    let mut payload = Vec::with_capacity(STATE_BYTES);
    for value in [
        settings.amount,
        settings.rate_hz,
        settings.right_phase_degrees,
        settings.offset_degrees,
        settings.shape,
        settings.spin,
    ] {
        payload.extend_from_slice(&value.to_le_bytes());
    }
    for tag in [
        settings.waveform as u32,
        settings.mode as u32,
        settings.rate_mode as u32,
        settings.sync_division.to_choice(),
        u32::from(settings.invert),
        settings.stereo_mode as u32,
        settings.mod_mode as u32,
    ] {
        payload.extend_from_slice(&tag.to_le_bytes());
    }
    NativeDeviceState::new(AUTO_PAN_TYPE_ID, AUTO_PAN_STATE_VERSION, payload)
}

#[derive(Clone, Copy, Debug)]
pub(super) struct AutoPanTargets {
    pub(super) amount: f64,
    pub(super) rate_hz: f64,
    pub(super) right_phase_degrees: f64,
    pub(super) waveform: Waveform,
    pub(super) mode: PanMode,
    pub(super) rate_mode: RateMode,
    pub(super) sync_division: SyncDivision,
    pub(super) offset_degrees: f64,
    pub(super) shape: f64,
    pub(super) invert: bool,
    pub(super) stereo_mode: StereoMode,
    pub(super) spin: f64,
    pub(super) mod_mode: ModMode,
}

impl From<AutoPanSettings> for AutoPanTargets {
    fn from(settings: AutoPanSettings) -> Self {
        Self {
            amount: f64::from(settings.amount),
            rate_hz: f64::from(settings.rate_hz),
            right_phase_degrees: normalize_degrees(f64::from(settings.right_phase_degrees)),
            waveform: settings.waveform,
            mode: settings.mode,
            rate_mode: settings.rate_mode,
            sync_division: settings.sync_division,
            offset_degrees: normalize_degrees(f64::from(settings.offset_degrees)),
            shape: f64::from(settings.shape),
            invert: settings.invert,
            stereo_mode: settings.stereo_mode,
            spin: f64::from(settings.spin),
            mod_mode: settings.mod_mode,
        }
    }
}
