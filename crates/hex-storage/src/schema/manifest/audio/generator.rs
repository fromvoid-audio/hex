//! Schema 202 persists the recipe and source-beat moves only. Earlier
//! sources have no generator. Project restoration validates before playback.
use super::{BeatTime, Deserialize, Serialize, bounded};
use hex_project::generator::{Control, Generator, Kind};

#[derive(Serialize, Deserialize)]
#[serde(remote = "Kind", rename_all = "snake_case")]
enum KindDto {
    Rail,
    Orbit,
    Drift,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "Control", rename_all = "snake_case")]
enum ControlDto {
    Root,
    Gate,
    Velocity,
    Step(u8),
    Length,
    Pulses,
    Rotate,
    Seed,
    Density,
    Range,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Move {
    beat_raw: u64,
    #[serde(with = "ControlDto")]
    control: Control,
    value: u8,
}

fn read_moves<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Move>, D::Error> {
    bounded(d, Generator::MAX_MOVES)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GeneratorDto {
    #[serde(with = "KindDto")]
    kind: Kind,
    division: u8,
    root: u8,
    gate: u8,
    velocity: u8,
    steps: [u8; 16],
    length: u8,
    pulses: u8,
    rotate: u8,
    seed: u8,
    density: u8,
    range: u8,
    #[serde(deserialize_with = "read_moves")]
    moves: Vec<Move>,
}

impl From<&Generator> for GeneratorDto {
    fn from(g: &Generator) -> Self {
        Self {
            kind: g.kind,
            division: g.division,
            root: g.root,
            gate: g.gate,
            velocity: g.velocity,
            steps: g.steps,
            length: g.length,
            pulses: g.pulses,
            rotate: g.rotate,
            seed: g.seed,
            density: g.density,
            range: g.range,
            moves: g
                .moves
                .iter()
                .map(|&(beat, control, value)| Move {
                    beat_raw: beat.raw(),
                    control,
                    value,
                })
                .collect(),
        }
    }
}

impl From<GeneratorDto> for Generator {
    fn from(g: GeneratorDto) -> Self {
        Self {
            kind: g.kind,
            division: g.division,
            root: g.root,
            gate: g.gate,
            velocity: g.velocity,
            steps: g.steps,
            length: g.length,
            pulses: g.pulses,
            rotate: g.rotate,
            seed: g.seed,
            density: g.density,
            range: g.range,
            moves: g
                .moves
                .into_iter()
                .map(|m| (BeatTime::from_raw(m.beat_raw), m.control, m.value))
                .collect(),
        }
    }
}

pub(super) fn read<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<GeneratorDto>, D::Error> {
    GeneratorDto::deserialize(d).map(Some)
}
