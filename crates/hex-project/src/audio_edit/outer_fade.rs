//! Instance envelope in the unwrapped, forward destination clock. Admission
//! verifies the same projection consumed by prepared playback.
use super::{
    AudioClipDomain, AudioClipFadeClock, AudioDomainClock, AudioFadeProjection,
    AudioViewProjection, audio_projection_beat, audio_projection_frame,
};
use crate::{Clip, ClipFade, Invalid, TempoMap};
mod crop;
pub(crate) use crop::retain_outer_fade_crop_context;
pub(super) use crop::retain_source_offset;

/// Clip-context outer fade projection. Source repetition, slip and reflection
/// never restart or reverse this envelope. Gain samples use project frames;
/// knot/inverse queries also accept the exclusive clip-end boundary.
/// The borrowed placement and authoring maps retain live/frozen musical laws.
pub struct ProjectedOuterAudioFade<'a> {
    view: AudioViewProjection<'a>,
    fade: ClipFade,
    fade_start: u64,
    displacement: i128,
    author: Option<Author<'a>>,
}

#[derive(Clone, Copy)]
enum Author<'a> {
    Stored(&'a AudioFadeProjection),
    Placement,
}

impl Clip {
    /// Reauthor an instance fade at the resized clip's edges. Capturing a
    /// plain clip for event, pitch or timing edits can leave its full-length
    /// fade in the root clock. Move that envelope outside the repeat before
    /// it can wrap with the source. Keep partial root fades in their clock.
    pub(crate) fn with_resized_instance_fade(
        self,
        original: &Clip,
        tempo: &TempoMap,
    ) -> Result<Self, Invalid> {
        let fade = original.retained_fade();
        if self.audio_edit().is_none()
            || fade.is_neutral()
            || (self.start(), self.duration()) == (original.start(), original.duration())
        {
            return Ok(self);
        }
        if let Some(edit) = original.audio_edit()
            && edit.domain.fade_clock == AudioClipFadeClock::LegacyRoot
        {
            let covers_clip = fade.offset() == 0
                && fade.span() == original.duration()
                && edit.domain.fade_start == edit.view_start;
            let extending_repeat = self.repeats()
                && self.duration() > original.duration()
                && (self.start() == original.start()
                    || self.start().checked_add(self.duration())
                        == original.start().checked_add(original.duration()));
            // Reveal the tail behind a pitched one-shot without leaving the
            // old fade-out mid-sample. A silent left prefix must keep the
            // original fade at the same song time.
            let revealing_tail = self.start() == original.start()
                && self.duration() > original.duration()
                && edit.domain.pitch_cents < 0
                && !edit.domain.warp_enabled
                && edit.domain.events.is_none()
                && self.audio_edit().is_some_and(|next| {
                    next.placement
                        .is_some_and(|p| p.mode == super::AudioViewMode::Once)
                });
            if !covers_clip || !(extending_repeat || revealing_tail) {
                return Ok(self);
            }
        }
        let fade = fade.reanchor_to_corners(self.duration())?;
        self.with_authored_outer_fade(tempo, fade)
    }

    /// Corner-anchored local fade reflecting only the ramps visible inside this
    /// clip's `[start, start + duration)` window. Hidden ramps from retained
    /// section or split domains are omitted rather than re-materialized at corners.
    pub fn visible_corner_fade(&self, tempo: &TempoMap) -> Result<ClipFade, Invalid> {
        let fade = self.retained_fade();
        if fade.is_neutral() {
            return ClipFade::neutral(self.duration);
        }
        if let Some(outer) = self.projected_outer_fade(tempo)? {
            let end = self
                .start
                .checked_add(self.duration)
                .ok_or(Invalid("timeline end overflow"))?;
            let Some(vis_end) = outer.domain_position_at_frame(end)? else {
                return ClipFade::neutral(self.duration);
            };
            // A silent prefix precedes the envelope's own clock.
            let Some(vis_start) = outer.domain_position_at_frame(self.start)? else {
                return fade.fit_visible_domain_to_corners(self.duration, fade.offset(), vis_end);
            };
            return fade.fit_projected_domain_to_corners(
                self.duration,
                (vis_start, vis_end),
                |position| {
                    let frame = outer.frame_at_domain_position(position)?;
                    Ok(frame.map(|frame| frame.saturating_sub(self.start)))
                },
            );
        }
        if let Some(edit) = self.audio_edit() {
            // Reversing a finite source changes the read direction, but its
            // fade still runs forward over the destination crop. Only reuse
            // that crop when it matches the directed view's base clock.
            let aligned = edit.content_view.is_none_or(|view| {
                view.base_placement.is_none()
                    && view.base_start_delta
                        == i128::from(view.base_view_start) - i128::from(edit.view_start)
                    && edit.view_end <= view.base_view_end
            });
            if edit.placement.is_none() && aligned {
                let (_, _, view_start, view_end) = edit.projected_domain(tempo)?;
                let projected = edit.projected_fade(tempo)?;
                let Some(vis_end) = projected.domain_position_at_frame(view_end)? else {
                    return ClipFade::neutral(self.duration);
                };
                let vis_start = projected
                    .domain_position_at_frame(view_start)?
                    .unwrap_or(fade.offset());
                return fade.fit_visible_domain_to_corners(self.duration, vis_start, vis_end);
            }
            return fade.reanchor_to_corners(self.duration);
        }
        fade.fit_segment_to_corners(self.duration)
    }

    /// Project an explicitly Outer instance fade.
    /// Legacy roots and ordinary clips return None; their existing fade paths
    /// remain unchanged. Callers must separately admit/prepare supported state.
    pub fn projected_outer_fade<'a>(
        &'a self,
        tempo: &'a TempoMap,
    ) -> Result<Option<ProjectedOuterAudioFade<'a>>, Invalid> {
        let Some(edit) = self
            .audio_edit()
            .filter(|edit| edit.domain.fade_clock == AudioClipFadeClock::Outer)
        else {
            return Ok(None);
        };
        let domain = &edit.domain;
        if matches!(domain.clock, AudioDomainClock::Frames(_))
            && domain.fade.offset() != 0
            && domain.fade_start != 0
        {
            return Err(Invalid("outer frame fade context must be normalized"));
        }
        let author = domain.fade_projection.as_ref();
        if matches!(domain.clock, AudioDomainClock::Beats(_)) != author.is_some()
            || author.is_some_and(|author| author.tempo.sample_rate() != tempo.sample_rate())
        {
            return Err(Invalid(
                "outer fade authoring clock differs from its placement",
            ));
        }
        if let Some(author) = author {
            audio_projection_frame(&author.tempo, author.origin_beat_raw)?;
        }
        Ok(Some(ProjectedOuterAudioFade {
            view: AudioViewProjection::new(self, tempo)?,
            fade: domain.fade,
            fade_start: domain.fade_start,
            displacement: if author.is_some() {
                domain.outer_fade_displacement()?
            } else {
                0
            },
            author: author.map(Author::Stored),
        }))
    }

    /// Project a held/pending explicit fade edit as its prospective Outer law.
    /// The payload has the same local-frame span/offset requirements as
    /// SetClipFadeEnvelope. It adopts Outer even on a Legacy root, without
    /// changing the clip, cloning a tempo map or granting canonical admission.
    /// An already prospective clip should use projected_outer_fade instead.
    pub fn projected_outer_fade_preview<'a>(
        &'a self,
        tempo: &'a TempoMap,
        fade: ClipFade,
    ) -> Result<ProjectedOuterAudioFade<'a>, Invalid> {
        if fade.span() != self.duration() || fade.offset() != 0 {
            return Err(Invalid("clip fade envelope must match clip duration"));
        }
        fade.validate_segment(self.duration())?;
        let author = self
            .audio_edit()
            .filter(|edit| matches!(edit.domain.clock, AudioDomainClock::Beats(_)))
            .map(|_| Author::Placement);
        Ok(ProjectedOuterAudioFade {
            view: AudioViewProjection::new(self, tempo)?,
            fade,
            fade_start: 0,
            displacement: 0,
            author,
        })
    }

    /// Capture an explicit fade gesture in the same clock as its held preview.
    /// A plain clip uses its ordinary frame envelope. A retained edit owns a
    /// new instance fade with zero age and a captured destination authoring
    /// map for musical placements. This constructs a candidate clip; project
    /// admission, source preparation and save compatibility are separate.
    pub fn with_authored_outer_fade(
        &self,
        tempo: &TempoMap,
        fade: ClipFade,
    ) -> Result<Self, Invalid> {
        let preview = self.projected_outer_fade_preview(tempo, fade)?;
        let author = preview
            .author_clock()
            .map(|(tempo, origin_beat_raw)| AudioFadeProjection {
                tempo: tempo.clone(),
                origin_beat_raw,
                local_start_raw: 0,
            });
        let mut clip = self.clone();
        if let Some(edit) = clip.audio_edit_mut() {
            let domain = std::sync::Arc::make_mut(&mut edit.domain);
            domain.fade = fade;
            domain.fade_clock = AudioClipFadeClock::Outer;
            domain.fade_start = 0;
            domain.fade_projection = author;
            // Clips that first retained their root through an event edit may
            // still carry the legacy plain envelope in their top-level cache.
            clip.fade = ClipFade::neutral(clip.duration)?;
        } else {
            clip.fade = fade;
        }
        Ok(clip)
    }
}

pub(super) fn validate_context(
    clip: &Clip,
    edit: &super::AudioClipEdit,
    tempo: &TempoMap,
) -> Result<(), Invalid> {
    if !clip.fade.is_neutral() || clip.audio_edit() != Some(edit) {
        return Err(Invalid(
            "outer fade differs from its clip's processing state",
        ));
    }
    let projection = clip
        .projected_outer_fade(tempo)?
        .ok_or(Invalid("outer fade projection missing"))?;
    if matches!(edit.domain.clock, AudioDomainClock::Frames(_)) {
        projection.frame_playback_envelope()?;
    } else {
        if !projection.is_neutral()
            && clip.duration() > crate::MAX_AUDIO_DOMAIN_FRAMES
            && !projection.has_repeat_clock()
        {
            return Err(Invalid(
                "musical outer fade exceeds bounded preparation frames",
            ));
        }
        let (_, end) = projection.view.outer_frame_bounds();
        projection.domain_position_at_frame(end)?;
    }
    Ok(())
}

impl AudioClipDomain {
    /// Signed raw-beat displacement of an Outer musical envelope. The author
    /// origin and shape offset stay immutable: consumed ticks use local_start,
    /// prefix ticks use fade_start, and at most one may be nonzero.
    pub fn outer_fade_displacement(&self) -> Result<i128, Invalid> {
        if self.fade_clock != AudioClipFadeClock::Outer
            || !matches!(self.clock, AudioDomainClock::Beats(_))
        {
            return Err(Invalid(
                "outer fade displacement requires a musical outer clock",
            ));
        }
        let author = self
            .fade_projection
            .as_ref()
            .ok_or(Invalid("musical outer fade authoring clock is missing"))?;
        if author.local_start_raw != 0 && self.fade_start != 0 {
            return Err(Invalid("outer fade displacement must be normalized"));
        }
        Ok(i128::from(author.local_start_raw) - i128::from(self.fade_start))
    }

    /// Shift the unwrapped destination context without changing the captured
    /// author origin, tempo or shape. This metadata helper grants no admission.
    /// Overflow refuses before either half of the normalized pair changes.
    pub fn shift_outer_fade_displacement(&mut self, elapsed_raw: i128) -> Result<(), Invalid> {
        let next = self
            .outer_fade_displacement()?
            .checked_add(elapsed_raw)
            .ok_or(Invalid("outer fade displacement overflow"))?;
        let distance = u64::try_from(next.unsigned_abs())
            .map_err(|_| Invalid("outer fade displacement exceeds clock range"))?;
        let author = self
            .fade_projection
            .as_mut()
            .ok_or(Invalid("musical outer fade authoring clock is missing"))?;
        author.local_start_raw = if next >= 0 { distance } else { 0 };
        self.fade_start = if next < 0 { distance } else { 0 };
        Ok(())
    }
}

impl ProjectedOuterAudioFade<'_> {
    /// Whether this instance envelope contributes unity throughout the clip.
    pub fn is_neutral(&self) -> bool {
        self.fade.is_neutral()
    }

    /// Scheduled repeats keep the envelope in forward destination time.
    pub fn has_repeat_clock(&self) -> bool {
        self.author.is_some()
            && (self.view.needs_indexed_repeat()
                || (self.view.clip().repeats()
                    && self.view.clip().audio_edit().is_some_and(|edit| {
                        edit.placement.is_some() && edit.content_view.is_none()
                    })))
    }

    /// A repeat resized in its current musical clock has one frame of fade
    /// age per destination frame. The inverse and forward tempo projections
    /// cancel, independently of the source cycle's fractional frame period.
    /// Keep displaced, retimed and directed envelopes on the projected path.
    pub fn repeat_playback_envelope(&self) -> Option<ClipFade> {
        let (tempo, origin) = self.author_clock()?;
        let clip = self.view.clip();
        (self.has_repeat_clock()
            && self.displacement == 0
            && origin == self.view.placement_reference()
            && tempo == self.view.placement_tempo()
            && self.fade.validate_segment(clip.duration()).is_ok())
        .then_some(self.fade)
    }

    /// Project a finite Frame envelope into the playback scalar fade slot.
    /// Positive prefix shifts both ramps. Padding after the authored end
    /// preserves its silent tail, and the retained offset stays unwrapped.
    /// Musical placement requires a separate prepared representation.
    pub fn frame_playback_envelope(&self) -> Result<ClipFade, Invalid> {
        if self.author.is_some() {
            return Err(Invalid(
                "musical outer fade requires musical playback preparation",
            ));
        }
        let (start, end) = self.view.outer_frame_bounds();
        let duration = end - start;
        let fade = self.fade;
        if fade.is_neutral() {
            return ClipFade::neutral(duration);
        }
        let prefix = self.fade_start;
        if prefix >= duration {
            return ClipFade::new(duration, 0, 0, 1)?.with_shape(0, duration - 1, 0, 0);
        }
        let shifted_span = fade
            .span()
            .checked_add(prefix)
            .ok_or(Invalid("outer frame fade prefix exceeds its playback span"))?;
        let required_span = fade
            .offset()
            .checked_add(duration)
            .ok_or(Invalid("outer frame fade playback span overflow"))?;
        let span = shifted_span.max(required_span);
        let out_end = shifted_span - fade.out_end_offset();
        ClipFade::new(span, fade.offset(), fade.fade_in(), fade.fade_out())?
            .with_shape(
                fade.in_start() + prefix,
                span - out_end,
                fade.in_curve(),
                fade.out_curve(),
            )?
            .with_curve_positions(fade.in_position(), fade.out_position())?
            .with_endpoint_floors(fade.in_floor(), fade.out_floor())
            .map(|placed| placed.with_curve_laws(fade.curve_laws()))
    }

    fn author_clock(&self) -> Option<(&TempoMap, i128)> {
        self.author.map(|author| match author {
            Author::Stored(author) => (&author.tempo, author.origin_beat_raw),
            Author::Placement => (self.view.placement_tempo(), self.view.placement_reference()),
        })
    }
    fn elapsed_at_frame(&self, frame: u64) -> Result<u64, Invalid> {
        let (start, end) = self.view.outer_frame_bounds();
        if !(start..=end).contains(&frame) {
            return Err(Invalid("fade boundary is outside the outer clip"));
        }
        self.view.elapsed_at_frame(frame)
    }

    fn age_at_frame(&self, frame: u64) -> Result<Option<u64>, Invalid> {
        let elapsed = self.elapsed_at_frame(frame)?;
        if let Some((tempo, origin)) = self.author_clock() {
            let raw_age = self
                .displacement
                .checked_add(i128::from(elapsed))
                .ok_or(Invalid("outer fade elapsed coordinate overflow"))?;
            if raw_age < 0 {
                return Ok(None);
            }
            let start = audio_projection_frame(tempo, origin)?;
            let at = audio_projection_frame(
                tempo,
                origin
                    .checked_add(raw_age)
                    .ok_or(Invalid("outer fade authoring coordinate overflow"))?,
            )?;
            Ok(Some(
                u64::try_from(at - start).map_err(|_| Invalid("outer fade age exceeds frames"))?,
            ))
        } else {
            Ok(elapsed.checked_sub(self.fade_start))
        }
    }

    /// Gain at one project-frame sample inside the half-open clip bounds.
    pub fn gain_at(&self, frame: u64) -> Result<f32, Invalid> {
        let (start, end) = self.view.outer_frame_bounds();
        if frame < start || frame >= end {
            return Err(Invalid("fade sample is outside the outer clip"));
        }
        if self.fade.is_neutral() {
            return Ok(1.0);
        }
        Ok(self
            .age_at_frame(frame)?
            .map_or(0.0, |age| self.fade.gain_at(age)))
    }

    /// Authored fade-domain coordinate, including the full retained offset.
    /// Before-envelope context returns None. No repeat modulo is applied.
    pub fn domain_position_at_frame(&self, frame: u64) -> Result<Option<u64>, Invalid> {
        self.age_at_frame(frame)?
            .map(|age| {
                self.fade
                    .offset()
                    .checked_add(age)
                    .ok_or(Invalid("outer fade domain position overflow"))
            })
            .transpose()
    }

    /// Project a shape-domain boundary to the forward destination, if visible.
    /// Hidden knots return None; this does not clamp them onto an outer edge.
    pub fn frame_at_domain_position(&self, position: u64) -> Result<Option<u64>, Invalid> {
        if position > self.fade.span() {
            return Err(Invalid("fade boundary exceeds its authored span"));
        }
        let Some(age) = position.checked_sub(self.fade.offset()) else {
            return Ok(None);
        };
        let elapsed = if let Some((tempo, origin)) = self.author_clock() {
            // Zero author age is an identity even at a sub-frame signed origin.
            // Crop displacement is removed only after that original reference.
            let raw_age = if age == 0 {
                0
            } else {
                let first = audio_projection_frame(tempo, origin)?;
                let at = first
                    .checked_add(i128::from(age))
                    .ok_or(Invalid("outer fade authoring frame overflow"))?;
                audio_projection_beat(tempo, at)? - origin
            };
            let elapsed = raw_age
                .checked_sub(self.displacement)
                .ok_or(Invalid("outer fade inverse coordinate overflow"))?;
            let Ok(elapsed) = u64::try_from(elapsed) else {
                return Ok(None);
            };
            elapsed
        } else {
            self.fade_start
                .checked_add(age)
                .ok_or(Invalid("outer fade boundary overflow"))?
        };
        let (start, end) = self.view.outer_frame_bounds();
        if elapsed > self.view.elapsed_at_frame(end)? {
            return Ok(None);
        }
        let frame = self.view.frame_at_elapsed(elapsed)?;
        Ok((start..=end).contains(&frame).then_some(frame))
    }

    /// At most eight authored curve knots in project-frame coordinates.
    pub fn breakpoints(&self) -> Result<[Option<u64>; 8], Invalid> {
        let mut points = [None; 8];
        for (out, position) in points.iter_mut().zip(self.fade.breakpoints()) {
            if let Some(position) = position {
                *out = self.frame_at_domain_position(position)?;
            }
        }
        Ok(points)
    }
}

#[cfg(test)]
mod tests;
