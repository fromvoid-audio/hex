//! Control-only fallback when the sum of independent lane peaks does not fit.
//! A traversal advances on one Arrangement clock. SDK timing cuts subdivide
//! it, but do not move a later envelope into the same window.
use super::{Invalid, Knot, Lane, MAX_POINTS, QuantumProfile};

#[derive(Clone, Copy)]
struct Corner {
    frame: u64,
    first: bool,
    last: bool,
    cost: u8,
}

pub(super) fn fits(
    lanes: &[Lane],
    profile: QuantumProfile,
    preview: Option<(u32, &[Knot])>,
) -> Result<bool, Invalid> {
    let mut fixed = 0;
    let mut varying = 0;
    let mut corners = Vec::new();
    let count = lanes
        .iter()
        .filter(|lane| lane.overlay.is_none() && lane.knots.len() > 1)
        .try_fold(0usize, |n, lane| n.checked_add(lane.knots.len()))
        .ok_or(Invalid("foreign automation knot count overflow"))?;
    corners
        .try_reserve_exact(count)
        .map_err(|_| Invalid("could not reserve foreign automation window"))?;
    for lane in lanes {
        if let Some(overlay) = &lane.overlay {
            fixed += overlay.point_bounds(profile).0;
            continue;
        }
        let knots = preview
            .filter(|(id, _)| *id == lane.id)
            .map_or(lane.knots.as_slice(), |(_, knots)| knots);
        if knots.len() == 1 {
            fixed += 1;
            continue;
        }
        varying += 1;
        for (i, knot) in knots.iter().enumerate() {
            let step = i > 0 && !knots[i - 1].linear && knots[i - 1].value != knot.value;
            corners.push(Corner {
                frame: knot.frame,
                first: i == 0,
                last: i + 1 == knots.len(),
                cost: 1 + u8::from(step),
            });
        }
    }

    // One window for the entire plug-in. A lane spans a window from the
    // moment its first corner enters until its last corner leaves, even on
    // a long ramp with neither endpoint inside. Count coincident knots too.
    corners.sort_unstable_by_key(|corner| corner.frame);
    let (mut left, mut active, mut interior) = (0, 0usize, 0usize);
    let (mut peak_active, mut peak_interior) = (0, 0);
    for corner in &corners {
        while corner.frame - corners[left].frame >= u64::from(profile.frames) {
            active -= usize::from(corners[left].last);
            interior -= usize::from(corners[left].cost);
            left += 1;
        }
        active += usize::from(corner.first);
        interior += usize::from(corner.cost);
        peak_active = peak_active.max(active);
        peak_interior = peak_interior.max(interior);
    }

    // Each traversal needs a start value for every varying lane, and a
    // terminal guard before a jump. Only active lanes need a final endpoint
    // and two extra endpoints per timing cut. A wrap can revisit corners.
    let traversals = usize::from(profile.max_traversals);
    let cuts = usize::from(profile.max_runs) - traversals;
    let total = fixed
        + varying * (2 * traversals - 1)
        + peak_active * (1 + 2 * cuts)
        + peak_interior * traversals;
    Ok(total <= MAX_POINTS)
}

/// Callback only. Missing origins can interrupt delivery while the clock
/// keeps advancing. Look through just the following gap, once per run.
pub(super) fn jump_after(origins: &[Option<u64>], start: usize, end: usize, origin: u64) -> bool {
    origins[end..]
        .iter()
        .enumerate()
        .find_map(|(gap, next)| next.map(|frame| (gap, frame)))
        .is_some_and(|(gap, frame)| origin.checked_add((end - start + gap) as u64) != Some(frame))
}
