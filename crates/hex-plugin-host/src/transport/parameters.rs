//! Copied VST3 parameter points in the existing PCM carrier. IDs are the
//! provider's raw stable ParamIDs, including zero, rather than Hex's native
//! device IDs. Metadata/flags and actual SDK admission remain the host's job.
use super::Fault;

/// Plain input, feedback and stopped flush capacity. Authored requests
/// use the independent request budget, never extra space in replies.
pub const MAX_PARAMETER_POINTS: usize = 128;
pub use hex_lattice_contract::MAX_FOREIGN_PARAMETER_POINTS as MAX_AUTHORED_POINTS;

pub use hex_lattice_contract::ForeignParameterPoint as ParameterPoint;

pub(super) fn valid_id(id: u32) -> bool {
    // The upper half of the SDK ParamID range is reserved for the host.
    id <= i32::MAX as u32
}
fn valid_value(point: ParameterPoint) -> bool {
    valid_id(point.id) && point.normalized.is_finite() && (0.0..=1.0).contains(&point.normalized)
}
pub(super) fn valid(point: ParameterPoint, frames: usize) -> bool {
    usize::from(point.frame) < frames && valid_value(point)
}

/// Globally ordered offsets preserve each parameter queue's ordering. The
/// last value for an equal ID/offset replaces its earlier value, without
/// consuming another slot or changing equal-offset parameter order. The sorted
/// prefix makes the last offset's group the only possible replacement site.
/// Overflow and malformed/out-of-order input refuse before changing this payload.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Parameters {
    values: [ParameterPoint; MAX_AUTHORED_POINTS],
    len: usize,
}
impl Default for Parameters {
    fn default() -> Self {
        Self {
            values: [ParameterPoint::default(); MAX_AUTHORED_POINTS],
            len: 0,
        }
    }
}
impl Parameters {
    #[inline]
    pub(super) fn clear(&mut self) {
        self.len = 0;
    }
    /// The caller has already checked the worker reply, including its length.
    pub(super) fn copy_validated(&mut self, source: &Self) {
        self.values[..source.len].copy_from_slice(source.as_slice());
        self.len = source.len;
    }
    pub fn as_slice(&self) -> &[ParameterPoint] {
        &self.values[..self.len]
    }
    pub fn push(&mut self, point: ParameterPoint) -> Result<(), Fault> {
        self.push_with_limit(point, MAX_PARAMETER_POINTS)
    }
    /// Only for validated authored PCM input, including mixed manual points.
    pub fn push_authored(&mut self, point: ParameterPoint) -> Result<(), Fault> {
        self.push_with_limit(point, MAX_AUTHORED_POINTS)
    }
    /// The engine emits unique points sorted by frame and ID. Copy that
    /// prefix in linear time, retaining last-wins insertion for other producers.
    pub fn extend_authored(&mut self, points: &[ParameterPoint]) -> Result<(), Fault> {
        if self.len == 0
            && points.len() <= self.values.len()
            && points
                .windows(2)
                .all(|pair| (pair[0].frame, pair[0].id) < (pair[1].frame, pair[1].id))
        {
            if !points.iter().copied().all(valid_value) {
                return Err(Fault::InvalidParameters);
            }
            self.values[..points.len()].copy_from_slice(points);
            self.len = points.len();
            return Ok(());
        }
        for &point in points {
            self.push_authored(point)?;
        }
        Ok(())
    }
    fn push_with_limit(&mut self, point: ParameterPoint, limit: usize) -> Result<(), Fault> {
        if !valid_value(point)
            || self
                .as_slice()
                .last()
                .is_some_and(|last| last.frame > point.frame)
        {
            return Err(Fault::InvalidParameters);
        }
        if let Some(previous) = self.values[..self.len]
            .iter_mut()
            .rev()
            .take_while(|previous| previous.frame == point.frame)
            .find(|previous| previous.id == point.id)
        {
            *previous = point;
            return Ok(());
        }
        let slot = self.values[..limit]
            .get_mut(self.len)
            .ok_or(Fault::InvalidParameters)?;
        *slot = point;
        self.len += 1;
        Ok(())
    }
    pub(super) fn valid(&self, frames: usize) -> bool {
        self.as_slice().iter().all(|point| valid(*point, frames))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_parameter_can_keep_an_exact_point_at_each_admitted_frame() {
        let mut points = Parameters::default();
        let final_frame = (MAX_PARAMETER_POINTS - 1) as u16;
        let point = |frame, normalized| ParameterPoint {
            frame,
            id: 17,
            normalized,
        };
        for frame in 0..=final_frame {
            points.push(point(frame, 0.25)).unwrap();
        }
        points.push(point(final_frame, 0.75)).unwrap();
        assert_eq!(points.as_slice().len(), MAX_PARAMETER_POINTS);
        for frame in 0..final_frame {
            assert_eq!(points.as_slice()[usize::from(frame)], point(frame, 0.25));
        }
        assert_eq!(points.as_slice().last(), Some(&point(final_frame, 0.75)));
        let before = points;
        for rejected in [point(final_frame - 1, 0.5), point(final_frame + 1, 0.5)] {
            assert_eq!(points.push(rejected), Err(Fault::InvalidParameters));
            assert_eq!(points, before);
        }
        assert!(points.valid(MAX_PARAMETER_POINTS));
    }

    #[test]
    fn equal_offset_last_value_wins_at_capacity_without_reordering_other_ids() {
        let mut points = Parameters::default();
        for id in 0..MAX_PARAMETER_POINTS as u32 {
            points
                .push(ParameterPoint {
                    frame: 7,
                    id,
                    normalized: 0.25,
                })
                .unwrap();
        }
        points
            .push(ParameterPoint {
                frame: 7,
                id: 0,
                normalized: 0.75,
            })
            .unwrap();
        assert_eq!(points.as_slice().len(), MAX_PARAMETER_POINTS);
        assert_eq!(points.as_slice()[0].normalized, 0.75);
        assert_eq!(points.as_slice()[1].id, 1);
        let before = points;
        assert_eq!(
            points.push(ParameterPoint {
                frame: 7,
                id: MAX_PARAMETER_POINTS as u32,
                normalized: 0.5
            }),
            Err(Fault::InvalidParameters)
        );
        assert_eq!(points, before);
        assert!(points.valid(8));
        assert!(!points.valid(7));
    }

    #[test]
    fn invalid_values_reserved_ids_and_decreasing_offsets_preserve_prior_points() {
        let mut points = Parameters::default();
        points
            .push(ParameterPoint {
                frame: 3,
                id: 0,
                normalized: 1.0,
            })
            .unwrap();
        let before = points;
        for point in [
            ParameterPoint {
                frame: 2,
                id: 1,
                normalized: 0.5,
            },
            ParameterPoint {
                frame: 3,
                id: 0x8000_0000,
                normalized: 0.5,
            },
            ParameterPoint {
                frame: 3,
                id: 1,
                normalized: f64::NAN,
            },
            ParameterPoint {
                frame: 3,
                id: 1,
                normalized: f64::INFINITY,
            },
            ParameterPoint {
                frame: 3,
                id: 1,
                normalized: -0.01,
            },
            ParameterPoint {
                frame: 3,
                id: 1,
                normalized: 1.01,
            },
        ] {
            assert_eq!(points.push(point), Err(Fault::InvalidParameters));
            assert_eq!(points, before);
        }
    }
}
