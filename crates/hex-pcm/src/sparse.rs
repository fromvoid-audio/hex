//! Immutable root coordinates for packed, nonoverlapping resident event PCM.
//! A gap consumes no PCM; readers borrow slices in root order.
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
    /// Construct from already-validated sorted, disjoint spans.
    pub fn from_parts(extent: usize, packed_len: usize, spans: Vec<SparseFrameSpan>) -> Self {
        Self {
            extent,
            packed_len,
            spans,
        }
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
        );
        assert_eq!(map.packed_index(9), None);
        assert_eq!(map.packed_index(12), Some(2));
        assert_eq!(map.packed_index(20), None);
        assert_eq!(map.packed_index(54), Some(14));

        let mut visited = Vec::new();
        map.visit(15..52, |r, p| visited.push((r, p)));
        assert_eq!(visited, vec![(15..20, 5..10), (50..52, 10..12)]);
    }
}
