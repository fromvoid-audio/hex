//! Bounded independent project layers, owned by the existing analyzer worker.

mod capture;
mod insight;
mod selection;
mod terrain;
#[cfg(test)]
mod tests;
mod worker;

use super::MAX_CAPTURE_FRAMES;
use std::time::Duration;

pub const MAX_PROJECT_TRACKS: usize = hex_engine::MAX_SESSION_ROUTE_TRACKS;
pub const MAX_PROJECT_LAYERS: usize = MAX_PROJECT_TRACKS + 1;
/// Includes additive retained-release/tail contributions. Exhaustion rejects
/// the whole project batch; it never publishes a capped subset of tracks.
pub const MAX_PROJECT_CONTRIBUTION_FRAMES: usize = MAX_PROJECT_LAYERS * MAX_CAPTURE_FRAMES * 4;
// Project packets have a separate, larger payload than per-EQ packets.
// Keep their established pool bound independent of visible-EQ fanout.
const PROJECT_CAPTURE_QUEUE_CAPACITY: usize = 32;
pub const PROJECT_PACKET_OWNERS: usize = PROJECT_CAPTURE_QUEUE_CAPACITY + 1;
/// The 256-band histories and three frame sets across all 257 layers need
/// about 580 KiB more than the former 192-band layout. Keep the packet pool
/// and maximum track count intact within a fixed whole-MiB ceiling.
pub const MAX_PROJECT_PAYLOAD_BYTES: usize = 33 * 1024 * 1024;
/// 120 Hz analysis cadence for normal selections (master alone or up to 8 tracks),
/// matching `MAIN_WAVEFORM_COLUMNS_PER_SEC` and 120 Hz ProMotion displays.
pub const PROJECT_FAST_ANALYSIS_INTERVAL: Duration = Duration::from_nanos(8_333_334);
pub const PROJECT_DISPLAY_STALE_AFTER: Duration = Duration::from_millis(400);

pub(crate) use capture::{ProjectCapture, ProjectReader};
pub use insight::{
    MAIN_STEREO_SCOPE_POINTS, MAIN_WAVEFORM_COLUMNS, MAIN_WAVEFORM_COLUMNS_PER_SEC, MainInsight,
    MainWaveformColumn,
};
pub(crate) use selection::ProjectSelectionMailbox;
pub use selection::{ProjectSelection, PublishedProjectSpectrum};
pub use terrain::{TerrainLayers, TerrainTap};
pub(super) use worker::constructor_storage_quote;
pub(crate) use worker::{ProjectWorker, channel};
