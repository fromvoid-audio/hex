//! Version 1 stores a seed and an absolute rate in Hz. Version 2 extends
//! the two little-endian words with timing, restart, polarity and slew.
//! Version 3 uses the same layout with independent values for each note.
pub use super::lfo::Rate;
pub use hex_lattice::RandomTrigger as Trigger;
use hex_lattice::{ModulationSourceId, PreparedModulationSource};
use hex_lattice_contract::{DeviceContractError as Error, DeviceTypeId, NativeDeviceState};
pub const TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.modulator.random-hold");
const VERSION: u32 = 1;
const SHAPED: u32 = 2;
const PER_VOICE: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub seed: u64,
    pub rate: Rate,
    pub trigger: Trigger,
    pub per_voice: bool,
    pub bipolar: bool,
    /// Fraction of a cycle used to move toward the next seeded value.
    pub slew: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            seed: 1,
            rate: Rate::Hertz(1.),
            trigger: Trigger::Free,
            per_voice: false,
            bipolar: true,
            slew: 0.,
        }
    }
}

impl Settings {
    /// Initial held levels of the seeded sequence, before slew. Useful for
    /// drawing a static preview independent of the current transport clock.
    pub fn preview_levels<const N: usize>(self) -> Result<[f32; N], Error> {
        self.validate()?;
        // At two frames per cycle each pair starts at the exact held value.
        let mut sampler = hex_dsp::RandomHold::new(self.seed, 2, 1.0)
            .map_err(|_| Error::InvalidParameterValue)?;
        sampler
            .shape(0., self.bipolar)
            .map_err(|_| Error::InvalidParameterValue)?;
        Ok(std::array::from_fn(|_| {
            let held = sampler.next_sample();
            sampler.next_sample();
            held
        }))
    }

    pub fn encode(self) -> Result<NativeDeviceState, Error> {
        self.validate()?;
        let (timing, rate) = match self.rate {
            Rate::Hertz(value) => (0, value),
            Rate::BeatsPerCycle(value) => (1, value),
        };
        let extended =
            timing != 0 || self.trigger != Trigger::Free || !self.bipolar || self.slew != 0.;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(if extended { 23 } else { 16 })
            .map_err(|_| Error::RuntimeAllocation)?;
        bytes.extend(self.seed.to_le_bytes());
        bytes.extend(rate.to_le_bytes());
        if extended {
            let mode = match self.trigger {
                Trigger::Free => 0,
                Trigger::Song => 1,
                Trigger::Note => 2,
            };
            bytes.extend([timing, mode, u8::from(self.bipolar)]);
            bytes.extend(self.slew.to_le_bytes());
        }
        let version = if self.per_voice {
            PER_VOICE
        } else if extended {
            SHAPED
        } else {
            VERSION
        };
        NativeDeviceState::new(TYPE_ID, version, bytes)
    }

    pub fn decode(state: &NativeDeviceState) -> Result<Self, Error> {
        if state.type_id() != TYPE_ID {
            return Err(Error::WrongDeviceType);
        }
        state.require_asset_free_processing()?;
        if state.input_gain_millidb() != 0 || state.output_gain_millidb() != 0 {
            return Err(Error::MalformedState);
        }
        let (head, extra) = state
            .payload()
            .split_at_checked(16)
            .ok_or(Error::MalformedState)?;
        let seed = u64::from_le_bytes(head[..8].try_into().map_err(|_| Error::MalformedState)?);
        let value = f64::from_le_bytes(head[8..].try_into().map_err(|_| Error::MalformedState)?);
        let settings = match (state.state_version(), extra) {
            (VERSION, []) => Self {
                seed,
                rate: Rate::Hertz(value),
                ..Self::default()
            },
            (SHAPED | PER_VOICE, [timing @ 0..=1, mode, polarity @ 0..=1, a, b, c, d]) => Self {
                seed,
                rate: if *timing == 0 {
                    Rate::Hertz(value)
                } else {
                    Rate::BeatsPerCycle(value)
                },
                trigger: match mode {
                    0 => Trigger::Free,
                    1 => Trigger::Song,
                    2 => Trigger::Note,
                    _ => return Err(Error::MalformedState),
                },
                bipolar: *polarity == 1,
                per_voice: state.state_version() == PER_VOICE,
                slew: f32::from_le_bytes([*a, *b, *c, *d]),
            },
            _ => return Err(Error::MalformedState),
        };
        settings.validate()?;
        Ok(settings)
    }

    /// Prepare without a project clock, using the default tempo until a clock is supplied.
    pub fn prepare(
        self,
        id: ModulationSourceId,
        sample_rate: u32,
    ) -> Result<PreparedModulationSource, Error> {
        self.prepare_with_tempo(id, sample_rate, 120., 120.)
    }

    pub fn prepare_with_tempo(
        self,
        id: ModulationSourceId,
        sample_rate: u32,
        fallback_bpm: f64,
        maximum_bpm: f64,
    ) -> Result<PreparedModulationSource, Error> {
        self.validate()?;
        let prepared = match self.rate {
            Rate::Hertz(hz) => {
                PreparedModulationSource::random_hold(id, sample_rate, self.seed, hz)
            }
            Rate::BeatsPerCycle(beats) => PreparedModulationSource::tempo_random_hold(
                id,
                sample_rate,
                self.seed,
                beats,
                fallback_bpm,
                maximum_bpm,
            ),
        }?;
        let source = prepared.with_random_shape(self.slew, self.bipolar, self.trigger)?;
        if self.per_voice {
            source.with_per_voice()
        } else {
            Ok(source)
        }
    }

    fn validate(self) -> Result<(), Error> {
        let valid = match self.rate {
            Rate::Hertz(hz) => hz.is_finite() && hz >= 0.,
            Rate::BeatsPerCycle(beats) => beats.is_finite() && beats > 0.,
        };
        if !valid
            || (self.per_voice && self.trigger != Trigger::Note)
            || !(0.0..=1.0).contains(&self.slew)
        {
            return Err(Error::InvalidParameterValue);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn song_random_follows_absolute_steps_interpolates_and_reopens() {
        struct Clock;
        impl hex_lattice::NativeInstrumentClock for Clock {
            fn beat_at_offset(&self, _: usize) -> Option<u64> {
                None
            }
            fn arrangement_beat_at_offset(&self, i: usize) -> Option<u64> {
                Some([0, 1 << 31, 1 << 32, 2 << 32, 0][i])
            }
        }
        let mut bytes = 0u64.to_le_bytes().to_vec();
        bytes.extend(1f64.to_le_bytes());
        bytes.extend([1, 1, 0]); // Beats, song, positive.
        bytes.extend(1f32.to_le_bytes());
        let state = NativeDeviceState::new(TYPE_ID, 2, bytes.clone()).unwrap();
        let settings = Settings::decode(&state).expect("song random settings");
        assert_eq!(settings.encode().unwrap(), state);
        let id = ModulationSourceId::new(1).unwrap();
        let source = settings.prepare(id, 8).unwrap();
        let mut bank = hex_lattice::ModulationSourceBank::new(&[source], 8).unwrap();
        bank.begin();
        bank.render_chunk_with_clock(5, Some(&Clock)).unwrap();
        let [a, b, c] =
            [0x3f44_4150, 0xbe0c_3b10, 0xbf72_7746].map(|bits| (f32::from_bits(bits) + 1.) * 0.5);
        assert_eq!(settings.preview_levels::<3>().unwrap(), [a, b, c]);
        for (&actual, expected) in bank
            .samples(id)
            .unwrap()
            .iter()
            .zip([a, 0.5 * (a + b), b, c, a])
        {
            assert!((actual - expected).abs() < 1e-6);
        }
        for (index, value) in [(16, 2), (17, 3), (18, 2), (22, 255)] {
            let mut invalid = bytes.clone();
            invalid[index] = value;
            assert!(
                Settings::decode(&NativeDeviceState::new(TYPE_ID, 2, invalid).unwrap()).is_err()
            );
        }
    }

    #[test]
    fn random_hold_codec_preserves_seed_and_rejects_malformed_rates_and_envelopes() {
        let settings = Settings {
            seed: u64::MAX,
            rate: Rate::Hertz(4_000.0),
            ..Default::default()
        };
        let state = settings.encode().unwrap();
        assert_eq!(Settings::decode(&state).unwrap(), settings);
        assert_eq!(state.state_version(), VERSION);
        assert_eq!(
            state.payload(),
            [u64::MAX.to_le_bytes(), 4000_f64.to_le_bytes()].concat()
        );
        for slew in [f32::NAN, -0.01, 1.01] {
            assert!(Settings { slew, ..settings }.encode().is_err());
        }
        let id = ModulationSourceId::new(1).unwrap();
        assert!(settings.prepare(id, 8_000).is_ok());
        assert!(settings.prepare(id, 7_999).is_err());
        for len in [15, 17] {
            assert!(
                Settings::decode(&NativeDeviceState::new(TYPE_ID, VERSION, vec![0; len]).unwrap())
                    .is_err()
            );
        }
        let mut malformed = vec![0; 8];
        malformed.extend_from_slice(&f64::NAN.to_le_bytes());
        assert!(
            Settings::decode(&NativeDeviceState::new(TYPE_ID, VERSION, malformed).unwrap())
                .is_err()
        );
        assert!(Settings::decode(&state.with_output_gain_millidb(1).unwrap()).is_err());
    }
}
