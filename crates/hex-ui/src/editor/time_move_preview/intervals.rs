//! Pure interval splitting for passive time-move previews.

/// The parts of `[start, end)` before and after `excluded`.
pub(in crate::editor) fn time_fragments_outside(
    start: u64,
    end: u64,
    excluded: (u64, u64),
) -> [Option<(u64, u64)>; 2] {
    let from = excluded.0.max(start);
    let to = excluded.1.min(end);
    if from >= to {
        return [(start < end).then_some((start, end)), None];
    }
    [
        (start < from).then_some((start, from)),
        (to < end).then_some((to, end)),
    ]
}

#[cfg(all(test, feature = "ui-unit-tier"))]
mod tests {
    use super::time_fragments_outside;

    #[test]
    fn a_moved_part_leaves_what_lies_outside_it() {
        assert_eq!(
            time_fragments_outside(0, 96_000, (24_000, 72_000)),
            [Some((0, 24_000)), Some((72_000, 96_000))]
        );
        assert_eq!(
            time_fragments_outside(24_000, 96_000, (0, 48_000)),
            [None, Some((48_000, 96_000))]
        );
        assert_eq!(time_fragments_outside(0, 96_000, (0, 96_000)), [None, None]);
    }

    #[test]
    fn a_move_elsewhere_keeps_the_whole_clip() {
        assert_eq!(
            time_fragments_outside(0, 96_000, (96_000, 120_000)),
            [Some((0, 96_000)), None]
        );
    }
}
