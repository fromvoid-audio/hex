//! Bounded playback-rate source windows for grouped audio roots backed by
//! streamed/file-backed media.
//!
//! `hex-engine` performs no file I/O: the caller (`hex-session`) verifies file
//! integrity, converts windows to the project sample rate, bounds memory, and
//! scopes the resulting [`PreparedAudioWindow`] table on
//! [`AudioTransformPreparation`] for the duration of compilation or preview.
use super::*;
use std::collections::BTreeMap;

/// Bounded playback-rate PCM window `[offset .. offset + audio.frames().len())`
/// extracted from a verified file-backed asset for grouped audio preparation.
#[derive(Clone, Debug)]
pub struct PreparedAudioWindow {
    offset: u64,
    audio: Audio,
}

/// Keep the same validated backing alive through grouped compilation.
pub(crate) enum ResolvedGroupAudio<'a> {
    Resident(&'a Audio),
    Window(PreparedAudioWindow),
}

impl ResolvedGroupAudio<'_> {
    pub(crate) fn audio_and_offset(&self) -> (&Audio, u64) {
        match self {
            Self::Resident(audio) => (audio, 0),
            Self::Window(window) => (window.audio(), window.offset()),
        }
    }
}

impl PreparedAudioWindow {
    /// Construct a validated non-empty playback-rate window starting at `offset`.
    pub fn new(offset: u64, audio: Audio) -> Result<Self, Invalid> {
        let len = u64::try_from(audio.frames().len())
            .map_err(|_| Invalid("grouped audio source window length overflow"))?;
        if len == 0 {
            return Err(Invalid("grouped audio source window must not be empty"));
        }
        offset
            .checked_add(len)
            .ok_or(Invalid("grouped audio source window range overflow"))?;
        Ok(Self { offset, audio })
    }

    pub const fn offset(&self) -> u64 {
        self.offset
    }

    pub fn audio(&self) -> &Audio {
        &self.audio
    }

    pub fn end(&self) -> u64 {
        self.offset + self.audio.frames().len() as u64
    }

    pub(crate) fn covers(
        &self,
        start: u64,
        end: u64,
        sample_rate: u32,
        playback_frames: u64,
    ) -> bool {
        self.audio.sample_rate() == sample_rate
            && self.end() <= playback_frames
            && self.offset <= start
            && end <= self.end()
    }
}

type GroupWindowMap = BTreeMap<hex_project::AssetId, Vec<PreparedAudioWindow>>;

/// Compute the half-open playback-rate frame range `[start, end)` of
/// `clip.asset()` required to compile a leaf retained audio root inside a
/// grouped clip.
///
/// Returns `Ok(None)` when the leaf clip reads zero source frames (for example,
/// a non-looping clip cropped past its source extent).
pub fn group_leaf_source_window(
    clip: &hex_project::Clip,
    tempo: &hex_project::TempoMap,
    playback_frames: u64,
) -> Result<Option<(u64, u64)>, Invalid> {
    if clip.has_retained_audio_roots() {
        return Err(Invalid("nested grouped root is not a leaf source"));
    }
    let source_end = clip
        .source_offset()
        .checked_add(clip.source_length())
        .ok_or(Invalid("grouped source extent overflow"))?;
    if source_end > playback_frames {
        return Err(Invalid("grouped source extent exceeds media length"));
    }
    let Some(edit) = clip
        .audio_edit()
        .filter(|edit| !edit.is_long_inactive_warp_root(clip.duration()))
    else {
        let start = clip.source_offset();
        let len = if clip.looping() {
            clip.source_length()
        } else {
            clip.source_length().min(clip.duration())
        };
        if len == 0 {
            return Ok(None);
        }
        let end = start
            .checked_add(len)
            .ok_or(Invalid("grouped source window overflow"))?;
        return Ok(Some((start, end)));
    };
    edit.validate(clip, tempo, playback_frames)?;
    if let Some((offset, length)) = edit.plain_reversed_source(clip) {
        if length == 0 {
            return Ok(None);
        }
        let end = offset
            .checked_add(length)
            .ok_or(Invalid("grouped source window overflow"))?;
        return Ok(Some((offset, end)));
    }
    if edit.content_view.is_none()
        && edit.placement.is_none()
        && !compile_clip::edit_requires_resident_source(clip, edit)
    {
        let (_, _, view_start, _) = edit.projected_domain(tempo)?;
        if !edit.domain.looping {
            if view_start >= edit.domain.source_length {
                return Ok(None);
            }
            let start = edit
                .domain
                .source_offset
                .checked_add(view_start)
                .ok_or(Invalid("grouped source window overflow"))?;
            let len = (edit.domain.source_length - view_start).min(clip.duration());
            if len == 0 {
                return Ok(None);
            }
            let end = start
                .checked_add(len)
                .ok_or(Invalid("grouped source window overflow"))?;
            return Ok(Some((start, end)));
        }
    }
    if edit.domain.source_length == 0 {
        return Ok(None);
    }
    let start = edit.domain.source_offset;
    let end = start
        .checked_add(edit.domain.source_length)
        .ok_or(Invalid("grouped source window overflow"))?;
    Ok(Some((start, end)))
}

/// Maximum stereo frames staged across verified files. A single file may
/// consume half of staging, matching the optional verified window cache.
pub fn source_window_staging_frames() -> u64 {
    (retained_audio_limit_bytes() / 4 / std::mem::size_of::<crate::Frame>()) as u64
}

/// Merge required reads for one asset and return its charge before read-ahead.
/// Each edit must fit the processing domain independently. Separate edits
/// share the host allowance, with overlapping samples charged only once.
pub fn merge_source_windows(
    ranges: &mut Vec<(u64, u64)>,
    staging_frames: u64,
) -> Result<u64, Invalid> {
    for &(start, end) in ranges.iter() {
        let length = end
            .checked_sub(start)
            .ok_or(Invalid("grouped audio window range reversed"))?;
        if length > hex_project::MAX_AUDIO_DOMAIN_FRAMES {
            return Err(Invalid("audio source window exceeds one processing domain"));
        }
    }
    ranges.sort_unstable();
    ranges.dedup_by(|next, previous| {
        if next.0 <= previous.1 {
            previous.1 = previous.1.max(next.1);
            true
        } else {
            false
        }
    });
    ranges.iter().try_fold(0u64, |total, &(start, end)| {
        total
            .checked_add(end - start)
            .filter(|&frames| frames <= staging_frames / 2)
            .ok_or(Invalid(
                "audio source windows exceed the per-file preparation limit",
            ))
    })
}

fn intervals_fit_bounded_budget(mut ranges: Vec<(u64, u64)>) -> bool {
    merge_source_windows(&mut ranges, source_window_staging_frames()).is_ok()
}

/// True when `clip` streams directly without requiring a bounded resident
/// source window (complete plain pitch, or long streamed granular / Re-Pitch),
/// matching `hex-session`'s `prepare_group_source_windows` skip rules.
fn clip_uses_direct_streamed_path(
    project: &CanonicalProject,
    clip: &hex_project::Clip,
    media: &hex_project::Asset,
) -> bool {
    let Some(edit) = clip.audio_edit() else {
        return false;
    };
    if edit.is_plain_pitch_source(clip) && clip.source_length() == media.playback_frames() {
        return true;
    }
    if clip.duration() <= hex_project::MAX_AUDIO_DOMAIN_FRAMES
        && media.playback_frames() <= hex_project::MAX_AUDIO_DOMAIN_FRAMES
    {
        return false;
    }
    if edit.is_long_direct_frame_view() || edit.is_streamed_granular_root() {
        return true;
    }
    let cancel = std::sync::atomic::AtomicBool::new(false);
    streamed_repitch_map(edit, project.tempo_map(), media.playback_frames(), &cancel).is_ok()
}

fn grouped_clip_has_offline_asset(project: &CanonicalProject, clip: &hex_project::Clip) -> bool {
    project.asset_offline(clip.asset())
        || clip
            .retained_audio_roots()
            .any(|root| project.asset_offline(root.clip.asset()))
}

/// True when a grouped clip's retained reads of this asset fit the per-file
/// allowance and the asset can stay file-backed during recovery or opening.
pub fn group_clip_uses_bounded_source_windows(
    project: &CanonicalProject,
    clip: &hex_project::Clip,
    asset: hex_project::AssetId,
) -> bool {
    if !clip.has_retained_audio_roots() {
        return false;
    }
    if grouped_clip_has_offline_asset(project, clip) {
        return true;
    }
    let mut ranges = Vec::new();
    for root in clip.retained_audio_roots() {
        if root.clip.has_retained_audio_roots() || root.clip.asset() != asset {
            continue;
        }
        let Some(media) = project.asset(asset) else {
            return false;
        };
        let Ok(window) = group_leaf_source_window(&root.clip, &root.tempo, media.playback_frames())
        else {
            return false;
        };
        if let Some(span) = window {
            if ranges.try_reserve(1).is_err() {
                return false;
            }
            ranges.push(span);
        }
    }
    intervals_fit_bounded_budget(ranges)
}

/// True when all arrangement reads of this asset, including grouped roots,
/// fit the per-file allowance and the asset can stay file-backed on opening.
pub fn asset_clips_use_bounded_source_windows(
    project: &CanonicalProject,
    asset: hex_project::AssetId,
) -> bool {
    let Some(media) = project.asset(asset) else {
        return false;
    };
    if project.asset_offline(asset) {
        return true;
    }
    let mut ranges = Vec::new();
    let mut record = |window: Option<(u64, u64)>| -> bool {
        if let Some(span) = window {
            if ranges.try_reserve(1).is_err() {
                return false;
            }
            ranges.push(span);
        }
        true
    };
    for clip in project.tracks().iter().flat_map(|track| track.clips()) {
        if clip.has_retained_audio_roots() {
            if grouped_clip_has_offline_asset(project, clip) {
                continue;
            }
            for root in clip.retained_audio_roots() {
                if root.clip.has_retained_audio_roots() || root.clip.asset() != asset {
                    continue;
                }
                let Ok(window) =
                    group_leaf_source_window(&root.clip, &root.tempo, media.playback_frames())
                else {
                    return false;
                };
                if !record(window) {
                    return false;
                }
            }
        } else if clip.asset() == asset
            && AudioTransformPreparation::clip_requires_resident_source(clip)
            && !clip_uses_direct_streamed_path(project, clip, media)
        {
            let Ok(window) =
                group_leaf_source_window(clip, project.tempo_map(), media.playback_frames())
            else {
                return false;
            };
            if !record(window) {
                return false;
            }
        }
    }
    intervals_fit_bounded_budget(ranges)
}

/// Collect the assets exceeding the per-file allowance in one arrangement
/// traversal. For any asset present in `project.assets()`,
/// `!assets_with_unbounded_source_windows(project).contains(&asset)` is equivalent
/// to [`asset_clips_use_bounded_source_windows`].
pub fn assets_with_unbounded_source_windows(
    project: &CanonicalProject,
) -> std::collections::BTreeSet<hex_project::AssetId> {
    let mut unbounded = std::collections::BTreeSet::new();
    let mut ranges_by_asset: BTreeMap<hex_project::AssetId, Vec<(u64, u64)>> = BTreeMap::new();
    let mut record =
        |asset: hex_project::AssetId, clip: &hex_project::Clip, tempo: &hex_project::TempoMap| {
            if unbounded.contains(&asset) || project.asset_offline(asset) {
                return;
            }
            let Some(media) = project.asset(asset) else {
                unbounded.insert(asset);
                return;
            };
            let Ok(window) = group_leaf_source_window(clip, tempo, media.playback_frames()) else {
                unbounded.insert(asset);
                return;
            };
            if let Some(span) = window {
                let ranges = ranges_by_asset.entry(asset).or_default();
                if ranges.try_reserve(1).is_err() {
                    unbounded.insert(asset);
                    return;
                }
                ranges.push(span);
            }
        };
    for clip in project.tracks().iter().flat_map(|track| track.clips()) {
        if clip.has_retained_audio_roots() {
            if grouped_clip_has_offline_asset(project, clip) {
                continue;
            }
            for root in clip.retained_audio_roots() {
                if root.clip.has_retained_audio_roots() {
                    continue;
                }
                record(root.clip.asset(), &root.clip, &root.tempo);
            }
        } else if AudioTransformPreparation::clip_requires_resident_source(clip) {
            let asset = clip.asset();
            if project.asset_offline(asset) {
                continue;
            }
            if let Some(media) = project.asset(asset)
                && clip_uses_direct_streamed_path(project, clip, media)
            {
                continue;
            }
            record(asset, clip, project.tempo_map());
        }
    }
    for (asset, ranges) in ranges_by_asset {
        if !unbounded.contains(&asset) && !intervals_fit_bounded_budget(ranges) {
            unbounded.insert(asset);
        }
    }
    unbounded
}

/// Control-only source resolution for one synchronous compilation.
pub enum SourceWindows {
    Prepared(Arc<GroupWindowMap>),
    Deferred(Box<WindowLoader>),
}

type WindowLoader = dyn Fn(
        &AudioTransformPreparation,
        hex_project::AssetId,
        Option<(u64, u64)>,
    ) -> Result<Option<PreparedAudioWindow>, Invalid>
    + Send
    + Sync;

impl From<Arc<GroupWindowMap>> for SourceWindows {
    fn from(map: Arc<GroupWindowMap>) -> Self {
        Self::Prepared(map)
    }
}

struct WindowScopeGuard<'a> {
    slot: &'a RefCell<Option<SourceWindows>>,
    previous: Option<SourceWindows>,
}

impl Drop for WindowScopeGuard<'_> {
    fn drop(&mut self) {
        self.slot.replace(self.previous.take());
    }
}

impl AudioTransformPreparation {
    /// Scope bounded playback-rate source windows for grouped audio roots
    /// during one synchronous control compilation or preview pass.
    pub fn with_group_source_windows<T>(
        &self,
        windows: impl Into<SourceWindows>,
        prepare: impl FnOnce() -> T,
    ) -> T {
        let previous = self.group_source_windows.replace(Some(windows.into()));
        let _guard = WindowScopeGuard {
            slot: &self.group_source_windows,
            previous,
        };
        prepare()
    }

    pub(crate) fn resolve_group_source_window(
        &self,
        root: &hex_project::RetainedAudioRoot,
        asset: &Asset,
        project_rate: u32,
    ) -> Result<Option<PreparedAudioWindow>, Invalid> {
        self.resolve_window(asset, project_rate, || {
            if root.clip.has_retained_audio_roots() {
                Ok(None)
            } else {
                group_leaf_source_window(&root.clip, &root.tempo, asset.playback_frames())
            }
        })
    }

    /// Resolve a scoped bounded playback-rate source window for a non-grouped
    /// file-backed clip that needs resident transform preparation (audio events,
    /// pitch, warp, source-envelope, fades, placement, or directed content).
    /// Returns `Ok(None)` when the caller did not scope a window for `asset`.
    pub(crate) fn resolve_clip_source_window(
        &self,
        clip: &hex_project::Clip,
        tempo: &hex_project::TempoMap,
        asset: &Asset,
    ) -> Result<Option<PreparedAudioWindow>, Invalid> {
        if clip.has_retained_audio_roots() {
            return Ok(None);
        }
        self.resolve_window(asset, tempo.sample_rate(), || {
            group_leaf_source_window(clip, tempo, asset.playback_frames())
        })
    }

    /// Charge deferred source PCM before decoding and keep the reservation
    /// with the samples even when a group or a transform outlives the read.
    pub fn load_source_window(
        &self,
        rate: u32,
        start: u64,
        len: usize,
        decode: impl FnOnce() -> Result<Vec<crate::Frame>, Invalid>,
    ) -> Result<PreparedAudioWindow, Invalid> {
        let bytes = len
            .checked_mul(std::mem::size_of::<crate::Frame>())
            .ok_or(Invalid("source window byte count overflow"))?;
        let charge = self.reserve_with_eviction(bytes)?;
        let frames = decode()?;
        if frames.len() != len || frames.capacity() != len {
            return Err(Invalid("source window size differs from reservation"));
        }
        PreparedAudioWindow::new(start, crate::audio_from_derived(rate, frames, charge)?)
    }

    fn resolve_window(
        &self,
        asset: &Asset,
        rate: u32,
        range: impl FnOnce() -> Result<Option<(u64, u64)>, Invalid>,
    ) -> Result<Option<PreparedAudioWindow>, Invalid> {
        let borrow = self
            .group_source_windows
            .try_borrow()
            .map_err(|_| Invalid("grouped audio source windows are already borrowed"))?;
        let Some(source) = borrow.as_ref() else {
            return Ok(None);
        };
        let covers = |window: &PreparedAudioWindow, needed: Option<(u64, u64)>| match needed {
            Some((start, end)) => window.covers(start, end, rate, asset.playback_frames()),
            None => window.audio.sample_rate() == rate && window.end() <= asset.playback_frames(),
        };
        let found = match source {
            SourceWindows::Prepared(map) => {
                let Some(windows) = map.get(&asset.id()) else {
                    return Ok(None);
                };
                let needed = range()?;
                windows.iter().find(|w| covers(w, needed)).cloned()
            }
            SourceWindows::Deferred(load) => {
                let needed = range()?;
                let Some(window) = load(self, asset.id(), needed)? else {
                    return Ok(None);
                };
                covers(&window, needed).then_some(window)
            }
        };
        found
            .map(Some)
            .ok_or(Invalid("grouped audio source window does not cover clip"))
    }
}
