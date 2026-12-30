//! Convert portable parameters to canonical, editable source state. The same
//! encoders validate UI edits, and no package identity enters the saved graph.
use hex_devices::modulation::*;
use hex_lattice_contract::{DeviceContractError, NativeDeviceState};
use hex_storage::device_packages::modulator::{
    Curve, Direction, ModulatorProfile as Profile, Operation, Rate, Timing, Waveform,
};

fn curve(c: Curve) -> ramp::Curve {
    match c {
        Curve::Linear => ramp::Curve::Linear,
        Curve::EaseIn => ramp::Curve::EaseIn,
        Curve::EaseOut => ramp::Curve::EaseOut,
    }
}

pub(super) fn state(profile: Profile) -> Result<NativeDeviceState, DeviceContractError> {
    match profile {
        Profile::Adsr {
            durations_micros,
            sustain,
            single_trigger,
        } => adsr::Settings {
            pre_delay: Default::default(),
            durations_micros,
            sustain,
            single_trigger,
        }
        .encode(),
        Profile::AhdRelease {
            durations_micros,
            curves,
            single_trigger,
        } => ahd_release::Settings {
            durations_micros,
            curves: curves.map(curve),
            single_trigger,
        }
        .encode(),
        Profile::AudioRate {} => audio_rate::default_state(),
        Profile::Button { on } => button::encode(on),
        Profile::Buttons { on } => buttons::Settings {
            on,
            ..Default::default()
        }
        .encode(),
        Profile::EnvelopeFollower {
            attack_seconds,
            release_seconds,
        } => envelope_follower::Settings {
            attack_seconds,
            release_seconds,
            ..Default::default()
        }
        .encode(),
        Profile::Lfo {
            rate,
            phase,
            waveform,
        } => lfo::Settings {
            rate: match rate {
                Rate::Hertz(v) => lfo::Rate::Hertz(v),
                Rate::BeatsPerCycle(v) => lfo::Rate::BeatsPerCycle(v),
            },
            phase,
            waveform: match waveform {
                Waveform::Sine => lfo::Waveform::Sine,
                Waveform::Triangle => lfo::Waveform::Triangle,
                Waveform::RisingRamp => lfo::Waveform::RisingRamp,
                Waveform::Square => lfo::Waveform::Square,
            },
            ..Default::default()
        }
        .encode(),
        Profile::MacroFour { values } => macro_four::Settings { values }.encode(),
        Profile::Macro { value } => macro_value::Settings { value }.encode(),
        Profile::Math { operation, inputs } => math::Settings {
            operation: match operation {
                Operation::Multiply => math::Operation::Multiply,
                Operation::Add => math::Operation::Add,
                Operation::Subtract => math::Operation::Subtract,
                Operation::Minimum => math::Operation::Minimum,
                Operation::Maximum => math::Operation::Maximum,
            },
            inputs,
        }
        .encode(),
        Profile::Mix { inputs, blend } => mix::Settings { inputs, blend }.encode(),
        Profile::NoteCounter {
            steps,
            increment,
            bipolar,
        } => note_counter::Settings {
            steps,
            increment,
            bipolar,
        }
        .encode(),
        Profile::NoteSnapshots {
            glide_micros,
            snapshots,
        } => note_snapshots::Settings {
            glide_micros,
            snapshots: snapshots
                .into_iter()
                .map(|s| note_snapshots::NoteSnapshot {
                    pitch: s.pitch,
                    offsets: s.offsets,
                })
                .collect(),
        }
        .encode(),
        Profile::Ramp {
            duration_micros,
            curve: c,
            falling,
            looping,
        } => ramp::Settings {
            duration_micros,
            curve: curve(c),
            falling,
            looping,
        }
        .encode(),
        Profile::RandomHold { seed, rate_hz } => random_hold::Settings {
            seed,
            rate: random_hold::Rate::Hertz(rate_hz),
            ..Default::default()
        }
        .encode(),
        Profile::Steps {
            timing,
            direction,
            pattern,
        } => steps::Settings {
            options: Default::default(),
            timing: match timing {
                Timing::FreeMicros(v) => steps::Timing::FreeMicros(v),
                Timing::StepsPerBeat(steps_per_beat) => {
                    steps::Timing::Arrangement { steps_per_beat }
                }
            },
            direction: match direction {
                Direction::Forward => steps::Direction::Forward,
                Direction::Backward => steps::Direction::Backward,
                Direction::PingPong => steps::Direction::PingPong,
            },
            pattern,
        }
        .encode(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn authored_sync_and_waveform_use_the_canonical_lfo_codec() {
        let profile = |beats| Profile::Lfo {
            rate: Rate::BeatsPerCycle(beats),
            phase: 0.25,
            waveform: Waveform::Triangle,
        };
        let encoded = state(profile(2.)).unwrap();
        assert_eq!(
            lfo::Settings::decode(&encoded).unwrap(),
            lfo::Settings {
                rate: lfo::Rate::BeatsPerCycle(2.),
                phase: 0.25,
                waveform: lfo::Waveform::Triangle,
                ..Default::default()
            }
        );
        assert!(state(profile(0.)).is_err());
        assert!(state(Profile::Macro { value: f32::NAN }).is_err());
    }
}
