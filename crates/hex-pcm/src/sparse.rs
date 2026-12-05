//! Immutable root coordinates for packed, nonoverlapping resident event PCM.
//! A gap consumes no PCM; readers borrow slices in root order.
use crate::PcmError;
use std::ops::Range;

/// One occupied logical root span mapped into packed PCM frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SparseFrameSpan {
    pub start: usize,
    pub end: usize,
    pub packed_start: usize,
}

/// Sorted, disjoint logical-to-packed frame map for sparse resident PCM.
#[derive(Debug, PartialEq, Eq)]
pub struct SparseFrameMap {
    extent: usize,
    packed_len: usize,
    spans: Vec<SparseFrameSpan>,
}

impl SparseFrameMap {
    /// Validate and construct a sorted, disjoint logical-to-packed frame map.
    ///
    /// Enforces:
    /// - `extent > 0` and `packed_len <= extent`.
    /// - Every span is non-empty (`start < end`), within `extent` (`end <= extent`),
    ///   strictly ordered and disjoint (`prev_end <= start`), and contiguously
    ///   packed (`packed_start == sum of prior span lengths`) without overflow.
    /// - When `spans` is non-empty, the sum of span lengths equals `packed_len`.
    /// - When `spans` is empty (a fully silent sparse root), `packed_len == 1`
    ///   to carry the single unread neutral frame required by [`crate::Audio`].
    pub fn from_parts(
        extent: usize,
        packed_len: usize,
        spans: Vec<SparseFrameSpan>,
    ) -> Result<Self, PcmError> {
        if extent == 0 {
            return Err(PcmError("sparse frame map extent must be non-zero"));
        }
        if packed_len > extent {
            return Err(PcmError("sparse frame map packed length exceeds extent"));
        }
        let mut prev_end = 0_usize;
        let mut total_packed = 0_usize;
        for (index, span) in spans.iter().enumerate() {
            let len = span
                .end
                .checked_sub(span.start)
                .filter(|&len| len > 0)
                .ok_or(PcmError("sparse frame span must be non-empty"))?;
            if span.start.checked_add(len).is_none_or(|end| end > extent) {
                return Err(PcmError("sparse frame span exceeds extent"));
            }
            if index > 0 && span.start < prev_end {
                return Err(PcmError("sparse frame spans must be sorted and disjoint"));
            }
            if span.packed_start != total_packed {
                return Err(PcmError("sparse frame span packed offset mismatch"));
            }
            total_packed = total_packed
                .checked_add(len)
                .ok_or(PcmError("sparse frame map packed length overflow"))?;
            prev_end = span.end;
        }
        let expected_packed_len = if spans.is_empty() { 1 } else { total_packed };
        if packed_len != expected_packed_len {
            return Err(PcmError(
                "sparse frame map packed length does not match spans",
            ));
        }
        Ok(Self {
            extent,
            packed_len,
            spans,
        })
    }

    pub fn extent(&self) -> usize {
        self.extent
    }

    pub fn packed_len(&self) -> usize {
        self.packed_len
    }

    pub fn span_capacity(&self) -> usize {
        self.spans.capacity()
    }

    pub fn packed_index(&self, root: usize) -> Option<usize> {
        let span = self
            .spans
            .get(self.spans.partition_point(|span| span.end <= root))?;
        Some(span.packed_start + root.checked_sub(span.start)?)
    }

    /// Visit only occupied intersections. Ranges use logical root coordinates
    /// and packed PCM indices respectively. Cost depends on spans, not gap length.
    pub fn visit(&self, root: Range<usize>, mut visit: impl FnMut(Range<usize>, Range<usize>)) {
        if root.is_empty() {
            return;
        }
        let first = self.spans.partition_point(|span| span.end <= root.start);
        for span in &self.spans[first..] {
            let start = span.start.max(root.start);
            let end = span.end.min(root.end);
            if start >= end {
                break;
            }
            let packed = span.packed_start + (start - span.start);
            visit(start..end, packed..packed + (end - start));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visit_and_packed_index_map_only_occupied_spans() {
        let map = SparseFrameMap::from_parts(
            100,
            15,
            vec![
                SparseFrameSpan {
                    start: 10,
                    end: 20,
                    packed_start: 0,
                },
                SparseFrameSpan {
                    start: 50,
                    end: 55,
                    packed_start: 10,
                },
            ],
        )
        .unwrap();
        assert_eq!(map.packed_index(9), None);
        assert_eq!(map.packed_index(12), Some(2));
        assert_eq!(map.packed_index(20), None);
        assert_eq!(map.packed_index(54), Some(14));

        let mut visited = Vec::new();
        map.visit(15..52, |r, p| visited.push((r, p)));
        assert_eq!(visited, vec![(15..20, 5..10), (50..52, 10..12)]);
    }

    #[test]
    fn from_parts_accepts_adjacent_silent_and_upper_boundary_maps() {
        // Adjacent disjoint half-open spans.
        let adjacent = SparseFrameMap::from_parts(
            25,
            25,
            vec![
                SparseFrameSpan {
                    start: 0,
                    end: 10,
                    packed_start: 0,
                },
                SparseFrameSpan {
                    start: 10,
                    end: 25,
                    packed_start: 10,
                },
            ],
        )
        .unwrap();
        assert_eq!(adjacent.packed_index(9), Some(9));
        assert_eq!(adjacent.packed_index(10), Some(10));
        assert_eq!(adjacent.packed_index(24), Some(24));
        assert_eq!(adjacent.packed_index(25), None);

        // Fully silent sparse root (single unread neutral frame).
        let silent = SparseFrameMap::from_parts(100, 1, vec![]).unwrap();
        assert_eq!(silent.extent(), 100);
        assert_eq!(silent.packed_len(), 1);
        assert_eq!(silent.packed_index(0), None);
        let min_silent = SparseFrameMap::from_parts(1, 1, vec![]).unwrap();
        assert_eq!(min_silent.extent(), 1);

        // Upper usize boundary without arithmetic overflow.
        let upper = SparseFrameMap::from_parts(
            usize::MAX,
            1,
            vec![SparseFrameSpan {
                start: usize::MAX - 1,
                end: usize::MAX,
                packed_start: 0,
            }],
        )
        .unwrap();
        assert_eq!(upper.packed_index(usize::MAX - 1), Some(0));
        let mut visited = Vec::new();
        upper.visit(usize::MAX - 2..usize::MAX, |r, p| visited.push((r, p)));
        assert_eq!(visited, vec![(usize::MAX - 1..usize::MAX, 0..1)]);
    }

    #[test]
    fn from_parts_rejects_malformed_spans_bounds_ordering_and_packed_mismatch() {
        // Zero extent or packed_len exceeding extent.
        assert!(SparseFrameMap::from_parts(0, 0, vec![]).is_err());
        assert!(SparseFrameMap::from_parts(0, 1, vec![]).is_err());
        assert!(SparseFrameMap::from_parts(10, 11, vec![]).is_err());

        // Empty spans must carry packed_len == 1 (never 0 or > 1).
        assert!(SparseFrameMap::from_parts(10, 0, vec![]).is_err());
        assert!(SparseFrameMap::from_parts(10, 2, vec![]).is_err());

        // Empty and inverted spans.
        assert!(
            SparseFrameMap::from_parts(
                10,
                1,
                vec![SparseFrameSpan {
                    start: 5,
                    end: 5,
                    packed_start: 0,
                }],
            )
            .is_err()
        );
        assert!(
            SparseFrameMap::from_parts(
                10,
                1,
                vec![SparseFrameSpan {
                    start: 6,
                    end: 5,
                    packed_start: 0,
                }],
            )
            .is_err()
        );

        // Span exceeding extent.
        assert!(
            SparseFrameMap::from_parts(
                10,
                6,
                vec![SparseFrameSpan {
                    start: 5,
                    end: 11,
                    packed_start: 0,
                }],
            )
            .is_err()
        );

        // Unsorted and overlapping spans.
        assert!(
            SparseFrameMap::from_parts(
                100,
                15,
                vec![
                    SparseFrameSpan {
                        start: 20,
                        end: 30,
                        packed_start: 0,
                    },
                    SparseFrameSpan {
                        start: 10,
                        end: 15,
                        packed_start: 10,
                    },
                ],
            )
            .is_err()
        );
        assert!(
            SparseFrameMap::from_parts(
                100,
                16,
                vec![
                    SparseFrameSpan {
                        start: 10,
                        end: 20,
                        packed_start: 0,
                    },
                    SparseFrameSpan {
                        start: 19,
                        end: 25,
                        packed_start: 10,
                    },
                ],
            )
            .is_err()
        );

        // Mismatched or overflow-prone packed_start.
        assert!(
            SparseFrameMap::from_parts(
                100,
                10,
                vec![SparseFrameSpan {
                    start: 10,
                    end: 20,
                    packed_start: 1,
                }],
            )
            .is_err()
        );
        assert!(
            SparseFrameMap::from_parts(
                100,
                10,
                vec![SparseFrameSpan {
                    start: 10,
                    end: 20,
                    packed_start: usize::MAX,
                }],
            )
            .is_err()
        );
        assert!(
            SparseFrameMap::from_parts(
                100,
                15,
                vec![
                    SparseFrameSpan {
                        start: 10,
                        end: 20,
                        packed_start: 0,
                    },
                    SparseFrameSpan {
                        start: 30,
                        end: 35,
                        packed_start: 11,
                    },
                ],
            )
            .is_err()
        );

        // Sum of span lengths differs from packed_len (too small and too large).
        assert!(
            SparseFrameMap::from_parts(
                100,
                14,
                vec![
                    SparseFrameSpan {
                        start: 10,
                        end: 20,
                        packed_start: 0,
                    },
                    SparseFrameSpan {
                        start: 30,
                        end: 35,
                        packed_start: 10,
                    },
                ],
            )
            .is_err()
        );
        assert!(
            SparseFrameMap::from_parts(
                100,
                16,
                vec![
                    SparseFrameSpan {
                        start: 10,
                        end: 20,
                        packed_start: 0,
                    },
                    SparseFrameSpan {
                        start: 30,
                        end: 35,
                        packed_start: 10,
                    },
                ],
            )
            .is_err()
        );
    }
}
