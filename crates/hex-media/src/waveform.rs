//! Control-side peak summaries. Compute once after import, cache for visible UI.
use crate::ImportError;
use hex_pcm::{Audio, SparseFrameMap};
use std::{
    ops::Range,
    sync::{Arc, atomic::AtomicBool},
};

mod overrange;
mod retained_samples;
pub use overrange::Overrange;

#[cfg(test)]
mod channel_tests;

mod build;
mod query;
mod scan;
mod summarize;
#[cfg(test)]
mod tests;

use scan::{
    BinLayout, MAX_PYRAMID_LEVELS, SumSqTree, accumulate_peaks_rms_and_diff,
    bin_frame_boundary_with, include, merge, scan_peaks_slice, scan_sum_sq_slice,
};
use summarize::sparse_peaks;
#[cfg(test)]
use summarize::summarize_slice_with_check;
pub use summarize::{
    PeakBuilder, summarize, summarize_cancellable, summarize_peaks, summarize_peaks_cancellable,
    summarize_preview, summarize_repeated, summarize_sparse, summarize_with_cancel,
};
pub const MAX_BINS: usize = 65_536;
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Peak {
    pub min: f32,
    pub max: f32,
}
/// An immutable, allocation-free control-side read for a virtual waveform.
/// Implementations use prepared memory only and never fetch or decode files.
pub trait WaveformReader: std::fmt::Debug + Send + Sync {
    fn frame(&self, index: usize) -> Option<[f32; 2]>;
}

/// A bin summarizes a nonempty, disjoint interval of the original PCM. The full
/// source is covered exactly once, even when its length is not divisible by bins.
#[derive(Debug, Clone)]
pub struct Waveform {
    source_frames: usize,
    bins: Vec<[Peak; 2]>,
    bin_layout: BinLayout,
    identical_channels: bool,
    /// Flattened pairwise extrema above `bins`, sliced by `level_offsets[..=level_count]`.
    levels: Vec<[Peak; 2]>,
    level_offsets: [usize; MAX_PYRAMID_LEVELS + 1],
    level_count: u8,
    /// Per-bin mean-square energy (`sum(x^2) / bin_frames`) for inner RMS bands.
    /// Absent for peak-only fixtures constructed via [`Waveform::from_peaks`].
    rms_bins: Option<Vec<[f32; 2]>>,
    /// Flattened frame-count-weighted mean-square pyramid above `rms_bins`,
    /// sharing `level_offsets[..=level_count]`.
    rms_levels: Vec<[f32; 2]>,
    reader: Option<Arc<dyn WaveformReader>>,
    samples: Option<Audio>,
    sparse: Option<Arc<SparseFrameMap>>,
    /// Present when summary frame `f` reads `samples[offset + (phase + f) % period]`.
    repeat: Option<Repeat>,
    // A bounded pyramid for one cycle prevents an extended clip from losing
    // source detail as its outer-summary bins grow.
    repeat_root: Option<Box<Waveform>>,
}

/// Loop geometry over retained samples, for clips that repeat one shared root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Repeat {
    pub offset: usize,
    pub period: usize,
    pub phase: usize,
}
