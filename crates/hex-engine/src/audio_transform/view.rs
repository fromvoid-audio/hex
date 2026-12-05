//! Control-side realization of the canonical finite placement projection.
//! A placement whose occurrences all read one shared root (frame clocks, or
//! musical clocks at translation-free origins) and tile its window plays that
//! root as a loop (or crop); split and copied pieces add no PCM. Other placements
//! materialize one contiguous outer buffer shared with waveform preparation.
//! Full processing roots keep their own cache/reservation; their crops never
//! restart warp, source envelopes, events or fades. No callback scheduler changes.
use super::*;
use hex_project::{
    AudioClipTiming, AudioDomainClock, AudioProcessingProjection, AudioViewOccurrence,
    AudioViewProjection, MAX_AUDIO_DOMAIN_FRAMES, ProjectedOuterAudioFade,
};

/// Bound metadata traversal independently from PCM size. Total processed root
/// frames and outer PCM each share the existing 16777216-frame preparation cap.
const MAX_VIEW_OCCURRENCES: u64 = 8_192;

/// Control-only processing root for a finite placement's visual preview.
/// The same transform cache/budget owns PCM; this shared query transfers no
/// callback or canonical-state authority. Summarize on the worker, never render.
pub struct AudioPreviewRoot {
    pub audio: Audio,
    /// Technical domain-clock origin (raw beats for a musical domain).
    pub origin: i128,
    /// Unweighted source summary and its clock for an eligible processing root.
    pub event_source_peaks: Option<Arc<PreparedEventSourcePeaks>>,
}

/// Borrowed clip, edit, asset, and tempo-map inputs for audio view compilation.
#[derive(Clone, Copy)]
pub(super) struct ViewCompileTarget<'a> {
    pub(super) tempo_map: &'a hex_project::TempoMap,
    pub(super) clip: &'a hex_project::Clip,
    pub(super) edit: &'a AudioClipEdit,
    pub(super) asset: &'a Asset,
}

impl AudioTransformPreparation {
    /// Prepare a resident, uncommitted frame-clock repeat-period preview.
    ///
    /// Call on a control worker with the clip's already accepted decoded source;
    /// rate and extent checks do not establish its identity. The
    /// returned clip owns its prepared audio but does not publish a graph,
    /// mutate the project or confer a saved edit. Unsupported source shapes,
    /// incompatible rate or extent and capacity/cancellation failures refuse.
    pub fn preview_repeat_period(
        &self,
        project: &CanonicalProject,
        clip_id: hex_project::ClipId,
        source: &Audio,
        period: u64,
    ) -> Result<Clip, Invalid> {
        let clip = project
            .clip(clip_id)
            .ok_or(Invalid("audio preview clip is missing"))?;
        let edit = clip
            .audio_edit()
            .ok_or(Invalid("audio repeat preview requires a captured repeat"))?;
        let asset = project
            .asset(clip.asset())
            .ok_or(Invalid("audio preview asset is missing"))?;
        edit.validate(clip, project.tempo_map(), asset.playback_frames())?;
        let projection = AudioViewProjection::new(clip, project.tempo_map())?
            .preview_frame_repeat_period(period)?;
        let target = ViewCompileTarget {
            tempo_map: project.tempo_map(),
            clip,
            edit,
            asset,
        };
        self.compile_view_projection(target, PreparedAudioSourceRef::Resident(source), projection)
    }

    /// Resolve the retained first forward processing root for an accepted finite
    /// placement or directed content view. Use inside the caller's existing
    /// preparation transaction;
    /// failure must refuse that candidate alongside its playback preparation.
    /// Original assets must have already passed the resident source boundary.
    pub fn preview_root(
        &self,
        project: &CanonicalProject,
        clip: hex_project::ClipId,
        source: &Audio,
    ) -> Result<Option<AudioPreviewRoot>, Invalid> {
        self.preview_root_with_window(project, clip, source, 0, false)
    }

    fn preview_root_with_window(
        &self,
        project: &CanonicalProject,
        clip: hex_project::ClipId,
        source: &Audio,
        window_offset: u64,
        partial_window: bool,
    ) -> Result<Option<AudioPreviewRoot>, Invalid> {
        let clip = project
            .clip(clip)
            .ok_or(Invalid("audio preview clip is missing"))?;
        let Some(edit) = clip
            .audio_edit()
            .filter(|edit| edit.placement.is_some() || edit.content_view.is_some())
        else {
            return Ok(None);
        };
        if clip.has_retained_audio_roots() {
            return Err(Invalid(
                "grouped audio preview requires every retained source",
            ));
        }
        let asset = project
            .asset(clip.asset())
            .ok_or(Invalid("audio preview asset is missing"))?;
        let source_frames = source.frames().len() as u64;
        let valid_extent = if partial_window {
            window_offset
                .checked_add(source_frames)
                .is_some_and(|end| end <= asset.playback_frames())
        } else {
            window_offset == 0 && source_frames == asset.playback_frames()
        };
        if source.sample_rate() != project.sample_rate() || !valid_extent {
            return Err(Invalid("audio preview source differs from project media"));
        }
        edit.validate(clip, project.tempo_map(), asset.playback_frames())?;
        let projection = AudioViewProjection::new(clip, project.tempo_map())?;
        let origin = projection.root_origin();
        let root = occurrence_edit(edit, origin, self, project.tempo_map())?;
        let audio = self.prepare_audio_at_tempo_with_window(
            project.tempo_map(),
            &root,
            asset,
            source,
            window_offset,
        )?;
        if audio.frames().len() as u64 != root.projected_domain(project.tempo_map())?.1 {
            return Err(Invalid(
                "audio preview root differs from canonical projection",
            ));
        }
        let event_source_peaks = self.event_source_peaks(&audio);
        Ok(Some(AudioPreviewRoot {
            audio,
            origin,
            event_source_peaks,
        }))
    }

    /// Resolve every original resident dependency for a finite-placement root
    /// preview. Grouped clips use the same bounded composite renderer as their
    /// playback; holes, retained processing and fades survive outside the visible
    /// crop. The returned root omits outer clip gain, like `preview_root`.
    pub fn preview_root_with_sources<'a>(
        &self,
        project: &CanonicalProject,
        clip: hex_project::ClipId,
        mut source: impl FnMut(hex_project::AssetId) -> Option<&'a Audio>,
    ) -> Result<Option<AudioPreviewRoot>, Invalid> {
        let canonical = project
            .clip(clip)
            .ok_or(Invalid("audio preview clip is missing"))?;
        let Some(edit) = canonical
            .audio_edit()
            .filter(|edit| edit.placement.is_some() || edit.content_view.is_some())
        else {
            return Ok(None);
        };
        let Some(events) = edit
            .domain
            .events
            .as_ref()
            .filter(|events| !events.sources.is_empty())
        else {
            let backing = if let Some(audio) = source(canonical.asset()) {
                ResolvedGroupAudio::Resident(audio)
            } else if let Some(asset) = project.asset(canonical.asset())
                && let Some(window) =
                    self.resolve_clip_source_window(canonical, project.tempo_map(), asset)?
            {
                ResolvedGroupAudio::Window(window)
            } else {
                return Err(Invalid("audio preview requires resident source"));
            };
            let partial_window = matches!(backing, ResolvedGroupAudio::Window(_));
            let (audio, window_offset) = backing.audio_and_offset();
            return self.preview_root_with_window(
                project,
                clip,
                audio,
                window_offset,
                partial_window,
            );
        };
        let asset = project
            .asset(canonical.asset())
            .ok_or(Invalid("audio preview asset is missing"))?;
        edit.validate(canonical, project.tempo_map(), asset.playback_frames())?;
        let mut resolved = Vec::new();
        resolved
            .try_reserve_exact(events.sources.len())
            .map_err(|_| Invalid("grouped audio preview dependency allocation failed"))?;
        for root in canonical.retained_audio_roots() {
            resolved
                .try_reserve(1)
                .map_err(|_| Invalid("grouped audio preview dependency allocation failed"))?;
            let asset = project
                .asset(root.clip.asset())
                .ok_or(Invalid("audio preview asset is missing"))?;
            let backing = if let Some(audio) = source(asset.id()) {
                if audio.sample_rate() != project.sample_rate()
                    || audio.frames().len() as u64 != asset.playback_frames()
                {
                    return Err(Invalid("audio preview source differs from project media"));
                }
                ResolvedGroupAudio::Resident(audio)
            } else {
                let window = self
                    .resolve_group_source_window(root, asset, project.sample_rate())?
                    .ok_or(Invalid(
                        "grouped audio preview requires every resident source",
                    ))?;
                ResolvedGroupAudio::Window(window)
            };
            resolved.push((root, asset, backing));
        }
        let mut sources = Vec::new();
        sources
            .try_reserve_exact(resolved.len())
            .map_err(|_| Invalid("grouped audio preview dependency allocation failed"))?;
        for (root, asset, backing) in &resolved {
            let (audio, window_offset) = backing.audio_and_offset();
            sources.push(GroupSource {
                root,
                asset,
                audio,
                window_offset,
            });
        }
        let audio = self.prepare_group_root(canonical, &sources)?;
        let origin = AudioViewProjection::new(canonical, project.tempo_map())?.root_origin();
        if audio.frames().len() as u64 != edit.domain.clock.length() {
            return Err(Invalid(
                "grouped audio preview root differs from canonical domain",
            ));
        }
        Ok(Some(AudioPreviewRoot {
            audio,
            origin,
            event_source_peaks: None,
        }))
    }

    #[allow(dead_code)]
    pub(super) fn compile_view(
        &self,
        target: ViewCompileTarget<'_>,
        source: PreparedAudioSourceRef<'_>,
    ) -> Result<Clip, Invalid> {
        self.compile_view_with_window(target, source, 0)
    }

    pub(super) fn compile_view_with_window(
        &self,
        target: ViewCompileTarget<'_>,
        source: PreparedAudioSourceRef<'_>,
        window_offset: u64,
    ) -> Result<Clip, Invalid> {
        if self.cancelled() {
            return Err(Invalid("audio preparation cancelled"));
        }
        let projection = AudioViewProjection::new(target.clip, target.tempo_map)?;
        self.compile_view_projection_with_window(target, source, projection, window_offset)
    }

    // A preview can differ from the canonical edit, so it must never use the
    // canonical view cache key. Root processing remains shared as before.
    pub(super) fn compile_view_projection(
        &self,
        target: ViewCompileTarget<'_>,
        source: PreparedAudioSourceRef<'_>,
        projection: AudioViewProjection<'_>,
    ) -> Result<Clip, Invalid> {
        self.compile_view_projection_with_window(target, source, projection, 0)
    }

    fn compile_view_projection_with_window(
        &self,
        target: ViewCompileTarget<'_>,
        source: PreparedAudioSourceRef<'_>,
        projection: AudioViewProjection<'_>,
        window_offset: u64,
    ) -> Result<Clip, Invalid> {
        let ViewCompileTarget {
            tempo_map,
            clip,
            edit,
            asset,
        } = target;
        if self.cancelled() {
            return Err(Invalid("audio preparation cancelled"));
        }
        if !std::ptr::eq(projection.clip(), clip)
            || clip
                .audio_edit()
                .is_none_or(|value| !std::ptr::eq(value, edit))
            || clip.asset() != asset.id()
            || projection.outer_frame_bounds()
                != (
                    clip.start(),
                    clip.start()
                        .checked_add(clip.duration())
                        .ok_or(Invalid("audio placement end overflow"))?,
                )
        {
            return Err(Invalid("audio projection differs from its clip"));
        }
        let outer = clip.projected_outer_fade(tempo_map)?;
        self.compile_view_with_outer_fade_and_window(
            target,
            source,
            projection,
            outer.as_ref(),
            window_offset,
        )
    }

    /// Assemble a checked finite placement on control. The instance envelope
    /// follows the source placement. The cached view PCM retains
    /// only its processing-root law, including the repeated event fades.
    #[cfg(test)]
    pub(super) fn compile_view_with_outer_fade(
        &self,
        target: ViewCompileTarget<'_>,
        source: PreparedAudioSourceRef<'_>,
        projection: AudioViewProjection<'_>,
        outer: Option<&ProjectedOuterAudioFade<'_>>,
    ) -> Result<Clip, Invalid> {
        self.compile_view_with_outer_fade_and_window(target, source, projection, outer, 0)
    }

    fn compile_view_with_outer_fade_and_window(
        &self,
        target: ViewCompileTarget<'_>,
        source: PreparedAudioSourceRef<'_>,
        projection: AudioViewProjection<'_>,
        outer: Option<&ProjectedOuterAudioFade<'_>>,
        window_offset: u64,
    ) -> Result<Clip, Invalid> {
        let ViewCompileTarget {
            tempo_map,
            clip,
            edit,
            asset,
        } = target;
        if outer.is_some() != (edit.domain.fade_clock == hex_project::AudioClipFadeClock::Outer) {
            return Err(Invalid(
                "audio placement fade differs from its processing clock",
            ));
        }
        let fade = OuterPlaybackFade::projected(outer, edit.domain.clock)?;
        if let Some(fade) = fade {
            fade.admit(
                clip.duration(),
                matches!(&source, PreparedAudioSourceRef::Resident(_)),
            )?;
        }
        let attach_fade = |compiled: Clip| self.finish_outer_fade(compiled, fade);
        let processing = super::processing_root::unfaded_outer_edit(edit, tempo_map)?;
        let edit = processing.as_ref();
        let canonical_cache = !projection.has_silent_repeat_gap();
        let PreparedAudioSourceRef::Resident(source) = source else {
            return Err(Invalid(
                "finite audio placement preparation currently requires resident audio; source changes were not committed",
            ));
        };
        let source_frames = source.frames().len() as u64;
        let window_valid = if window_offset == 0 && source_frames == asset.playback_frames() {
            true
        } else {
            let window_end = window_offset
                .checked_add(source_frames)
                .filter(|end| *end <= asset.playback_frames());
            let domain_end = edit
                .domain
                .source_offset
                .checked_add(edit.domain.source_length);
            matches!((window_end, domain_end), (Some(w_end), Some(d_end))
                if edit.domain.source_offset >= window_offset && d_end <= w_end)
        };
        if source.sample_rate() != tempo_map.sample_rate() || !window_valid {
            return Err(Invalid("audio preview source differs from project media"));
        }
        // Check O(1) zero-outer-PCM shared-root loops BEFORE materialized-buffer
        // duration/occurrence bounds: playing one prepared root in a loop allocates
        // zero outer PCM and needs only the single root to fit its frame bound.
        if let Some(shape) = root_loop(clip, edit, &projection)? {
            let first = projection.occurrence(0)?;
            let root_edit = occurrence_edit(edit, first.root_origin, self, tempo_map)?;
            let root = self.prepare_audio_at_tempo_with_window(
                tempo_map,
                &root_edit,
                asset,
                source,
                window_offset,
            )?;
            return looped_clip(root, clip, shape).and_then(attach_fade);
        }
        if let Some(shape) = constant_tempo_musical_root_loop(tempo_map, clip, edit, &projection)? {
            let first = projection.occurrence(0)?;
            let root_edit = occurrence_edit(edit, first.root_origin, self, tempo_map)?;
            let root = self.prepare_audio_at_tempo_with_window(
                tempo_map,
                &root_edit,
                asset,
                source,
                window_offset,
            )?;
            return looped_clip(root, clip, shape).and_then(attach_fade);
        }
        let exceeds_materialized_bounds = clip.duration() > MAX_AUDIO_DOMAIN_FRAMES
            || projection.occurrence_count() > MAX_VIEW_OCCURRENCES
            || (matches!(edit.domain.clock, AudioDomainClock::Beats(_))
                && projection.occurrence_count() > 1
                && projection
                    .occurrence(0)
                    .ok()
                    .and_then(|first| {
                        first
                            .root_frame_length
                            .checked_mul(projection.occurrence_count())
                    })
                    .is_none_or(|total| total > MAX_AUDIO_DOMAIN_FRAMES));
        if exceeds_materialized_bounds
            && let Some((root_frames, repeat)) =
                constant_tempo_musical_repeat(tempo_map, clip, edit, &projection)?
        {
            let first = projection.occurrence(0)?;
            let root_edit = occurrence_edit(edit, first.root_origin, self, tempo_map)?;
            let root = self.prepare_audio_at_tempo_with_window(
                tempo_map,
                &root_edit,
                asset,
                source,
                window_offset,
            )?;
            return musical_looped_clip(root, clip, root_frames, repeat).and_then(attach_fade);
        }
        if clip.duration() > MAX_AUDIO_DOMAIN_FRAMES
            || projection.occurrence_count() > MAX_VIEW_OCCURRENCES
        {
            return Err(Invalid(
                "audio placement exceeds bounded preparation frames or occurrences",
            ));
        }
        let tempo = self.shared_tempo(tempo_map)?;
        // Admit all projections before PCM allocation or root preparation. Each
        // distinct musical occurrence has its own processing origin. Frame
        // roots are identical across occurrences and need processing only once.
        let mut root_frames = 0_u64;
        for index in 0..projection.occurrence_count() {
            if self.cancelled() {
                return Err(Invalid("audio preparation cancelled"));
            }
            let occurrence = projection.occurrence(index)?;
            validate_copy(clip, occurrence)?;
            if index == 0 || matches!(edit.domain.clock, AudioDomainClock::Beats(_)) {
                root_frames = root_frames
                    .checked_add(occurrence.root_frame_length)
                    .filter(|frames| *frames <= MAX_AUDIO_DOMAIN_FRAMES)
                    .ok_or(Invalid(
                        "audio placement exceeds bounded full-root preparation work",
                    ))?;
            }
        }
        if matches!(edit.domain.clock, AudioDomainClock::Beats(_))
            && let Some((root, shape)) = self.shared_musical_root(
                ViewCompileTarget {
                    tempo_map,
                    clip,
                    edit,
                    asset,
                },
                source,
                window_offset,
                &projection,
            )?
        {
            return looped_clip(root, clip, shape).and_then(attach_fade);
        }
        if canonical_cache
            && let Some(audio) = self.lookup_key(source, asset, |key| {
                key.matches_view(edit, tempo_map, clip.start(), clip.duration())
            })?
        {
            return placed_clip(audio, clip).and_then(attach_fade);
        }
        let length = usize::try_from(clip.duration())
            .map_err(|_| Invalid("audio placement exceeds addressable frames"))?;
        let bytes = length
            .checked_mul(std::mem::size_of::<crate::Frame>())
            .ok_or(Invalid("audio placement byte count overflow"))?;
        let reservation = self.reserve_with_eviction(bytes)?;
        let mut frames = Vec::new();
        frames
            .try_reserve_exact(length)
            .map_err(|_| Invalid("audio placement allocation failed"))?;
        frames.resize(length, [0.0; 2]);
        let musical = matches!(edit.domain.clock, AudioDomainClock::Beats(_));
        let mut event_sources = if musical
            && canonical_cache
            && projection.occurrence_count() > 1
            && self.entry_limit > 0
            && bytes <= self.cache_limit
        {
            PreparedEventOccurrences::admit(
                projection.occurrence_count(),
                super::preview_peaks::event_source_budget(),
            )
        } else {
            None
        };
        let mut frame_root: Option<Audio> = None;
        for index in 0..projection.occurrence_count() {
            if self.cancelled() {
                return Err(Invalid("audio preparation cancelled"));
            }
            let occurrence = projection.occurrence(index)?;
            let root = if let Some(root) = frame_root.as_ref() {
                root
            } else {
                let root_edit = occurrence_edit(edit, occurrence.root_origin, self, tempo_map)?;
                let prepared = self.prepare_audio_at_tempo_with_window(
                    tempo_map,
                    &root_edit,
                    asset,
                    source,
                    window_offset,
                )?;
                frame_root = Some(prepared);
                frame_root
                    .as_ref()
                    .ok_or(Invalid("audio placement root is missing"))?
            };
            if root.frames().len() as u64 != occurrence.root_frame_length {
                return Err(Invalid(
                    "audio placement root projection differs from prepared pcm",
                ));
            }
            self.capture_event_occurrence(&mut event_sources, occurrence, root);
            let source_range = occurrence.root_start as usize..occurrence.root_end as usize;
            let elapsed = occurrence
                .destination_start
                .checked_sub(clip.start())
                .ok_or(Invalid("audio placement precedes its destination"))?;
            let start = usize::try_from(elapsed)
                .map_err(|_| Invalid("audio placement destination overflow"))?;
            let end = start
                .checked_add(source_range.len())
                .ok_or(Invalid("audio placement destination end overflow"))?;
            let destination = frames
                .get_mut(start..end)
                .ok_or(Invalid("audio placement copy exceeds admitted bounds"))?;
            let source = root
                .frames()
                .get(source_range)
                .ok_or(Invalid("audio placement root crop exceeds pcm"))?;
            destination.copy_from_slice(source);
            if musical {
                frame_root = None;
            }
        }
        if self.cancelled() {
            return Err(Invalid("audio preparation cancelled"));
        }
        let audio = crate::audio_from_derived(source.sample_rate(), frames, reservation)?;
        if canonical_cache {
            self.retain(Entry {
                source: source.clone(),
                key: EntryKey::View {
                    edit: edit.clone(),
                    tempo,
                    start: clip.start(),
                    duration: clip.duration(),
                },
                algorithm_version: hex_warp::ALGORITHM_VERSION,
                conversion: asset.conversion_version(),
                source_rate: asset.source_sample_rate(),
                prepared: audio.clone(),
                event_source_peaks: None,
                event_source_occurrences: event_sources.map(Arc::new),
                event_sources: None,
                bytes,
            })?;
        }
        placed_clip(audio, clip).and_then(attach_fade)
    }
}

pub(super) fn validate_copy(
    clip: &hex_project::Clip,
    occurrence: AudioViewOccurrence,
) -> Result<(), Invalid> {
    validate_copy_lengths(occurrence)?;
    if occurrence.destination_start < clip.start()
        || occurrence.destination_end
            > clip
                .start()
                .checked_add(clip.duration())
                .ok_or(Invalid("audio placement end overflow"))?
    {
        return Err(Invalid(
            "audio placement requires an unsupported processing rebase",
        ));
    }
    Ok(())
}

pub(super) fn validate_copy_lengths(occurrence: AudioViewOccurrence) -> Result<(), Invalid> {
    let source = occurrence
        .root_end
        .checked_sub(occurrence.root_start)
        .filter(|length| *length > 0)
        .ok_or(Invalid("audio placement has an empty processing crop"))?;
    let destination = occurrence
        .destination_end
        .checked_sub(occurrence.destination_start)
        .ok_or(Invalid("audio placement destination is reversed"))?;
    if source != destination {
        return Err(Invalid(
            "audio placement requires an unsupported processing rebase",
        ));
    }
    Ok(())
}

pub(super) fn occurrence_edit(
    edit: &AudioClipEdit,
    origin: i128,
    preparation: &AudioTransformPreparation,
    current_tempo: &hex_project::TempoMap,
) -> Result<AudioClipEdit, Invalid> {
    bind_occurrence_clock(edit, origin, || {
        preparation.shared_tempo(edit.processing_tempo(current_tempo))
    })
}

pub(super) fn bind_occurrence_clock(
    edit: &AudioClipEdit,
    origin: i128,
    tempo: impl FnOnce() -> Result<Arc<hex_project::TempoMap>, Invalid>,
) -> Result<AudioClipEdit, Invalid> {
    let mut root = edit.clone();
    root.content_view = None;
    root.view_start = 0;
    root.view_end = root.domain.clock.length();
    root.placement = None;
    if let AudioDomainClock::Beats(_) = edit.domain.clock {
        match &mut root.timing {
            AudioClipTiming::Musical(_) => {
                root.processing_projection = Some(Arc::new(AudioProcessingProjection {
                    tempo: tempo()?,
                    origin_beat_raw: origin,
                }));
            }
            AudioClipTiming::Frozen {
                reference_start_raw,
                ..
            } => {
                *reference_start_raw = origin;
            }
            AudioClipTiming::Frames => return Err(Invalid("musical audio placement has no clock")),
        }
    }
    Ok(root)
}

impl AudioTransformPreparation {
    /// Prepare each musical occurrence root (translation-free origins share one
    /// cached render). Only when all of them are that one PCM can the placement
    /// play it as a loop; otherwise the caller materializes as before, reusing
    /// the roots prepared here through the cache.
    fn shared_musical_root(
        &self,
        target: ViewCompileTarget<'_>,
        source: &Audio,
        window_offset: u64,
        projection: &AudioViewProjection,
    ) -> Result<Option<(Audio, RootLoop)>, Invalid> {
        let ViewCompileTarget {
            tempo_map,
            clip,
            edit,
            asset,
        } = target;
        let mut shared: Option<Audio> = None;
        for index in 0..projection.occurrence_count() {
            if self.cancelled() {
                return Err(Invalid("audio preparation cancelled"));
            }
            let occurrence = projection.occurrence(index)?;
            let root_edit = occurrence_edit(edit, occurrence.root_origin, self, tempo_map)?;
            let root = self.prepare_audio_at_tempo_with_window(
                tempo_map,
                &root_edit,
                asset,
                source,
                window_offset,
            )?;
            match &shared {
                Some(first) if !first.shares_pcm_with(&root) => return Ok(None),
                Some(_) => {}
                None => shared = Some(root),
            }
        }
        let Some(root) = shared else {
            return Ok(None);
        };
        Ok(occurrence_loop(clip, projection)?.map(|shape| (root, shape)))
    }
}

/// Loop geometry of a placement whose output equals its processing root's crop
/// window `[offset, offset + period)` looped from `phase`.
#[derive(Clone, Copy)]
pub(super) struct RootLoop {
    offset: u64,
    period: u64,
    phase: u64,
    root_frames: u64,
}

/// Shared control-side reservation plan for placements that compile over one
/// prepared processing root without materializing an outer PCM buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SharedLoopPlan {
    pub(crate) root_frames: u64,
    pub(crate) reserved_phase: Option<std::num::NonZeroU64>,
    pub(crate) musical_repeat: Option<crate::MusicalRepeat>,
}

/// Frame-clock occurrences read one identical processing root through the
/// edit's crop window. When they tile the whole clip contiguously, each
/// starting where the previous one wrapped inside that window, the outer output
/// equals the window looped. Checked in O(1) without iterating occurrences.
pub(super) fn root_loop(
    clip: &hex_project::Clip,
    edit: &AudioClipEdit,
    projection: &AudioViewProjection,
) -> Result<Option<RootLoop>, Invalid> {
    if !matches!(edit.domain.clock, AudioDomainClock::Frames(_))
        || edit.content_view.is_some()
        || projection.has_silent_repeat_gap()
        || projection.occurrence_count() == 0
    {
        return Ok(None);
    }
    tiled_window_fast(clip, projection, edit.view_start, edit.view_end)
}

fn exact_integer_beat_span(tempo: &hex_project::TempoMap, ticks: i128) -> bool {
    let ([point], Ok(raw)) = (tempo.points(), u64::try_from(ticks)) else {
        return false;
    };
    if point.beat() != hex_project::BeatTime::ZERO {
        return false;
    }
    let factor = 60_000_000_u128 * u128::from(tempo.sample_rate());
    let denom = u128::from(point.tempo().micro_bpm()) << 32;
    u128::from(raw)
        .checked_mul(factor)
        .is_some_and(|scaled| scaled % denom == 0)
}

fn constant_tempo_point(tempo: &hex_project::TempoMap) -> Option<hex_project::Tempo> {
    let [point] = tempo.points() else {
        return None;
    };
    (point.beat() == hex_project::BeatTime::ZERO).then_some(point.tempo())
}

/// O(1) exact shared-root loop check for constant-tempo musical placements
/// whose initial origin and repeat cycle both fall on exact integer frames.
pub(super) fn constant_tempo_musical_root_loop(
    tempo_map: &hex_project::TempoMap,
    clip: &hex_project::Clip,
    edit: &AudioClipEdit,
    projection: &AudioViewProjection,
) -> Result<Option<RootLoop>, Invalid> {
    if !matches!(edit.domain.clock, AudioDomainClock::Beats(_))
        || edit.content_view.is_some()
        || projection.has_silent_repeat_gap()
        || projection.occurrence_count() == 0
    {
        return Ok(None);
    }
    let processing_tempo = edit.processing_tempo(tempo_map);
    let placement_tempo = projection.placement_tempo();
    let count = projection.occurrence_count();
    let first = projection.occurrence(0)?;
    if first.root_frame_length > MAX_AUDIO_DOMAIN_FRAMES
        || !exact_integer_beat_span(processing_tempo, first.root_origin)
        || !exact_integer_beat_span(placement_tempo, first.root_origin)
    {
        return Ok(None);
    }
    let (start, end) = if count == 1 {
        (first.root_start, first.root_end)
    } else {
        let second = projection.occurrence(1)?;
        let Some(cycle_raw) = second
            .root_origin
            .checked_sub(first.root_origin)
            .filter(|n| *n > 0)
        else {
            return Ok(None);
        };
        if !exact_integer_beat_span(processing_tempo, cycle_raw)
            || !exact_integer_beat_span(placement_tempo, cycle_raw)
        {
            return Ok(None);
        }
        (second.root_start, first.root_end)
    };
    tiled_window_fast(clip, projection, start, end)
}

/// O(1) constant-tempo beat-locked loop schedule for musical repeat placements
/// whose cycle has a fractional frame period (e.g. 140 BPM or 130 BPM at 48 kHz)
/// when the clip exceeds bounded materialized outer-PCM preparation limits.
pub(super) fn constant_tempo_musical_repeat(
    tempo_map: &hex_project::TempoMap,
    clip: &hex_project::Clip,
    edit: &AudioClipEdit,
    projection: &AudioViewProjection,
) -> Result<Option<(u64, crate::MusicalRepeat)>, Invalid> {
    let Some(placement) = edit.placement else {
        return Ok(None);
    };
    if !matches!(edit.domain.clock, AudioDomainClock::Beats(_))
        || edit.content_view.is_some()
        || placement.mode != hex_project::AudioViewMode::Repeat
        || projection.has_silent_repeat_gap()
        || projection.has_subframe_intro()
        || projection.occurrence_count() < 2
    {
        return Ok(None);
    }
    let processing_tempo = edit.processing_tempo(tempo_map);
    let placement_tempo = projection.placement_tempo();
    let (Some(_), Some(tempo_value)) = (
        constant_tempo_point(processing_tempo),
        constant_tempo_point(placement_tempo),
    ) else {
        return Ok(None);
    };
    let count = projection.occurrence_count();
    let first = projection.occurrence(0)?;
    let second = projection.occurrence(1)?;
    let last = projection.occurrence(count - 1)?;
    validate_copy(clip, first)?;
    validate_copy(clip, second)?;
    validate_copy(clip, last)?;
    if first.root_frame_length > MAX_AUDIO_DOMAIN_FRAMES
        || first.destination_start != clip.start()
        || second.destination_start != first.destination_end
        || Some(last.destination_end) != clip.start().checked_add(clip.duration())
    {
        return Ok(None);
    }
    let Some(cycle_ticks) = edit
        .view_end
        .checked_sub(edit.view_start)
        .filter(|n| *n > 0)
    else {
        return Ok(None);
    };
    let phase_ticks = placement.cycle_phase;
    if phase_ticks >= cycle_ticks {
        return Ok(None);
    }
    let Ok(first_read_ticks) = u64::try_from(projection.placement_reference()) else {
        return Ok(None);
    };
    let base_projected =
        hex_project::audio_projection_frame(placement_tempo, i128::from(first_read_ticks))?;
    let displacement = i128::from(projection.base_frame_at_elapsed(0)?) - base_projected;
    let cycle_root_end = first
        .root_end
        .max(second.root_end)
        .min(first.root_frame_length);
    let repeat = crate::MusicalRepeat {
        cycle_ticks,
        phase_ticks,
        first_read_ticks,
        displacement,
        frame_factor: 60_000_000_u128 * u128::from(placement_tempo.sample_rate()),
        micro_bpm: u64::from(tempo_value.micro_bpm()),
        first_root_start: first.root_start,
        cycle_root_start: second.root_start,
        cycle_root_end,
    };
    if repeat
        .validate(clip.start(), first.root_frame_length)
        .is_err()
    {
        return Ok(None);
    }
    if repeat.dest_start(clip.start(), 0) != Some(first.destination_start)
        || repeat.dest_start(clip.start(), 1) != Some(second.destination_start)
        || repeat.dest_start(clip.start(), count - 1) != Some(last.destination_start)
    {
        return Ok(None);
    }
    Ok(Some((first.root_frame_length, repeat)))
}

/// Shared reservation plan for native storage quoting and slot construction.
/// Returns `Some` whenever the placement compiles over one prepared root
/// without materializing an outer PCM buffer.
pub(crate) fn shared_loop_plan(
    clip: &hex_project::Clip,
    tempo: &hex_project::TempoMap,
) -> Result<Option<SharedLoopPlan>, Invalid> {
    let Some(edit) = clip.audio_edit() else {
        return Ok(None);
    };
    if edit.content_view.is_some()
        || edit.placement.is_none()
        || super::instance_fade::materializes_musical_outer_fade(edit)
    {
        return Ok(None);
    }
    let projection = AudioViewProjection::new(clip, tempo)?;
    if let Some(shape) = root_loop(clip, edit, &projection)?.or(constant_tempo_musical_root_loop(
        tempo,
        clip,
        edit,
        &projection,
    )?) {
        let reserved_phase = (clip.duration() > shape.period - shape.phase)
            .then(|| std::num::NonZeroU64::new(shape.phase))
            .flatten();
        return Ok(Some(SharedLoopPlan {
            root_frames: shape.root_frames,
            reserved_phase,
            musical_repeat: None,
        }));
    }
    let exceeds_materialized_bounds = clip.duration() > MAX_AUDIO_DOMAIN_FRAMES
        || projection.occurrence_count() > MAX_VIEW_OCCURRENCES
        || (matches!(edit.domain.clock, AudioDomainClock::Beats(_))
            && projection.occurrence_count() > 1
            && projection
                .occurrence(0)
                .ok()
                .and_then(|first| {
                    first
                        .root_frame_length
                        .checked_mul(projection.occurrence_count())
                })
                .is_none_or(|total| total > MAX_AUDIO_DOMAIN_FRAMES));
    if exceeds_materialized_bounds
        && let Some((root_frames, repeat)) =
            constant_tempo_musical_repeat(tempo, clip, edit, &projection)?
    {
        return Ok(Some(SharedLoopPlan {
            root_frames,
            reserved_phase: None,
            musical_repeat: Some(repeat),
        }));
    }
    Ok(None)
}

/// O(1) verification that a periodic projection tiles `[clip.start(), clip.end())`
/// by looping root window `[offset, end)` from `phase`.
fn tiled_window_fast(
    clip: &hex_project::Clip,
    projection: &AudioViewProjection,
    offset: u64,
    end: u64,
) -> Result<Option<RootLoop>, Invalid> {
    let count = projection.occurrence_count();
    if count == 0 {
        return Ok(None);
    }
    let first = projection.occurrence(0)?;
    validate_copy(clip, first)?;
    if first.root_frame_length > MAX_AUDIO_DOMAIN_FRAMES {
        return Ok(None);
    }
    let Some(period) = end.checked_sub(offset).filter(|n| *n > 0) else {
        return Ok(None);
    };
    let Some(phase) = first
        .root_start
        .checked_sub(offset)
        .filter(|phase| *phase < period)
    else {
        return Ok(None);
    };
    if end > first.root_frame_length || first.destination_start != clip.start() {
        return Ok(None);
    }
    let clip_end = clip
        .start()
        .checked_add(clip.duration())
        .ok_or(Invalid("audio placement end overflow"))?;
    let first_len = first.root_end - first.root_start;
    if count == 1 {
        if first.destination_end != clip_end || first_len != clip.duration() {
            return Ok(None);
        }
        return Ok(Some(RootLoop {
            offset,
            period,
            phase,
            root_frames: first.root_frame_length,
        }));
    }
    let second = projection.occurrence(1)?;
    let last = projection.occurrence(count - 1)?;
    validate_copy(clip, second)?;
    validate_copy(clip, last)?;
    let last_len = last.root_end - last.root_start;
    if first.root_end != end
        || first_len != period - phase
        || second.root_frame_length != first.root_frame_length
        || second.root_start != offset
        || second.destination_start != first.destination_end
        || last.root_frame_length != first.root_frame_length
        || last.root_start != offset
        || last.root_end > end
        || last.destination_end != clip_end
        || last.destination_start != clip_end - last_len
    {
        return Ok(None);
    }
    let middle_frames = u128::from(count - 2)
        .checked_mul(u128::from(period))
        .ok_or(Invalid("audio placement duration overflow"))?;
    let total = u128::from(first_len)
        .checked_add(middle_frames)
        .and_then(|n| n.checked_add(u128::from(last_len)))
        .ok_or(Invalid("audio placement duration overflow"))?;
    Ok((total == u128::from(clip.duration())).then_some(RootLoop {
        offset,
        period,
        phase,
        root_frames: first.root_frame_length,
    }))
}

/// Musical occurrences carry their own projected window. When every occurrence
/// already resolved to one shared root, the window is read from the first two
/// occurrences (a lone occurrence is a crop) and verified like a frame window.
pub(super) fn occurrence_loop(
    clip: &hex_project::Clip,
    projection: &AudioViewProjection,
) -> Result<Option<RootLoop>, Invalid> {
    let (start, end) = match projection.occurrence_count() {
        0 => return Ok(None),
        1 => {
            let only = projection.occurrence(0)?;
            (only.root_start, only.root_end)
        }
        _ => (
            projection.occurrence(1)?.root_start,
            projection.occurrence(0)?.root_end,
        ),
    };
    tiled_window(clip, projection, start, end)
}

/// Verify that occurrences tile the clip by looping root window `[offset, end)`.
fn tiled_window(
    clip: &hex_project::Clip,
    projection: &AudioViewProjection,
    offset: u64,
    end: u64,
) -> Result<Option<RootLoop>, Invalid> {
    let first = projection.occurrence(0)?;
    let Some(period) = end.checked_sub(offset).filter(|n| *n > 0) else {
        return Ok(None);
    };
    let Some(phase) = first
        .root_start
        .checked_sub(offset)
        .filter(|phase| *phase < period)
    else {
        return Ok(None);
    };
    if offset
        .checked_add(period)
        .is_none_or(|end| end > first.root_frame_length)
    {
        return Ok(None);
    }
    let mut elapsed = 0_u64;
    for index in 0..projection.occurrence_count() {
        let occurrence = projection.occurrence(index)?;
        let Some(remaining) = clip.duration().checked_sub(elapsed).filter(|n| *n > 0) else {
            return Ok(None);
        };
        // Both terms are below `period`, so the sum cannot overflow a u128.
        let at = ((u128::from(phase) + u128::from(elapsed % period)) % u128::from(period)) as u64;
        let length = (period - at).min(remaining);
        if occurrence.root_frame_length != first.root_frame_length
            || clip.start().checked_add(elapsed) != Some(occurrence.destination_start)
            || occurrence.root_start != offset + at
            || occurrence.root_end.checked_sub(occurrence.root_start) != Some(length)
        {
            return Ok(None);
        }
        elapsed += length;
    }
    Ok((elapsed == clip.duration()).then_some(RootLoop {
        offset,
        period,
        phase,
        root_frames: first.root_frame_length,
    }))
}

/// Play a shared processing root's window as the clip's loop, without outer
/// PCM. Split or duplicated placements of the same root share one buffer. A
/// window that never wraps is an ordinary crop of that root.
pub(super) fn looped_clip(
    root: Audio,
    clip: &hex_project::Clip,
    shape: RootLoop,
) -> Result<Clip, Invalid> {
    if root.frames().len() as u64 != shape.root_frames {
        return Err(Invalid(
            "audio placement root projection differs from prepared pcm",
        ));
    }
    let compiled = if shape
        .phase
        .checked_add(clip.duration())
        .is_some_and(|end| end <= shape.period)
    {
        Clip::region(
            root,
            clip.start(),
            clip.duration(),
            shape.offset + shape.phase,
            clip.duration(),
            false,
        )?
    } else {
        Clip::region(
            root,
            clip.start(),
            clip.duration(),
            shape.offset,
            shape.period,
            true,
        )?
        .with_source_phase(shape.phase)?
    };
    Ok(compiled.with_gain(clip.gain()))
}

pub(super) fn musical_looped_clip(
    root: Audio,
    clip: &hex_project::Clip,
    root_frames: u64,
    repeat: crate::MusicalRepeat,
) -> Result<Clip, Invalid> {
    if root.frames().len() as u64 != root_frames {
        return Err(Invalid(
            "audio placement root projection differs from prepared pcm",
        ));
    }
    Clip::region(root, clip.start(), clip.duration(), 0, root_frames, false)?
        .with_musical_repeat(repeat)
        .map(|compiled| compiled.with_gain(clip.gain()))
}

pub(super) fn placed_clip(audio: Audio, clip: &hex_project::Clip) -> Result<Clip, Invalid> {
    Clip::region(
        audio,
        clip.start(),
        clip.duration(),
        0,
        clip.duration(),
        false,
    )
    .map(|compiled| compiled.with_gain(clip.gain()))
}

#[cfg(test)]
mod directed_preview_root_tests {
    use super::*;
    use hex_project::{Command, Created, Editor, Project, TrimEdge};
    #[test]
    fn directed_ordinary_clip_prepares_forward_root_before_first_repeat() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Imported { clip, .. } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "source".into(),
                path: "source.wav".into(),
                sample_rate: 48_000,
                frames: 8,
            }))
            .unwrap()
        else {
            panic!("clip");
        };
        editor
            .execute(Command::from(hex_project::ClipCommand::SetAudioClipPitch {
                clip,
                cents: 1,
            }))
            .unwrap();
        editor
            .execute(Command::from(hex_project::ClipCommand::SetAudioClipPitch {
                clip,
                cents: 0,
            }))
            .unwrap();
        editor
            .execute(Command::from(hex_project::ClipCommand::SetClipFades {
                clip,
                fade_in: 0,
                fade_out: 0,
            }))
            .unwrap();
        editor
            .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
                clip,
                edge: TrimEdge::Left,
                frame: 2,
            }))
            .unwrap();
        editor
            .execute(Command::from(hex_project::ClipCommand::ReverseClips(vec![
                clip,
            ])))
            .unwrap();
        assert!(
            editor
                .project()
                .clip(clip)
                .unwrap()
                .audio_edit()
                .unwrap()
                .placement
                .is_none()
        );
        let before = editor.project().snapshot();
        let source = Audio::new(48_000, (0..8).map(|i| [i as f32 / 10.0; 2]).collect()).unwrap();
        let transforms = AudioTransformPreparation::default();
        let first = transforms
            .preview_root(editor.project(), clip, &source)
            .unwrap()
            .unwrap();
        assert_eq!(
            first.audio.frames(),
            source.frames(),
            "full forward root retains hidden prefix and original order"
        );
        let again = transforms
            .preview_root(editor.project(), clip, &source)
            .unwrap()
            .unwrap();
        assert!(first.audio.shares_pcm_with(&again.audio));
        assert_eq!(editor.project().snapshot(), before);
    }
}
