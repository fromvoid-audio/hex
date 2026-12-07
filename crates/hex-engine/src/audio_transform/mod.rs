//! Control-owned immutable audio transformation, cache and retained PCM accounting.
//! Structural relocation may freeze original tempo/root context independently of
//! destination placement. Cache identity, mapping, fades and events all consume
//! that retained processing law; a crop never restarts full-root analysis.
//! Frame-clock placements that tile their root window loop the shared cached
//! root without outer PCM. Musical roots at translation-free origins (one
//! constant tempo, exact-frame onset) share a single render, so their copies and
//! placements reuse it the same way. Other finite Once/Repeat placements compose the
//! canonical projection into one resident outer buffer, shared with waveform
//! preparation; their distinct cache identity retains geometry and tempo. Outer frames and summed
//! musical full-root work each cap at 16777216; at most 8192 occurrences are
//! admitted before PCM allocation. Unsupported streamed placement preparation
//! refuses without changing project or media. Ordinary crops keep their path.
//! Grouped frame events resolve every retained root before PCM work. Each source
//! keeps its captured tempo, finite placement and fade/gain order. The container
//! and distinct sibling programs share the 16777216-frame finite/full-root work
//! cap. Identical retained edits, tempos and resident media share preparation
//! and waveform peaks while each event keeps its own source ID. Source
//! count is bounded by MAX_AUDIO_EVENTS and placement by 8192 occurrences. All
//! child PCM/conversion identities participate in the group cache key. Streamed
//! roots and outer pitch/warp/source processing refuse before history commit.
mod budget;
mod content;
mod events;
mod frame_fade_preview;
pub use frame_fade_preview::{
    DirectedMusicalDestinationFade, FrameFadeCoverage, FrameFadeEvent, FrameFadeOverrides,
    FrameFadePreview, FrameFadeRange, FrameFadeSample, MusicalEventFadePreview,
};
mod granular_requirements;
mod group;
mod group_window;
pub use granular_requirements::{StreamedGranularRequirement, StreamedGranularRequirements};
pub(crate) use group::{GroupSource, sparse_group_plan};
pub(crate) use group_window::ResolvedGroupAudio;
pub use group_window::{
    PreparedAudioWindow, asset_clips_use_bounded_source_windows,
    assets_with_unbounded_source_windows, group_clip_uses_bounded_source_windows,
    group_leaf_source_window,
};
mod instance_fade;
pub(crate) use instance_fade::materializes_musical_outer_fade;
use instance_fade::{MusicalPeakCapture, OuterPlaybackFade};
mod mapping;
mod preview_peaks;
pub use preview_peaks::{
    MAX_PREPARED_PEAK_BINS, PreparedDirectedEventRead, PreparedDirectedEventSpan,
    PreparedEventOccurrence, PreparedEventOccurrences, PreparedEventSourcePeaks,
    PreparedEventSources, PreparedMusicalEventSourceClock,
};
mod processing_root;
mod view;
use crate::{Audio, Clip, Invalid, compile::PreparedAudioSourceRef};
pub(crate) use budget::Reservation;
use hex_project::{
    Asset, AudioClipDomain, AudioClipEdit, BeatsTail, Project as CanonicalProject, WarpMode,
    WarpResampler,
};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
pub use view::AudioPreviewRoot;
pub(crate) use view::shared_loop_plan;
mod cache_store;
mod compile_clip;
mod prepare_audio;
mod streamed_roots;
use cache_store::{Cache, Entry, EntryKey, source_charge};
pub(crate) use cache_store::{previews_event_source_peaks, previews_transformed_frame_events};
pub use compile_clip::native_metadata_workspace_bytes;
pub(crate) use compile_clip::{checked_frame_outer_fade, translation_free_origin};
use compile_clip::{same_translated_domain, warp_error};
pub use streamed_roots::{
    StreamedGranularRoot, StreamedRepitchRequirement, StreamedRepitchRequirements,
    streamed_granular_root, streamed_repitch_map, validate_clip_warp_preview,
};
use streamed_roots::{render_mode, render_resampler, warp_law};

pub const MAX_CACHED_DERIVED_BYTES: usize = 512 * 1024 * 1024;
pub const MAX_CACHED_TRANSFORMS: usize = 2_048;
/// Maximum unique source PCM capacity retained by committed and pending cache entries.
pub const MAX_CACHED_SOURCE_BYTES: usize = 512 * 1024 * 1024;
pub const MAX_RETAINED_DERIVED_BYTES: usize = budget::RETAINED_LIMIT;

/// One control owner's bounded cache. Never construct, query, reserve or destroy
/// this owner in the audio callback. Derived buffers retain their own budget token.
pub struct AudioTransformPreparation {
    cache: RefCell<Cache>,
    pending: RefCell<Option<Vec<Entry>>>,
    tempo: RefCell<Option<Arc<hex_project::TempoMap>>>,
    musical_peak_capture: RefCell<Option<MusicalPeakCapture>>,
    shutdown: Arc<AtomicBool>,
    preview_cancel: RefCell<Option<Arc<AtomicBool>>>,
    group_source_windows: RefCell<Option<Arc<group_window::GroupWindowMap>>>,
    budget: Arc<budget::Budget>,
    cache_limit: usize,
    source_limit: usize,
    entry_limit: usize,
    hits: Cell<u64>,
    #[cfg(test)]
    cancel_after_polls: Cell<Option<usize>>,
}
impl Default for AudioTransformPreparation {
    fn default() -> Self {
        Self::new(Arc::new(AtomicBool::new(false)))
    }
}
impl AudioTransformPreparation {
    /// Native constructor bridge: no cache/domain/source owners survive this
    /// one control-side clip compilation or enter the native storage ledger.
    pub(crate) fn new_uncached_on_control() -> Self {
        Self {
            cache_limit: 0,
            source_limit: 0,
            entry_limit: 0,
            ..Self::default()
        }
    }
    pub fn new(shutdown: Arc<AtomicBool>) -> Self {
        Self {
            cache: RefCell::new(Cache {
                entries: VecDeque::new(),
                bytes: 0,
            }),
            pending: RefCell::new(None),
            tempo: RefCell::new(None),
            musical_peak_capture: RefCell::new(None),
            shutdown,
            preview_cancel: RefCell::new(None),
            group_source_windows: RefCell::new(None),
            budget: budget::production_budget(),
            cache_limit: MAX_CACHED_DERIVED_BYTES,
            source_limit: MAX_CACHED_SOURCE_BYTES,
            entry_limit: MAX_CACHED_TRANSFORMS,
            hits: Cell::new(0),
            #[cfg(test)]
            cancel_after_polls: Cell::new(None),
        }
    }
}

#[cfg(test)]
mod tests;
