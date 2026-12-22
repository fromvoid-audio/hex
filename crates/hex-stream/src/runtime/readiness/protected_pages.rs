//! Borrowed protected callback page view (`ProtectedStreamPages`) and adaptive lookahead policy.
use super::super::*;
use super::extents::distinct_source_count;
use crate::StreamResourceExtent;
use hex_engine::StreamResourceKey;

/// Exact protected borrowed samples. No endpoint ownership, pin mutation,
/// scheduling, catalog clone or disposal operation is exposed.
pub struct ProtectedStreamPages<'a> {
    sources: &'a [hex_engine::StreamedSourceMetadata],
    pages: &'a mut StreamCallbackPages,
    extents: &'a [StreamResourceExtent],
    depth: usize,
}

impl<'a> ProtectedStreamPages<'a> {
    pub(super) fn new(
        sources: &'a [hex_engine::StreamedSourceMetadata],
        pages: &'a mut StreamCallbackPages,
        extents: &'a [StreamResourceExtent],
    ) -> Self {
        // Capacity and the protected set are fixed for this borrow. Queue
        // headroom can change after each request and is checked at use.
        let depth = lookahead_depth(
            pages.endpoint.cache_capacity(),
            distinct_source_count(extents),
        )
        .min(MAX_LOOKAHEAD_PAGES);
        Self {
            sources,
            pages,
            extents,
            depth,
        }
    }

    // Readiness admits only strictly sorted, unique source/page pairs.
    fn contains(&self, source: StreamResourceKey, index: u64) -> bool {
        self.extents
            .binary_search_by_key(&(source, index), |e| (e.source, e.page_index))
            .is_ok()
    }
}

/// Maximum adaptive speculative lookahead window per active source when cache
/// headroom permits (~743 ms at 44.1 kHz, absorbing 200+ ms USB/disk bursts).
const MAX_LOOKAHEAD_PAGES: usize = 8;

/// On release the consumed page becomes MRU. Reserve room for both the
/// upcoming pages and the equally recent consumed pages, plus the live
/// page. Otherwise distant lookahead can evict its own nearest successor.
fn lookahead_depth(capacity: usize, sources: usize) -> usize {
    (capacity / sources.max(1)).saturating_sub(1) / 2
}

/// Never speculate beyond `MAX_LOOKAHEAD_PAGES`, and never queue a farther
/// page before nearer pages have arrived.
fn next_missing(
    first: u64,
    end: u64,
    depth: usize,
    mut present: impl FnMut(u64) -> bool,
) -> Option<u64> {
    let limit = end.min(first.saturating_add(depth.min(MAX_LOOKAHEAD_PAGES) as u64));
    (first..limit).find(|index| !present(*index))
}

/// Reverse counterpart of [`next_missing`]: walks backward from `first`
/// without underflowing `0` and never queues a farther page before nearer ones.
fn prev_missing(first: u64, depth: usize, mut present: impl FnMut(u64) -> bool) -> Option<u64> {
    let count = depth.min(MAX_LOOKAHEAD_PAGES) as u64;
    (0..count)
        .map_while(|step| first.checked_sub(step))
        .find(|index| !present(*index))
}

impl MediaPages for ProtectedStreamPages<'_> {
    fn page(
        &mut self,
        key: StreamSourceKey,
        index: u64,
    ) -> Option<hex_engine::BorrowedMediaPage<'_>> {
        self.contains(StreamResourceKey::Audio(key), index)
            .then_some(())?;
        self.pages.page(key, index)
    }

    fn scalar_page(
        &mut self,
        key: hex_engine::ScalarSourceKey,
        index: u64,
    ) -> Option<hex_engine::BorrowedScalarPage<'_>> {
        self.contains(StreamResourceKey::Scalar(key), index)
            .then_some(())?;
        self.pages.scalar_page(key, index)
    }

    fn request_scalar_page(&mut self, _key: hex_engine::ScalarSourceKey, _index: u64) {}

    fn request_page(&mut self, _key: StreamSourceKey, _index: u64) {
        // This borrow contains already protected pages only. Actual missing
        // demand must return to readiness service, never schedule from render.
    }

    fn prefetch_page(&mut self, key: StreamSourceKey, index: u64) {
        // Bounded speculative lookahead only (`Endpoint::prefetch`): it never
        // pins, never satisfies or changes readiness, and the page it may
        // load stays evictable, so readiness keeps sole custody of demand.
        if !self.pages.endpoint.can_accept_prefetch() {
            return;
        }
        let depth = self.depth;
        let source = StreamResourceKey::Audio(key);
        if depth >= 2 && index > 0 && self.contains(source, index - 1) {
            let Ok(row) = self
                .sources
                .binary_search_by_key(&key, hex_engine::StreamedSourceMetadata::key)
            else {
                return;
            };
            let end = self.sources[row]
                .playback_frames()
                .div_ceil(hex_engine::STREAM_PAGE_FRAMES as u64);
            if let Some(page) = next_missing(index, end, depth, |page_index| {
                self.pages.endpoint.has_extent(StreamResourceExtent {
                    source,
                    page_index,
                    start: 0,
                    end: 1,
                })
            }) && !self
                .pages
                .endpoint
                .is_pending_prefetch(crate::ResourcePageKey {
                    source,
                    page_index: page,
                })
            {
                self.pages.prefetch_page(key, page);
            }
            return;
        }
        if depth >= 2
            && index
                .checked_add(1)
                .is_some_and(|next| self.contains(source, next))
        {
            if let Some(page) = prev_missing(index, depth, |page_index| {
                self.pages.endpoint.has_extent(StreamResourceExtent {
                    source,
                    page_index,
                    start: 0,
                    end: 1,
                })
            }) && !self
                .pages
                .endpoint
                .is_pending_prefetch(crate::ResourcePageKey {
                    source,
                    page_index: page,
                })
            {
                self.pages.prefetch_page(key, page);
            }
            return;
        }
        self.pages.prefetch_page(key, index);
    }

    fn prefetch_lookahead_pages(&self) -> usize {
        if !self.pages.endpoint.can_accept_prefetch() {
            return 0;
        }
        self.depth
    }

    fn prefetch_exact_page(&mut self, key: StreamSourceKey, index: u64) {
        if !self.pages.endpoint.can_accept_prefetch() {
            return;
        }
        self.pages.prefetch_page(key, index);
    }

    fn prefetch_scalar_page(&mut self, key: hex_engine::ScalarSourceKey, index: u64) {
        if !self.pages.endpoint.can_accept_prefetch() {
            return;
        }
        self.pages.endpoint.prefetch(crate::ResourcePageKey {
            source: key.into(),
            page_index: index,
        });
    }
}

#[cfg(test)]
mod lookahead_tests {
    use super::{
        MAX_LOOKAHEAD_PAGES, distinct_source_count, lookahead_depth, next_missing, prev_missing,
    };
    use crate::StreamResourceExtent;
    use hex_engine::{StreamResourceKey, StreamSourceKey};

    #[test]
    fn dense_lookahead_only_advances_over_present_pages_and_never_past_eof() {
        for n in [47, 100, 200] {
            let depth = lookahead_depth(1023, n);
            assert!(depth >= 2 && (2 * depth + 1) * n <= 1023);
        }
        assert!(lookahead_depth(1023, 47) >= MAX_LOOKAHEAD_PAGES);
        assert_eq!(lookahead_depth(2, 1), 0);
        assert_eq!(lookahead_depth(3, 1), 1);
        assert_eq!(next_missing(8, 30, 3, |i| i == 8), Some(9));
        assert_eq!(next_missing(8, 30, 3, |i| i != 8), Some(8));
        assert_eq!(next_missing(8, 10, 3, |i| i < 10), None);
        assert_eq!(
            next_missing(8, 30, 100, |i| i < 8 + MAX_LOOKAHEAD_PAGES as u64 - 1),
            Some(8 + MAX_LOOKAHEAD_PAGES as u64 - 1)
        );
        assert_eq!(
            next_missing(8, 30, 100, |i| i < 8 + MAX_LOOKAHEAD_PAGES as u64),
            None
        );
        assert_eq!(next_missing(u64::MAX, u64::MAX, 3, |_| false), None);

        assert_eq!(prev_missing(8, 3, |i| i == 8), Some(7));
        assert_eq!(prev_missing(8, 3, |i| i != 8), Some(8));
        assert_eq!(prev_missing(1, 8, |i| i <= 1), None);
        assert_eq!(
            prev_missing(20, 100, |i| i > 20 - MAX_LOOKAHEAD_PAGES as u64),
            None
        );
        assert_eq!(prev_missing(0, 8, |_| false), Some(0));
    }

    #[test]
    fn distinct_source_count_does_not_halve_lookahead_for_multipage_single_source() {
        let mut editor =
            hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 1).unwrap();
        let hex_project::Created::Asset(asset) = editor
            .execute(hex_project::Command::from(
                hex_project::ClipCommand::AddAsset {
                    path: "source.wav".into(),
                    sample_rate: 48_000,
                    frames: 8_192,
                },
            ))
            .unwrap()
        else {
            panic!("asset");
        };
        let src_a = StreamResourceKey::Audio(StreamSourceKey::new(1, asset));
        let src_b = StreamResourceKey::Audio(StreamSourceKey::new(2, asset));
        // A single source straddling two adjacent pages must count as 1 active source, not 2.
        let single_source_two_pages = [
            StreamResourceExtent {
                source: src_a,
                page_index: 0,
                start: 4000,
                end: 4096,
            },
            StreamResourceExtent {
                source: src_a,
                page_index: 1,
                start: 0,
                end: 160,
            },
        ];
        assert_eq!(distinct_source_count(&single_source_two_pages), 1);
        assert_eq!(
            lookahead_depth(16, distinct_source_count(&single_source_two_pages)),
            lookahead_depth(16, 1)
        );
        assert!(
            lookahead_depth(16, distinct_source_count(&single_source_two_pages))
                > lookahead_depth(16, single_source_two_pages.len())
        );

        // Two distinct sources straddling two pages each count as 2 active sources, not 4.
        let two_sources_four_pages = [
            single_source_two_pages[0],
            single_source_two_pages[1],
            StreamResourceExtent {
                source: src_b,
                page_index: 3,
                start: 4000,
                end: 4096,
            },
            StreamResourceExtent {
                source: src_b,
                page_index: 4,
                start: 0,
                end: 160,
            },
        ];
        assert_eq!(distinct_source_count(&two_sources_four_pages), 2);
        assert_eq!(distinct_source_count(&[]), 0);
    }
}
