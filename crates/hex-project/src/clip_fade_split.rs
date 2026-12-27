//! Arrangement cuts that keep every clip fade anchored to each part's corners.
//!
//! Splitting any audio clip (one-shot, looped, warped, stretched, musical, or
//! outer-fade) produces left and right parts whose fades are anchored strictly
//! to each part's own boundaries (`offset == 0`, `span == part.duration()`,
//! `in_start == 0`, `out_end_offset == 0`). A cut outside the ramps preserves
//! each uncut outer ramp and starts the new edges neutral. A cut inside a ramp
//! crops it: both parts keep following the original curve, with raised bottom
//! handles at the level the curve had at the cut.
use crate::{Clip, ClipId, Invalid, TempoMap, edit::split_clip_at_tempo};

pub(crate) fn split(
    original: &Clip,
    frame: u64,
    right_id: ClipId,
    tempo: &TempoMap,
) -> Result<(Clip, Clip), Invalid> {
    split_clip_at_tempo(original, frame, right_id, tempo)
}

pub(crate) fn milliseconds_to_frames(milliseconds: u16, rate: u32) -> Result<u64, Invalid> {
    if !(1..=100).contains(&milliseconds) {
        return Err(Invalid("default fade length must be 1 to 100 ms"));
    }
    Ok((u64::from(milliseconds) * u64::from(rate) + 500)
        .div_euclid(1_000)
        .max(1))
}

/// Fit both cut edges together so a short middle fragment shares its length.
pub(crate) fn fade_cut_edges(
    mut clip: Clip,
    incoming: bool,
    outgoing: bool,
    frames: u64,
    tempo: &TempoMap,
) -> Result<Clip, Invalid> {
    let length = if incoming && outgoing {
        frames.min(clip.duration() / 2)
    } else {
        frames
    };
    if incoming {
        clip = fade_cut_edge(&clip, true, length, tempo)?;
    }
    if outgoing {
        clip = fade_cut_edge(&clip, false, length, tempo)?;
    }
    Ok(clip)
}

/// Supply only the newly cut edge. Preserve any fade already needed by an
/// overlapping neighbour and leave the uncut edge's shape and endpoint alone.
pub(crate) fn fade_cut_edge(
    clip: &Clip,
    incoming: bool,
    frames: u64,
    tempo: &TempoMap,
) -> Result<Clip, Invalid> {
    let shape = clip.visible_corner_fade(tempo)?;
    let next = with_cut_fade(shape, incoming, frames)?;
    if next == shape {
        return Ok(clip.clone());
    }
    clip.with_authored_outer_fade(tempo, next)
}

/// Apply one corner ramp in the shape's own clock, preserving the opposite ramp.
/// A fade already on this edge stays, including one the cut cropped: its curve
/// is what the edge should sound like. A cropped sliver shorter than the
/// requested fade is still close to full level and cannot protect the cut, so
/// the requested fade replaces it.
pub(crate) fn with_cut_fade(
    shape: crate::ClipFade,
    incoming: bool,
    requested: u64,
) -> Result<crate::ClipFade, Invalid> {
    let (existing, floor, opposite) = if incoming {
        (shape.fade_in(), shape.in_floor(), shape.fade_out())
    } else {
        (shape.fade_out(), shape.out_floor(), shape.fade_in())
    };
    let length = requested.min(shape.span().saturating_sub(opposite));
    let cropped_sliver = floor >= 500 && existing > 1 && existing < length;
    if length == 0 || (existing > 0 || floor > 0) && !cropped_sliver {
        return Ok(shape);
    }
    // Only the replacement edge gets fresh, centered S-curve controls.
    let mut laws = shape.curve_laws();
    laws[usize::from(!incoming)] = crate::ClipFade::DEFAULT_S_CURVE;
    let shape = shape.straighten_ramp(!incoming);
    let shape = if cropped_sliver {
        shape.with_endpoint_floors(
            if incoming { 0 } else { shape.in_floor() },
            if incoming { shape.out_floor() } else { 0 },
        )?
    } else {
        shape
    };
    let (fade_in, fade_out) = if incoming {
        (length, opposite)
    } else {
        (opposite, length)
    };
    Ok(crate::ClipFade::new(shape.span(), 0, fade_in, fade_out)?
        .with_shape(0, 0, shape.in_curve(), shape.out_curve())?
        .with_curve_positions(shape.in_position(), shape.out_position())?
        .with_endpoint_floors(shape.in_floor(), shape.out_floor())?
        .with_curve_laws(laws))
}

pub(crate) fn fade_unfaded(
    project: &mut crate::Project,
    ids: &[ClipId],
    milliseconds: u16,
) -> Result<crate::Created, Invalid> {
    if ids.len() > crate::MAX_CLIPS {
        return Err(Invalid("fade selection exceeds the clip limit"));
    }
    let frames = milliseconds_to_frames(milliseconds, project.sample_rate())?;
    let mut prepared = Vec::new();
    for &id in ids {
        let clip = project
            .clip(id)
            .ok_or(Invalid("audio clip no longer exists"))?;
        if !clip.retained_fade().is_neutral() {
            continue;
        }
        let length = frames.min(clip.duration() / 2);
        if length == 0 {
            continue;
        }
        let fade = crate::ClipFade::new(clip.duration(), 0, length, length)?
            .with_curve_laws([crate::ClipFade::DEFAULT_S_CURVE; 2]);
        let clip = clip.with_authored_outer_fade(project.tempo_map(), fade)?;
        crate::audio_edit::validate_clip(project, &clip)?;
        prepared.push(clip);
    }
    for clip in prepared {
        let id = clip.id();
        *project.clip_mut(id)? = clip;
    }
    Ok(crate::Created::None)
}

#[cfg(test)]
#[path = "clip_fade_split_tests.rs"]
mod tests;
