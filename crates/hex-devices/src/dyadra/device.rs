//! v5 adds performance settings and two 25×19 signed depth banks after
//! the scalar words. Little endian i16 basis points, target then source order.
//! v4 appends two independently bypassed filter banks.
//! v3 appends independent contours and LFOs with neutral depths.
//! Dyadra v2 adds two scale switches and expands the model choices. V1
//! retains the initial two choices and migrates with both switches off. Each version uses one little-endian word per descriptor, in stable ID order.
//! The payload is device-local and carries no resource references. Keep the
//! original descriptor order when migrating older states.
use super::{
    Model,
    runtime::Factory,
    voices::{Layer, Patch},
};
use hex_lattice::{DevicePreparationContext, NativeInstrumentDefinition, PreparedNativeInstrument};
use hex_lattice_contract::{
    DeviceContractError as Error, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor as Descriptor, ParameterId, ParameterKind, ParameterLabel,
    ParameterPresentation, ParameterSemantics, ParameterValue as Value,
};

pub const TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.instrument.dyadra");
pub struct Definition;
pub static DEFINITION: Definition = Definition;
const fn scalar(
    id: u32,
    name: &'static str,
    min: f32,
    max: f32,
    default: f32,
    unit: Option<&'static str>,
) -> Descriptor {
    Descriptor {
        id: ParameterId::from_static(id),
        label: ParameterLabel::from_static(name),
        kind: ParameterKind::Float { min, max, unit },
        default: Value::Float(default),
        presentation: ParameterPresentation::Linear,
    }
}
const fn choice(
    id: u32,
    name: &'static str,
    labels: &'static [&'static str],
    default: u32,
) -> Descriptor {
    Descriptor {
        id: ParameterId::from_static(id),
        label: ParameterLabel::from_static(name),
        kind: ParameterKind::Choice { labels },
        default: Value::Choice(default),
        presentation: ParameterPresentation::Linear,
    }
}
const SWITCH: &[&str] = &["off", "on"];
use super::bank::{ALGORITHMS, LABELS as MODELS};
pub(super) const N: usize = 136;
use super::matrix::Matrix;
const FILTERS: &[&str] = &[
    "morph 12",
    "morph 24",
    "soft low",
    "soft high",
    "hard band",
    "crunch",
    "switched",
    "filth",
    "peak",
    "notch",
    "phaser",
    "reduce",
    "vowel",
    "comb +",
    "comb -",
    "plate",
    "membrane",
];
const MODES: &[&str] = &["gate", "trigger", "loop", "ad loop"];
const WAVES: &[&str] = &["morph", "ramp", "wander", "alternate", "euclid", "pulsate"];
const CLASSIC: &[&str] = &["sine", "triangle", "rise", "fall", "square", "sample hold"];
const DIVISIONS: &[&str] = &[
    "free", "1/64", "1/32", "1/16t", "1/16", "1/8t", "1/8", "1/8d", "1/4", "1/4d", "1/2", "1 bar",
    "2 bars", "4 bars", "8 bars",
];
const BEATS: [f64; 15] = [
    0.,
    0.0625,
    0.125,
    1. / 6.,
    0.25,
    1. / 3.,
    0.5,
    0.75,
    1.,
    1.5,
    2.,
    4.,
    8.,
    16.,
    32.,
];
const FX: &[&str] = &[
    "off",
    "offset",
    "attenuverter",
    "gate",
    "skew unipolar",
    "skew bipolar",
    "unipolar",
    "quantize",
    "sample hold",
    "free hold",
    "clip",
    "fade in",
    "fade out",
    "slew down",
    "slew up",
    "slew both",
    "trigger envelope",
    "compare",
    "scramble",
];
pub(super) static CONTROLS: [Descriptor; N] = [
    choice(1, "a model", MODELS, 0),
    scalar(2, "a macro 1", 0., 1., 0.25, None),
    scalar(3, "a macro 2", 0., 1., 0.5, None),
    scalar(4, "a transpose", -48., 48., 0., Some("st")),
    scalar(5, "a fine", -100., 100., 0., Some("ct")),
    choice(6, "a key track", SWITCH, 1),
    choice(7, "a reset", SWITCH, 1),
    scalar(8, "a level", 0., 2., 1.0, None),
    scalar(9, "a pan", -1., 1., 0., None),
    scalar(10, "a tone", -1., 1., 0., None),
    scalar(11, "a attack", 0., 20., 0.002, Some("s")),
    scalar(12, "a release", 0., 20., 0.1, Some("s")),
    choice(13, "a power", SWITCH, 1),
    choice(14, "b model", MODELS, 0),
    scalar(15, "b macro 1", 0., 1., 0.25, None),
    scalar(16, "b macro 2", 0., 1., 0.5, None),
    scalar(17, "b transpose", -48., 48., 0., Some("st")),
    scalar(18, "b fine", -100., 100., 7., Some("ct")),
    choice(19, "b key track", SWITCH, 1),
    choice(20, "b reset", SWITCH, 1),
    scalar(21, "b level", 0., 2., 0.5, None),
    scalar(22, "b pan", -1., 1., 0., None),
    scalar(23, "b tone", -1., 1., 0., None),
    scalar(24, "b attack", 0., 20., 0.002, Some("s")),
    scalar(25, "b release", 0., 20., 0.1, Some("s")),
    choice(26, "b power", SWITCH, 1),
    scalar(27, "volume", 0., 2., 0.2, None),
    scalar(28, "drive", 1., 16., 1., None),
    choice(29, "limit", SWITCH, 1),
    scalar(30, "glide", 0., 10., 0., Some("s")),
    choice(31, "glide mode", &["continuous", "stepped"], 0),
    scalar(32, "spread", 0., 1., 0., None),
    scalar(33, "spread to pan", -1., 1., 0., None),
    choice(
        34,
        "voices",
        &[
            "mono", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12",
        ],
        7,
    ),
    choice(35, "stack", &["off", "2", "3", "4", "5", "6", "7", "8"], 0),
    choice(36, "legato", SWITCH, 0),
    choice(37, "a scale", SWITCH, 0),
    choice(38, "b scale", SWITCH, 0),
    scalar(39, "a decay", 0.0, 20.0, 0.0, Some("s")),
    scalar(40, "a sustain", 0.0, 1.0, 1.0, None),
    scalar(41, "a attack curve", -1.0, 1.0, 0.0, None),
    scalar(42, "a decay curve", -1.0, 1.0, 0.0, None),
    scalar(43, "a release curve", -1.0, 1.0, 0.0, None),
    choice(44, "a mode", MODES, 0),
    scalar(45, "a mod attack", 0.0, 20.0, 0.01, Some("s")),
    scalar(46, "a mod release", 0.0, 20.0, 0.1, Some("s")),
    scalar(47, "a mod decay", 0.0, 20.0, 0.25, Some("s")),
    scalar(48, "a mod sustain", -1.0, 1.0, 0.0, None),
    scalar(49, "a mod attack curve", -1.0, 1.0, 0.0, None),
    scalar(50, "a mod decay curve", -1.0, 1.0, 0.0, None),
    scalar(51, "a mod release curve", -1.0, 1.0, 0.0, None),
    choice(52, "a mod mode", MODES, 0),
    scalar(53, "a mod initial", -1.0, 1.0, 0.0, None),
    scalar(54, "a mod peak", -1.0, 1.0, 1.0, None),
    scalar(55, "a mod final", -1.0, 1.0, 0.0, None),
    choice(56, "a lfo 1 wave", WAVES, 0),
    scalar(57, "a lfo 1 rate", 0.01, 100.0, 1.0, Some("hz")),
    choice(58, "a lfo 1 sync", DIVISIONS, 0),
    scalar(59, "a lfo 1 phase", 0.0, 1.0, 0.0, None),
    choice(60, "a lfo 1 retrigger", SWITCH, 0),
    choice(61, "a lfo 2 wave", CLASSIC, 0),
    scalar(62, "a lfo 2 rate", 0.01, 100.0, 6.0, Some("hz")),
    choice(63, "a lfo 2 sync", DIVISIONS, 0),
    scalar(64, "a lfo 2 phase", 0.0, 1.0, 0.0, None),
    choice(65, "a lfo 2 retrigger", SWITCH, 0),
    scalar(66, "a lfo shape", 0.0, 1.0, 0.0, None),
    scalar(67, "a lfo width", 0.0, 1.0, 0.5, None),
    choice(68, "a fx 1", FX, 0),
    scalar(69, "a fx 1 amount", 0.0, 1.0, 0.5, None),
    choice(70, "a fx 2", FX, 0),
    scalar(71, "a fx 2 amount", 0.0, 1.0, 0.5, None),
    scalar(72, "a mod to macro 1", -1.0, 1.0, 0.0, None),
    scalar(73, "a lfo 1 to macro 1", -1.0, 1.0, 0.0, None),
    scalar(74, "a fx to macro 1", -1.0, 1.0, 0.0, None),
    scalar(75, "a lfo 2 to macro 1", -1.0, 1.0, 0.0, None),
    scalar(76, "b decay", 0.0, 20.0, 0.0, Some("s")),
    scalar(77, "b sustain", 0.0, 1.0, 1.0, None),
    scalar(78, "b attack curve", -1.0, 1.0, 0.0, None),
    scalar(79, "b decay curve", -1.0, 1.0, 0.0, None),
    scalar(80, "b release curve", -1.0, 1.0, 0.0, None),
    choice(81, "b mode", MODES, 0),
    scalar(82, "b mod attack", 0.0, 20.0, 0.01, Some("s")),
    scalar(83, "b mod release", 0.0, 20.0, 0.1, Some("s")),
    scalar(84, "b mod decay", 0.0, 20.0, 0.25, Some("s")),
    scalar(85, "b mod sustain", -1.0, 1.0, 0.0, None),
    scalar(86, "b mod attack curve", -1.0, 1.0, 0.0, None),
    scalar(87, "b mod decay curve", -1.0, 1.0, 0.0, None),
    scalar(88, "b mod release curve", -1.0, 1.0, 0.0, None),
    choice(89, "b mod mode", MODES, 0),
    scalar(90, "b mod initial", -1.0, 1.0, 0.0, None),
    scalar(91, "b mod peak", -1.0, 1.0, 1.0, None),
    scalar(92, "b mod final", -1.0, 1.0, 0.0, None),
    choice(93, "b lfo 1 wave", WAVES, 0),
    scalar(94, "b lfo 1 rate", 0.01, 100.0, 1.0, Some("hz")),
    choice(95, "b lfo 1 sync", DIVISIONS, 0),
    scalar(96, "b lfo 1 phase", 0.0, 1.0, 0.0, None),
    choice(97, "b lfo 1 retrigger", SWITCH, 0),
    choice(98, "b lfo 2 wave", CLASSIC, 0),
    scalar(99, "b lfo 2 rate", 0.01, 100.0, 6.0, Some("hz")),
    choice(100, "b lfo 2 sync", DIVISIONS, 0),
    scalar(101, "b lfo 2 phase", 0.0, 1.0, 0.0, None),
    choice(102, "b lfo 2 retrigger", SWITCH, 0),
    scalar(103, "b lfo shape", 0.0, 1.0, 0.0, None),
    scalar(104, "b lfo width", 0.0, 1.0, 0.5, None),
    choice(105, "b fx 1", FX, 0),
    scalar(106, "b fx 1 amount", 0.0, 1.0, 0.5, None),
    choice(107, "b fx 2", FX, 0),
    scalar(108, "b fx 2 amount", 0.0, 1.0, 0.5, None),
    scalar(109, "b mod to macro 1", -1.0, 1.0, 0.0, None),
    scalar(110, "b lfo 1 to macro 1", -1.0, 1.0, 0.0, None),
    scalar(111, "b fx to macro 1", -1.0, 1.0, 0.0, None),
    scalar(112, "b lfo 2 to macro 1", -1.0, 1.0, 0.0, None),
    choice(113, "link envelopes", SWITCH, 0),
    choice(114, "a filter", SWITCH, 0),
    choice(115, "a filter type", FILTERS, 0),
    scalar(116, "a cutoff", 20., 20000., 1200., Some("hz")),
    scalar(117, "a filter 1", 0., 1., 0.35, None),
    scalar(118, "a filter 2", 0., 1., 0., None),
    choice(119, "a filter scale", SWITCH, 0),
    choice(120, "b filter", SWITCH, 0),
    choice(121, "b filter type", FILTERS, 0),
    scalar(122, "b cutoff", 20., 20000., 1200., Some("hz")),
    scalar(123, "b filter 1", 0., 1., 0.35, None),
    scalar(124, "b filter 2", 0., 1., 0., None),
    choice(125, "b filter scale", SWITCH, 0),
    scalar(126, "a octave", -4., 4., 0., None),
    scalar(127, "b octave", -4., 4., 0., None),
    choice(128, "a phase spread", SWITCH, 0),
    choice(129, "b phase spread", SWITCH, 0),
    choice(130, "use scale", SWITCH, 0),
    choice(
        131,
        "scale root",
        &[
            "c", "c#", "d", "d#", "e", "f", "f#", "g", "g#", "a", "a#", "b",
        ],
        0,
    ),
    choice(
        132,
        "scale",
        &["major", "minor", "dorian", "pentatonic", "chromatic"],
        0,
    ),
    choice(133, "b independent glide", SWITCH, 0),
    scalar(134, "b glide", 0., 10., 0., Some("s")),
    choice(135, "b glide mode", &["continuous", "stepped"], 0),
    scalar(136, "fixed note", 0., 127., 60., None),
];
pub(super) const AUTOMATED: usize = N - 5;
pub(super) static PARAMETERS: [Descriptor; AUTOMATED] = {
    let mut result = [CONTROLS[0]; AUTOMATED];
    let mut i = 0;
    while i < AUTOMATED {
        result[i] = CONTROLS[if i < 33 { i } else { i + 5 }];
        i += 1;
    }
    result
};
// Parameter IDs are one-based. The five performance switches are patch-only.
pub(super) fn automation_index(id: ParameterId) -> Option<usize> {
    (id.value() as usize)
        .checked_sub(1)
        .filter(|i| *i < N && !(33..38).contains(i))
}
pub(super) fn semantics(id: ParameterId) -> Option<ParameterSemantics> {
    automation_index(id)
        .map(|i| crate::parameter_binding::descriptor_envelope_semantics(CONTROLS[i]))
}
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Settings(pub [Value; N], pub Matrix);
impl Matrix {
    pub fn read(state: &NativeDeviceState) -> Result<Self, Error> {
        Ok(Settings::decode(state)?.1)
    }
    pub fn write(self, state: &NativeDeviceState) -> Result<NativeDeviceState, Error> {
        let mut settings = Settings::decode(state)?;
        settings.1 = self;
        settings.encode()?.with_host_metadata_from(state)
    }
}
impl Settings {
    fn defaults() -> Self {
        Self(CONTROLS.map(|d| d.default), Matrix::default())
    }
    fn decode(s: &NativeDeviceState) -> Result<Self, Error> {
        if s.type_id() != TYPE_ID {
            return Err(Error::WrongDeviceType);
        }
        let words = match s.state_version() {
            1 => 36,
            2 => 38,
            3 => 113,
            4 => 125,
            5 => N,
            _ => return Err(Error::UnsupportedStateVersion),
        };
        let extra = if s.state_version() == 5 {
            size_of::<Matrix>()
        } else {
            0
        };
        if s.payload().len() != 4 * words + extra || !s.asset_references().is_empty() {
            return Err(Error::MalformedState);
        }
        let mut settings = Self::defaults();
        for ((dst, d), word) in settings
            .0
            .iter_mut()
            .zip(&CONTROLS)
            .zip(s.payload().chunks_exact(4))
        {
            let raw = u32::from_le_bytes(word.try_into().map_err(|_| Error::MalformedState)?);
            if s.state_version() == 1 && matches!(d.id.value(), 1 | 14) && raw > 1 {
                return Err(Error::MalformedState);
            }
            *dst = match d.kind {
                ParameterKind::Float { .. } => Value::Float(f32::from_bits(raw)),
                ParameterKind::Choice { .. } => Value::Choice(raw),
                _ => return Err(Error::InvalidDescriptor),
            };
            d.validate(*dst).map_err(|_| Error::MalformedState)?;
        }
        for (cell, word) in settings
            .1
            .0
            .iter_mut()
            .flatten()
            .flatten()
            .zip(s.payload()[words * 4..].chunks_exact(2))
        {
            *cell = i16::from_le_bytes([word[0], word[1]]);
            if !(-10000..=10000).contains(cell) {
                return Err(Error::MalformedState);
            }
        }
        // Earlier versions used A4 as the fixed note when key tracking was disabled.
        if s.state_version() < 5 && [5, 18].iter().any(|&i| settings.0[i] == Value::Choice(0)) {
            settings.0[135] = Value::Float(69.);
        }
        Ok(settings)
    }
    fn encode(self) -> Result<NativeDeviceState, Error> {
        let mut bytes = Vec::with_capacity(N * 4 + size_of::<Matrix>());
        for value in self.0 {
            let word = match value {
                Value::Float(v) => v.to_bits(),
                Value::Choice(v) => v,
                Value::Bool(_) => return Err(Error::InvalidDescriptor),
            };
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        for cell in self.1.0.iter().flatten().flatten() {
            bytes.extend_from_slice(&cell.to_le_bytes());
        }
        NativeDeviceState::new(TYPE_ID, 5, bytes)
    }
    pub(super) fn patch(&self, rate: u32) -> Patch {
        let get = |i: usize| match self.0[i] {
            Value::Float(v) => f64::from(v),
            Value::Choice(v) => f64::from(v),
            Value::Bool(v) => f64::from(v),
        };
        let time = |i| (get(i) * f64::from(rate)).round() as u32;
        use super::motion::{Envelope, Lfo, Motion};
        let envelope = |i: usize, levels| Envelope {
            decay: time(i),
            sustain: get(i + 1),
            slopes: [get(i + 2), get(i + 3), get(i + 4)],
            mode: get(i + 5) as u8,
            levels,
        };
        let lfo = |i: usize| Lfo {
            shape: get(i) as u8,
            hz: get(i + 1),
            beats: BEATS[get(i + 2) as usize],
            offset: get(i + 3),
            restart: get(i + 4) != 0.,
        };
        let layer = |i: usize| {
            let m = 38 + i / 13 * 37;
            let f = 113 + i / 13 * 6;
            Layer {
                filter: super::Filter {
                    kind: if get(f) > 0. { get(f + 1) as u8 + 1 } else { 0 },
                    hz: get(f + 2),
                    a: get(f + 3),
                    b: get(f + 4),
                    scale: get(f + 5) > 0.,
                },
                motion: Motion {
                    amp: envelope(m, [0., 1., 0.]),
                    attack: time(m + 6),
                    release: time(m + 7),
                    modulation: envelope(m + 8, [get(m + 14), get(m + 15), get(m + 16)]),
                    lfos: [lfo(m + 17), lfo(m + 22)],
                    macros: [get(m + 27), get(m + 28)],
                    fx: [
                        (get(m + 29) as u8, get(m + 30)),
                        (get(m + 31) as u8, get(m + 32)),
                    ],
                    depths: std::array::from_fn(|j| get(m + 33 + j)),
                },
                model: match get(i) as usize {
                    0 => Model::Shape { width: get(i + 2) },
                    1 => Model::Dual { detune: get(i + 2) },
                    other => Model::Macro {
                        algorithm: ALGORITHMS[other - 2],
                        amount: get(i + 2),
                    },
                },
                scale: get(36 + i / 13) != 0.,
                shape: get(i + 1),
                octave: get(125 + i / 13).round() as i16,
                phase_spread: get(127 + i / 13) != 0.,
                scale_mode: if get(129) != 0. {
                    get(131) as u8 + 1
                } else {
                    0
                },
                root: get(130) as u8,
                fixed: get(135).round() as u8,
                transpose: get(i + 3).round() as i16,
                cents: get(i + 4),
                tracking: get(i + 5) != 0.,
                reset: get(i + 6) != 0.,
                level: get(i + 7) * get(i + 12),
                pan: get(i + 8),
                tone: get(i + 9),
                attack: time(i + 10),
                release: time(i + 11),
            }
        };
        let mut layers = [layer(0), layer(13)];
        if get(112) != 0. {
            let a = layers[0];
            let b = &mut layers[1];
            b.attack = a.attack;
            b.release = a.release;
            b.motion.amp = a.motion.amp;
            b.motion.attack = a.motion.attack;
            b.motion.release = a.motion.release;
            b.motion.modulation = a.motion.modulation;
        }
        Patch {
            layers,
            volume: get(26),
            bps: 2.,
            drive: get(27),
            limit: get(28) != 0.,
            glide: time(29),
            b_glide: (get(132) != 0.).then(|| (time(133), get(134) != 0.)),
            stepped: get(30) != 0.,
            spread: get(31),
            spread_to_pan: get(32),
            voices: get(33) as usize + 1,
            stack: get(34) as usize + 1,
            legato: get(35) != 0.,
        }
    }
}
fn index(id: ParameterId) -> Result<usize, Error> {
    crate::scalar_effect::parameter_index(&CONTROLS, id).ok_or(Error::UnknownParameter)
}
impl NativeDeviceMetadata for Definition {
    fn type_id(&self) -> DeviceTypeId {
        TYPE_ID
    }
    fn display_name(&self) -> Option<&'static str> {
        Some("dyadra")
    }
    fn state_version(&self) -> u32 {
        5
    }
    fn descriptors(&self) -> &'static [Descriptor] {
        &CONTROLS
    }
    fn static_descriptors_for_state(
        &self,
        s: &NativeDeviceState,
    ) -> Result<Option<&'static [Descriptor]>, Error> {
        Settings::decode(s)?;
        Ok(Some(&CONTROLS))
    }
    fn parameter_semantics_for_state(
        &self,
        s: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<Option<ParameterSemantics>, Error> {
        Settings::decode(s)?;
        index(id)?;
        Ok(semantics(id))
    }
    fn ports(&self) -> &'static [hex_lattice_contract::DevicePortDescriptor] {
        hex_lattice_contract::STEREO_INSTRUMENT_PORTS
    }
    fn default_state(&self) -> Result<NativeDeviceState, Error> {
        Settings::defaults().encode()
    }
    fn migrate_state(&self, s: &NativeDeviceState) -> Result<NativeDeviceState, Error> {
        Settings::decode(s)?.encode()?.with_host_metadata_from(s)
    }
    fn read_parameter(&self, s: &NativeDeviceState, id: ParameterId) -> Result<Value, Error> {
        Ok(Settings::decode(s)?.0[index(id)?])
    }
    fn patch_parameter(
        &self,
        s: &NativeDeviceState,
        id: ParameterId,
        value: Value,
    ) -> Result<NativeDeviceState, Error> {
        let mut settings = Settings::decode(s)?;
        let i = index(id)?;
        CONTROLS[i].validate(value)?;
        settings.0[i] = value;
        if settings.0[112] == Value::Choice(1) {
            for (a, b) in [(10, 23), (11, 24)]
                .into_iter()
                .chain((38..55).map(|a| (a, a + 37)))
            {
                if i == b {
                    settings.0[a] = value;
                } else if i == a || i == 112 {
                    settings.0[b] = settings.0[a];
                }
            }
        }
        settings.encode()?.with_host_metadata_from(s)
    }
}
impl NativeInstrumentDefinition for Definition {
    fn supports_per_note_pitch(&self) -> bool {
        true
    }
    fn supports_modulation_bank(&self, s: &NativeDeviceState) -> bool {
        s.type_id() == TYPE_ID
    }
    fn resource_factory_inline_bound(&self) -> Option<usize> {
        Some(size_of::<Factory>())
    }
    fn prepare_instrument(
        &self,
        s: &NativeDeviceState,
        ctx: &DevicePreparationContext<'_>,
    ) -> Result<Box<dyn PreparedNativeInstrument>, Error> {
        if !hex_lattice_contract::is_supported_device_sample_rate(ctx.sample_rate) {
            return Err(Error::InvalidParameterValue);
        }
        if !ctx.resources.is_empty() {
            return Err(Error::AssetResourcesUnavailable);
        }
        Ok(Box::new(Factory {
            settings: Settings::decode(s)?,
            rate: ctx.sample_rate,
            tuning: *ctx.tuning,
        }))
    }
}
