//! Outer-fade validation, uniform-event detection, and direct-clip helpers.

use super::*;

pub(crate) fn checked_frame_outer_fade(
    clip: &hex_project::Clip,
    tempo: &hex_project::TempoMap,
) -> Result<Option<hex_project::ClipFade>, Invalid> {
    let Some(projected) = clip.projected_outer_fade(tempo)? else {
        return Ok(None);
    };
    if projected.is_neutral()
        && clip.audio_edit().is_some_and(|edit| {
            matches!(edit.domain.clock, hex_project::AudioDomainClock::Beats(_))
        })
    {
        return Ok(None);
    }
    Ok(Some(projected.frame_playback_envelope()?))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum UniformEvents {
    Silent,
    Gain(hex_project::ClipGain),
}

/// Event sequence that either silences the whole domain or applies one uniform
/// gain across the original source span (no trims,
/// grouped sources, warp forks, or separate musical source clock). Long
/// direct reads apply their event envelopes separately in the renderer.
pub(super) fn uniform_events(
    clip: &hex_project::Clip,
    edit: &AudioClipEdit,
) -> Option<UniformEvents> {
    let events = edit.domain.events.as_deref()?;
    if edit.domain.musical_event_source.is_some() || !events.sources.is_empty() {
        return None;
    }
    let mut active = events.events.iter().filter(|event| event.active);
    let Some(first) = active.next() else {
        return Some(UniformEvents::Silent);
    };
    if active.next().is_some() || first.fade.is_some() {
        return edit.direct_frame_event_gain(clip).map(UniformEvents::Gain);
    }
    (first.start == 0
        && first.end == edit.domain.clock.length()
        && first.source_start == 0
        && first.source == 0)
        .then_some(UniformEvents::Gain(first.gain))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DirectFrameFade {
    OuterOrNeutral,
    Silent,
    Legacy(hex_project::ClipFade),
}

/// Frame-clock fades that compile directly onto the playback `Clip::with_fade`
/// slot without materializing derived PCM. Musical fades (`Beats`) and
/// unrepresentable legacy prefix+offset combinations stay on the resident path.
pub(super) fn direct_frame_fade(
    clip: &hex_project::Clip,
    edit: &AudioClipEdit,
) -> Option<DirectFrameFade> {
    let domain = &edit.domain;
    if domain.fade.is_neutral() || edit.plain_reversed_source(clip).is_some() {
        return Some(DirectFrameFade::OuterOrNeutral);
    }
    if edit.content_view.is_some()
        || edit.placement.is_some()
        || !matches!(domain.clock, hex_project::AudioDomainClock::Frames(_))
    {
        return None;
    }
    match domain.fade_clock {
        hex_project::AudioClipFadeClock::Outer => Some(DirectFrameFade::OuterOrNeutral),
        hex_project::AudioClipFadeClock::LegacyRoot => {
            if domain.fade_projection.is_some()
                || edit.view_end.checked_sub(edit.view_start) != Some(clip.duration())
            {
                return None;
            }
            legacy_root_frame_fade(
                domain.fade,
                domain.fade_start,
                edit.view_start,
                clip.duration(),
            )
        }
    }
}

pub(super) fn legacy_root_frame_fade(
    fade: hex_project::ClipFade,
    fade_start: u64,
    view_start: u64,
    duration: u64,
) -> Option<DirectFrameFade> {
    if duration == 0 {
        return None;
    }
    if view_start >= fade_start {
        let consumed = view_start - fade_start;
        let Some(new_offset) = fade.offset().checked_add(consumed) else {
            return Some(DirectFrameFade::Silent);
        };
        let out_end = fade.span().checked_sub(fade.out_end_offset())?;
        if new_offset >= out_end {
            return Some(DirectFrameFade::Silent);
        }
        let required_span = new_offset.checked_add(duration)?;
        let span = fade.span().max(required_span);
        let placed = hex_project::ClipFade::new(span, new_offset, fade.fade_in(), fade.fade_out())
            .ok()?
            .with_shape(
                fade.in_start(),
                span - out_end,
                fade.in_curve(),
                fade.out_curve(),
            )
            .ok()?
            .with_curve_positions(fade.in_position(), fade.out_position())
            .ok()?
            .with_endpoint_floors(fade.in_floor(), fade.out_floor())
            .ok()?
            .with_curve_laws(fade.curve_laws());
        Some(DirectFrameFade::Legacy(placed))
    } else {
        if fade.offset() != 0 {
            return None;
        }
        let prefix = fade_start - view_start;
        if prefix >= duration {
            return Some(DirectFrameFade::Silent);
        }
        let shifted_span = fade.span().checked_add(prefix)?;
        let span = shifted_span.max(duration);
        let out_end = shifted_span.checked_sub(fade.out_end_offset())?;
        let placed = hex_project::ClipFade::new(span, 0, fade.fade_in(), fade.fade_out())
            .ok()?
            .with_shape(
                fade.in_start().checked_add(prefix)?,
                span - out_end,
                fade.in_curve(),
                fade.out_curve(),
            )
            .ok()?
            .with_curve_positions(fade.in_position(), fade.out_position())
            .ok()?
            .with_endpoint_floors(fade.in_floor(), fade.out_floor())
            .ok()?
            .with_curve_laws(fade.curve_laws());
        Some(DirectFrameFade::Legacy(placed))
    }
}

pub(in super::super) fn edit_requires_resident_source(
    clip: &hex_project::Clip,
    edit: &AudioClipEdit,
) -> bool {
    if edit.is_direct_frame_view() {
        return false;
    }
    (edit.content_view.is_some() && edit.plain_reversed_source(clip).is_none())
        || edit.placement.is_some()
        || (edit.domain.events.is_some() && uniform_events(clip, edit).is_none())
        || edit.domain.pitch_cents != 0
        || edit.domain.warp_enabled
        || !edit.domain.source_gain.is_empty()
        // Native raw slots apply frame-clock Outer fades, representable
        // frame-clock LegacyRoot fades, and verified plain reversal directly
        // without resident PCM. Musical fades and other retained raw edits
        // require resident preparation. Pitched sources match separately.
        || direct_frame_fade(clip, edit).is_none()
}

/// A root's processing origin only enters its render through tempo points
/// relative to it, `tempo_at`, and differences `frame(origin + x) - frame(origin)`
/// / `beat(frame(origin) + f) - origin`. Under one constant tempo, a non-negative
/// origin on an exact Q32 frame boundary makes every such term independent of
/// the origin, so all translation-free origins prepare identical PCM. Copies of a
/// musical clip on the beat grid of a constant-tempo song can then share a root.
pub(crate) fn translation_free_origin(
    tempo: &hex_project::TempoMap,
    origin: i128,
) -> Result<bool, Invalid> {
    let ([point], Ok(raw)) = (tempo.points(), u64::try_from(origin)) else {
        return Ok(false);
    };
    if point.beat() != hex_project::BeatTime::ZERO {
        return Ok(false);
    }
    let frame_q32 = tempo.beat_to_frame_q32(hex_project::BeatTime::from_raw(raw))?;
    Ok(frame_q32 & ((1_u128 << 32) - 1) == 0)
}

/// A neutral fade never reads its projection, which records the clip's absolute
/// onset. Translated copies otherwise share every rendered domain input.
pub(in super::super) fn same_translated_domain(a: &AudioClipDomain, b: &AudioClipDomain) -> bool {
    a.content == b.content
        && a.source_phase == b.source_phase
        && a.looping == b.looping
        && a.fade == b.fade
        && a.fade_clock == b.fade_clock
        && a.fade_start == b.fade_start
        && (a.fade_projection == b.fade_projection || a.fade.is_neutral())
}

pub(super) fn direct_clip(
    clip: &hex_project::Clip,
    window_offset: u64,
    source: PreparedAudioSourceRef<'_>,
) -> Result<Clip, Invalid> {
    let compiled = match source {
        PreparedAudioSourceRef::Resident(audio) => Clip::region_with_fade(
            audio.clone(),
            clip.start(),
            clip.duration(),
            clip.source_offset()
                .checked_sub(window_offset)
                .ok_or(Invalid("audio window starts after clip source"))?,
            clip.source_length(),
            clip.looping(),
            clip.fade(),
        )?,
        PreparedAudioSourceRef::Streamed(source)
        | PreparedAudioSourceRef::StreamedWithPitch(source, _) => Clip::streamed_region_with_fade(
            Arc::clone(source),
            clip.start(),
            clip.duration(),
            clip.source_offset(),
            clip.source_length(),
            clip.looping(),
            clip.fade(),
        )?,
    };
    compiled
        .with_gain(clip.gain())
        .with_source_phase(clip.source_phase())
}
pub(in super::super) fn warp_error(error: hex_warp::Error) -> Invalid {
    Invalid(match error {
        hex_warp::Error::Invalid(message) => message,
        hex_warp::Error::Allocation => "audio transform allocation failed",
        hex_warp::Error::Cancelled => "audio preparation cancelled",
        hex_warp::Error::WorkLimit => "audio preparation exceeds bounded analysis work",
        hex_warp::Error::ScratchLimit => "audio preparation exceeds the 32 mib scratch limit",
    })
}

/// Conservative metadata envelope for one sequential uncached native transform.
/// Bounded growable map boundaries, two maps, attack/gain points, group bindings
/// and identities, tempo/projection copies and fixed wrappers are independent of
/// PCM and of the warp library's separate scratch ceiling.
pub fn native_metadata_workspace_bytes() -> Option<usize> {
    use std::mem::size_of;
    let maps = hex_warp::MAX_MAP_SEGMENTS.checked_mul(
        4usize
            .checked_mul(size_of::<(u64, bool)>())?
            .checked_add(2usize.checked_mul(size_of::<(u64, u64)>())?)?
            .checked_add(2usize.checked_mul(size_of::<hex_warp::MapSegment>())?)?,
    )?;
    let points = hex_project::MAX_AUDIO_POINTS
        .checked_mul(4usize.checked_mul(size_of::<hex_warp::GainPoint>() + size_of::<u64>())?)?;
    let sources = hex_project::MAX_AUDIO_EVENTS
        .checked_mul(size_of::<GroupSource<'static>>() + size_of::<(Audio, u64, u32, u32)>())?;
    maps.checked_add(points)?
        .checked_add(sources)?
        .checked_add(hex_project::MAX_TEMPO_POINTS.checked_mul(128)?)?
        .checked_add(64 * 1024)
}
