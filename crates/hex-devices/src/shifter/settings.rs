use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum ShifterMode {
    Pitch = 0,
    Freq = 1,
    Ring = 2,
}

impl ShifterMode {
    pub(super) fn from_choice(v: u32) -> Result<Self, DeviceContractError> {
        match v {
            0 => Ok(Self::Pitch),
            1 => Ok(Self::Freq),
            2 => Ok(Self::Ring),
            _ => Err(DeviceContractError::InvalidParameterValue),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(super) enum LfoWaveform {
    Sine = 0,
    Triangle = 1,
    SawUp = 2,
    SawDown = 3,
    Square = 4,
    SampleAndHold = 5,
}

impl LfoWaveform {
    pub(super) fn from_choice(v: u32) -> Result<Self, DeviceContractError> {
        match v {
            0 => Ok(Self::Sine),
            1 => Ok(Self::Triangle),
            2 => Ok(Self::SawUp),
            3 => Ok(Self::SawDown),
            4 => Ok(Self::Square),
            5 => Ok(Self::SampleAndHold),
            _ => Err(DeviceContractError::InvalidParameterValue),
        }
    }

    /// Evaluate bipolar LFO shape in `[-1.0, 1.0]` with Duty Cycle symmetry warp.
    pub(super) fn eval(self, phase: f64, cycle: u64, duty: f64) -> f64 {
        let p = warp_duty(phase.rem_euclid(1.0), duty);
        match self {
            Self::Sine => (TAU * p).sin(),
            Self::Triangle => 1.0 - 4.0 * ((p + 0.25).rem_euclid(1.0) - 0.5).abs(),
            Self::SawUp => 2.0 * p - 1.0,
            Self::SawDown => 1.0 - 2.0 * p,
            Self::Square => {
                if p < 0.5 {
                    1.0
                } else {
                    -1.0
                }
            }
            Self::SampleAndHold => {
                let sub = ((p * RANDOM_STEPS_PER_CYCLE as f64).floor() as usize)
                    .min(RANDOM_STEPS_PER_CYCLE - 1);
                let step = cycle
                    .wrapping_mul(RANDOM_STEPS_PER_CYCLE as u64)
                    .wrapping_add(sub as u64);
                random_bipolar(step)
            }
        }
    }
}

#[inline]
pub(super) fn warp_duty(phase: f64, duty: f64) -> f64 {
    if duty == 0.0 {
        return phase;
    }
    let mid = (0.5 + 0.45 * duty.clamp(-1.0, 1.0)).clamp(0.05, 0.95);
    if phase < mid {
        0.5 * phase / mid
    } else {
        0.5 + 0.5 * (phase - mid) / (1.0 - mid)
    }
}

pub(super) fn random_bipolar(step_index: u64) -> f64 {
    let mut z = step_index
        .wrapping_add(0x9E37_79B9_7F4A_7C15)
        .wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 30)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    let unit = (z >> 11) as f64 / ((1u64 << 53) - 1) as f64;
    2.0 * unit - 1.0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(super) enum RateMode {
    Hz = 0,
    Sync = 1,
}

impl RateMode {
    pub(super) fn from_choice(v: u32) -> Result<Self, DeviceContractError> {
        match v {
            0 => Ok(Self::Hz),
            1 => Ok(Self::Sync),
            _ => Err(DeviceContractError::InvalidParameterValue),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(super) enum StereoMode {
    Phase = 0,
    Spin = 1,
}

impl StereoMode {
    pub(super) fn from_choice(v: u32) -> Result<Self, DeviceContractError> {
        match v {
            0 => Ok(Self::Phase),
            1 => Ok(Self::Spin),
            _ => Err(DeviceContractError::InvalidParameterValue),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SyncDivision(pub(super) u8);

impl SyncDivision {
    const DEFAULT: Self = Self(9); // 1/4

    pub(super) fn from_choice(v: u32) -> Result<Self, DeviceContractError> {
        if (v as usize) < SYNC_DIVISION_BEATS.len() {
            Ok(Self(v as u8))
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

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ShifterSettings {
    pub(super) mode: ShifterMode,
    pub(super) coarse_st: f32,
    pub(super) fine_ct: f32,
    pub(super) coarse_hz: f32,
    pub(super) fine_hz: f32,
    pub(super) wide: bool,
    pub(super) window_ms: f32,
    pub(super) tone_hz: f32,
    pub(super) delay_enabled: bool,
    pub(super) delay_sync: bool,
    pub(super) delay_time_ms: f32,
    pub(super) delay_division: SyncDivision,
    pub(super) feedback: f32,
    pub(super) lfo_waveform: LfoWaveform,
    pub(super) lfo_rate_mode: RateMode,
    pub(super) lfo_rate_hz: f32,
    pub(super) lfo_sync_division: SyncDivision,
    pub(super) lfo_duty: f32,
    pub(super) lfo_stereo_mode: StereoMode,
    pub(super) lfo_stereo_amount: f32,
    pub(super) lfo_amount: f32,
    pub(super) env_enabled: bool,
    pub(super) env_attack_ms: f32,
    pub(super) env_release_ms: f32,
    pub(super) env_amount: f32,
    pub(super) drive_enabled: bool,
    pub(super) output_gain_db: f32,
    pub(super) dry_wet: f32,
}

impl Default for ShifterSettings {
    fn default() -> Self {
        Self {
            mode: ShifterMode::Pitch,
            coarse_st: 0.0,
            fine_ct: 0.0,
            coarse_hz: 0.0,
            fine_hz: 0.0,
            wide: false,
            window_ms: 10.0,
            tone_hz: 22_000.0,
            delay_enabled: false,
            delay_sync: true,
            delay_time_ms: 250.0,
            delay_division: SyncDivision::DEFAULT,
            feedback: 0.0,
            lfo_waveform: LfoWaveform::Triangle,
            lfo_rate_mode: RateMode::Hz,
            lfo_rate_hz: 0.5,
            lfo_sync_division: SyncDivision::DEFAULT,
            lfo_duty: 0.0,
            lfo_stereo_mode: StereoMode::Spin,
            lfo_stereo_amount: 0.0,
            lfo_amount: 0.0,
            env_enabled: false,
            env_attack_ms: 6.0,
            env_release_ms: 200.0,
            env_amount: 0.0,
            drive_enabled: false,
            output_gain_db: 0.0,
            dry_wet: 1.0,
        }
    }
}

pub(super) fn validate(settings: ShifterSettings) -> Result<(), DeviceContractError> {
    for binding in &BINDINGS {
        binding.descriptor.validate(binding.read(&settings))?;
    }
    Ok(())
}

pub(super) fn decode(state: &NativeDeviceState) -> Result<ShifterSettings, DeviceContractError> {
    if state.type_id() != SHIFTER_TYPE_ID {
        return Err(DeviceContractError::WrongDeviceType);
    }
    if state.state_version() != SHIFTER_STATE_VERSION {
        return Err(DeviceContractError::UnsupportedStateVersion);
    }
    let bytes = state.payload();
    if bytes.len() != STATE_BYTES {
        return Err(DeviceContractError::MalformedState);
    }
    let read_f32 = |index: usize| -> Result<f32, DeviceContractError> {
        let off = index * 4;
        let slice: [u8; 4] = bytes
            .get(off..off + 4)
            .ok_or(DeviceContractError::MalformedState)?
            .try_into()
            .map_err(|_| DeviceContractError::MalformedState)?;
        Ok(f32::from_le_bytes(slice))
    };
    let read_u32 = |index: usize| -> Result<u32, DeviceContractError> {
        let off = index * 4;
        let slice: [u8; 4] = bytes
            .get(off..off + 4)
            .ok_or(DeviceContractError::MalformedState)?
            .try_into()
            .map_err(|_| DeviceContractError::MalformedState)?;
        Ok(u32::from_le_bytes(slice))
    };
    let read_bool = |index: usize| -> Result<bool, DeviceContractError> {
        match read_u32(index)? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(DeviceContractError::MalformedState),
        }
    };
    let settings = ShifterSettings {
        mode: ShifterMode::from_choice(read_u32(0)?)?,
        coarse_st: read_f32(1)?,
        fine_ct: read_f32(2)?,
        coarse_hz: read_f32(3)?,
        fine_hz: read_f32(4)?,
        wide: read_bool(5)?,
        window_ms: read_f32(6)?,
        tone_hz: read_f32(7)?,
        delay_enabled: read_bool(8)?,
        delay_sync: read_bool(9)?,
        delay_time_ms: read_f32(10)?,
        delay_division: SyncDivision::from_choice(read_u32(11)?)?,
        feedback: read_f32(12)?,
        lfo_waveform: LfoWaveform::from_choice(read_u32(13)?)?,
        lfo_rate_mode: RateMode::from_choice(read_u32(14)?)?,
        lfo_rate_hz: read_f32(15)?,
        lfo_sync_division: SyncDivision::from_choice(read_u32(16)?)?,
        lfo_duty: read_f32(17)?,
        lfo_stereo_mode: StereoMode::from_choice(read_u32(18)?)?,
        lfo_stereo_amount: read_f32(19)?,
        lfo_amount: read_f32(20)?,
        env_enabled: read_bool(21)?,
        env_attack_ms: read_f32(22)?,
        env_release_ms: read_f32(23)?,
        env_amount: read_f32(24)?,
        drive_enabled: read_bool(25)?,
        output_gain_db: read_f32(26)?,
        dry_wet: read_f32(27)?,
    };
    validate(settings)?;
    Ok(settings)
}

pub(super) fn encode(settings: ShifterSettings) -> Result<NativeDeviceState, DeviceContractError> {
    validate(settings)?;
    let mut payload = Vec::with_capacity(STATE_BYTES);
    let words: [[u8; 4]; PARAM_COUNT] = [
        (settings.mode as u32).to_le_bytes(),
        settings.coarse_st.to_le_bytes(),
        settings.fine_ct.to_le_bytes(),
        settings.coarse_hz.to_le_bytes(),
        settings.fine_hz.to_le_bytes(),
        u32::from(settings.wide).to_le_bytes(),
        settings.window_ms.to_le_bytes(),
        settings.tone_hz.to_le_bytes(),
        u32::from(settings.delay_enabled).to_le_bytes(),
        u32::from(settings.delay_sync).to_le_bytes(),
        settings.delay_time_ms.to_le_bytes(),
        settings.delay_division.to_choice().to_le_bytes(),
        settings.feedback.to_le_bytes(),
        (settings.lfo_waveform as u32).to_le_bytes(),
        (settings.lfo_rate_mode as u32).to_le_bytes(),
        settings.lfo_rate_hz.to_le_bytes(),
        settings.lfo_sync_division.to_choice().to_le_bytes(),
        settings.lfo_duty.to_le_bytes(),
        (settings.lfo_stereo_mode as u32).to_le_bytes(),
        settings.lfo_stereo_amount.to_le_bytes(),
        settings.lfo_amount.to_le_bytes(),
        u32::from(settings.env_enabled).to_le_bytes(),
        settings.env_attack_ms.to_le_bytes(),
        settings.env_release_ms.to_le_bytes(),
        settings.env_amount.to_le_bytes(),
        u32::from(settings.drive_enabled).to_le_bytes(),
        settings.output_gain_db.to_le_bytes(),
        settings.dry_wet.to_le_bytes(),
    ];
    for word in words {
        payload.extend_from_slice(&word);
    }
    NativeDeviceState::new(SHIFTER_TYPE_ID, SHIFTER_STATE_VERSION, payload)
}

pub(super) fn parameter_slot(id: ParameterId) -> Option<usize> {
    id.value()
        .checked_sub(1)
        .map(|i| i as usize)
        .filter(|&i| i < PARAM_COUNT)
}

/// Control-side LFO curve preview computed directly from the provider's exact
/// waveform, Duty Cycle, stereo Phase/Spin, and LFO Amount laws.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShifterLfoPreview {
    pub left: [[f32; 2]; 129],
    pub right: [[f32; 2]; 129],
}

/// Compute the provider-owned LFO preview for a validated `hex.shifter` state.
pub fn lfo_preview(state: &NativeDeviceState) -> Result<ShifterLfoPreview, DeviceContractError> {
    let settings = decode(state)?;
    const SAMPLES: usize = 129;
    let duty = f64::from(settings.lfo_duty);
    let amount = f64::from(settings.lfo_amount);
    let stereo = f64::from(settings.lfo_stereo_amount);
    let mut left = [[0.0_f32; 2]; SAMPLES];
    let mut right = [[0.0_f32; 2]; SAMPLES];
    for i in 0..SAMPLES {
        let x = i as f64 / (SAMPLES - 1) as f64;
        let phase_l = match settings.lfo_stereo_mode {
            StereoMode::Phase => x,
            StereoMode::Spin => (x * (1.0 + 0.5 * stereo)).rem_euclid(1.0),
        };
        let phase_r = match settings.lfo_stereo_mode {
            StereoMode::Phase => (x + stereo).rem_euclid(1.0),
            StereoMode::Spin => (x * (1.0 - 0.5 * stereo).max(0.1)).rem_euclid(1.0),
        };
        let yl = 0.5 + 0.45 * amount * settings.lfo_waveform.eval(phase_l, 0, duty);
        let yr = 0.5 + 0.45 * amount * settings.lfo_waveform.eval(phase_r, 0, duty);
        left[i] = [x as f32, yl.clamp(0.0, 1.0) as f32];
        right[i] = [x as f32, yr.clamp(0.0, 1.0) as f32];
    }
    Ok(ShifterLfoPreview { left, right })
}
