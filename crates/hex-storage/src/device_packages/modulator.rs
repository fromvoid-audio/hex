//! Declarative source settings for the host modulation graph. Signed files
//! cannot supply routes, project identities, callbacks, or arbitrary state bytes.
//! The corresponding device codec checks numeric ranges before publication.
use serde::Deserialize;

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ModulatorProfile {
    Adsr {
        durations_micros: [u32; 3],
        sustain: f32,
        single_trigger: bool,
    },
    AhdRelease {
        durations_micros: [u32; 3],
        curves: [Curve; 2],
        single_trigger: bool,
    },
    AudioRate {},
    Button {
        on: bool,
    },
    Buttons {
        on: [bool; 2],
    },
    EnvelopeFollower {
        attack_seconds: f64,
        release_seconds: f64,
    },
    Lfo {
        rate: Rate,
        phase: f64,
        waveform: Waveform,
    },
    MacroFour {
        values: [f32; 4],
    },
    Macro {
        value: f32,
    },
    Math {
        operation: Operation,
        inputs: [f32; 2],
    },
    Mix {
        inputs: [f32; 2],
        blend: f32,
    },
    NoteCounter {
        steps: u16,
        increment: u16,
        bipolar: bool,
    },
    NoteSnapshots {
        glide_micros: u32,
        snapshots: Vec<Snapshot>,
    },
    Ramp {
        duration_micros: u32,
        curve: Curve,
        falling: bool,
        looping: bool,
    },
    RandomHold {
        seed: u64,
        rate_hz: f64,
    },
    Steps {
        timing: Timing,
        direction: Direction,
        pattern: Vec<i16>,
    },
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub pitch: u8,
    pub offsets: [i16; 8],
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Curve {
    Linear,
    EaseIn,
    EaseOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Waveform {
    Sine,
    Triangle,
    RisingRamp,
    Square,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rate {
    Hertz(f64),
    BeatsPerCycle(f64),
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Multiply,
    Add,
    Subtract,
    Minimum,
    Maximum,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Timing {
    FreeMicros(u32),
    StepsPerBeat(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Forward,
    Backward,
    PingPong,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn source_settings_refuse_unknown_fields_or_invalid_shapes() {
        for json in [
            r#"{"kind":"note_snapshots","glide_micros":0,"snapshots":[],"route":42}"#,
            r#"{"kind":"macro_four","values":[0,1]}"#,
            r#"{"kind":"script","code":"example"}"#,
            r#"{"kind":"lfo","phase":0,"waveform":"sine","rate":{"hertz":1,"beats_per_cycle":2}}"#,
        ] {
            assert!(
                serde_json::from_str::<ModulatorProfile>(json).is_err(),
                "{json}"
            );
        }
    }
}
