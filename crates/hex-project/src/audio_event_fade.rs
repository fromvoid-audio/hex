//! Event-owned fade geometry in its retained source root's clock. Splitting,
//! carving, cropping, or trimming an event anchors each resulting event's fade
//! strictly to its own corners (`source_start`, `span`, `in_start == 0`,
//! `out_end_offset == 0`) while keeping uncut outer ramps intact and newly cut
//! edges neutral. Moving a whole placement keeps its source envelope intact.
//! Absence is exact unity, without an implicit ramp.
use crate::{ClipFade, Invalid};

/// A typed source-clock envelope. `shape` uses root-clock distances (frames or
/// Q32.32 beats), never an assumed sample rate. Consumers must project it to
/// sample frames before evaluating gain. Storage retains all shape coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioEventFade {
    source_start: u64,
    shape: ClipFade,
}
impl AudioEventFade {
    pub fn new(source_start: u64, shape: ClipFade) -> Result<Self, Invalid> {
        if shape.offset() != 0 || source_start.checked_add(shape.span()).is_none() {
            return Err(Invalid("audio event fade domain is invalid"));
        }
        Ok(Self {
            source_start,
            shape,
        })
    }
    pub fn source_start(self) -> u64 {
        self.source_start
    }
    /// Geometry only; lengths have the enclosing audio root's explicit units.
    pub fn shape(self) -> ClipFade {
        self.shape
    }

    /// Straighten one ramp without changing the source window.
    #[must_use]
    pub fn straighten_ramp(self, out: bool) -> Self {
        Self {
            shape: self.shape.straighten_ramp(out),
            ..self
        }
    }
    pub fn validate(self, root_length: u64, source_start: u64, length: u64) -> Result<(), Invalid> {
        let end = self.source_start.checked_add(self.shape.span());
        let source_end = source_start.checked_add(length);
        if self.shape.offset() != 0
            || length == 0
            || source_start < self.source_start
            || end.is_none_or(|end| end > root_length || source_end.is_none_or(|s| s > end))
        {
            return Err(Invalid("audio event fade does not cover its source window"));
        }
        Ok(())
    }
    pub fn reanchor(self, source_start: u64, length: u64) -> Result<Self, Invalid> {
        Self::new(source_start, self.shape.reanchor(length)?)
    }
    fn non_neutral(source_start: u64, shape: ClipFade) -> Result<Option<Self>, Invalid> {
        (!shape.is_neutral())
            .then(|| Self::new(source_start, shape))
            .transpose()
    }
    /// Fit this fade's active segment over `[source_start, source_start + length)`
    /// strictly to that event's own corners (`in_start == 0`, `out_end_offset == 0`).
    /// Returns `None` when the fitted fade is neutral.
    pub fn fit_to_corners(self, source_start: u64, length: u64) -> Result<Option<Self>, Invalid> {
        let offset = source_start
            .checked_sub(self.source_start)
            .ok_or(Invalid("audio event fade does not cover its source window"))?;
        let shape = self
            .shape
            .with_offset(offset, length)?
            .fit_segment_to_corners(length)?;
        Self::non_neutral(source_start, shape)
    }
    /// Reanchor an event fade strictly to `[source_start, source_start + length)`
    /// corners (`in_start == 0`, `out_end_offset == 0`), clamping ramp lengths.
    /// Returns `None` when the resulting fade is neutral.
    pub fn reanchor_to_corners(
        self,
        source_start: u64,
        length: u64,
    ) -> Result<Option<Self>, Invalid> {
        Self::non_neutral(source_start, self.shape.reanchor_to_corners(length)?)
    }
    /// A lower handle moves the event edge under a fixed ramp. An edge
    /// without a ramp stays neutral even when the source window grows.
    pub(crate) fn trim_lower_handles(
        self,
        source_start: u64,
        length: u64,
    ) -> Result<Option<Self>, Invalid> {
        let end = source_start
            .checked_add(length)
            .ok_or(Invalid("audio event trim overflow"))?;
        let shape = self.shape;
        let in_end = self.source_start + shape.fade_in();
        let out_start = self.source_start + shape.span() - shape.fade_out();
        let fade_in = if shape.fade_in() == 0 {
            0
        } else {
            in_end.saturating_sub(source_start).min(length)
        };
        let fade_out = if shape.fade_out() == 0 {
            0
        } else {
            end.saturating_sub(out_start).min(length)
        };
        let next = ClipFade::new(length, 0, fade_in, fade_out)?
            .with_shape(0, 0, shape.in_curve(), shape.out_curve())?
            .with_curve_positions(shape.in_position(), shape.out_position())?
            .with_endpoint_floors(shape.in_floor(), shape.out_floor())?
            .with_curve_laws(shape.curve_laws());
        Self::non_neutral(source_start, next)
    }
    /// Split an event fade at `cut` inside `[source_start, source_start + length)`,
    /// producing left (`cut`) and right (`length - cut`) corner-anchored fades.
    /// Each half preserves its uncut outer ramp (clamped if the cut falls inside
    /// it), and each freshly created cut edge starts neutral (`None` when neutral).
    pub fn split_at_corners(
        self,
        source_start: u64,
        length: u64,
        cut: u64,
    ) -> Result<(Option<Self>, Option<Self>), Invalid> {
        let offset = source_start
            .checked_sub(self.source_start)
            .ok_or(Invalid("audio event fade does not cover its source window"))?;
        let right_source_start = source_start
            .checked_add(cut)
            .ok_or(Invalid("audio event split source overflow"))?;
        let (left, right) = self
            .shape
            .with_offset(offset, length)?
            .split_at_corners(length, cut)?;
        Ok((
            Self::non_neutral(source_start, left)?,
            Self::non_neutral(right_source_start, right)?,
        ))
    }
    /// Project complete source knots together, preserving bends and horizontal
    /// positions. Used for frame/beat authoring conversions and control-side
    /// compilation to sample frames. A collapsed/reversed domain refuses.
    pub fn reproject(
        self,
        mut position: impl FnMut(u64) -> Result<u64, Invalid>,
    ) -> Result<Self, Invalid> {
        let point = |relative: u64| {
            self.source_start
                .checked_add(relative)
                .ok_or(Invalid("audio event fade position overflow"))
        };
        let start = position(self.source_start)?;
        let end = position(point(self.shape.span())?)?;
        let in_start = position(point(self.shape.in_start())?)?;
        let in_end = position(point(self.shape.in_start() + self.shape.fade_in())?)?;
        let out_end = position(point(self.shape.span() - self.shape.out_end_offset())?)?;
        let out_start = position(point(
            self.shape.span() - self.shape.out_end_offset() - self.shape.fade_out(),
        )?)?;
        let difference = |a: u64, b: u64| {
            a.checked_sub(b)
                .ok_or(Invalid("audio event fade projection is reversed"))
        };
        Self::new(
            start,
            ClipFade::new(
                difference(end, start)?,
                0,
                difference(in_end, in_start)?,
                difference(out_end, out_start)?,
            )?
            .with_shape(
                difference(in_start, start)?,
                difference(end, out_end)?,
                self.shape.in_curve(),
                self.shape.out_curve(),
            )?
            .with_curve_positions(self.shape.in_position(), self.shape.out_position())?
            .with_endpoint_floors(self.shape.in_floor(), self.shape.out_floor())?
            .with_curve_laws(self.shape.curve_laws()),
        )
    }
}

#[cfg(test)]
#[path = "audio_event_fade_tests.rs"]
mod tests;
