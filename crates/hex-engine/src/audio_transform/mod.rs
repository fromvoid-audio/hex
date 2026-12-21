//! Control-owned immutable audio transformation, cache and retained PCM accounting.
//! Structural relocation may freeze original tempo/root context independently of
//! destination placement. Cache identity, mapping, fades and events all consume
//! that retained processing law; a crop never restarts full-root analysis.
//! Repeats use shared windows or a prepared schedule of source roots, with
//! a destination envelope independent of the loop cursor. Finite output and
//! distinct root work retain their 16777216-frame bounds. Only materialized
//! placement traversal and optional preview tables are limited to 8192 reads.
//! Unsupported streamed preparation refuses without changing project or media.
//! Adjacent unmodified reads of one source retain one playback placement per
//! authored section and bypass composite PCM for fades and tempo changes.
//! Other grouped events resolve every root before PCM work. Each source
//! keeps its captured tempo, finite placement and fade/gain order. The container
//! and distinct sibling programs share the 16777216-frame finite/full-root work
//! cap. Identical retained edits, tempos and resident media share preparation
//! and waveform peaks while each event keeps its own source ID. Source
//! count is bounded by MAX_AUDIO_EVENTS and placement by 8192 occurrences. All
//! child PCM/conversion identities participate in the group cache key. Streamed
//! roots and outer pitch/warp/source processing refuse before history commit.
mod budget;
mod content;
mod dry_peaks;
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
pub(crate) use group::{GroupSource, arrangement_parts, sparse_group_plan};
pub(crate) use group_window::ResolvedGroupAudio;
pub use group_window::{
    PreparedAudioWindow, SourceWindows, asset_clips_use_bounded_source_windows,
    assets_with_unbounded_source_windows, group_clip_uses_bounded_source_windows,
    group_leaf_source_window, merge_source_windows, source_window_staging_frames,
};
mod instance_fade;
pub(crate) use instance_fade::materializes_musical_outer_fade;
use instance_fade::{MusicalPeakCapture, OuterPlaybackFade};
mod mapping;
mod preview_peaks;
pub use preview_peaks::{
    MAX_PREPARED_PEAK_BINS, PeakSummary, PreparedDirectedEventRead, PreparedDirectedEventSpan,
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
pub(crate) use view::{RepeatSchedule, shared_loop_plan};
mod cache_store;
mod compile_clip;
mod prepare_audio;
mod streamed_roots;
#[cfg(test)]
use cache_store::source_charge;
use cache_store::{Cache, Entry, EntryKey};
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
pub use budget::retained_audio_limit_bytes;
/// Absolute ceiling. Admission uses the host-specific retained audio limit.
pub const MAX_RETAINED_DERIVED_BYTES: usize = budget::RETAINED_LIMIT;

/// One control owner's bounded cache. Never construct, query, reserve or destroy
/// this owner in the audio callback. Derived buffers retain their own budget token.
pub struct AudioTransformPreparation {
    cache: RefCell<Cache>,
    dry_peaks: RefCell<dry_peaks::DryPeaks>,
    section_previews: RefCell<std::collections::VecDeque<group::SectionPreview>>,
    pending: RefCell<Option<Vec<Entry>>>,
    tempo: RefCell<Option<Arc<hex_project::TempoMap>>>,
    musical_peak_capture: RefCell<Option<MusicalPeakCapture>>,
    shutdown: Arc<AtomicBool>,
    preview_cancel: RefCell<Option<Arc<AtomicBool>>>,
    group_source_windows: RefCell<Option<SourceWindows>>,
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
            cache: RefCell::new(Cache::default()),
            dry_peaks: RefCell::default(),
            section_previews: RefCell::default(),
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
