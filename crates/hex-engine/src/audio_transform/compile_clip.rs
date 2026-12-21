//! Clip compilation against prepared transforms, outer fades, and domain helpers.
use super::*;

mod helpers;
pub use helpers::native_metadata_workspace_bytes;
use helpers::{DirectFrameFade, UniformEvents, direct_clip, direct_frame_fade, uniform_events};
pub(crate) use helpers::{checked_frame_outer_fade, translation_free_origin};
pub(super) use helpers::{edit_requires_resident_source, same_translated_domain, warp_error};

impl AudioTransformPreparation {
    pub(crate) fn compile_clip(
        &self,
        project: &CanonicalProject,
        clip: &hex_project::Clip,
        asset: &Asset,
        source: PreparedAudioSourceRef<'_>,
    ) -> Result<Option<Clip>, Invalid> {
        self.compile_clip_at_tempo(project.tempo_map(), clip, asset, source)
    }
    /// Current streamed clip eligibility, shared by compilation and recovery
    /// planning. Processing roots that materialize PCM keep their original
    /// resident boundary; this pure query grants no decoding/admission custody.
    pub fn clip_requires_resident_source(clip: &hex_project::Clip) -> bool {
        clip.audio_edit()
            .is_some_and(|edit| edit_requires_resident_source(clip, edit))
    }

    pub(crate) fn compile_clip_at_tempo(
        &self,
        tempo_map: &hex_project::TempoMap,
        clip: &hex_project::Clip,
        asset: &Asset,
        source: PreparedAudioSourceRef<'_>,
    ) -> Result<Option<Clip>, Invalid> {
        let Some(edit) = clip.audio_edit() else {
            return direct_clip(clip, 0, source).map(Some);
        };
        edit.validate(clip, tempo_map, asset.playback_frames())?;
        let projection = clip.projected_outer_fade(tempo_map)?;
        let fade = OuterPlaybackFade::projected_cached(
            projection.as_ref(),
            super::view::ViewCompileTarget {
                tempo_map,
                clip,
                edit,
                asset,
            },
        )?;
        self.compile_captured_clip_at_tempo_with_window(
            super::view::ViewCompileTarget {
                tempo_map,
                clip,
                edit,
                asset,
            },
            source,
            fade,
            0,
        )
    }

    pub(crate) fn compile_group_leaf_clip(
        &self,
        tempo_map: &hex_project::TempoMap,
        clip: &hex_project::Clip,
        asset: &Asset,
        audio: &Audio,
        window_offset: u64,
    ) -> Result<Option<Clip>, Invalid> {
        let window_frames = u64::try_from(audio.frames().len())
            .map_err(|_| Invalid("grouped audio source window length overflow"))?;
        if window_offset == 0 && window_frames == asset.playback_frames() {
            return self.compile_clip_at_tempo(
                tempo_map,
                clip,
                asset,
                PreparedAudioSourceRef::Resident(audio),
            );
        }
        let window_end = window_offset
            .checked_add(window_frames)
            .filter(|end| *end <= asset.playback_frames())
            .ok_or(Invalid("grouped audio source window exceeds media length"))?;
        if audio.sample_rate() != tempo_map.sample_rate() {
            return Err(Invalid(
                "grouped audio source window rate differs from project",
            ));
        }
        let Some(edit) = clip
            .audio_edit()
            .filter(|edit| !edit.is_long_inactive_warp_root(clip.duration()))
        else {
            let req_start = clip.source_offset();
            let req_len = if clip.looping() {
                clip.source_length()
            } else {
                clip.source_length().min(clip.duration())
            };
            if req_len == 0 {
                return Ok(None);
            }
            let req_end = req_start
                .checked_add(req_len)
                .ok_or(Invalid("grouped audio source range overflow"))?;
            if req_start < window_offset || req_end > window_end {
                return Err(Invalid("grouped audio source window does not cover clip"));
            }
            return Clip::region_with_fade(
                audio.clone(),
                clip.start(),
                clip.duration(),
                req_start - window_offset,
                req_len,
                clip.looping(),
                clip.fade(),
            )?
            .with_gain(clip.gain())
            .with_source_phase(clip.source_phase())
            .map(Some);
        };
        edit.validate(clip, tempo_map, asset.playback_frames())?;
        let projection = clip.projected_outer_fade(tempo_map)?;
        let fade = OuterPlaybackFade::projected_cached(
            projection.as_ref(),
            super::view::ViewCompileTarget {
                tempo_map,
                clip,
                edit,
                asset,
            },
        )?;
        if let Some((rev_offset, rev_len)) = edit.plain_reversed_source(clip) {
            if rev_len == 0 {
                return Ok(None);
            }
            let rev_end = rev_offset
                .checked_add(rev_len)
                .ok_or(Invalid("grouped reversed source range overflow"))?;
            if rev_offset < window_offset || rev_end > window_end {
                return Err(Invalid("grouped audio source window does not cover clip"));
            }
            let local_start = usize::try_from(rev_offset - window_offset)
                .map_err(|_| Invalid("grouped reversed source offset overflow"))?;
            let local_len = usize::try_from(rev_len)
                .map_err(|_| Invalid("grouped reversed source length overflow"))?;
            let bytes = local_len
                .checked_mul(std::mem::size_of::<crate::Frame>())
                .ok_or(Invalid("grouped reversed byte count overflow"))?;
            let reservation = self.reserve_with_eviction(bytes)?;
            let mut reversed = Vec::new();
            reversed
                .try_reserve_exact(local_len)
                .map_err(|_| Invalid("grouped reversed audio allocation failed"))?;
            let slice = audio
                .frames()
                .get(local_start..local_start + local_len)
                .ok_or(Invalid("grouped audio source window does not cover clip"))?;
            for (index, &frame) in slice.iter().rev().enumerate() {
                if index % 4096 == 0 && self.cancelled() {
                    return Err(Invalid("audio preparation cancelled"));
                }
                reversed.push(frame);
            }
            let reversed_audio =
                crate::audio_from_derived(audio.sample_rate(), reversed, reservation)?;
            let compiled = Clip::region(
                reversed_audio,
                clip.start(),
                clip.duration(),
                0,
                rev_len,
                false,
            )?;
            return self
                .finish_outer_fade(compiled.with_gain(clip.gain()), fade)
                .map(Some);
        }
        if edit.content_view.is_none()
            && edit.placement.is_none()
            && !edit_requires_resident_source(clip, edit)
        {
            let direct_fade = match direct_frame_fade(clip, edit) {
                Some(DirectFrameFade::Silent) => return Ok(None),
                Some(DirectFrameFade::Legacy(legacy)) => Some(OuterPlaybackFade::Frame(legacy)),
                Some(DirectFrameFade::OuterOrNeutral) => fade,
                None => return Err(Invalid("clip fade requires resident audio")),
            };
            let event_gain = match uniform_events(clip, edit) {
                Some(UniformEvents::Silent) => return Ok(None),
                Some(UniformEvents::Gain(gain)) => gain.linear(),
                None => 1.0,
            };
            let combined_gain = clip.gain().linear() * event_gain;
            let (_, _, view_start, _) = edit.projected_domain(tempo_map)?;
            if !edit.domain.looping {
                if view_start >= edit.domain.source_length {
                    return Ok(None);
                }
                let req_start = edit
                    .domain
                    .source_offset
                    .checked_add(view_start)
                    .ok_or(Invalid("audio crop source overflow"))?;
                let req_len = (edit.domain.source_length - view_start).min(clip.duration());
                if req_len == 0 {
                    return Ok(None);
                }
                let req_end = req_start
                    .checked_add(req_len)
                    .ok_or(Invalid("audio crop source overflow"))?;
                if req_start < window_offset || req_end > window_end {
                    return Err(Invalid("grouped audio source window does not cover clip"));
                }
                let mut compiled = Clip::region(
                    audio.clone(),
                    clip.start(),
                    clip.duration(),
                    req_start - window_offset,
                    req_len,
                    false,
                )?
                .with_source_phase(0)?;
                if let Some(fades) = crate::clip::EventFades::new(clip) {
                    compiled.metadata.get_or_insert_default().event_fades = Some(fades);
                }
                return self
                    .finish_outer_fade(compiled.with_linear_gain(combined_gain)?, direct_fade)
                    .map(Some);
            }
            let req_start = edit.domain.source_offset;
            let req_len = edit.domain.source_length;
            let req_end = req_start
                .checked_add(req_len)
                .ok_or(Invalid("grouped audio source range overflow"))?;
            if req_start < window_offset || req_end > window_end {
                return Err(Invalid("grouped audio source window does not cover clip"));
            }
            let phase = ((u128::from(edit.domain.source_phase) + u128::from(view_start))
                % u128::from(req_len)) as u64;
            let compiled = Clip::region(
                audio.clone(),
                clip.start(),
                clip.duration(),
                req_start - window_offset,
                req_len,
                true,
            )?
            .with_source_phase(phase)?;
            return self
                .finish_outer_fade(compiled.with_linear_gain(combined_gain)?, direct_fade)
                .map(Some);
        }
        self.compile_captured_clip_at_tempo_with_window(
            super::view::ViewCompileTarget {
                tempo_map,
                clip,
                edit,
                asset,
            },
            PreparedAudioSourceRef::Resident(audio),
            fade,
            window_offset,
        )
    }

    #[cfg(test)]
    pub(super) fn compile_captured_clip_at_tempo(
        &self,
        tempo_map: &hex_project::TempoMap,
        clip: &hex_project::Clip,
        edit: &AudioClipEdit,
        asset: &Asset,
        source: PreparedAudioSourceRef<'_>,
        fade: Option<OuterPlaybackFade<'_>>,
    ) -> Result<Option<Clip>, Invalid> {
        self.compile_captured_clip_at_tempo_with_window(
            super::view::ViewCompileTarget {
                tempo_map,
                clip,
                edit,
                asset,
            },
            source,
            fade,
            0,
        )
    }

    fn compile_captured_clip_at_tempo_with_window(
        &self,
        target: super::view::ViewCompileTarget<'_>,
        source: PreparedAudioSourceRef<'_>,
        fade: Option<OuterPlaybackFade<'_>>,
        window_offset: u64,
    ) -> Result<Option<Clip>, Invalid> {
        let super::view::ViewCompileTarget {
            tempo_map,
            clip,
            edit,
            asset,
        } = target;
        if fade.is_some() != (edit.domain.fade_clock == hex_project::AudioClipFadeClock::Outer) {
            return Err(Invalid(
                "clip source fade differs from its processing clock",
            ));
        }
        let is_resident = matches!(&source, PreparedAudioSourceRef::Resident(_));
        if let Some(view) = crate::clip::FrameView::new(edit) {
            let mut compiled = direct_clip(clip, window_offset, source)?;
            compiled.metadata.get_or_insert_default().frame_view = Some(view);
            return self.finish_outer_fade(compiled, fade).map(Some);
        }
        if edit.is_long_inactive_warp_root(clip.duration()) {
            if let Some(fade) = fade {
                fade.admit(clip.duration(), is_resident)?;
            }
            return direct_clip(clip, window_offset, source).map(Some);
        }
        let finish = |prepared: Clip| {
            self.finish_outer_fade(prepared.with_gain(clip.gain()), fade)
                .map(Some)
        };
        if let PreparedAudioSourceRef::StreamedWithPitch(raw, derived_sources) = source
            && let Ok((map, law)) =
                streamed_repitch_map(edit, tempo_map, raw.playback_frames(), &self.shutdown)
        {
            if let Some(fade) = fade {
                fade.admit(clip.duration(), false)?;
            }
            let expected = raw.with_repitch(&map, law)?;
            let derived = derived_sources
                .get(&expected.key())
                .filter(|candidate| candidate.as_ref() == &expected)
                .ok_or(Invalid("matching repitch stream is unavailable"))?;
            let (_, _, view_start, view_end) = edit.projected_domain(tempo_map)?;
            return Clip::streamed_region(
                Arc::clone(derived),
                clip.start(),
                clip.duration(),
                view_start,
                view_end - view_start,
                false,
            )
            .map(|prepared| Some(prepared.with_gain(clip.gain())));
        }
        if let PreparedAudioSourceRef::StreamedWithPitch(raw, derived_sources) = source
            && let Ok(root) = streamed_granular_root(raw, edit, tempo_map, &self.shutdown)
        {
            if let Some(fade) = fade {
                fade.admit(clip.duration(), false)?;
            }
            let expected = root.metadata();
            let derived = derived_sources
                .get(&expected.key())
                .filter(|candidate| candidate.as_ref() == expected)
                .ok_or(Invalid("matching granular stream is unavailable"))?;
            let (_, _, view_start, view_end) = edit.projected_domain(tempo_map)?;
            return Clip::streamed_region(
                Arc::clone(derived),
                clip.start(),
                clip.duration(),
                view_start,
                view_end - view_start,
                false,
            )
            .map(|prepared| Some(prepared.with_gain(clip.gain())));
        }
        if let PreparedAudioSourceRef::StreamedWithPitch(raw, pitched) = source
            && edit.is_plain_pitch_source(clip)
            && clip.source_length() == asset.playback_frames()
        {
            if let Some(fade) = fade {
                fade.admit(clip.duration(), false)?;
            }
            let expected =
                raw.with_plain_pitch(edit.domain.pitch_cents, edit.domain.warp_resampler)?;
            let derived = pitched
                .get(&expected.key())
                .filter(|candidate| candidate.as_ref() == &expected)
                .ok_or(Invalid("matching pitched stream is unavailable"))?;
            return Clip::streamed_region_with_fade(
                Arc::clone(derived),
                clip.start(),
                clip.duration(),
                0,
                clip.duration(),
                false,
                match fade {
                    Some(OuterPlaybackFade::Frame(fade)) => fade,
                    _ => edit.domain.fade,
                },
            )
            .map(|prepared| Some(prepared.with_gain(clip.gain())));
        }
        let source = match source {
            PreparedAudioSourceRef::StreamedWithPitch(raw, _) => {
                PreparedAudioSourceRef::Streamed(raw)
            }
            source => source,
        };
        if edit.content_view.is_some()
            && let PreparedAudioSourceRef::Streamed(stream) = source
            && let Some((offset, length)) = edit.plain_reversed_source(clip)
        {
            if let Some(fade) = fade {
                fade.admit(clip.duration(), false)?;
            }
            return Clip::streamed_region_reversed(
                Arc::clone(stream),
                clip.start(),
                clip.duration(),
                offset,
                length,
                false,
            )
            .and_then(finish);
        }
        if edit.content_view.is_none()
            && edit.placement.is_none()
            && !edit_requires_resident_source(clip, edit)
            && (matches!(source, PreparedAudioSourceRef::Streamed(_))
                || (matches!(source, PreparedAudioSourceRef::Resident(_))
                    && !previews_event_source_peaks(edit)))
        {
            let direct_fade = match direct_frame_fade(clip, edit) {
                Some(DirectFrameFade::Silent) => return Ok(None),
                Some(DirectFrameFade::Legacy(legacy)) => Some(OuterPlaybackFade::Frame(legacy)),
                Some(DirectFrameFade::OuterOrNeutral) => fade,
                None => return Err(Invalid("clip fade requires resident audio")),
            };
            if let Some(fade) = direct_fade {
                fade.admit(clip.duration(), is_resident)?;
            }
            let event_gain = match uniform_events(clip, edit) {
                Some(UniformEvents::Silent) => return Ok(None),
                Some(UniformEvents::Gain(gain)) => gain.linear(),
                None => 1.0,
            };
            let combined_gain = clip.gain().linear() * event_gain;
            let (_, _, view_start, _) = edit.projected_domain(tempo_map)?;
            let domain = &edit.domain;
            if !domain.looping && view_start >= domain.source_length {
                return Ok(None);
            }
            let (offset, length, phase) = if domain.looping {
                (
                    domain.source_offset,
                    domain.source_length,
                    ((u128::from(domain.source_phase) + u128::from(view_start))
                        % u128::from(domain.source_length)) as u64,
                )
            } else {
                (
                    domain
                        .source_offset
                        .checked_add(view_start)
                        .ok_or(Invalid("audio crop source overflow"))?,
                    domain.source_length - view_start,
                    0,
                )
            };
            let mut compiled = match source {
                PreparedAudioSourceRef::Streamed(stream) => Clip::streamed_region(
                    Arc::clone(stream),
                    clip.start(),
                    clip.duration(),
                    offset,
                    length,
                    domain.looping,
                )?
                .with_source_phase(phase)?,
                PreparedAudioSourceRef::Resident(audio) => {
                    let local_offset = offset
                        .checked_sub(window_offset)
                        .ok_or(Invalid("grouped audio source window does not cover clip"))?;
                    let req_len = if domain.looping {
                        length
                    } else {
                        length.min(clip.duration())
                    };
                    if req_len == 0 {
                        return Ok(None);
                    }
                    if local_offset
                        .checked_add(req_len)
                        .is_none_or(|end| end > audio.frames().len() as u64)
                    {
                        return Err(Invalid("grouped audio source window does not cover clip"));
                    }
                    Clip::region(
                        audio.clone(),
                        clip.start(),
                        clip.duration(),
                        local_offset,
                        req_len,
                        domain.looping,
                    )?
                    .with_source_phase(phase)?
                }
                PreparedAudioSourceRef::StreamedWithPitch(_, _) => {
                    return Err(Invalid("streamed source unavailable"));
                }
            };
            if let Some(fades) = crate::clip::EventFades::new(clip) {
                compiled.metadata.get_or_insert_default().event_fades = Some(fades);
            }
            return self
                .finish_outer_fade(compiled.with_linear_gain(combined_gain)?, direct_fade)
                .map(Some);
        }
        // A non-grouped file-backed clip that needs resident transform preparation
        // can compile against a caller-scoped bounded playback-rate window.
        if matches!(source, PreparedAudioSourceRef::Streamed(_))
            && let Some(window) = self.resolve_clip_source_window(clip, tempo_map, asset)?
        {
            return self.compile_captured_clip_at_tempo_with_window(
                super::view::ViewCompileTarget {
                    tempo_map,
                    clip,
                    edit,
                    asset,
                },
                PreparedAudioSourceRef::Resident(window.audio()),
                fade,
                window.offset(),
            );
        }
        if let Some(fade) = fade {
            fade.admit(clip.duration(), is_resident)?;
        }
        if edit.content_view.is_some() {
            return self
                .compile_content_with_window(
                    super::view::ViewCompileTarget {
                        tempo_map,
                        clip,
                        edit,
                        asset,
                    },
                    source,
                    window_offset,
                )
                .map(Some);
        }
        if edit.placement.is_some() {
            return self
                .compile_view_with_window(
                    super::view::ViewCompileTarget {
                        tempo_map,
                        clip,
                        edit,
                        asset,
                    },
                    source,
                    window_offset,
                )
                .map(Some);
        }
        let (_, _, view_start, view_end) = edit.projected_domain(tempo_map)?;
        let PreparedAudioSourceRef::Resident(source) = source else {
            return Err(Invalid(
                "audio events, pitch, warp, source-envelope and fade preparation currently require resident audio; streamed source changes were not committed",
            ));
        };
        let audio =
            self.prepare_audio_at_tempo_with_window(tempo_map, edit, asset, source, window_offset)?;
        Clip::region(
            audio,
            clip.start(),
            clip.duration(),
            view_start,
            view_end - view_start,
            false,
        )
        .and_then(finish)
    }
}
