//! Audio clip splitting, crossfade-overlap preservation, and retained source fragments.
use crate::{Clip, ClipFade, ClipId, Invalid};

pub(crate) fn split_clip_at(
    original: &Clip,
    frame: u64,
    right_id: ClipId,
) -> Result<(Clip, Clip), Invalid> {
    if original.edit.is_some() {
        return Err(Invalid(
            "musical audio split requires the project tempo map",
        ));
    }
    let end = original
        .start
        .checked_add(original.duration)
        .ok_or(Invalid("timeline end overflow"))?;
    if frame <= original.start || frame >= end {
        return Err(Invalid("split cursor must be inside the clip"));
    }
    let left_length = frame - original.start;
    if !original.looping && left_length >= original.source_length {
        return Err(Invalid("split cursor is beyond the one-shot source"));
    }
    let (right_source_offset, right_source_length, right_phase) = if original.looping {
        (
            original.source_offset,
            original.source_length,
            ((u128::from(original.source_phase) + u128::from(left_length))
                % u128::from(original.source_length)) as u64,
        )
    } else {
        (
            original
                .source_offset
                .checked_add(left_length)
                .ok_or(Invalid("source offset overflow"))?,
            original
                .source_length
                .checked_sub(left_length)
                .ok_or(Invalid("source length underflow"))?,
            0,
        )
    };
    let right_duration = end - frame;
    let (left_fade, right_fade) = original
        .fade
        .split_at_corners(original.duration, left_length)?;
    let mut left = original.clone();
    left.duration = left_length;
    left.fade = left_fade;
    if !left.looping {
        left.source_length = left_length;
        left.source_phase = 0;
    }
    let right = Clip {
        id: right_id,
        start: frame,
        duration: right_duration,
        source_offset: right_source_offset,
        source_length: right_source_length,
        source_phase: right_phase,
        edit: None,
        fade: right_fade,
        ..original.clone()
    };
    Ok((left, right))
}

fn apply_split_audio_edit_fades(
    original: &Clip,
    left: Clip,
    right: Clip,
    tempo: &crate::TempoMap,
) -> Result<(Clip, Clip), Invalid> {
    let original_fade = original.retained_fade();
    let preserve_outer = original.audio_edit().is_some_and(|edit| {
        edit.domain.fade_clock == crate::AudioClipFadeClock::Outer || !original_fade.is_neutral()
    });
    if !preserve_outer {
        return Ok((left, right));
    }
    let visible_fade = original.visible_corner_fade(tempo)?;
    let (left_fade, right_fade) =
        visible_fade.split_at_corners(original.duration, left.duration)?;
    let left = left.with_authored_outer_fade(tempo, left_fade)?;
    let right = right.with_authored_outer_fade(tempo, right_fade)?;
    Ok((left, right))
}

pub(super) fn preserve_crossfade_overlaps_on_split(
    original: &Clip,
    left: &mut Clip,
    right: &mut Clip,
    track_clips: &[Clip],
    original_index: usize,
    tempo: &crate::TempoMap,
) -> Result<(), Invalid> {
    let original_fade = original.retained_fade();
    let left_end = left
        .start
        .checked_add(left.duration)
        .ok_or(Invalid("timeline end overflow"))?;
    let right_end = right
        .start
        .checked_add(right.duration)
        .ok_or(Invalid("timeline end overflow"))?;

    if original_fade.fade_out() > 0 {
        let mut needed_out = 0u64;
        for (index, other) in track_clips.iter().enumerate() {
            if index == original_index {
                continue;
            }
            let other_end = other.start.saturating_add(other.duration);
            if other.start < left_end && left.start < other_end {
                let overlap_start = other.start.max(left.start);
                needed_out = needed_out.max(left_end - overlap_start);
            }
        }
        let current = left.retained_fade();
        if needed_out > current.fade_out() {
            let fade_out = needed_out.min(left.duration);
            let fade_in = current.fade_in().min(left.duration - fade_out);
            let next = ClipFade::new(left.duration, 0, fade_in, fade_out)?
                .with_shape(0, 0, current.in_curve(), original_fade.out_curve())?
                .with_curve_positions(current.in_position(), original_fade.out_position())?
                .with_endpoint_floors(current.in_floor(), original_fade.out_floor())?
                .with_curve_laws([current.curve_laws()[0], original_fade.curve_laws()[1]]);
            if left.audio_edit().is_some() {
                *left = left.with_authored_outer_fade(tempo, next)?;
            } else {
                left.fade = next;
            }
        }
    }

    if original_fade.fade_in() > 0 {
        let mut needed_in = 0u64;
        for (index, other) in track_clips.iter().enumerate() {
            if index == original_index {
                continue;
            }
            let other_end = other.start.saturating_add(other.duration);
            if other.start < right_end && right.start < other_end {
                let overlap_end = other_end.min(right_end);
                needed_in = needed_in.max(overlap_end - right.start);
            }
        }
        let current = right.retained_fade();
        if needed_in > current.fade_in() {
            let fade_in = needed_in.min(right.duration);
            let fade_out = current.fade_out().min(right.duration - fade_in);
            let next = ClipFade::new(right.duration, 0, fade_in, fade_out)?
                .with_shape(0, 0, original_fade.in_curve(), current.out_curve())?
                .with_curve_positions(original_fade.in_position(), current.out_position())?
                .with_endpoint_floors(original_fade.in_floor(), current.out_floor())?
                .with_curve_laws([original_fade.curve_laws()[0], current.curve_laws()[1]]);
            if right.audio_edit().is_some() {
                *right = right.with_authored_outer_fade(tempo, next)?;
            } else {
                right.fade = next;
            }
        }
    }

    Ok(())
}

pub(crate) fn split_clip_at_tempo(
    original: &Clip,
    frame: u64,
    right_id: ClipId,
    tempo: &crate::TempoMap,
) -> Result<(Clip, Clip), Invalid> {
    let Some(edit) = &original.edit else {
        if cuts_silent_tail(original, frame) {
            // A raw source offset cannot advance past the audible interval, so
            // crop a captured retained domain, as `retained_audio_fragment` does.
            let mut captured = original.clone();
            captured.edit = Some(crate::AudioClipEdit::capture(original).into());
            return split_clip_at_tempo(&captured, frame, right_id, tempo);
        }
        return split_clip_at(original, frame, right_id);
    };
    let end = original
        .start
        .checked_add(original.duration)
        .ok_or(Invalid("audio split end overflow"))?;
    if frame <= original.start || frame >= end {
        return Err(Invalid("split cursor must be inside the clip"));
    }
    if edit.content_view.is_some() || edit.placement.is_some() {
        let left = crate::audio_edit::trim_view(original, crate::TrimEdge::Right, frame, tempo)?;
        let mut right =
            crate::audio_edit::trim_view(original, crate::TrimEdge::Left, frame, tempo)?;
        right.id = right_id;
        return apply_split_audio_edit_fades(original, left, right, tempo);
    }
    let cut = edit.crop_at_frame(original, frame, tempo)?;
    if cut <= edit.view_start || cut >= edit.view_end {
        return Err(Invalid("split has no positive musical crop"));
    }
    let reference_start = edit
        .reference_start_raw()
        .map(|_| edit.reference_beat_at_destination(original, frame, tempo))
        .transpose()?;
    let mut left = original.clone();
    let mut right = original.clone();
    left.audio_edit_mut()
        .ok_or(Invalid("audio domain missing"))?
        .view_end = cut;
    let view = right
        .audio_edit_mut()
        .ok_or(Invalid("audio domain missing"))?;
    view.view_start = cut;
    view.set_reference_start_raw(reference_start)?;
    right.id = right_id;
    right.start = frame;
    if edit.processing_projection.is_some() {
        left.audio_edit_mut()
            .ok_or(Invalid("audio domain missing"))?
            .retain_frame_bounds(original.start, frame, tempo)?;
        right
            .audio_edit_mut()
            .ok_or(Invalid("audio domain missing"))?
            .retain_frame_bounds(frame, end, tempo)?;
    }
    crate::audio_edit::project_clip(&mut left, tempo)?;
    crate::audio_edit::project_clip(&mut right, tempo)?;
    apply_split_audio_edit_fades(original, left, right, tempo)
}

/// Whether `frame` falls inside a raw one-shot's silent tail, past its source.
fn cuts_silent_tail(clip: &Clip, frame: u64) -> bool {
    clip.edit.is_none()
        && !clip.looping
        && frame
            .checked_sub(clip.start)
            .is_some_and(|offset| offset >= clip.source_length && offset < clip.duration)
}

/// Retain the processed source within one interval for arrangement section edits.
/// Preserves the original fade clock and position across section boundaries.
pub(crate) fn retained_audio_fragment(
    victim: &Clip,
    start: u64,
    end: u64,
    id: ClipId,
    tempo: &crate::TempoMap,
) -> Result<Clip, Invalid> {
    let original_end = validate_fragment_interval(victim, start, end)?;
    if victim.audio_edit().is_some_and(|edit| {
        edit.domain.fade_clock == crate::AudioClipFadeClock::Outer || !edit.domain.fade.is_neutral()
    }) {
        let mut fragment = crate::audio_edit::retained_source_interval(victim, start, end, tempo)?;
        fragment.id = id;
        return Ok(fragment);
    }
    split_audio_fragment_bounds(victim, start, end, original_end, id, tempo)
}

/// Crop an audio clip to `[start, end)` through the typed split law for
/// arrangement time-range deletes and clip overwrites: surviving outer ramps
/// stay anchored to the fragment's corners and newly cut edges start neutral.
pub(crate) fn split_audio_fragment(
    victim: &Clip,
    start: u64,
    end: u64,
    id: ClipId,
    tempo: &crate::TempoMap,
) -> Result<Clip, Invalid> {
    let original_end = validate_fragment_interval(victim, start, end)?;
    split_audio_fragment_bounds(victim, start, end, original_end, id, tempo)
}

fn validate_fragment_interval(victim: &Clip, start: u64, end: u64) -> Result<u64, Invalid> {
    let original_end = victim
        .start
        .checked_add(victim.duration)
        .ok_or(Invalid("timeline end overflow"))?;
    if start < victim.start || start >= end || end > original_end {
        return Err(Invalid(
            "retained audio interval is outside its source clip",
        ));
    }
    Ok(original_end)
}

fn split_audio_fragment_bounds(
    victim: &Clip,
    start: u64,
    end: u64,
    original_end: u64,
    id: ClipId,
    tempo: &crate::TempoMap,
) -> Result<Clip, Invalid> {
    // A raw one-shot can outlive its audible source. Its silent suffix cannot
    // be represented by advancing a raw source offset past that interval; crop
    // the existing retained domain instead, preserving silence and root fades.
    let captured;
    let victim =
        if victim.edit.is_none() && !victim.looping && victim.duration > victim.source_length {
            captured = {
                let mut clip = victim.clone();
                clip.edit = Some(crate::AudioClipEdit::capture(victim).into());
                clip
            };
            &captured
        } else {
            victim
        };
    let mut retained = if start > victim.start {
        split_clip_at_tempo(victim, start, id, tempo)?.1
    } else {
        victim.clone()
    };
    if end < original_end {
        retained = split_clip_at_tempo(&retained, end, id, tempo)?.0;
    }
    retained.id = id;
    Ok(retained)
}
