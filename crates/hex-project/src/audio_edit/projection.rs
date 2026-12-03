//! Read-only audio fade and beat/frame projection math.
use super::*;

impl AudioClipEdit {
    /// Absolute frame zero of a fade clock that advances one tick for every
    /// output frame. An unslipped finite read can end in silence.
    pub(crate) fn linear_frame_fade_base(&self, start: u64) -> Option<i128> {
        if !matches!(self.domain.clock, AudioDomainClock::Frames(_)) {
            return None;
        }
        if self.domain.fade_clock == crate::AudioClipFadeClock::Outer {
            return Some(i128::from(start));
        }
        if self.content_view.is_some()
            || self
                .placement
                .is_some_and(|p| p.mode != AudioViewMode::Once || p.cycle_phase != 0)
        {
            return None;
        }
        Some(i128::from(start) - i128::from(self.view_start))
    }
}

/// Read-only output/root-frame fade projection shared by preparation and views.
/// Construction and sampling allocate nothing; source gain is deliberately separate.
pub struct ProjectedAudioFade<'a> {
    pub(super) edit: &'a AudioClipEdit,
    pub(super) tempo: &'a TempoMap,
    pub(super) first: i128,
    pub(super) origin: i128,
    pub(super) length: u64,
}
impl ProjectedAudioFade<'_> {
    /// Finite curve knots in the same root-output clock, with explicit rounding.
    pub fn breakpoints(&self) -> Result<[Option<u64>; 8], Invalid> {
        let mut result = [None; 8];
        for (index, position) in self.edit.domain.fade.breakpoints().into_iter().enumerate() {
            if let Some(position) = position {
                result[index] = self.frame_at_domain_position(position)?;
            }
        }
        Ok(result)
    }
    /// Project an authored fade-domain knot into the prepared root output clock.
    pub fn frame_at_domain_position(&self, position: u64) -> Result<Option<u64>, Invalid> {
        let domain = &self.edit.domain;
        let Some(age) = position.checked_sub(domain.fade.offset()) else {
            return Ok(None);
        };
        let root = if let Some(projection) = &domain.fade_projection {
            let first = audio_projection_frame(&projection.tempo, projection.origin_beat_raw)?;
            let beat = audio_projection_beat(&projection.tempo, first + i128::from(age))?;
            let local = i128::from(projection.local_start_raw) + beat - projection.origin_beat_raw;
            u64::try_from(audio_projection_frame(self.tempo, self.origin + local)? - self.first)
                .ok()
        } else {
            domain.fade_start.checked_add(age)
        };
        Ok(root.filter(|frame| *frame < self.length))
    }

    /// Inverse authoring coordinate for a root-output frame boundary. The
    /// exclusive root end is accepted; negative retained context returns None.
    /// This retains the existing fade reference clock so editing one ramp does
    /// not re-quantize or reanchor the opposite authored ramp.
    pub fn domain_position_at_frame(&self, frame: u64) -> Result<Option<u64>, Invalid> {
        if frame > self.length {
            return Err(Invalid("fade boundary is outside the prepared root"));
        }
        let domain = &self.edit.domain;
        let age = if let Some(projection) = &domain.fade_projection {
            let beat =
                audio_projection_beat(self.tempo, self.first + i128::from(frame))? - self.origin;
            let delta = beat - i128::from(projection.local_start_raw);
            let start = audio_projection_frame(&projection.tempo, projection.origin_beat_raw)?;
            audio_projection_frame(&projection.tempo, projection.origin_beat_raw + delta)? - start
        } else {
            i128::from(frame) - i128::from(domain.fade_start)
        };
        Ok(u64::try_from(i128::from(domain.fade.offset()) + age).ok())
    }

    pub fn gain_at(&self, root_output_frame: u64) -> Result<f32, Invalid> {
        if root_output_frame >= self.length {
            return Err(Invalid("fade sample is outside the prepared root"));
        }
        let domain = &self.edit.domain;
        if domain.fade.is_neutral() {
            return Ok(1.0);
        }
        let age = if let Some(projection) = &domain.fade_projection {
            let beat =
                audio_projection_beat(self.tempo, self.first + i128::from(root_output_frame))?
                    - self.origin;
            let delta = beat - i128::from(projection.local_start_raw);
            if delta < 0 {
                None
            } else {
                let start = audio_projection_frame(&projection.tempo, projection.origin_beat_raw)?;
                let at =
                    audio_projection_frame(&projection.tempo, projection.origin_beat_raw + delta)?;
                u64::try_from(at - start).ok()
            }
        } else {
            root_output_frame.checked_sub(domain.fade_start)
        };
        Ok(age.map_or(0.0, |age| domain.fade.gain_at(age)))
    }
}

/// Fractional signed project frames (32 fraction bits) for control-prepared
/// read maps. Negative technical context uses tempo at zero, like the rounded
/// projection; no frame rounding is performed here.
pub fn audio_projection_frame_q32(tempo: &TempoMap, beat_raw: i128) -> Result<i128, Invalid> {
    if beat_raw >= 0 {
        return i128::try_from(
            tempo.beat_to_frame_q32(BeatTime::from_raw(
                u64::try_from(beat_raw)
                    .map_err(|_| Invalid("audio fractional projection exceeds beat range"))?,
            ))?,
        )
        .map_err(|_| Invalid("audio fractional frame projection overflow"));
    }
    if beat_raw < -2 * i128::from(u64::MAX) {
        return Err(Invalid(
            "audio fractional projection precedes bounded context",
        ));
    }
    beat_raw
        .checked_mul(i128::from(tempo.sample_rate()))
        .and_then(|n| n.checked_mul(60_000_000))
        .map(|n| n / i128::from(tempo.tempo_at(BeatTime::ZERO).micro_bpm()))
        .ok_or(Invalid("audio fractional frame projection overflow"))
}

/// Signed nearest-frame conversion; exact half ties move later, including -0.5.
/// Negative projection uses tempo-at-zero for bounded, non-transport context,
/// including the virtual clip-editor grid. It does not enable playback before zero.
pub fn audio_projection_frame(tempo: &TempoMap, beat_raw: i128) -> Result<i128, Invalid> {
    if beat_raw >= 0 {
        return tempo
            .beat_to_frame(BeatTime::from_raw(
                u64::try_from(beat_raw)
                    .map_err(|_| Invalid("audio projection exceeds beat range"))?,
            ))
            .map(i128::from);
    }
    // A legal Once cursor and selected root offset are each u64. Their
    // technical signed origin can therefore precede zero by up to two ranges.
    if beat_raw < -2 * i128::from(u64::MAX) {
        return Err(Invalid("audio projection precedes bounded beat range"));
    }
    let numerator = beat_raw
        .checked_mul(i128::from(tempo.sample_rate()) * 60_000_000)
        .ok_or(Invalid("audio projection overflow"))?;
    signed_round(
        numerator,
        u128::from(tempo.tempo_at(BeatTime::ZERO).micro_bpm()) << 32,
    )
}
pub fn audio_projection_beat(tempo: &TempoMap, frame: i128) -> Result<i128, Invalid> {
    if frame >= 0 {
        return tempo
            .frame_to_beat(
                u64::try_from(frame)
                    .map_err(|_| Invalid("audio projection exceeds frame range"))?,
            )
            .map(|beat| i128::from(beat.raw()));
    }
    let numerator = frame
        .checked_mul(i128::from(tempo.tempo_at(BeatTime::ZERO).micro_bpm()) << 32)
        .ok_or(Invalid("inverse audio projection overflow"))?;
    signed_round(numerator, u128::from(tempo.sample_rate()) * 60_000_000)
}
fn signed_round(numerator: i128, denominator: u128) -> Result<i128, Invalid> {
    if denominator == 0 {
        return Err(Invalid("audio projection denominator must be positive"));
    }
    let magnitude = numerator.unsigned_abs();
    let quotient = magnitude / denominator;
    let remainder = magnitude % denominator;
    let advance = if numerator < 0 {
        remainder > denominator - remainder
    } else {
        remainder >= denominator - remainder
    };
    let rounded = quotient
        .checked_add(u128::from(advance))
        .ok_or(Invalid("audio projection rounding overflow"))?;
    let rounded =
        i128::try_from(rounded).map_err(|_| Invalid("audio projection result overflow"))?;
    Ok(if numerator < 0 { -rounded } else { rounded })
}
