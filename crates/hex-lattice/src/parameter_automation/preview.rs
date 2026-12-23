//! Reversible edits to a prepared native curve between render transactions.
//! A drag usually edits one point. Carry at most eight adjacent replacements
//! inline, independent of lane length. Structural edits use normal preparation.
use super::*;
use crate::{NativeRuntimeChain, ProcessorInstanceIdentity};

const CAPACITY: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CurvePreview {
    pub identity: ProcessorInstanceIdentity,
    parameter: ParameterId,
    lane_len: usize,
    first: usize,
    count: usize,
    points: [ParameterAutomationPoint; CAPACITY],
}

impl CurvePreview {
    pub fn from_points(
        identity: ProcessorInstanceIdentity,
        parameter: ParameterId,
        lane_len: usize,
        first: usize,
        mut points: impl ExactSizeIterator<Item = ParameterAutomationPoint>,
    ) -> Option<Self> {
        let count = points.len();
        if count == 0
            || count > CAPACITY
            || first.checked_add(count)? > lane_len
            || lane_len > MAX_AUTOMATION_POINTS_PER_LANE
        {
            return None;
        }
        let mut data = [points.next()?; CAPACITY];
        for point in &mut data[1..count] {
            *point = points.next()?;
        }
        Some(Self {
            identity,
            parameter,
            lane_len,
            first,
            count,
            points: data,
        })
    }

    pub fn same_range(&self, other: &Self) -> bool {
        (
            self.identity,
            self.parameter,
            self.lane_len,
            self.first,
            self.count,
        ) == (
            other.identity,
            other.parameter,
            other.lane_len,
            other.first,
            other.count,
        )
    }
}

impl NativeRuntimeChain {
    /// Apply only after the output/source fence. Return the overwritten points
    /// for cancellation. Validation and canonical conversion precede mutation.
    pub fn exchange_curve_preview(&mut self, patch: CurvePreview) -> Result<CurvePreview, Error> {
        let entry = self
            .entries
            .iter_mut()
            .find(|entry| {
                entry.owner == patch.identity.owner()
                    && entry.device_id == patch.identity.device_id()
                    && !entry.automation_frozen
            })
            .ok_or(Error::InvalidId)?;
        let program = &mut entry.automation;
        let index = program
            .ids
            .binary_search(&patch.parameter)
            .map_err(|_| Error::InvalidId)?;
        let lane = &program.lanes[index];
        let PreparedLaneSource::Curve { points, .. } = &lane.source else {
            return Err(Error::InvalidParameterValue);
        };
        if points.len() != patch.lane_len || !lane.touch.is_empty() {
            return Err(Error::InvalidParameterValue);
        }
        let range = points.clone();
        let data = &program.points[range.clone()];
        let first = patch.first;
        let end = first + patch.count;
        let mut inverse = patch;
        let mut replacements = [data[first]; CAPACITY];
        for (i, dst) in replacements[..patch.count].iter_mut().enumerate() {
            let point = patch.points[i];
            NormalizedAutomationValue::new(point.normalized)?;
            if !(-1000..=1000).contains(&point.curve_tension_millis) {
                return Err(Error::InvalidParameterValue);
            }
            inverse.points[i] = data[first + i].point;
            *dst = PreparedParameterAutomationPoint {
                point,
                canonical: lane.mapping.value(point.normalized)?,
            };
        }
        let beat_at = |i: usize| {
            if (first..end).contains(&i) {
                patch.points[i - first].beat_raw
            } else {
                data[i].point.beat_raw
            }
        };
        for i in first.max(1)..(end + 2).min(data.len()) {
            if beat_at(i) < beat_at(i - 1) || (i >= 2 && beat_at(i) == beat_at(i - 2)) {
                return Err(Error::InvalidParameterValue);
            }
        }
        let mut cursor = entry.committed_edit;
        let previous = cursor.last_value(program, index);
        let data = &mut program.points[range];
        data[first..end].copy_from_slice(&replacements[..patch.count]);
        if let PreparedLaneSource::Curve { constant, .. } = &mut program.lanes[index].source {
            *constant = data
                .iter()
                .all(|p| p.point.normalized == data[0].point.normalized)
                .then_some(data[0].canonical);
        }
        cursor.rebase(program, index, previous, entry.sample_rate);
        entry.committed_edit = cursor;
        entry.scratch_edit = cursor;
        Ok(inverse)
    }
}
