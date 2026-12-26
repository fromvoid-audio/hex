//! Stereo grain echo. A complementary pair of moving read heads shares one
//! feedback history with an unpitched, unscattered tap. All three are wet.
//! State v1 is ten little-endian words in descriptor order (grid index and
//! nine f32 controls). The host owns the project envelope and trim metadata.
//! The ring, random sequence and current grains are playback history only.

mod definition;
mod dsp;
mod runtime;
mod settings;
#[cfg(test)]
mod tests;

pub use definition::{DEFINITION, GrainEchoDefinition, PreparedGrainEcho};
use hex_lattice_contract::DeviceTypeId;
pub use runtime::GrainEchoRuntime;
pub use settings::parameter;

pub const TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.grain-echo");
const VERSION: u32 = 1;
const COUNT: usize = 10;
const TAIL_SECONDS: u32 = 16;
