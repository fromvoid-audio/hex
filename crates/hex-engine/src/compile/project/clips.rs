//! Per-track Arrangement audio clip compilation and shared-source density validation.
use super::*;

pub(super) struct TrackClipsContext<'a, 'b, F> {
    pub(super) snapshot: &'a hex_project::Project,
    pub(super) project_rate: u32,
    pub(super) any_offline_assets: bool,
    pub(super) transforms: &'b crate::audio_transform::AudioTransformPreparation,
    pub(super) audio_clip_views: &'b mut Vec<crate::PreparedAudioClipView>,
    pub(super) musical_peak_limit: &'b mut Option<usize>,
    pub(super) neutral_peak_budget: &'b mut u64,
    pub(super) cached_asset:
        &'b mut Option<(AssetId, &'a Asset, bool, Option<PreparedAudioSourceRef<'a>>)>,
    pub(super) resolve_source: &'b mut F,
}

pub(super) fn compile_track_clips<'a, F>(
    frozen: Option<hex_project::TrackFreezeState>,
    placements: &[hex_project::Clip],
    ctx: TrackClipsContext<'a, '_, F>,
) -> Result<(Vec<crate::Clip>, bool), Invalid>
where
    F: FnMut(&'a Asset, u32) -> Result<PreparedAudioSourceRef<'a>, Invalid>,
{
    let TrackClipsContext {
        snapshot,
        project_rate,
        any_offline_assets,
        transforms,
        audio_clip_views,
        musical_peak_limit,
        neutral_peak_budget,
        cached_asset,
        resolve_source,
    } = ctx;
    let musical_peak_candidate = |clip: &hex_project::Clip| {
        clip.audio_edit().is_some_and(|edit| {
            matches!(edit.domain.clock, hex_project::AudioDomainClock::Beats(_))
                && (edit.domain.fade_clock == hex_project::AudioClipFadeClock::Outer
                    || edit.domain.fade.is_neutral())
        })
    };
    let (clips, has_streamed_clips) = if let Some(freeze) = frozen {
        let asset = snapshot
            .asset(freeze.asset)
            .ok_or(Invalid("frozen track asset missing"))?;
        if any_offline_assets && snapshot.asset_offline(asset.id()) {
            (Vec::new(), false)
        } else {
            let source = resolve_source(asset, project_rate)?;
            let (clip, streamed) = match source {
                PreparedAudioSourceRef::Resident(audio) => (
                    crate::Clip::region(
                        audio.clone(),
                        freeze.start,
                        freeze.duration,
                        0,
                        freeze.source_frames,
                        false,
                    )?,
                    false,
                ),
                PreparedAudioSourceRef::Streamed(stream)
                | PreparedAudioSourceRef::StreamedWithPitch(stream, _) => (
                    crate::Clip::streamed_region(
                        Arc::clone(stream),
                        freeze.start,
                        freeze.duration,
                        0,
                        freeze.source_frames,
                        false,
                    )?,
                    true,
                ),
            };
            if !clip.matches_sample_rate(project_rate) {
                return Err(Invalid(
                    "prepared audio sources must match the project rate",
                ));
            }
            (vec![clip], streamed)
        }
    } else {
        let mut compiled_clips = Vec::new();
        compiled_clips
            .try_reserve_exact(
                placements
                    .iter()
                    .map(|clip| {
                        clip.audio_sections()
                            .map_or(1, <[hex_project::RetainedAudioRoot]>::len)
                    })
                    .sum(),
            )
            .map_err(|_| Invalid("could not reserve compiled clips"))?;
        let mut track_has_streamed = false;
        for clip in placements {
            let asset_id = clip.asset();
            let (asset, asset_offline, cached_source) = match *cached_asset {
                Some((id, asset, offline, source)) if id == asset_id => (asset, offline, source),
                _ => {
                    let asset = snapshot
                        .asset(asset_id)
                        .ok_or(Invalid("project asset missing"))?;
                    let offline = any_offline_assets && snapshot.asset_offline(asset_id);
                    *cached_asset = Some((asset_id, asset, offline, None));
                    (asset, offline, None)
                }
            };
            if clip.audio_edit().is_none() {
                if asset_offline {
                    continue;
                }
                let source = match cached_source {
                    Some(source) => source,
                    None => {
                        let resolved = resolve_source(asset, project_rate)?;
                        *cached_asset = Some((asset_id, asset, false, Some(resolved)));
                        resolved
                    }
                };
                let compiled = match source {
                    PreparedAudioSourceRef::Resident(audio) => {
                        crate::Clip::direct_resident(audio.clone(), clip)?
                    }
                    PreparedAudioSourceRef::Streamed(stream)
                    | PreparedAudioSourceRef::StreamedWithPitch(stream, _) => {
                        track_has_streamed = true;
                        crate::Clip::direct_streamed(Arc::clone(stream), clip)?
                    }
                };
                if !compiled.matches_sample_rate(project_rate) {
                    return Err(Invalid(
                        "prepared audio sources must match the project rate",
                    ));
                }
                if let Some(audio) = &compiled.audio
                    && audio.has_custody()
                {
                    audio_clip_views
                        .try_reserve(1)
                        .map_err(|_| Invalid("audio waveform sidecar allocation failed"))?;
                    audio_clip_views.push(crate::PreparedAudioClipView {
                        section_peaks: None,
                        clip: clip.id(),
                        audio: audio.clone(),
                        offset: compiled.source_offset as u64,
                        length: compiled.end - compiled.start,
                        sparse: compiled.metadata.as_deref().and_then(|m| m.sparse.clone()),
                        neutral_musical_peaks: Vec::new(),
                        neutral_musical_mean_squares: Vec::new(),
                        neutral_musical_identical_channels: false,
                        event_source_peaks: None,
                        event_source_repeat: None,
                        event_source_occurrences: None,
                        event_sources: None,
                        repeat: crate::PreparedAudioRepeat::from_clip(&compiled),
                    });
                }
                compiled_clips.push(compiled);
                continue;
            }
            // Offline media (missing at open) compiles to no playback: the clip
            // stays in the project and renders silence with no callback work.
            if asset_offline
                || (any_offline_assets
                    && clip.has_retained_audio_roots()
                    && clip
                        .retained_audio_roots()
                        .any(|root| snapshot.asset_offline(root.clip.asset())))
            {
                continue;
            }
            let musical_peak_limit = *musical_peak_limit.get_or_insert_with(|| {
                let candidates = snapshot
                    .tracks()
                    .iter()
                    .flat_map(|track| track.clips())
                    .chain(snapshot.session_audio_placements())
                    .filter(|clip| musical_peak_candidate(clip))
                    .count();
                // Quantize to a power-of-two tier so adding or duplicating clips
                // within a tier preserves `musical_outer_peaks` cache keys instead
                // of invalidating every musical fade/peak in the project.
                let raw = (262_144 / candidates.max(1))
                    .clamp(1, crate::audio_transform::MAX_PREPARED_PEAK_BINS);
                1_usize << raw.ilog2()
            });
            let bakes_musical_fade = materializes_musical_outer_fade(clip, snapshot.tempo_map())?;
            let (mut compiled, materialized) = if let Some(events) = clip
                .audio_edit()
                .and_then(|edit| edit.domain.events.as_ref())
                .filter(|events| !events.sources.is_empty())
            {
                let mut resolved = Vec::new();
                resolved
                    .try_reserve_exact(events.sources.len())
                    .map_err(|_| Invalid("grouped audio dependency allocation failed"))?;
                for root in clip.retained_audio_roots() {
                    resolved
                        .try_reserve(1)
                        .map_err(|_| Invalid("grouped audio dependency allocation failed"))?;
                    let asset = snapshot
                        .asset(root.clip.asset())
                        .ok_or(Invalid("grouped audio source asset missing"))?;
                    let backing = match resolve_source(asset, project_rate) {
                        Ok(PreparedAudioSourceRef::Resident(audio)) => {
                            ResolvedGroupAudio::Resident(audio)
                        }
                        Ok(
                            PreparedAudioSourceRef::Streamed(_)
                            | PreparedAudioSourceRef::StreamedWithPitch(_, _),
                        ) => match transforms.resolve_group_source_window(
                            root,
                            asset,
                            project_rate,
                        )? {
                            Some(window) => ResolvedGroupAudio::Window(window),
                            None => {
                                return Err(Invalid(
                                    "grouped audio preparation requires resident sources; source changes were not committed",
                                ));
                            }
                        },
                        Err(Invalid("decoded media missing")) => match transforms
                            .resolve_group_source_window(root, asset, project_rate)?
                        {
                            Some(window) => ResolvedGroupAudio::Window(window),
                            None => return Err(Invalid("decoded media missing")),
                        },
                        Err(error) => return Err(error),
                    };
                    resolved.push((root, asset, backing));
                }
                let mut sources = Vec::new();
                sources
                    .try_reserve_exact(resolved.len())
                    .map_err(|_| Invalid("grouped audio dependency allocation failed"))?;
                for (root, asset, backing) in &resolved {
                    let (audio, window_offset) = backing.audio_and_offset();
                    sources.push(crate::audio_transform::GroupSource {
                        root,
                        asset,
                        audio,
                        window_offset,
                    });
                }
                if let Some(placements) = clip.audio_section_placements() {
                    let begin = compiled_clips.len();
                    for (source, (position, _)) in sources.iter().zip(placements) {
                        let part = source.root;
                        if let Some(mut compiled) = transforms.compile_group_leaf_clip(
                            &part.tempo,
                            &part.clip,
                            source.asset,
                            source.audio,
                            source.window_offset,
                        )? {
                            if !compiled.matches_sample_rate(project_rate) {
                                return Err(Invalid(
                                    "prepared audio sources must match the project rate",
                                ));
                            }
                            compiled.place_section(position)?;
                            compiled.active = clip.active() && part.clip.active();
                            compiled_clips.push(compiled);
                        }
                    }
                    if clip.repeats() {
                        let parts = &mut compiled_clips[begin..];
                        let count = parts.len();
                        let last = parts
                            .last_mut()
                            .ok_or(Invalid("missing audio repeat sections"))?;
                        let cycle = crate::clip::SectionCycle::at_end(clip, last.end)
                            .filter(|cycle| cycle.count == count)
                            .ok_or(Invalid("incomplete audio repeat sections"))?;
                        last.metadata
                            .get_or_insert_with(Default::default)
                            .section_cycle = Some(cycle);
                    }
                    if let Some(view) = transforms.section_preview(clip, &compiled_clips[begin..]) {
                        audio_clip_views
                            .try_reserve(1)
                            .map_err(|_| Invalid("audio waveform sidecar allocation failed"))?;
                        audio_clip_views.push(view);
                    }
                    continue;
                }
                (
                    Some(transforms.compile_arrangement_group(clip, &sources)?),
                    None,
                )
            } else {
                let source = match cached_source {
                    Some(source) => source,
                    None => {
                        let resolved = resolve_source(asset, project_rate)?;
                        *cached_asset = Some((asset_id, asset, false, Some(resolved)));
                        resolved
                    }
                };
                if bakes_musical_fade {
                    let (compiled, peaks) = transforms
                        .capture_musical_peaks(musical_peak_limit, || {
                            transforms.compile_clip(snapshot, clip, asset, source)
                        })?;
                    (compiled, Some(peaks))
                } else {
                    (
                        transforms.compile_clip(snapshot, clip, asset, source)?,
                        None,
                    )
                }
            };
            let mut materialized = materialized.unwrap_or_default();
            let mut neutral_musical_peaks = std::mem::take(&mut materialized.destination);
            let mut neutral_musical_mean_squares =
                std::mem::take(&mut materialized.destination_mean_squares);
            let mut neutral_musical_identical_channels =
                materialized.destination_identical_channels;
            if let Some(compiled) = compiled.as_mut() {
                if !bakes_musical_fade && musical_peak_candidate(clip) {
                    let summary = transforms.capture_unbaked_musical_peaks(
                        compiled,
                        musical_peak_limit,
                        neutral_peak_budget,
                    );
                    neutral_musical_peaks = summary.peaks;
                    neutral_musical_mean_squares = summary.mean_squares;
                    neutral_musical_identical_channels = summary.identical_channels;
                }
                compiled.active = clip.active();
            }
            if let Some(compiled) = &compiled
                && let Some(audio) = &compiled.audio
                && (audio.has_custody() || !neutral_musical_peaks.is_empty())
            {
                let event_source_peaks = materialized.event_source.or_else(|| {
                    clip.audio_edit()
                        .filter(|edit| previews_event_source_peaks(edit))
                        .and_then(|_| transforms.event_source_peaks(audio))
                });
                let repeat = crate::PreparedAudioRepeat::from_clip(compiled);
                let event_source_repeat = event_source_peaks
                    .as_ref()
                    .filter(|source| source.musical_clock().is_some())
                    .and(materialized.event_source_repeat.or(repeat));
                let event_source_occurrences =
                    materialized.event_source_occurrences.or_else(|| {
                        clip.audio_edit()
                            .filter(|edit| {
                                (edit.placement.is_some() || edit.content_view.is_some())
                                    && matches!(
                                        edit.domain.clock,
                                        hex_project::AudioDomainClock::Beats(_)
                                    )
                            })
                            .and_then(|_| transforms.event_source_occurrences(audio))
                    });
                audio_clip_views
                    .try_reserve(1)
                    .map_err(|_| Invalid("audio waveform sidecar allocation failed"))?;
                audio_clip_views.push(crate::PreparedAudioClipView {
                    section_peaks: None,
                    clip: clip.id(),
                    audio: audio.clone(),
                    offset: compiled.source_offset as u64,
                    length: compiled.end - compiled.start,
                    sparse: compiled.metadata.as_deref().and_then(|m| m.sparse.clone()),
                    neutral_musical_peaks,
                    neutral_musical_mean_squares,
                    neutral_musical_identical_channels,
                    event_source_peaks,
                    event_source_repeat,
                    event_source_occurrences,
                    event_sources: (clip.has_retained_audio_roots()
                        || clip
                            .audio_edit()
                            .and_then(|edit| edit.domain.events.as_ref())
                            .is_some_and(|events| !events.warp_sources.is_empty()))
                    .then(|| transforms.event_sources(audio))
                    .flatten(),
                    repeat,
                });
            }
            if let Some(compiled) = compiled {
                if !compiled.matches_sample_rate(project_rate) {
                    return Err(Invalid(
                        "prepared audio sources must match the project rate",
                    ));
                }
                track_has_streamed |= compiled.is_streamed();
                compiled_clips.push(compiled);
            }
        }
        (compiled_clips, track_has_streamed)
    };
    Ok((clips, has_streamed_clips))
}

/// Compile a single launcher placement through the ordinary arrangement path.
/// Keep its original clock. The render cursor translates launch-relative time.
pub(crate) fn compile_console_placement<'a>(
    snapshot: &'a hex_project::Project,
    placement: &hex_project::Clip,
    transforms: &crate::audio_transform::AudioTransformPreparation,
    resolve_source: &mut impl FnMut(&'a Asset, u32) -> Result<PreparedAudioSourceRef<'a>, Invalid>,
    musical_peak_limit: &mut Option<usize>,
    neutral_peak_budget: &mut u64,
) -> Result<crate::session_inventory::AudioPlacement, Invalid> {
    let mut views = Vec::new();
    let (clips, streamed) = compile_track_clips(
        None,
        std::slice::from_ref(placement),
        TrackClipsContext {
            snapshot,
            project_rate: snapshot.sample_rate(),
            any_offline_assets: false,
            transforms,
            audio_clip_views: &mut views,
            musical_peak_limit,
            neutral_peak_budget,
            cached_asset: &mut None,
            resolve_source,
        },
    )?;
    crate::session_inventory::AudioPlacement::new(placement, clips, streamed, views.pop())
}

/// their combined intervals without moving or rewriting canonical clip IDs.
pub(super) fn validate_shared_arrangement_density(
    snapshot: &hex_project::Project,
    tracks: &[Track],
    sources: &PreparedSourceInstruments,
) -> Result<(), Invalid> {
    for source in snapshot
        .native_sources()
        .iter()
        .filter(|source| source.receiver().is_some())
    {
        if snapshot.source_contributors(source.id()).count() < 2 {
            continue;
        }
        let limits = sources
            .get(&source.instrument().id())
            .and_then(|prepared| prepared.mutable_limits);
        let spans = snapshot
            .tracks()
            .iter()
            .zip(tracks)
            .filter(|(canonical, _)| canonical.source_id() == Some(source.id()))
            .filter_map(|(_, track)| track.instrument.as_ref())
            .flat_map(|instrument| instrument.spans.iter());
        let envelope = crate::midi_compile::envelope(spans)?;
        let max_voices = limits.map_or(
            crate::midi_compile::MAX_SIMULTANEOUS_VOICES_PER_TRACK,
            |limits| limits.max_active_occurrences,
        );
        if envelope.voices > max_voices {
            return Err(Invalid(
                "shared source exceeds its aggregate voice capacity",
            ));
        }
        if envelope.onsets > crate::midi_compile::MAX_ONSETS_PER_WINDOW
            || limits.is_some_and(|l| envelope.events > l.max_events_per_query)
        {
            return Err(Invalid(
                "shared source exceeds its aggregate event capacity",
            ));
        }
    }
    Ok(())
}
