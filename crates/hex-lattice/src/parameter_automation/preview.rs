//! Reversible edits to a prepared effect curve between render transactions.
//! A drag usually edits one point. Carry at most eight adjacent replacements
//! inline, independent of lane length. Structural edits use normal preparation.
use super::*;
use crate::foreign::{ForeignCurve, ForeignKnot};
use crate::{NativeRuntimeChain, ProcessorInstanceIdentity};
use hex_lattice_contract::ForeignProcessorBinding;
use std::num::NonZeroU64;

const CAPACITY: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CurvePreview {
    pub identity: ProcessorInstanceIdentity,
    edit: Edit,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Edit {
    Native(NativeCurve),
    Foreign {
        binding: ForeignProcessorBinding,
        revision: NonZeroU64,
        curve: Option<ForeignCurve>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct NativeCurve {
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
            edit: Edit::Native(NativeCurve {
                parameter,
                lane_len,
                first,
                count,
                points: data,
            }),
        })
    }

    /// Compile on control against the exact admitted worker program.
    pub fn for_foreign(
        identity: ProcessorInstanceIdentity,
        program: &PreparedForeignAutomation,
        parameter: u32,
        knots: &[ForeignKnot],
    ) -> Option<Self> {
        let view = program.borrow();
        let curve = view.program.prepare_curve(parameter, knots)?;
        Some(Self {
            identity,
            edit: Edit::Foreign {
                binding: view.binding,
                revision: view.revision,
                curve: Some(curve),
            },
        })
    }

    pub fn same_range(&self, other: &Self) -> bool {
        if self.identity != other.identity {
            return false;
        }
        match (&self.edit, &other.edit) {
            (Edit::Native(a), Edit::Native(b)) => {
                (a.parameter, a.lane_len, a.first, a.count)
                    == (b.parameter, b.lane_len, b.first, b.count)
            }
            // A foreign edit replaces the entire previous overlay. The
            // original program is never modified, even across range changes.
            (
                Edit::Foreign {
                    binding: a,
                    revision: r,
                    ..
                },
                Edit::Foreign {
                    binding: b,
                    revision: s,
                    ..
                },
            ) => (a, r) == (b, s),
            _ => false,
        }
    }
}

impl PreparedForeignAutomation {
    /// Exchange only a patch prepared for this exact worker and program.
    /// The returned inverse restores the previous overlay without touching history.
    pub fn exchange_curve_preview(
        &mut self,
        mut patch: CurvePreview,
    ) -> Result<CurvePreview, Error> {
        let Edit::Foreign {
            binding,
            revision,
            curve,
        } = &mut patch.edit
        else {
            return Err(Error::InvalidId);
        };
        let view = self.borrow();
        if (view.binding, view.revision) != (*binding, *revision) {
            return Err(Error::InvalidId);
        }
        *curve = self.exchange_preview(*curve);
        Ok(patch)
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
        let identity = patch.identity;
        let program = &mut entry.automation;
        let Edit::Native(patch) = patch.edit else {
            return program
                .foreign
                .as_mut()
                .ok_or(Error::InvalidId)?
                .exchange_curve_preview(patch);
        };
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
            *dst = lane.mapping.prepare_point(point)?;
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
        Ok(CurvePreview {
            identity,
            edit: Edit::Native(inverse),
        })
    }
}
