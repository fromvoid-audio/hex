//! One canonical Arrangement-timeline absolute gain lane per track.
use crate::{BeatTime, Created, Invalid, Project, TrackId};

pub const MAX_GAIN_POINTS_PER_TRACK: usize = 1_024;
pub const MAX_GAIN_POINTS: usize = 65_536;
pub const AUTOMATION_EDIT_UNSUPPORTED: &str = "time transforms require automation support";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GainInterpolation {
    Step,
    Linear,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GainPoint {
    /// Explicit left limit at a splice; None uses this point's ordinary gain.
    pub incoming_gain: Option<f32>,
    pub beat: BeatTime,
    pub gain: f32,
    pub outgoing: GainInterpolation,
}

pub fn validate_gain_envelope(points: &[GainPoint]) -> Result<(), Invalid> {
    if points.len() > MAX_GAIN_POINTS_PER_TRACK {
        return Err(Invalid("track gain envelope point limit reached"));
    }
    for (index, point) in points.iter().enumerate() {
        if !point.gain.is_finite()
            || !(0.0..=2.0).contains(&point.gain)
            || point
                .incoming_gain
                .is_some_and(|gain| !gain.is_finite() || !(0.0..=2.0).contains(&gain))
        {
            return Err(Invalid("automation gain must be finite and within 0..2"));
        }
        if index > 0 && points[index - 1].beat >= point.beat {
            return Err(Invalid("gain envelope beats must strictly increase"));
        }
    }
    Ok(())
}
impl Project {
    pub fn has_gain_automation(&self) -> bool {
        self.tracks()
            .iter()
            .any(|track| !track.gain_envelope().is_empty() || !track.gain_lane().spans().is_empty())
    }
    pub fn has_gain_touch_metadata(&self) -> bool {
        self.tracks()
            .iter()
            .any(|track| track.gain_lane.recording_epoch != 0 || !track.gain_lane.spans.is_empty())
    }
    pub(crate) fn refuse_automation_transform(&self, tracks: &[TrackId]) -> Result<(), Invalid> {
        for &id in tracks {
            let track = self.track(id).ok_or(Invalid("track no longer exists"))?;
            if !track.gain_envelope().is_empty()
                || !track.gain_lane.spans.is_empty()
                || track.has_mixer_automation()
                || track
                    .devices()
                    .iter()
                    .chain(track.instrument())
                    .any(|device| !device.automation().is_empty())
                || track
                    .source_id()
                    .and_then(|id| self.native_source(id))
                    .is_some_and(|source| {
                        source
                            .devices()
                            .any(|device| !device.automation().is_empty())
                    })
            {
                return Err(Invalid(AUTOMATION_EDIT_UNSUPPORTED));
            }
        }
        Ok(())
    }
    pub(crate) fn available_gain_units(&self, track: TrackId) -> Result<usize, Invalid> {
        let other = self
            .tracks()
            .iter()
            .filter(|owner| owner.id() != track)
            .try_fold(0_usize, |count, owner| {
                count
                    .checked_add(owner.gain_lane.units()?)
                    .ok_or(Invalid("gain lane count overflow"))
            })?;
        MAX_GAIN_POINTS
            .checked_sub(other)
            .ok_or(Invalid("project gain lane limit reached"))
    }

    fn editable_gain_base(&self, track: TrackId) -> Result<&[GainPoint], Invalid> {
        let owner = self.track(track).ok_or(Invalid("track no longer exists"))?;
        if !owner.gain_lane.spans.is_empty() {
            return Err(Invalid(crate::GAIN_TOUCH_UNSUPPORTED));
        }
        Ok(&owner.gain_lane.base)
    }

    pub(crate) fn replace_gain_envelope(
        &mut self,
        track: TrackId,
        points: Vec<GainPoint>,
    ) -> Result<Created, Invalid> {
        self.editable_gain_base(track)?;
        validate_gain_envelope(&points)?;
        if points.len() > self.available_gain_units(track)? {
            return Err(Invalid("project gain envelope point limit reached"));
        }
        self.track_mut(track)?.gain_lane.base = points;
        Ok(Created::None)
    }
    pub(crate) fn upsert_gain_point(
        &mut self,
        track: TrackId,
        point: GainPoint,
    ) -> Result<Created, Invalid> {
        let points = self.editable_gain_base(track)?;
        validate_gain_envelope(std::slice::from_ref(&point))?;
        match points.binary_search_by_key(&point.beat, |point| point.beat) {
            Ok(index) => self.track_mut(track)?.gain_lane.base[index] = point,
            Err(index) => {
                if points.len() >= MAX_GAIN_POINTS_PER_TRACK {
                    return Err(Invalid("track gain envelope point limit reached"));
                }
                if points.len() >= self.available_gain_units(track)? {
                    return Err(Invalid("project gain envelope point limit reached"));
                }
                let points = &mut self.track_mut(track)?.gain_lane.base;
                points
                    .try_reserve(1)
                    .map_err(|_| Invalid("could not reserve gain point"))?;
                points.insert(index, point);
            }
        }
        Ok(Created::None)
    }
    pub(crate) fn move_gain_point(
        &mut self,
        track: TrackId,
        from: BeatTime,
        to: BeatTime,
    ) -> Result<Created, Invalid> {
        let points = self.editable_gain_base(track)?;
        let index = points
            .binary_search_by_key(&from, |point| point.beat)
            .map_err(|_| Invalid("gain point no longer exists"))?;
        let destination = match points.binary_search_by_key(&to, |point| point.beat) {
            Ok(other) if other == index => return Ok(Created::None),
            Ok(_) => return Err(Invalid("gain point destination is occupied")),
            Err(index) => index,
        };
        // The insertion index includes the original point. Rotate only the
        // crossed anchors, keeping interpolation and both gains together.
        let points = &mut self.track_mut(track)?.gain_lane.base;
        points[index].beat = to;
        if destination > index {
            points[index..destination].rotate_left(1);
        } else {
            points[destination..=index].rotate_right(1);
        }
        Ok(Created::None)
    }
    pub(crate) fn remove_gain_point(
        &mut self,
        track: TrackId,
        beat: BeatTime,
    ) -> Result<Created, Invalid> {
        let points = self.editable_gain_base(track)?;
        let index = points
            .binary_search_by_key(&beat, |point| point.beat)
            .map_err(|_| Invalid("gain point no longer exists"))?;
        self.track_mut(track)?.gain_lane.base.remove(index);
        Ok(Created::None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(beat: u64, gain: f32) -> GainPoint {
        GainPoint {
            incoming_gain: None,
            beat: BeatTime::from_quarters(beat).unwrap(),
            gain,
            outgoing: GainInterpolation::Linear,
        }
    }

    #[test]
    fn point_edits_reuse_storage_and_move_both_sides_of_a_step() {
        let mut project = Project::new(48000).unwrap();
        let Created::Track(id) = project
            .apply(crate::Command::AddTrack {
                name: "gain".into(),
            })
            .unwrap()
        else {
            panic!("expected a track")
        };
        let mut moving = pt(2, 0.7);
        moving.incoming_gain = Some(1.0);
        moving.outgoing = GainInterpolation::Step;
        project
            .replace_gain_envelope(id, vec![pt(1, 0.1), moving, pt(3, 0.3), pt(4, 0.4)])
            .unwrap();
        let storage = project.editable_gain_base(id).unwrap().as_ptr();
        for (to, index) in [(5, 3), (0, 0), (2, 1)] {
            let beat = BeatTime::from_quarters(to).unwrap();
            project.move_gain_point(id, moving.beat, beat).unwrap();
            moving.beat = beat;
            let points = project.editable_gain_base(id).unwrap();
            validate_gain_envelope(points).unwrap();
            assert_eq!(points[index], moving);
            assert_eq!(points.as_ptr(), storage);
        }
        project.upsert_gain_point(id, pt(3, 0.8)).unwrap();
        project.remove_gain_point(id, moving.beat).unwrap();
        let points = project.editable_gain_base(id).unwrap();
        assert_eq!(points, &[pt(1, 0.1), pt(3, 0.8), pt(4, 0.4)]);
        assert_eq!(points.as_ptr(), storage);
    }

    #[test]
    fn validate_gain_envelope_enforces_order_and_finite_range() {
        assert!(validate_gain_envelope(&[pt(0, 1.0), pt(4, 0.5)]).is_ok());
        assert!(validate_gain_envelope(&[pt(4, 1.0), pt(4, 0.5)]).is_err());
        assert!(validate_gain_envelope(&[pt(4, 1.0), pt(2, 0.5)]).is_err());
        assert!(validate_gain_envelope(&[pt(0, -0.1)]).is_err());
        assert!(validate_gain_envelope(&[pt(0, 2.5)]).is_err());
        assert!(validate_gain_envelope(&[pt(0, f32::NAN)]).is_err());
    }
}
