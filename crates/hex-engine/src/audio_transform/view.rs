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

mod loops;
pub(crate) use loops::shared_loop_plan;
pub(super) use loops::{
    bind_occurrence_clock, constant_tempo_musical_repeat, constant_tempo_musical_root_loop,
    looped_clip, musical_looped_clip, occurrence_edit, placed_clip, root_loop, validate_copy,
    validate_copy_lengths,
};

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

    #[cfg(test)]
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
        let fade = OuterPlaybackFade::projected_cached(
            outer,
            ViewCompileTarget {
                tempo_map,
                clip,
                edit,
                asset,
            },
        )?;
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
                musical_outer_peaks: None,
                bytes,
            })?;
        }
        placed_clip(audio, clip).and_then(attach_fade)
    }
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
