//! Version 1 saves a timing tag, a little-endian rate and a little-endian
//! initial phase. Version 2 appends one non-sine shape tag to that exact
//! payload. Version 3 appends skew, polarity and fade time after a shape
//! tag (zero for sine). Default shaping keeps the original encodings.
//! Version 4 adds a non-default trigger to the v3 data. Version 5 uses
//! that layout with one oscillator per instrument voice.
pub use hex_lattice::{LfoTrigger as Trigger, LfoWaveform as Waveform};
use hex_lattice::{ModulationSourceId, PreparedModulationSource};
use hex_lattice_contract::{DeviceContractError as Error, DeviceTypeId, NativeDeviceState};

pub const TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.modulator.lfo");
/// Stable canonical rate destination in either authored timing mode.
pub const RATE_PARAMETER: hex_lattice_contract::ParameterId =
    hex_lattice_contract::ParameterId::from_static(1);
const SINE_VERSION: u32 = 1;
const SHAPE_VERSION: u32 = 2;
const EXTENDED_VERSION: u32 = 3;
const TRIGGER_VERSION: u32 = 4;
const VOICE_VERSION: u32 = 5;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Rate {
    Hertz(f64),
    BeatsPerCycle(f64),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub rate: Rate,
    pub phase: f64,
    pub waveform: Waveform,
    /// Signed cycle asymmetry. Neutral divides the period equally.
    pub skew: f32,
    pub bipolar: bool,
    pub fade_micros: u32,
    pub trigger: Trigger,
    pub per_voice: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            rate: Rate::Hertz(1.0),
            phase: 0.0,
            waveform: Waveform::Sine,
            skew: 0.,
            bipolar: true,
            fade_micros: 0,
            trigger: Trigger::Free,
            per_voice: false,
        }
    }
}

impl Settings {
    fn validate(self) -> Result<(), Error> {
        let valid_rate = match self.rate {
            Rate::Hertz(value) => value.is_finite() && value >= 0.0,
            Rate::BeatsPerCycle(value) => value.is_finite() && value > 0.0,
        };
        if Waveform::midpoint(self.skew).is_err()
            || self.fade_micros > super::ramp::MAX_MICROS
            || (self.per_voice && !self.trigger.needs_notes())
            || !valid_rate
            || !self.phase.is_finite()
            || !(0.0..1.0).contains(&self.phase)
        {
            return Err(Error::InvalidParameterValue);
        }
        Ok(())
    }

    pub fn encode(self) -> Result<NativeDeviceState, Error> {
        self.validate()?;
        let (tag, rate) = match self.rate {
            Rate::Hertz(value) => (0, value),
            Rate::BeatsPerCycle(value) => (1, value),
        };
        let shape = match self.waveform {
            Waveform::Sine => None,
            Waveform::Triangle => Some(1),
            Waveform::RisingRamp => Some(2),
            Waveform::Square => Some(3),
        };
        let triggered = self.trigger != Trigger::Free;
        let extended = triggered || self.skew != 0. || !self.bipolar || self.fade_micros != 0;
        let mut payload = Vec::new();
        payload
            .try_reserve_exact(if triggered {
                28
            } else if extended {
                27
            } else {
                17 + usize::from(shape.is_some())
            })
            .map_err(|_| Error::RuntimeAllocation)?;
        payload.push(tag);
        payload.extend_from_slice(&rate.to_le_bytes());
        payload.extend_from_slice(&self.phase.to_le_bytes());
        let version = if extended {
            payload.push(shape.unwrap_or(0));
            payload.extend(self.skew.to_le_bytes());
            payload.push(u8::from(self.bipolar));
            payload.extend(self.fade_micros.to_le_bytes());
            if triggered {
                payload.push(match self.trigger {
                    Trigger::Free => 0,
                    Trigger::Song => 1,
                    Trigger::Note => 2,
                    Trigger::RandomNote => 3,
                });
                if self.per_voice {
                    VOICE_VERSION
                } else {
                    TRIGGER_VERSION
                }
            } else {
                EXTENDED_VERSION
            }
        } else if let Some(tag) = shape {
            payload.push(tag);
            SHAPE_VERSION
        } else {
            SINE_VERSION
        };
        NativeDeviceState::new(TYPE_ID, version, payload)
    }

    pub fn decode(state: &NativeDeviceState) -> Result<Self, Error> {
        if state.type_id() != TYPE_ID {
            return Err(Error::WrongDeviceType);
        }
        state.require_asset_free_processing()?;
        if state.input_gain_millidb() != 0 || state.output_gain_millidb() != 0 {
            return Err(Error::MalformedState);
        }
        let (body, extra) = state
            .payload()
            .split_at_checked(17)
            .ok_or(Error::MalformedState)?;
        let mut settings = Self::default();
        let (version, extra) = if matches!(state.state_version(), TRIGGER_VERSION | VOICE_VERSION) {
            settings.per_voice = state.state_version() == VOICE_VERSION;
            let Some((&tag, extra)) = extra.split_last() else {
                return Err(Error::MalformedState);
            };
            settings.trigger = match tag {
                1 => Trigger::Song,
                2 => Trigger::Note,
                3 => Trigger::RandomNote,
                _ => return Err(Error::MalformedState),
            };
            (EXTENDED_VERSION, extra)
        } else {
            (state.state_version(), extra)
        };
        let shape = match (version, extra) {
            (SINE_VERSION, []) => 0,
            (SHAPE_VERSION, [tag @ 1..=3]) => *tag,
            (EXTENDED_VERSION, [tag, a, b, c, d, polarity @ 0..=1, e, f, g, h]) => {
                settings.skew = f32::from_le_bytes([*a, *b, *c, *d]);
                settings.bipolar = *polarity != 0;
                settings.fade_micros = u32::from_le_bytes([*e, *f, *g, *h]);
                *tag
            }
            _ => return Err(Error::MalformedState),
        };
        settings.waveform = match shape {
            0 => Waveform::Sine,
            1 => Waveform::Triangle,
            2 => Waveform::RisingRamp,
            3 => Waveform::Square,
            _ => return Err(Error::MalformedState),
        };
        let [tag, rest @ ..] = body else {
            return Err(Error::MalformedState);
        };
        let (rate, phase) = rest.split_at_checked(8).ok_or(Error::MalformedState)?;
        let rate = f64::from_le_bytes(rate.try_into().map_err(|_| Error::MalformedState)?);
        let phase = f64::from_le_bytes(phase.try_into().map_err(|_| Error::MalformedState)?);
        let rate = match tag {
            0 => Rate::Hertz(rate),
            1 => Rate::BeatsPerCycle(rate),
            _ => return Err(Error::MalformedState),
        };
        settings.rate = rate;
        settings.phase = phase;
        settings.validate()?;
        Ok(settings)
    }

    /// Playback admission also checks Nyquist at the fastest authored tempo.
    /// The fallback tempo is used only when a render origin supplies no clock.
    pub fn prepare(
        self,
        id: ModulationSourceId,
        sample_rate: u32,
        fallback_bpm: f64,
        maximum_bpm: f64,
    ) -> Result<PreparedModulationSource, Error> {
        self.validate()?;
        let rate = f64::from(sample_rate);
        let prepared = match self.rate {
            Rate::Hertz(hz) => PreparedModulationSource::free_with_waveform(
                id,
                rate,
                hz,
                self.phase,
                self.waveform,
            ),
            Rate::BeatsPerCycle(beats) => {
                PreparedModulationSource::tempo(id, rate, maximum_bpm, beats, self.phase)?;
                PreparedModulationSource::tempo_with_waveform(
                    id,
                    rate,
                    fallback_bpm,
                    beats,
                    self.phase,
                    self.waveform,
                )
            }
        }?;
        let source = prepared.with_lfo_trigger(self.trigger)?.with_lfo_shape(
            self.skew,
            self.bipolar,
            super::ramp::duration_frames(self.fade_micros, sample_rate)?,
        )?;
        if self.per_voice {
            source.with_per_voice()
        } else {
            Ok(source)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn song_phase_reopens_and_tracks_the_arrangement_through_wraps() {
        struct Clock;
        impl hex_lattice::NativeInstrumentClock for Clock {
            fn beat_at_offset(&self, _: usize) -> Option<u64> {
                Some(9 << 32)
            }
            fn arrangement_beat_at_offset(&self, i: usize) -> Option<u64> {
                [Some(3 << 30), Some(0), Some(1 << 30), None][i]
            }
            fn arrangement_frame_at_offset(&self, i: usize) -> Option<u64> {
                [Some(6000), Some(0), Some(2000), None][i]
            }
        }
        let id = ModulationSourceId::new(1).unwrap();
        for (tag, rate) in [(0, 1.0_f64), (1, 1.0)] {
            let mut bytes = vec![tag];
            bytes.extend(rate.to_le_bytes());
            bytes.extend(0.125_f64.to_le_bytes());
            bytes.push(2);
            bytes.extend(0_f32.to_le_bytes());
            bytes.push(1);
            bytes.extend(0_u32.to_le_bytes());
            bytes.push(1);
            let state = NativeDeviceState::new(TYPE_ID, 4, bytes.clone()).unwrap();
            let settings = Settings::decode(&state).expect("song phase payload");
            assert_eq!(settings.encode().unwrap(), state);
            let source = settings.prepare(id, 8000, 60., 120.).unwrap();
            assert!(!source.reads_note_events());
            let mut bank = hex_lattice::ModulationSourceBank::new(&[source], 8).unwrap();
            bank.begin();
            bank.render_chunk_with_clock(4, Some(&Clock)).unwrap();
            let samples = bank.samples(id).unwrap();
            assert_eq!(&samples[..3], &[0.75, -0.75, -0.25]);
            assert!((samples[3] + 0.24975).abs() < 1e-6);
            for mode in [0, 4, 255] {
                bytes[27] = mode;
                assert!(
                    Settings::decode(&NativeDeviceState::new(TYPE_ID, 4, bytes.clone()).unwrap())
                        .is_err()
                );
            }
        }
    }

    #[test]
    fn extended_square_reopens_and_fades_without_advancing_on_rollback() {
        let mut bytes = vec![0];
        bytes.extend(1_f64.to_le_bytes());
        bytes.extend(0.5_f64.to_le_bytes());
        bytes.push(3);
        bytes.extend(0.5_f32.to_le_bytes());
        bytes.push(0);
        bytes.extend(500_u32.to_le_bytes());
        let state = NativeDeviceState::new(TYPE_ID, 3, bytes.clone()).unwrap();
        let settings = Settings::decode(&state).expect("shaped oscillator state");
        assert_eq!(settings.encode().unwrap(), state);
        let id = ModulationSourceId::new(1).unwrap();
        let source = settings.prepare(id, 8_000, 120., 120.).unwrap();
        let mut bank = hex_lattice::ModulationSourceBank::new(&[source], 8).unwrap();
        bank.begin();
        bank.render_chunk(5).unwrap();
        assert_eq!(bank.samples(id).unwrap(), &[0., 0.25, 0.5, 0.75, 1.]);
        bank.rollback();
        bank.begin();
        bank.render_chunk(2).unwrap();
        assert_eq!(bank.samples(id).unwrap(), &[0., 0.25]);
        bank.commit().unwrap();
        let mut next = hex_lattice::ModulationSourceBank::new(&[source], 8).unwrap();
        next.inherit_committed(&bank).unwrap();
        next.begin();
        next.render_chunk(3).unwrap();
        assert_eq!(next.samples(id).unwrap(), &[0.5, 0.75, 1.]);
        for (index, value) in [(17, 4), (22, 2), (26, 254)] {
            let mut invalid = bytes.clone();
            invalid[index] = value;
            assert!(
                Settings::decode(&NativeDeviceState::new(TYPE_ID, 3, invalid).unwrap()).is_err()
            );
        }
        bytes[18..22].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(Settings::decode(&NativeDeviceState::new(TYPE_ID, 3, bytes).unwrap()).is_err());
    }

    #[test]
    fn historical_sine_payload_and_versioned_shapes_are_exact() {
        let payload = [0, 0, 0, 0, 0, 0, 0, 240, 63, 0, 0, 0, 0, 0, 0, 0, 0];
        let historical = NativeDeviceState::new(TYPE_ID, SINE_VERSION, payload.to_vec()).unwrap();
        let sine = Settings::decode(&historical).unwrap();
        assert_eq!(sine, Settings::default());
        assert_eq!(sine.encode().unwrap(), historical);

        for (shape, tag) in [
            (Waveform::Triangle, 1),
            (Waveform::RisingRamp, 2),
            (Waveform::Square, 3),
        ] {
            let authored = Settings {
                waveform: shape,
                ..sine
            };
            let state = authored.encode().unwrap();
            assert_eq!(state.state_version(), SHAPE_VERSION);
            assert_eq!(state.payload()[..17], payload);
            assert_eq!(state.payload()[17], tag);
            assert_eq!(Settings::decode(&state).unwrap(), authored);
        }
        for (version, tag) in [
            (SINE_VERSION, 3),
            (SHAPE_VERSION, 0),
            (SHAPE_VERSION, 4),
            (3, 2),
        ] {
            let mut invalid = payload.to_vec();
            invalid.push(tag);
            assert!(
                Settings::decode(&NativeDeviceState::new(TYPE_ID, version, invalid).unwrap())
                    .is_err()
            );
        }
    }

    #[test]
    fn codec_preserves_sync_and_rejects_malformed_payloads_and_unsafe_tempo() {
        let settings = Settings {
            rate: Rate::BeatsPerCycle(0.001),
            phase: 0.125,
            ..Settings::default()
        };
        let state = settings.encode().unwrap();
        assert_eq!(Settings::decode(&state).unwrap(), settings);
        let id = ModulationSourceId::new(1).unwrap();
        assert!(settings.prepare(id, 8000, 120.0, 120.0).is_ok());
        assert!(settings.prepare(id, 8000, 120.0, 300.0).is_err());
        for payload in [vec![0; 16], vec![2; 17], vec![0; 18]] {
            assert!(
                Settings::decode(&NativeDeviceState::new(TYPE_ID, SINE_VERSION, payload).unwrap())
                    .is_err()
            );
        }
        assert!(
            Settings {
                rate: Rate::Hertz(f64::NAN),
                ..Settings::default()
            }
            .encode()
            .is_err()
        );
    }
}
