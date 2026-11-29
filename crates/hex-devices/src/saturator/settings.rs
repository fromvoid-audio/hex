//! Saturator settings, curve enum, and v1/v2 state codec.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct SaturatorSettings {
    pub(super) drive_db: f32,
    pub(super) output_db: f32,
    pub(super) dry_wet: f32,
    pub(super) curve: SaturationCurve,
    pub(super) base_db: f32,
    pub(super) color: bool,
    pub(super) color_freq_hz: f32,
    pub(super) color_width: f32,
    pub(super) color_depth_db: f32,
    pub(super) soft_clip_out: bool,
    pub(super) dc_filter: bool,
    pub(super) ws_drive: f32,
    pub(super) ws_curve: f32,
    pub(super) ws_depth: f32,
    pub(super) ws_lin: f32,
    pub(super) ws_damp: f32,
    pub(super) ws_period: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SaturationCurve {
    AnalogClip,
    DigitalClip,
    SoftSine,
    MediumCurve,
    HardCurve,
    SinoidFold,
    BassShaper,
    Waveshaper,
}

impl SaturationCurve {
    pub(super) fn to_index(self) -> u32 {
        match self {
            Self::AnalogClip => 0,
            Self::DigitalClip => 1,
            Self::SoftSine => 2,
            Self::MediumCurve => 3,
            Self::HardCurve => 4,
            Self::SinoidFold => 5,
            Self::BassShaper => 6,
            Self::Waveshaper => 7,
        }
    }

    pub(super) fn from_index(index: u32) -> Option<Self> {
        match index {
            0 => Some(Self::AnalogClip),
            1 => Some(Self::DigitalClip),
            2 => Some(Self::SoftSine),
            3 => Some(Self::MediumCurve),
            4 => Some(Self::HardCurve),
            5 => Some(Self::SinoidFold),
            6 => Some(Self::BassShaper),
            7 => Some(Self::Waveshaper),
            _ => None,
        }
    }
}

impl Default for SaturatorSettings {
    fn default() -> Self {
        Self {
            drive_db: 0.0,
            output_db: 0.0,
            dry_wet: 1.0,
            curve: SaturationCurve::AnalogClip,
            base_db: 0.0,
            color: false,
            color_freq_hz: 1_000.0,
            color_width: 0.5,
            color_depth_db: 0.0,
            soft_clip_out: false,
            dc_filter: false,
            ws_drive: 0.5,
            ws_curve: 0.0,
            ws_depth: 0.0,
            ws_lin: 0.5,
            ws_damp: 0.0,
            ws_period: 0.0,
        }
    }
}

impl SaturatorSettings {
    pub(super) fn base_active(self) -> bool {
        self.base_db != 0.0
    }

    pub(super) fn color_active(self) -> bool {
        self.color && self.color_depth_db != 0.0
    }

    pub(super) fn has_active_filters(self) -> bool {
        self.base_active() || self.color_active()
    }

    pub(super) fn waveshaper_differs(self, other: Self) -> bool {
        self.ws_drive != other.ws_drive
            || self.ws_curve != other.ws_curve
            || self.ws_depth != other.ws_depth
            || self.ws_lin != other.ws_lin
            || self.ws_damp != other.ws_damp
            || self.ws_period != other.ws_period
    }
}

fn read_bool_tag(byte: u8) -> Result<bool, DeviceContractError> {
    match byte {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(DeviceContractError::MalformedState),
    }
}

pub(super) fn decode(state: &NativeDeviceState) -> Result<SaturatorSettings, DeviceContractError> {
    if state.type_id() != SATURATOR_TYPE_ID {
        return Err(DeviceContractError::WrongDeviceType);
    }
    let payload = state.payload();
    let read_f32 = |offset: usize| -> Result<f32, DeviceContractError> {
        let bytes: [u8; 4] = payload
            .get(offset..offset + 4)
            .ok_or(DeviceContractError::MalformedState)?
            .try_into()
            .map_err(|_| DeviceContractError::MalformedState)?;
        Ok(f32::from_le_bytes(bytes))
    };
    let settings = match state.state_version() {
        1 => {
            if payload.len() != STATE_BYTES_V1 || payload[12] > 1 {
                return Err(DeviceContractError::MalformedState);
            }
            let curve = SaturationCurve::from_index(u32::from(payload[12]))
                .ok_or(DeviceContractError::MalformedState)?;
            SaturatorSettings {
                drive_db: read_f32(0)?,
                output_db: read_f32(4)?,
                dry_wet: read_f32(8)?,
                curve,
                ..SaturatorSettings::default()
            }
        }
        SATURATOR_STATE_VERSION => {
            if payload.len() != STATE_BYTES {
                return Err(DeviceContractError::MalformedState);
            }
            let curve = SaturationCurve::from_index(u32::from(payload[52]))
                .ok_or(DeviceContractError::MalformedState)?;
            SaturatorSettings {
                drive_db: read_f32(0)?,
                output_db: read_f32(4)?,
                dry_wet: read_f32(8)?,
                base_db: read_f32(12)?,
                color_freq_hz: read_f32(16)?,
                color_width: read_f32(20)?,
                color_depth_db: read_f32(24)?,
                ws_drive: read_f32(28)?,
                ws_curve: read_f32(32)?,
                ws_depth: read_f32(36)?,
                ws_lin: read_f32(40)?,
                ws_damp: read_f32(44)?,
                ws_period: read_f32(48)?,
                curve,
                color: read_bool_tag(payload[53])?,
                soft_clip_out: read_bool_tag(payload[54])?,
                dc_filter: read_bool_tag(payload[55])?,
            }
        }
        _ => return Err(DeviceContractError::UnsupportedStateVersion),
    };
    validate_settings(settings)?;
    Ok(settings)
}

pub(super) fn validate_settings(settings: SaturatorSettings) -> Result<(), DeviceContractError> {
    for binding in &BINDINGS {
        binding.descriptor.validate(binding.read(&settings))?;
    }
    Ok(())
}

pub(super) fn encode(
    settings: SaturatorSettings,
) -> Result<NativeDeviceState, DeviceContractError> {
    validate_settings(settings)?;
    let mut payload = Vec::with_capacity(STATE_BYTES);
    for value in [
        settings.drive_db,
        settings.output_db,
        settings.dry_wet,
        settings.base_db,
        settings.color_freq_hz,
        settings.color_width,
        settings.color_depth_db,
        settings.ws_drive,
        settings.ws_curve,
        settings.ws_depth,
        settings.ws_lin,
        settings.ws_damp,
        settings.ws_period,
    ] {
        payload.extend_from_slice(&value.to_le_bytes());
    }
    payload.push(settings.curve.to_index() as u8);
    payload.push(u8::from(settings.color));
    payload.push(u8::from(settings.soft_clip_out));
    payload.push(u8::from(settings.dc_filter));
    NativeDeviceState::new(SATURATOR_TYPE_ID, SATURATOR_STATE_VERSION, payload)
}
