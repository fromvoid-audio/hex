//! Parameter descriptors, payload codec, and validated state for `hex.instrument.wavetable`.

use crate::wavetable::{MIN_FRAME_SIZE, WavetableError, WavetableInterpolation, WavetableLimits};
use hex_lattice_contract::{
    DeviceAssetReference, DeviceAssetSlot, DeviceContractError, DeviceTypeId, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterKind, ParameterPresentation, ParameterValue,
};

pub const WAVETABLE_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.instrument.wavetable");
pub const WAVETABLE_STATE_VERSION: u32 = 9;
pub const MAX_WAVETABLE_VOICES: usize = 32;
pub const DEFAULT_WAVETABLE_VOICES: u8 = 16;
pub const DEFAULT_WAVETABLE_FRAME_SIZE: u16 = 256;
pub const MAX_WAVETABLE_EVENTS: usize = 1024;
pub(super) const DEFAULT_MAX_EVENTS_PER_BLOCK: usize = 259;

const PAYLOAD_MAGIC_V1: [u8; 4] = *b"HWT1";
pub(super) const PAYLOAD_BYTES: usize = 28 + 4 * MIX_COUNT;

/// Normalized table morph position (`0.0..=1.0`).
pub const TABLE_POSITION: ParameterId = ParameterId::from_static(1);
/// Master linear output gain (`0.0..=4.0`).
pub const GAIN: ParameterId = ParameterId::from_static(2);
/// Linear amplitude attack time in seconds (`0.0..=10.0 s`).
pub const ATTACK: ParameterId = ParameterId::from_static(3);
/// Linear amplitude release time in seconds (`0.0..=10.0 s`).
pub const RELEASE: ParameterId = ParameterId::from_static(4);
/// Intra-cycle waveform interpolation (`0 = linear`, `1 = cubic hermite`).
pub const INTERPOLATION: ParameterId = ParameterId::from_static(5);
/// Bounded voice count (`1..=32`).
pub const VOICE_LIMIT: ParameterId = ParameterId::from_static(6);

const INTERPOLATION_LABELS: [&str; 2] = ["linear", "cubic hermite"];

pub(super) const MIX_COUNT: usize = 88;
pub(super) const TARGET_COUNT: usize = 5 + MIX_COUNT;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OscillatorMix(pub(super) [f32; MIX_COUNT]);

impl OscillatorMix {
    pub(super) const INITIAL: Self = {
        let mut values = [0.; MIX_COUNT];
        let mut i = 0;
        while i < MIX_COUNT {
            values[i] = match DESCRIPTORS[5 + i].default {
                ParameterValue::Float(v) => v,
                ParameterValue::Choice(v) => v as f32,
                ParameterValue::Bool(v) => v as u8 as f32,
            };
            i += 1;
        }
        Self(values)
    };
    /// Internal descriptor constants from A_LEVEL onward are contiguous in the payload.
    pub(super) fn setting(&self, id: ParameterId) -> f32 {
        self.0[(id.value() - A_LEVEL.value()) as usize]
    }
    pub(super) fn value(&self, i: usize) -> ParameterValue {
        let raw = self.0[i];
        match DESCRIPTORS[5 + i].kind {
            ParameterKind::Choice { .. } => ParameterValue::Choice(raw as u32),
            _ => ParameterValue::Float(raw),
        }
    }
}
impl Default for OscillatorMix {
    fn default() -> Self {
        Self::INITIAL
    }
}

const fn scalar(
    id: ParameterId,
    label: &'static str,
    min: f32,
    max: f32,
    default: f32,
) -> ParameterDescriptor {
    ParameterDescriptor {
        id,
        label: hex_lattice_contract::ParameterLabel::from_static(label),
        kind: ParameterKind::Float {
            min,
            max,
            unit: None,
        },
        default: ParameterValue::Float(default),
        presentation: ParameterPresentation::Linear,
    }
}

pub const A_LEVEL: ParameterId = ParameterId::from_static(7);
pub const A_PAN: ParameterId = ParameterId::from_static(8);
pub const A_COARSE: ParameterId = ParameterId::from_static(9);
pub const A_FINE: ParameterId = ParameterId::from_static(10);
pub const B_POSITION: ParameterId = ParameterId::from_static(11);
pub const B_LEVEL: ParameterId = ParameterId::from_static(12);
pub const B_PAN: ParameterId = ParameterId::from_static(13);
pub const B_COARSE: ParameterId = ParameterId::from_static(14);
pub const B_FINE: ParameterId = ParameterId::from_static(15);
pub const SUB_LEVEL: ParameterId = ParameterId::from_static(16);
pub const A_BANK: ParameterId = ParameterId::from_static(17);
pub const B_BANK: ParameterId = ParameterId::from_static(18);
pub const A_WARP: ParameterId = ParameterId::from_static(19);
pub const B_WARP: ParameterId = ParameterId::from_static(20);
pub const A_AMOUNT: ParameterId = ParameterId::from_static(21);
pub const B_AMOUNT: ParameterId = ParameterId::from_static(22);

const fn choice(
    id: ParameterId,
    label: &'static str,
    labels: &'static [&'static str],
) -> ParameterDescriptor {
    ParameterDescriptor {
        id,
        label: hex_lattice_contract::ParameterLabel::from_static(label),
        kind: ParameterKind::Choice { labels },
        default: ParameterValue::Choice(0),
        presentation: ParameterPresentation::Linear,
    }
}
pub const F1_MODE: ParameterId = ParameterId::from_static(23);
pub const F1_CUTOFF: ParameterId = ParameterId::from_static(24);
pub const F1_RES: ParameterId = ParameterId::from_static(25);
pub const F1_SLOPE: ParameterId = ParameterId::from_static(26);
pub const F1_DRIVE: ParameterId = ParameterId::from_static(27);
pub const F2_MODE: ParameterId = ParameterId::from_static(28);
pub const F2_CUTOFF: ParameterId = ParameterId::from_static(29);
pub const F2_RES: ParameterId = ParameterId::from_static(30);
pub const F2_SLOPE: ParameterId = ParameterId::from_static(31);
pub const F2_DRIVE: ParameterId = ParameterId::from_static(32);
pub const ROUTING: ParameterId = ParameterId::from_static(33);
pub const LINK: ParameterId = ParameterId::from_static(34);

const MODES: [&str; 5] = ["off", "low pass", "high pass", "band pass", "notch"];
const SLOPES: [&str; 2] = ["12 db", "24 db"];
const fn cutoff(id: ParameterId, label: &'static str) -> ParameterDescriptor {
    ParameterDescriptor {
        presentation: ParameterPresentation::Logarithmic,
        ..scalar(id, label, 20., 20000., 16000.)
    }
}
pub const DECAY: ParameterId = ParameterId::from_static(35);
pub const SUSTAIN: ParameterId = ParameterId::from_static(36);
pub const AMP_CURVE: ParameterId = ParameterId::from_static(37);
pub const AMP_LOOP: ParameterId = ParameterId::from_static(38);
pub const E2_ATTACK: ParameterId = ParameterId::from_static(39);
pub const E2_DECAY: ParameterId = ParameterId::from_static(40);
pub const E2_SUSTAIN: ParameterId = ParameterId::from_static(41);
pub const E2_RELEASE: ParameterId = ParameterId::from_static(42);
pub const E2_CURVE: ParameterId = ParameterId::from_static(43);
pub const E2_LOOP: ParameterId = ParameterId::from_static(44);
pub const E3_ATTACK: ParameterId = ParameterId::from_static(45);
pub const E3_DECAY: ParameterId = ParameterId::from_static(46);
pub const E3_SUSTAIN: ParameterId = ParameterId::from_static(47);
pub const E3_RELEASE: ParameterId = ParameterId::from_static(48);
pub const E3_CURVE: ParameterId = ParameterId::from_static(49);
pub const E3_LOOP: ParameterId = ParameterId::from_static(50);
pub const SCAN_DEPTH: ParameterId = ParameterId::from_static(51);
pub const FILTER_DEPTH: ParameterId = ParameterId::from_static(52);

pub const ENVELOPES: [[ParameterId; 6]; 3] = [
    [ATTACK, DECAY, SUSTAIN, RELEASE, AMP_CURVE, AMP_LOOP],
    [
        E2_ATTACK, E2_DECAY, E2_SUSTAIN, E2_RELEASE, E2_CURVE, E2_LOOP,
    ],
    [
        E3_ATTACK, E3_DECAY, E3_SUSTAIN, E3_RELEASE, E3_CURVE, E3_LOOP,
    ],
];
const GATE: [&str; 2] = ["hold", "loop"];
pub const LFOS: [[ParameterId; 5]; 2] = [
    [
        ParameterId::from_static(53),
        ParameterId::from_static(54),
        ParameterId::from_static(55),
        ParameterId::from_static(56),
        ParameterId::from_static(57),
    ],
    [
        ParameterId::from_static(58),
        ParameterId::from_static(59),
        ParameterId::from_static(60),
        ParameterId::from_static(61),
        ParameterId::from_static(62),
    ],
];
pub const ROUTES: [[ParameterId; 3]; 8] = [
    [
        ParameterId::from_static(63),
        ParameterId::from_static(64),
        ParameterId::from_static(65),
    ],
    [
        ParameterId::from_static(66),
        ParameterId::from_static(67),
        ParameterId::from_static(68),
    ],
    [
        ParameterId::from_static(69),
        ParameterId::from_static(70),
        ParameterId::from_static(71),
    ],
    [
        ParameterId::from_static(72),
        ParameterId::from_static(73),
        ParameterId::from_static(74),
    ],
    [
        ParameterId::from_static(75),
        ParameterId::from_static(76),
        ParameterId::from_static(77),
    ],
    [
        ParameterId::from_static(78),
        ParameterId::from_static(79),
        ParameterId::from_static(80),
    ],
    [
        ParameterId::from_static(81),
        ParameterId::from_static(82),
        ParameterId::from_static(83),
    ],
    [
        ParameterId::from_static(84),
        ParameterId::from_static(85),
        ParameterId::from_static(86),
    ],
];

const SHAPES: [&str; 6] = ["sine", "triangle", "rise", "fall", "square", "random"];
const SYNC: [&str; 8] = [
    "free", "1/16", "1/8", "1/4", "1/2", "1 bar", "2 bars", "4 bars",
];
const SOURCES: [&str; 12] = [
    "off", "amp", "env 2", "env 3", "lfo 1", "lfo 2", "velocity", "key", "wheel", "pressure",
    "slide", "bend",
];
const DESTS: [&str; 11] = [
    "off",
    "a position",
    "b position",
    "cutoff",
    "pan",
    "pitch",
    "gain",
    "a warp",
    "b warp",
    "a level",
    "b level",
];
pub const VOICE_MODE: ParameterId = ParameterId::from_static(87);
pub const GLIDE: ParameterId = ParameterId::from_static(88);
pub const UNISON: ParameterId = ParameterId::from_static(89);
pub const STACK_COUNT: ParameterId = ParameterId::from_static(90);
pub const DETUNE: ParameterId = ParameterId::from_static(91);
pub const WIDTH: ParameterId = ParameterId::from_static(92);
pub const A_SOURCE: ParameterId = ParameterId::from_static(93);
pub const B_SOURCE: ParameterId = ParameterId::from_static(94);
const INPUTS: [&str; 3] = ["bank", "smooth", "raw"];
pub(super) static DESCRIPTORS: [ParameterDescriptor; TARGET_COUNT + 1] = [
    ParameterDescriptor {
        id: TABLE_POSITION,
        label: hex_lattice_contract::ParameterLabel::from_static("table position"),
        kind: ParameterKind::Float {
            min: 0.0,
            max: 1.0,
            unit: None,
        },
        default: ParameterValue::Float(0.0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: GAIN,
        label: hex_lattice_contract::ParameterLabel::from_static("gain"),
        kind: ParameterKind::Float {
            min: 0.0,
            max: 4.0,
            unit: None,
        },
        default: ParameterValue::Float(1.0),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: ATTACK,
        label: hex_lattice_contract::ParameterLabel::from_static("attack"),
        kind: ParameterKind::Float {
            min: 0.0,
            max: 10.0,
            unit: Some("s"),
        },
        default: ParameterValue::Float(0.002),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: RELEASE,
        label: hex_lattice_contract::ParameterLabel::from_static("release"),
        kind: ParameterKind::Float {
            min: 0.0,
            max: 10.0,
            unit: Some("s"),
        },
        default: ParameterValue::Float(0.02),
        presentation: ParameterPresentation::Linear,
    },
    ParameterDescriptor {
        id: INTERPOLATION,
        label: hex_lattice_contract::ParameterLabel::from_static("interpolation"),
        kind: ParameterKind::Choice {
            labels: &INTERPOLATION_LABELS,
        },
        default: ParameterValue::Choice(1),
        presentation: ParameterPresentation::Linear,
    },
    scalar(A_LEVEL, "a level", 0., 1., 1.),
    scalar(A_PAN, "a pan", -1., 1., 0.),
    scalar(A_COARSE, "a coarse", -48., 48., 0.),
    scalar(A_FINE, "a fine", -100., 100., 0.),
    scalar(B_POSITION, "b position", 0., 1., 0.),
    scalar(B_LEVEL, "b level", 0., 1., 0.),
    scalar(B_PAN, "b pan", -1., 1., 0.),
    scalar(B_COARSE, "b coarse", -48., 48., 0.),
    scalar(B_FINE, "b fine", -100., 100., 0.),
    scalar(SUB_LEVEL, "sub level", 0., 1., 0.),
    choice(A_BANK, "a bank", &crate::wavetable::BANK_NAMES),
    choice(B_BANK, "b bank", &crate::wavetable::BANK_NAMES),
    choice(A_WARP, "a warp", &crate::wavetable::WARP_NAMES),
    choice(B_WARP, "b warp", &crate::wavetable::WARP_NAMES),
    scalar(A_AMOUNT, "a amount", 0., 1., 0.),
    scalar(B_AMOUNT, "b amount", 0., 1., 0.),
    choice(F1_MODE, "filter 1 mode", &MODES),
    cutoff(F1_CUTOFF, "filter 1 cutoff"),
    scalar(F1_RES, "filter 1 resonance", 0., 1., 0.),
    choice(F1_SLOPE, "filter 1 slope", &SLOPES),
    scalar(F1_DRIVE, "filter 1 drive", 0., 1., 0.),
    choice(F2_MODE, "filter 2 mode", &MODES),
    cutoff(F2_CUTOFF, "filter 2 cutoff"),
    scalar(F2_RES, "filter 2 resonance", 0., 1., 0.),
    choice(F2_SLOPE, "filter 2 slope", &SLOPES),
    scalar(F2_DRIVE, "filter 2 drive", 0., 1., 0.),
    choice(ROUTING, "filter routing", &["serial", "parallel", "split"]),
    choice(LINK, "cutoff link", &["free", "linked"]),
    scalar(DECAY, "decay", 0., 10., 0.25),
    scalar(SUSTAIN, "sustain", 0., 1., 1.),
    scalar(AMP_CURVE, "amp curve", -1., 1., 0.),
    choice(AMP_LOOP, "amp loop", &GATE),
    scalar(E2_ATTACK, "env 2 attack", 0., 10., 0.01),
    scalar(E2_DECAY, "env 2 decay", 0., 10., 0.35),
    scalar(E2_SUSTAIN, "env 2 sustain", 0., 1., 0.),
    scalar(E2_RELEASE, "env 2 release", 0., 10., 0.2),
    scalar(E2_CURVE, "env 2 curve", -1., 1., 0.),
    choice(E2_LOOP, "env 2 loop", &GATE),
    scalar(E3_ATTACK, "env 3 attack", 0., 10., 0.01),
    scalar(E3_DECAY, "env 3 decay", 0., 10., 0.35),
    scalar(E3_SUSTAIN, "env 3 sustain", 0., 1., 0.),
    scalar(E3_RELEASE, "env 3 release", 0., 10., 0.2),
    scalar(E3_CURVE, "env 3 curve", -1., 1., 0.),
    choice(E3_LOOP, "env 3 loop", &GATE),
    scalar(SCAN_DEPTH, "scan depth", -1., 1., 0.),
    scalar(FILTER_DEPTH, "filter depth", -1., 1., 0.),
    choice(LFOS[0][0], "lfo 1 shape", &SHAPES),
    ParameterDescriptor {
        presentation: ParameterPresentation::Logarithmic,
        ..scalar(LFOS[0][1], "lfo 1 rate", 0.01, 40., 1.)
    },
    choice(LFOS[0][2], "lfo 1 sync", &SYNC),
    scalar(LFOS[0][3], "lfo 1 phase", 0., 1., 0.),
    scalar(LFOS[0][4], "lfo 1 fade", 0., 10., 0.),
    choice(LFOS[1][0], "lfo 2 shape", &SHAPES),
    ParameterDescriptor {
        presentation: ParameterPresentation::Logarithmic,
        ..scalar(LFOS[1][1], "lfo 2 rate", 0.01, 40., 2.)
    },
    choice(LFOS[1][2], "lfo 2 sync", &SYNC),
    scalar(LFOS[1][3], "lfo 2 phase", 0., 1., 0.),
    scalar(LFOS[1][4], "lfo 2 fade", 0., 10., 0.),
    choice(ROUTES[0][0], "route 1 source", &SOURCES),
    choice(ROUTES[0][1], "route 1 target", &DESTS),
    scalar(ROUTES[0][2], "route 1 depth", -1., 1., 0.),
    choice(ROUTES[1][0], "route 2 source", &SOURCES),
    choice(ROUTES[1][1], "route 2 target", &DESTS),
    scalar(ROUTES[1][2], "route 2 depth", -1., 1., 0.),
    choice(ROUTES[2][0], "route 3 source", &SOURCES),
    choice(ROUTES[2][1], "route 3 target", &DESTS),
    scalar(ROUTES[2][2], "route 3 depth", -1., 1., 0.),
    choice(ROUTES[3][0], "route 4 source", &SOURCES),
    choice(ROUTES[3][1], "route 4 target", &DESTS),
    scalar(ROUTES[3][2], "route 4 depth", -1., 1., 0.),
    choice(ROUTES[4][0], "route 5 source", &SOURCES),
    choice(ROUTES[4][1], "route 5 target", &DESTS),
    scalar(ROUTES[4][2], "route 5 depth", -1., 1., 0.),
    choice(ROUTES[5][0], "route 6 source", &SOURCES),
    choice(ROUTES[5][1], "route 6 target", &DESTS),
    scalar(ROUTES[5][2], "route 6 depth", -1., 1., 0.),
    choice(ROUTES[6][0], "route 7 source", &SOURCES),
    choice(ROUTES[6][1], "route 7 target", &DESTS),
    scalar(ROUTES[6][2], "route 7 depth", -1., 1., 0.),
    choice(ROUTES[7][0], "route 8 source", &SOURCES),
    choice(ROUTES[7][1], "route 8 target", &DESTS),
    scalar(ROUTES[7][2], "route 8 depth", -1., 1., 0.),
    choice(VOICE_MODE, "voice mode", &["poly", "mono"]),
    scalar(GLIDE, "glide", 0., 5., 0.),
    choice(
        UNISON,
        "unison",
        &["off", "classic", "shimmer", "fifths", "octaves"],
    ),
    choice(
        STACK_COUNT,
        "stack voices",
        &["2", "3", "4", "5", "6", "7", "8"],
    ),
    scalar(DETUNE, "detune", 0., 1., 0.24),
    scalar(WIDTH, "width", 0., 1., 0.85),
    choice(A_SOURCE, "a source", &INPUTS),
    choice(B_SOURCE, "b source", &INPUTS),
    ParameterDescriptor {
        id: VOICE_LIMIT,
        label: hex_lattice_contract::ParameterLabel::from_static("voice limit"),
        kind: ParameterKind::Float {
            min: 1.0,
            max: MAX_WAVETABLE_VOICES as f32,
            unit: None,
        },
        default: ParameterValue::Float(DEFAULT_WAVETABLE_VOICES as f32),
        presentation: ParameterPresentation::Linear,
    },
];

pub(super) fn interp_to_u8(mode: WavetableInterpolation) -> u8 {
    match mode {
        WavetableInterpolation::Linear => 0,
        WavetableInterpolation::CubicHermite => 1,
    }
}

pub(super) fn interp_from_u8(raw: u8) -> Result<WavetableInterpolation, DeviceContractError> {
    match raw {
        0 => Ok(WavetableInterpolation::Linear),
        1 => Ok(WavetableInterpolation::CubicHermite),
        _ => Err(DeviceContractError::MalformedState),
    }
}

pub(super) fn map_wavetable_error(error: WavetableError) -> DeviceContractError {
    match error {
        WavetableError::InvalidLimits
        | WavetableError::InvalidSampleRate
        | WavetableError::InvalidFrameSize
        | WavetableError::InvalidOscillatorSettings
        | WavetableError::WorkLimitExceeded => DeviceContractError::InvalidParameterValue,
        WavetableError::InvalidIdentity
        | WavetableError::UnalignedFrameCount
        | WavetableError::TableCountOutOfBounds
        | WavetableError::MemoryLimitExceeded
        | WavetableError::NonFiniteSample
        | WavetableError::SourceUnavailable => DeviceContractError::AssetResourcesUnavailable,
    }
}

/// Only explicitly selected factory patches may render without media.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WavetableSource {
    Empty,
    BasicShapes,
    Asset(DeviceAssetSlot),
    /// Free-length WAV scanned in overlapping or evenly spaced windows.
    Sample(DeviceAssetSlot),
}
impl WavetableSource {
    pub fn slot(self) -> Option<DeviceAssetSlot> {
        match self {
            Self::Asset(slot) | Self::Sample(slot) => Some(slot),
            Self::Empty | Self::BasicShapes => None,
        }
    }
}

/// Authored scalar state for `hex.instrument.wavetable` (no PCM or leases).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WavetableState {
    pub mix: OscillatorMix,
    pub source: WavetableSource,
    pub frame_size: u16,
    pub table_position: f32,
    pub gain: f32,
    pub attack_seconds: f32,
    pub release_seconds: f32,
    pub interpolation: WavetableInterpolation,
    pub voice_limit: u8,
}

impl WavetableState {
    /// Explicit empty silent state (unbound slot, 0 asset references).
    pub const fn empty() -> Self {
        Self {
            mix: OscillatorMix::INITIAL,
            source: WavetableSource::Empty,
            frame_size: DEFAULT_WAVETABLE_FRAME_SIZE,
            table_position: 0.0,
            gain: 1.0,
            attack_seconds: 0.002,
            release_seconds: 0.02,
            interpolation: WavetableInterpolation::CubicHermite,
            voice_limit: DEFAULT_WAVETABLE_VOICES,
        }
    }

    /// The project edit binds the new asset after checking the old references.
    /// Keep a replacement's source choices unless both were switched to banks.
    pub fn sample_template(
        state: &NativeDeviceState,
        slot: DeviceAssetSlot,
        frames: usize,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        if !(MIN_FRAME_SIZE..=crate::wavetable::MAX_TOTAL_FRAMES).contains(&frames) {
            return Err(DeviceContractError::MalformedState);
        }
        let mut patch = Self::from_native(state)?;
        patch.source = WavetableSource::Sample(slot);
        patch.frame_size =
            (1usize << frames.ilog2()).min(WavetableLimits::DEFAULT.max_frame_size) as u16;
        if patch.mix.setting(A_SOURCE) == 0. && patch.mix.setting(B_SOURCE) == 0. {
            patch.mix.0[(A_SOURCE.value() - A_LEVEL.value()) as usize] = 1.;
        }
        patch.to_native()?.with_host_metadata_from(state)
    }

    pub fn validate(self) -> Result<(), DeviceContractError> {
        for (i, descriptor) in DESCRIPTORS[5..TARGET_COUNT].iter().enumerate() {
            let value = self.mix.value(i);
            if let ParameterValue::Choice(raw) = value
                && raw as f32 != self.mix.0[i]
            {
                return Err(DeviceContractError::MalformedState);
            }
            descriptor
                .validate(value)
                .map_err(|_| DeviceContractError::MalformedState)?;
        }
        let frame_size = usize::from(self.frame_size);
        if (self.source == WavetableSource::BasicShapes
            && self.frame_size != DEFAULT_WAVETABLE_FRAME_SIZE)
            || !(MIN_FRAME_SIZE..=WavetableLimits::DEFAULT.max_frame_size).contains(&frame_size)
            || !frame_size.is_power_of_two()
        {
            return Err(DeviceContractError::MalformedState);
        }
        if !self.table_position.is_finite() || !(0.0..=1.0).contains(&self.table_position) {
            return Err(DeviceContractError::MalformedState);
        }
        if !self.gain.is_finite() || !(0.0..=4.0).contains(&self.gain) {
            return Err(DeviceContractError::MalformedState);
        }
        if !self.attack_seconds.is_finite() || !(0.0..=10.0).contains(&self.attack_seconds) {
            return Err(DeviceContractError::MalformedState);
        }
        if !self.release_seconds.is_finite() || !(0.0..=10.0).contains(&self.release_seconds) {
            return Err(DeviceContractError::MalformedState);
        }
        if self.voice_limit == 0 || usize::from(self.voice_limit) > MAX_WAVETABLE_VOICES {
            return Err(DeviceContractError::MalformedState);
        }
        Ok(())
    }

    pub fn encode_payload(self) -> Result<Vec<u8>, DeviceContractError> {
        self.validate()?;
        let mut out = Vec::new();
        out.try_reserve_exact(PAYLOAD_BYTES)
            .map_err(|_| DeviceContractError::MalformedState)?;
        out.extend_from_slice(if self.source == WavetableSource::BasicShapes {
            b"HWF9"
        } else if matches!(self.source, WavetableSource::Sample(_)) {
            b"HWS9"
        } else {
            b"HWT9"
        });
        out.push(interp_to_u8(self.interpolation));
        out.push(self.voice_limit);
        out.extend_from_slice(&self.frame_size.to_le_bytes());
        let raw_slot = self.source.slot().map_or(0_u32, DeviceAssetSlot::value);
        out.extend_from_slice(&raw_slot.to_le_bytes());
        out.extend_from_slice(&self.table_position.to_le_bytes());
        out.extend_from_slice(&self.gain.to_le_bytes());
        out.extend_from_slice(&self.attack_seconds.to_le_bytes());
        out.extend_from_slice(&self.release_seconds.to_le_bytes());
        for value in self.mix.0 {
            out.extend_from_slice(&value.to_le_bytes());
        }
        Ok(out)
    }

    pub fn decode_payload(payload: &[u8]) -> Result<Self, DeviceContractError> {
        Self::decode_versioned(WAVETABLE_STATE_VERSION, payload)
    }

    pub fn decode_versioned(version: u32, payload: &[u8]) -> Result<Self, DeviceContractError> {
        let factory = match (version, payload.get(..4)) {
            (1, Some(magic)) if magic == PAYLOAD_MAGIC_V1 => false,
            (2, Some(b"HWT2")) => false,
            (2, Some(b"HWF2")) => true,
            (3, Some(b"HWT3")) => false,
            (3, Some(b"HWF3")) => true,
            (4, Some(b"HWT4")) => false,
            (4, Some(b"HWF4")) => true,
            (5, Some(b"HWT5")) => false,
            (5, Some(b"HWF5")) => true,
            (6, Some(b"HWT6")) => false,
            (6, Some(b"HWF6")) => true,
            (7, Some(b"HWT7")) => false,
            (7, Some(b"HWF7")) => true,
            (8, Some(b"HWT8")) => false,
            (8, Some(b"HWF8")) => true,
            (9, Some(b"HWF9")) => true,
            (9, Some(b"HWT9" | b"HWS9")) => false,
            (1..=9, _) => return Err(DeviceContractError::MalformedState),
            _ => return Err(DeviceContractError::UnsupportedStateVersion),
        };
        if payload.len()
            != match version {
                1 | 2 => 28,
                3 => 68,
                4 => 92,
                5 => 140,
                6 => 212,
                7 => 348,
                8 => 372,
                _ => PAYLOAD_BYTES,
            }
        {
            return Err(DeviceContractError::MalformedState);
        }
        let interpolation = interp_from_u8(payload[4])?;
        let voice_limit = payload[5];
        let frame_size = u16::from_le_bytes([payload[6], payload[7]]);
        let raw_slot = u32::from_le_bytes([payload[8], payload[9], payload[10], payload[11]]);
        let source = match (factory, raw_slot) {
            (true, 0) => WavetableSource::BasicShapes,
            (true, _) => return Err(DeviceContractError::MalformedState),
            (false, id) if payload.starts_with(b"HWS9") => WavetableSource::Sample(
                DeviceAssetSlot::new(id).map_err(|_| DeviceContractError::MalformedState)?,
            ),
            (false, 0) => WavetableSource::Empty,
            (false, id) => WavetableSource::Asset(
                DeviceAssetSlot::new(id).map_err(|_| DeviceContractError::MalformedState)?,
            ),
        };
        let table_position =
            f32::from_le_bytes([payload[12], payload[13], payload[14], payload[15]]);
        let gain = f32::from_le_bytes([payload[16], payload[17], payload[18], payload[19]]);
        let attack_seconds =
            f32::from_le_bytes([payload[20], payload[21], payload[22], payload[23]]);
        let release_seconds =
            f32::from_le_bytes([payload[24], payload[25], payload[26], payload[27]]);
        let mut mix = OscillatorMix::INITIAL;
        for (dst, bytes) in mix.0.iter_mut().zip(payload[28..].chunks_exact(4)) {
            *dst = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        }
        let state = Self {
            mix,
            source,
            frame_size,
            table_position,
            gain,
            attack_seconds,
            release_seconds,
            interpolation,
            voice_limit,
        };
        state.validate()?;
        Ok(state)
    }

    pub fn to_native(self) -> Result<NativeDeviceState, DeviceContractError> {
        let payload = self.encode_payload()?;
        NativeDeviceState::new(WAVETABLE_TYPE_ID, WAVETABLE_STATE_VERSION, payload)
    }

    /// Encode bound wavetable state with its single validated host `DeviceAssetReference`.
    pub fn to_native_with_asset(
        self,
        reference: DeviceAssetReference,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        if self.source.slot() != Some(reference.slot) {
            return Err(DeviceContractError::MalformedState);
        }
        self.to_native()?.with_asset_references(vec![reference])
    }

    pub fn from_native(state: &NativeDeviceState) -> Result<Self, DeviceContractError> {
        if state.type_id() != WAVETABLE_TYPE_ID {
            return Err(DeviceContractError::MalformedState);
        }
        let decoded = Self::decode_versioned(state.state_version(), state.payload())?;
        validate_asset_binding(decoded.source.slot(), state.asset_references())?;
        Ok(decoded)
    }
}

pub(super) fn validate_asset_binding(
    slot: Option<DeviceAssetSlot>,
    references: &[DeviceAssetReference],
) -> Result<(), DeviceContractError> {
    match slot {
        None => {
            if !references.is_empty() {
                return Err(DeviceContractError::MalformedState);
            }
        }
        Some(expected_slot) => {
            if references.len() != 1 || references[0].slot != expected_slot {
                return Err(DeviceContractError::MalformedState);
            }
        }
    }
    Ok(())
}
