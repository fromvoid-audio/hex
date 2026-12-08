//! Deterministic slow-worker evidence for the bounded page lookahead (#4075).
use super::*;
use hex_project::{Command, Created, Editor, Project};
use rtrb::RingBuffer;
use std::collections::VecDeque;

const BLOCK: usize = 256;
const PAGES: u64 = 12;
/// Worker latency in callbacks: 6 blocks, 1536 frames, about 32 ms at 48 kHz,
/// longer than a block but shorter than half a page.
const LATENCY: u64 = 6;

fn source() -> StreamSourceKey {
    let mut editor = Editor::new(Project::new(48_000).expect("project"), 4).expect("editor");
    match editor
        .execute(Command::from(hex_project::ClipCommand::AddAsset {
            path: "prefetch-test.wav".into(),
            sample_rate: 48_000,
            frames: PAGES * STREAM_PAGE_FRAMES as u64,
        }))
        .expect("asset")
    {
        Created::Asset(asset) => StreamSourceKey::new(91, asset),
        other => panic!("unexpected asset result: {other:?}"),
    }
}

/// An endpoint with a test-owned worker that publishes each request exactly
/// `LATENCY` callbacks after it was queued, recycling returned buffers.
struct SlowWorker {
    endpoint: Endpoint,
    requests: Consumer<PageRequest>,
    ready: Producer<Box<PageBuffer>>,
    returns: Consumer<Box<PageBuffer>>,
    in_flight: VecDeque<(u64, ResourcePageKey)>,
    max_in_flight: usize,
}

impl SlowWorker {
    fn new(cache_pages: usize, key: StreamSourceKey) -> Self {
        let (request_tx, requests) = RingBuffer::new(4);
        let (ready, ready_rx) = RingBuffer::new(cache_pages);
        let (return_tx, returns) = RingBuffer::new(cache_pages);
        let (_failures, failure_rx) = RingBuffer::new(4);
        let endpoint = Endpoint::new(
            cache_pages,
            4,
            vec![key.into()],
            EndpointQueues {
                request_tx,
                ready_rx,
                return_tx,
                failure_rx,
            },
        )
        .expect("preallocated endpoint");
        Self {
            endpoint,
            requests,
            ready,
            returns,
            in_flight: VecDeque::new(),
            max_in_flight: 0,
        }
    }

    fn work(&mut self, tick: u64) {
        while self.returns.pop().is_ok() {}
        while let Ok(PageRequest(key)) = self.requests.pop() {
            self.in_flight.push_back((tick + LATENCY, key));
        }
        self.max_in_flight = self.max_in_flight.max(self.in_flight.len());
        while self.in_flight.front().is_some_and(|(due, _)| *due <= tick) {
            let Some((_, key)) = self.in_flight.pop_front() else {
                break;
            };
            let mut page = PageBuffer::new().expect("page buffer");
            page.key = Some(key);
            page.valid_frames = STREAM_PAGE_FRAMES;
            page.frames.fill([key.page_index as f32; 2]);
            assert!(
                self.ready.push(page).is_ok(),
                "ready queue sized to the pool"
            );
        }
    }
}

struct Run {
    missed_blocks: u64,
    stats: EndpointStats,
    max_in_flight: usize,
}

/// Play the whole source once in blocks, rendering silence for a missing
/// page (the playhead keeps moving, as the session renderer does).
fn play(cache_pages: usize, lookahead: bool) -> Run {
    let key = source();
    let mut worker = SlowWorker::new(cache_pages, key);
    let total = PAGES * STREAM_PAGE_FRAMES as u64;
    let mut missed_blocks = 0;
    let mut position = 0_u64;
    let mut tick = 0_u64;
    // Page 0 is warmed before Play, as readiness does.
    worker.endpoint.request_page(key, 0);
    while worker.endpoint.page(key, 0).is_none() {
        worker.work(tick);
        worker.endpoint.pump_ready(4);
        tick += 1;
    }
    let warm_misses = worker.endpoint.stats().misses;
    while position < total {
        worker.work(tick);
        worker.endpoint.pump_ready(4);
        let page_index = position / STREAM_PAGE_FRAMES as u64;
        let offset = (position % STREAM_PAGE_FRAMES as u64) as usize;
        match worker.endpoint.page(key, page_index) {
            Some(page) => assert_eq!(page.frames[offset], [page_index as f32; 2]),
            None => {
                missed_blocks += 1;
                worker.endpoint.request_page(key, page_index);
            }
        }
        let read_to = offset + BLOCK;
        if lookahead && read_to >= STREAM_PAGE_FRAMES / 2 && page_index + 1 < PAGES {
            worker.endpoint.prefetch_page(key, page_index + 1);
        }
        position += BLOCK as u64;
        tick += 1;
    }
    let mut stats = worker.endpoint.stats();
    stats.misses -= warm_misses;
    Run {
        missed_blocks,
        stats,
        max_in_flight: worker.max_in_flight,
    }
}

#[test]
fn lookahead_hides_worker_latency_with_bounded_requests() {
    for cache_pages in [3, 4, 8] {
        let demand_only = play(cache_pages, false);
        // Every page after the first is first touched by the playhead and
        // misses for the whole worker latency, plus the block in which the
        // worker first sees the request.
        assert_eq!(
            demand_only.missed_blocks,
            (PAGES - 1) * (LATENCY + 1),
            "pool {cache_pages}"
        );
        let ahead = play(cache_pages, true);
        assert_eq!(ahead.missed_blocks, 0, "pool {cache_pages}");
        assert_eq!(ahead.stats.misses, 0, "pool {cache_pages}");
        // One request per page, never more than one speculative in flight.
        assert_eq!(ahead.stats.queued_requests, PAGES, "pool {cache_pages}");
        assert_eq!(ahead.stats.rejected_requests, 0, "pool {cache_pages}");
        assert_eq!(ahead.max_in_flight, 1, "pool {cache_pages}");
        assert!(
            ahead.stats.prefetched_requests < PAGES,
            "pool {cache_pages}: {:?}",
            ahead.stats
        );
    }
}

fn full_page(key: StreamSourceKey, page_index: u64) -> Box<PageBuffer> {
    let mut page = PageBuffer::new().expect("page buffer");
    page.key = Some(ResourcePageKey {
        source: key.into(),
        page_index,
    });
    page.valid_frames = STREAM_PAGE_FRAMES;
    page
}

#[test]
fn prefetch_yields_to_demand_and_never_evicts_the_read_or_pinned_page() {
    let key = source();
    let mut worker = SlowWorker::new(4, key);
    let endpoint = &mut worker.endpoint;
    // A pending demand request suppresses lookahead.
    endpoint.request_page(key, 7);
    endpoint.prefetch_page(key, 3);
    assert_eq!(endpoint.stats().queued_requests, 1);
    assert_eq!(endpoint.stats().prefetched_requests, 0);
    assert!(worker.requests.pop().is_ok());
    worker.endpoint.pending_remove(ResourcePageKey {
        source: key.into(),
        page_index: 7,
    });
    let endpoint = &mut worker.endpoint;
    // Fill the cache (3 pages): the playhead reads page 1, page 5 is pinned.
    for page_index in [0, 1, 5] {
        assert!(endpoint.insert_ready_with_mask(full_page(key, page_index), 0));
    }
    assert!(endpoint.pin_pages(&[PageKey {
        source: key,
        page_index: 5,
    }]));
    // Cached pages are never re-requested.
    endpoint.prefetch_page(key, 1);
    assert_eq!(endpoint.stats().prefetched_requests, 0);
    // Scheduling lookahead keeps all resident pages until the worker returns.
    endpoint.prefetch_page(key, 2);
    let cached = |endpoint: &Endpoint, page_index| {
        endpoint
            .cache_lookup(PageKey {
                source: key,
                page_index,
            })
            .is_some()
    };
    assert!(cached(endpoint, 0) && cached(endpoint, 1) && cached(endpoint, 5));
    assert_eq!(endpoint.stats().prefetched_requests, 1);
    assert_eq!(
        worker
            .requests
            .pop()
            .map(|request| request.0.page_index)
            .ok(),
        Some(2)
    );
    assert!(worker.ready.push(full_page(key, 2)).is_ok());
    assert_eq!(worker.endpoint.pump_ready(1), 1);
    assert!(!cached(&worker.endpoint, 0));
    assert!(cached(&worker.endpoint, 1) && cached(&worker.endpoint, 5));
    // With every other page protected nothing is evicted or requested.
    let mut pinned = SlowWorker::new(3, key);
    for page_index in [4, 5] {
        assert!(
            pinned
                .endpoint
                .insert_ready_with_mask(full_page(key, page_index), 0)
        );
    }
    assert!(pinned.endpoint.pin_pages(&[PageKey {
        source: key,
        page_index: 4,
    }]));
    pinned.endpoint.prefetch_page(key, 6);
    assert_eq!(pinned.endpoint.stats().prefetched_requests, 0);
    assert!(pinned.requests.pop().is_err());
    // Unknown sources are ignored without counting a rejection.
    let other = StreamSourceKey::new(92, key.asset());
    pinned.endpoint.prefetch_page(other, 1);
    assert_eq!(pinned.endpoint.stats().rejected_requests, 0);
}

#[cfg(feature = "allocation-probe")]
#[test]
fn prefetch_eviction_and_request_are_allocation_free() {
    let key = source();
    let mut worker = SlowWorker::new(3, key);
    for page_index in [0, 1] {
        assert!(
            worker
                .endpoint
                .insert_ready_with_mask(full_page(key, page_index), 0)
        );
    }
    let info = allocation_counter::measure(|| {
        worker.endpoint.prefetch_page(key, 2);
        worker.endpoint.prefetch_page(key, 3);
    });
    assert_eq!(
        (
            info.count_total,
            info.bytes_total,
            info.count_current,
            info.bytes_current
        ),
        (0, 0, 0, 0)
    );
    assert_eq!(worker.endpoint.stats().prefetched_requests, 1);
}

#[test]
fn ready_lookahead_waits_for_demand_and_yields_its_buffer_to_a_missing_page() {
    let key = source();
    let mut worker = SlowWorker::new(3, key);
    for index in [0, 1] {
        assert!(
            worker
                .endpoint
                .insert_ready_with_mask(full_page(key, index), 0)
        );
    }
    worker.endpoint.prefetch_page(key, 2);
    assert_eq!(worker.requests.pop().unwrap().0.page_index, 2);
    assert!(worker.ready.push(full_page(key, 2)).is_ok());
    let current = [crate::StreamResourceExtent {
        source: key.into(),
        page_index: 1,
        start: 0,
        end: 1,
    }];
    worker.endpoint.protect_present(16, &current);
    #[cfg(feature = "allocation-probe")]
    let allocation = allocation_counter::measure(|| {
        assert_eq!(
            worker.endpoint.pump_ready_for_pending(3, &[(16, &current)]),
            0
        );
    });
    #[cfg(not(feature = "allocation-probe"))]
    assert_eq!(
        worker.endpoint.pump_ready_for_pending(3, &[(16, &current)]),
        0
    );
    #[cfg(feature = "allocation-probe")]
    assert_eq!(
        (
            allocation.count_total,
            allocation.bytes_total,
            allocation.count_current,
            allocation.bytes_current
        ),
        (0, 0, 0, 0)
    );
    assert!(worker.endpoint.ready_rx.peek().is_ok_and(|page| {
        page.key
            == Some(ResourcePageKey {
                source: key.into(),
                page_index: 2,
            })
    }));
    assert!(worker.endpoint.has_extent(current[0]));
    assert!(worker.returns.pop().is_err());

    let missing = [crate::StreamResourceExtent {
        page_index: 3,
        ..current[0]
    }];
    assert_eq!(
        worker.endpoint.pump_ready_for_pending(3, &[(16, &missing)]),
        0
    );
    assert_eq!(worker.returns.pop().unwrap().key.unwrap().page_index, 2);
    worker.endpoint.request_page(key, 3);
    assert_eq!(worker.requests.pop().unwrap().0.page_index, 3);
    assert!(worker.ready.push(full_page(key, 3)).is_ok());
    assert_eq!(
        worker.endpoint.pump_ready_for_pending(3, &[(16, &missing)]),
        1
    );
    assert!(worker.endpoint.has_extent(missing[0]));
    assert!(worker.endpoint.has_extent(current[0]));
}

#[test]
fn ready_lookahead_is_installed_when_exactly_demanded() {
    let key = source();
    let mut worker = SlowWorker::new(3, key);
    for index in [0, 1] {
        assert!(
            worker
                .endpoint
                .insert_ready_with_mask(full_page(key, index), 0)
        );
    }
    worker.endpoint.prefetch_page(key, 2);
    assert_eq!(worker.requests.pop().unwrap().0.page_index, 2);
    assert!(worker.ready.push(full_page(key, 2)).is_ok());
    let demanded = [crate::StreamResourceExtent {
        source: key.into(),
        page_index: 2,
        start: 0,
        end: 1,
    }];
    assert_eq!(
        worker
            .endpoint
            .pump_ready_for_pending(3, &[(16, &demanded)]),
        1
    );
    assert!(worker.endpoint.has_extent(demanded[0]));
    assert_eq!(worker.endpoint.pending_count, 0);
    assert!(worker.endpoint.prefetch_keys.is_empty());
}

#[test]
fn unrelated_queued_demand_cannot_be_blocked_by_ready_lookahead() {
    let key = source();
    let mut worker = SlowWorker::new(3, key);
    for index in [0, 1] {
        assert!(
            worker
                .endpoint
                .insert_ready_with_mask(full_page(key, index), 0)
        );
    }
    worker.endpoint.prefetch_page(key, 2);
    assert_eq!(worker.requests.pop().unwrap().0.page_index, 2);
    assert!(worker.ready.push(full_page(key, 2)).is_ok());
    worker.endpoint.request_page(key, 3);
    assert_eq!(worker.requests.pop().unwrap().0.page_index, 3);
    let resident = [crate::StreamResourceExtent {
        source: key.into(),
        page_index: 1,
        start: 0,
        end: 1,
    }];
    assert_eq!(
        worker
            .endpoint
            .pump_ready_for_pending(3, &[(16, &resident)]),
        0
    );
    assert_eq!(worker.returns.pop().unwrap().key.unwrap().page_index, 2);
    assert!(worker.endpoint.prefetch_keys.is_empty());
    assert_eq!(worker.endpoint.pending_count, 1);
}

#[test]
fn direct_missing_demand_releases_ready_lookahead_before_requesting_worker() {
    let key = source();
    let mut worker = SlowWorker::new(3, key);
    for index in [0, 1] {
        assert!(
            worker
                .endpoint
                .insert_ready_with_mask(full_page(key, index), 0)
        );
    }
    worker.endpoint.prefetch_page(key, 2);
    assert_eq!(worker.requests.pop().unwrap().0.page_index, 2);
    assert!(worker.ready.push(full_page(key, 2)).is_ok());
    #[cfg(feature = "allocation-probe")]
    let allocation = allocation_counter::measure(|| worker.endpoint.request_page(key, 3));
    #[cfg(not(feature = "allocation-probe"))]
    worker.endpoint.request_page(key, 3);
    #[cfg(feature = "allocation-probe")]
    assert_eq!(
        (
            allocation.count_total,
            allocation.bytes_total,
            allocation.count_current,
            allocation.bytes_current
        ),
        (0, 0, 0, 0)
    );
    assert_eq!(worker.returns.pop().unwrap().key.unwrap().page_index, 2);
    assert_eq!(worker.requests.pop().unwrap().0.page_index, 3);
    assert!(worker.endpoint.prefetch_keys.is_empty());
}

#[test]
fn cancelled_coalesced_demand_does_not_evict_a_resident_page() {
    let key = source();
    let mut worker = SlowWorker::new(3, key);
    for index in [0, 1] {
        assert!(
            worker
                .endpoint
                .insert_ready_with_mask(full_page(key, index), 0)
        );
    }
    worker.endpoint.prefetch_page(key, 2);
    assert_eq!(worker.requests.pop().unwrap().0.page_index, 2);
    // A readiness intent for the prefetched page coalesces with its worker request.
    worker.endpoint.queue_readiness_demand(
        ResourcePageKey {
            source: key.into(),
            page_index: 2,
        },
        16,
    );
    worker.endpoint.cancel_readiness_demand(16);
    // Before the worker returns, that intent is cancelled and current audio
    // again needs only page 1; page 0 is resident for a later loop boundary.
    assert!(worker.ready.push(full_page(key, 2)).is_ok());
    let current = [crate::StreamResourceExtent {
        source: key.into(),
        page_index: 1,
        start: 0,
        end: 1,
    }];
    worker.endpoint.protect_present(16, &current);
    worker.endpoint.pump_ready_for_pending(3, &[(16, &current)]);
    assert!(worker.endpoint.has_extent(current[0]));
    assert!(
        worker.endpoint.has_extent(crate::StreamResourceExtent {
            page_index: 0,
            ..current[0]
        }),
        "cancelled lookahead evicted a resident future page"
    );
}

#[test]
fn coalesced_direct_demand_survives_competing_request() {
    let key = source();
    let mut worker = SlowWorker::new(3, key);
    for index in [0, 1] {
        assert!(
            worker
                .endpoint
                .insert_ready_with_mask(full_page(key, index), 0)
        );
    }
    worker.endpoint.prefetch_page(key, 2);
    assert_eq!(worker.requests.pop().unwrap().0.page_index, 2);
    worker.endpoint.request_page(key, 2);
    assert!(worker.ready.push(full_page(key, 2)).is_ok());
    worker.endpoint.request_page(key, 3);
    assert_eq!(worker.endpoint.pump_ready(1), 1);
    assert!(worker.endpoint.page(key, 2).is_some());
    assert_eq!(worker.requests.pop().unwrap().0.page_index, 3);
}

#[test]
fn competing_demand_preserves_a_page_still_wanted_by_another_role() {
    let key = source();
    let mut worker = SlowWorker::new(3, key);
    worker.endpoint.prefetch_page(key, 2);
    assert_eq!(worker.requests.pop().unwrap().0.page_index, 2);
    let page = ResourcePageKey {
        source: key.into(),
        page_index: 2,
    };
    worker.endpoint.queue_readiness_demand(page, 16);
    worker.endpoint.queue_readiness_demand(page, 32);
    worker.endpoint.cancel_readiness_demand(16);
    assert!(worker.ready.push(full_page(key, 2)).is_ok());
    worker.endpoint.request_page(key, 3);
    assert!(
        worker
            .endpoint
            .ready_rx
            .peek()
            .is_ok_and(|ready| ready.key == Some(page))
    );
    assert_eq!(worker.requests.pop().unwrap().0.page_index, 3);
}

#[test]
fn concurrent_multitrack_lookahead_admits_16_aligned_sources_without_misses_or_overflow() {
    const TRACKS: usize = 16;
    const MULTI_PAGES: u64 = 6;
    const POOL_PAGES: usize = 48;
    const REQ_CAP: usize = 64;

    let mut editor = Editor::new(Project::new(48_000).expect("project"), 4).expect("editor");
    let mut keys = Vec::with_capacity(TRACKS);
    for idx in 0..TRACKS {
        let Created::Asset(asset) = editor
            .execute(Command::from(hex_project::ClipCommand::AddAsset {
                path: format!("track-{idx}.wav").into(),
                sample_rate: 48_000,
                frames: MULTI_PAGES * STREAM_PAGE_FRAMES as u64,
            }))
            .expect("asset")
        else {
            panic!("expected asset");
        };
        keys.push(StreamSourceKey::new(91, asset));
    }
    let mut resource_keys: Vec<StreamResourceKey> = keys.iter().map(|&k| k.into()).collect();
    resource_keys.sort_unstable();

    let (request_tx, mut requests) = RingBuffer::new(REQ_CAP);
    let (mut ready, ready_rx) = RingBuffer::new(POOL_PAGES);
    let (return_tx, mut returns) = RingBuffer::new(POOL_PAGES);
    let (_failures, failure_rx) = RingBuffer::new(REQ_CAP);
    let mut endpoint = Endpoint::new(
        POOL_PAGES,
        REQ_CAP,
        resource_keys,
        EndpointQueues {
            request_tx,
            ready_rx,
            return_tx,
            failure_rx,
        },
    )
    .expect("preallocated endpoint");

    let quoted = Endpoint::requested_data(POOL_PAGES, REQ_CAP, TRACKS).unwrap();
    assert_eq!(quoted.prefetch_keys.capacity, TRACKS);
    assert_eq!(
        endpoint.data_footprint().prefetch_keys,
        quoted.prefetch_keys
    );

    // Preallocate the exact worker pool so any buffer over-commitment panics.
    let mut free_pages: Vec<Box<PageBuffer>> = (0..POOL_PAGES)
        .map(|_| PageBuffer::new().expect("page buffer"))
        .collect();
    let mut in_flight: VecDeque<(u64, ResourcePageKey)> = VecDeque::new();
    let mut max_in_flight = 0usize;

    let mut step_worker = |tick: u64| {
        while let Ok(page) = returns.pop() {
            free_pages.push(page);
        }
        while let Ok(PageRequest(key)) = requests.pop() {
            in_flight.push_back((tick + LATENCY, key));
        }
        max_in_flight = max_in_flight.max(in_flight.len());
        while in_flight.front().is_some_and(|(due, _)| *due <= tick) {
            let Some((_, key)) = in_flight.pop_front() else {
                break;
            };
            let mut page = free_pages
                .pop()
                .expect("concurrent prefetch must never exhaust worker page pool");
            page.key = Some(key);
            page.valid_frames = STREAM_PAGE_FRAMES;
            page.frames.fill([key.page_index as f32; 2]);
            assert!(ready.push(page).is_ok(), "ready queue sized to pool");
        }
    };

    // Warm page 0 for all 16 tracks before playback starts.
    let mut tick = 0_u64;
    for &key in &keys {
        endpoint.request_page(key, 0);
    }
    while keys.iter().any(|&key| endpoint.page(key, 0).is_none()) {
        step_worker(tick);
        endpoint.pump_ready(POOL_PAGES);
        tick += 1;
    }
    let warm_misses = endpoint.stats().misses;
    let total = MULTI_PAGES * STREAM_PAGE_FRAMES as u64;
    let mut position = 0_u64;
    let mut missed_blocks = 0_u64;

    while position < total {
        step_worker(tick);
        endpoint.pump_ready(POOL_PAGES);
        let page_index = position / STREAM_PAGE_FRAMES as u64;
        let offset = (position % STREAM_PAGE_FRAMES as u64) as usize;
        // Pin active pages for the current render window, as real playback does.
        let active_extents: Vec<crate::StreamResourceExtent> = keys
            .iter()
            .map(|&k| crate::StreamResourceExtent {
                source: k.into(),
                page_index,
                start: 0,
                end: STREAM_PAGE_FRAMES,
            })
            .collect();
        endpoint.replace_protection(1, &active_extents);

        for &key in &keys {
            match endpoint.page(key, page_index) {
                Some(page) => assert_eq!(page.frames[offset], [page_index as f32; 2]),
                None => {
                    missed_blocks += 1;
                    endpoint.request_page(key, page_index);
                }
            }
        }
        let read_to = offset + BLOCK;
        if read_to >= STREAM_PAGE_FRAMES / 2 && page_index + 1 < MULTI_PAGES {
            #[cfg(feature = "allocation-probe")]
            let info = allocation_counter::measure(|| {
                for &key in &keys {
                    endpoint.prefetch_page(key, page_index + 1);
                }
            });
            #[cfg(not(feature = "allocation-probe"))]
            for &key in &keys {
                endpoint.prefetch_page(key, page_index + 1);
            }
            #[cfg(feature = "allocation-probe")]
            assert_eq!(
                (
                    info.count_total,
                    info.bytes_total,
                    info.count_current,
                    info.bytes_current
                ),
                (0, 0, 0, 0)
            );
            // Per-source cap remains 1: while page_index + 1 is pending on source 0,
            // queuing page_index + 2 on source 0 is ignored.
            if page_index + 2 < MULTI_PAGES
                && endpoint.test_speculative_request(ResourcePageKey {
                    source: keys[0].into(),
                    page_index: page_index + 1,
                })
            {
                let before = endpoint.stats().prefetched_requests;
                endpoint.prefetch_page(keys[0], page_index + 2);
                assert_eq!(endpoint.stats().prefetched_requests, before);
            }
        }
        position += BLOCK as u64;
        tick += 1;
    }

    let stats = endpoint.stats();
    assert_eq!(missed_blocks, 0);
    assert_eq!(stats.misses - warm_misses, 0);
    assert_eq!(stats.rejected_requests, 0);
    assert!(
        max_in_flight >= TRACKS,
        "expected >= {TRACKS} concurrent in-flight prefetches, got {max_in_flight}"
    );
}

#[test]
fn forty_seven_source_adaptive_lookahead_absorbs_burst_io_stalls_without_misses() {
    const TRACKS: usize = 47;
    const MULTI_PAGES: u64 = 24;
    const POOL_PAGES: usize = 1024;
    const REQ_CAP: usize = 2048;
    const SMALL_BLOCK: usize = 128;
    const LOOKAHEAD: u64 = 8;
    // Simulate external USB APFS burst latency: every 4th page batch stalls
    // for 76 callbacks (~220 ms at 44.1 kHz / 128 frames), while warm batches
    // complete in 2 callbacks (~5.8 ms).
    const BURST_LATENCY: u64 = 76;
    const WARM_LATENCY: u64 = 2;

    let mut editor = Editor::new(Project::new(44_100).expect("project"), 64).expect("editor");
    let mut keys = Vec::with_capacity(TRACKS);
    for idx in 0..TRACKS {
        let Created::Asset(asset) = editor
            .execute(Command::from(hex_project::ClipCommand::AddAsset {
                path: format!("stem-{idx:02}.wav").into(),
                sample_rate: 44_100,
                frames: MULTI_PAGES * STREAM_PAGE_FRAMES as u64,
            }))
            .expect("asset")
        else {
            panic!("expected asset");
        };
        keys.push(StreamSourceKey::new(91, asset));
    }
    let mut resource_keys: Vec<StreamResourceKey> = keys.iter().map(|&k| k.into()).collect();
    resource_keys.sort_unstable();

    let (request_tx, mut requests) = RingBuffer::new(REQ_CAP);
    let (mut ready, ready_rx) = RingBuffer::new(POOL_PAGES);
    let (return_tx, mut returns) = RingBuffer::new(POOL_PAGES);
    let (_failures, failure_rx) = RingBuffer::new(POOL_PAGES);
    let mut endpoint = Endpoint::new(
        POOL_PAGES,
        REQ_CAP,
        resource_keys,
        EndpointQueues {
            request_tx,
            ready_rx,
            return_tx,
            failure_rx,
        },
    )
    .expect("preallocated endpoint");

    // Preallocate the exact worker pool so buffer over-commitment panics.
    let mut free_pages: Vec<Box<PageBuffer>> = (0..POOL_PAGES)
        .map(|_| PageBuffer::new().expect("page buffer"))
        .collect();
    let mut in_flight: VecDeque<(u64, ResourcePageKey)> = VecDeque::new();
    let mut max_in_flight = 0usize;
    let mut active_extents = Vec::with_capacity(TRACKS);

    let mut step_worker = |tick: u64| {
        while let Ok(page) = returns.pop() {
            free_pages.push(page);
        }
        while let Ok(PageRequest(key)) = requests.pop() {
            let latency = if key.page_index > 0 && key.page_index.is_multiple_of(4) {
                BURST_LATENCY
            } else {
                WARM_LATENCY
            };
            in_flight.push_back((tick + latency, key));
        }
        max_in_flight = max_in_flight.max(in_flight.len());
        while in_flight.front().is_some_and(|(due, _)| *due <= tick) {
            let Some((_, key)) = in_flight.pop_front() else {
                break;
            };
            let mut page = free_pages
                .pop()
                .expect("adaptive lookahead must never exhaust worker page pool");
            page.key = Some(key);
            page.valid_frames = STREAM_PAGE_FRAMES;
            page.frames.fill([key.page_index as f32; 2]);
            assert!(ready.push(page).is_ok(), "ready queue sized to pool");
        }
    };

    // Warm page 0 for all 47 tracks before playback begins.
    let mut tick = 0_u64;
    for &key in &keys {
        endpoint.request_page(key, 0);
    }
    while keys.iter().any(|&key| endpoint.page(key, 0).is_none()) {
        step_worker(tick);
        endpoint.pump_ready(128);
        tick += 1;
    }
    let warm_misses = endpoint.stats().misses;
    let total = MULTI_PAGES * STREAM_PAGE_FRAMES as u64;
    let mut position = 0_u64;
    let mut missed_blocks = 0_u64;

    while position < total {
        step_worker(tick);
        endpoint.pump_ready(128);
        let page_index = position / STREAM_PAGE_FRAMES as u64;
        let offset = (position % STREAM_PAGE_FRAMES as u64) as usize;
        active_extents.clear();
        active_extents.extend(keys.iter().map(|&k| crate::StreamResourceExtent {
            source: k.into(),
            page_index,
            start: 0,
            end: STREAM_PAGE_FRAMES,
        }));
        endpoint.replace_protection(1, &active_extents);

        for &key in &keys {
            match endpoint.page(key, page_index) {
                Some(page) => assert_eq!(page.frames[offset], [page_index as f32; 2]),
                None => {
                    missed_blocks += 1;
                    endpoint.request_page(key, page_index);
                }
            }
        }
        // Immediate adaptive multi-page lookahead from the very first callback
        // of each page: queue the nearest missing page up to 8 pages ahead.
        let end = MULTI_PAGES.min(page_index + 1 + LOOKAHEAD);
        #[cfg(feature = "allocation-probe")]
        let info = allocation_counter::measure(|| {
            for &key in &keys {
                if let Some(next) = ((page_index + 1)..end).find(|&p| {
                    !endpoint.has_extent(crate::StreamResourceExtent {
                        source: key.into(),
                        page_index: p,
                        start: 0,
                        end: 1,
                    })
                }) {
                    endpoint.prefetch_page(key, next);
                }
            }
        });
        #[cfg(not(feature = "allocation-probe"))]
        for &key in &keys {
            if let Some(next) = ((page_index + 1)..end).find(|&p| {
                !endpoint.has_extent(crate::StreamResourceExtent {
                    source: key.into(),
                    page_index: p,
                    start: 0,
                    end: 1,
                })
            }) {
                endpoint.prefetch_page(key, next);
            }
        }
        #[cfg(feature = "allocation-probe")]
        assert_eq!(
            (
                info.count_total,
                info.bytes_total,
                info.count_current,
                info.bytes_current
            ),
            (0, 0, 0, 0)
        );
        position += SMALL_BLOCK as u64;
        tick += 1;
    }

    let stats = endpoint.stats();
    assert_eq!(missed_blocks, 0);
    assert_eq!(stats.misses - warm_misses, 0);
    assert_eq!(stats.rejected_requests, 0);
    assert!(max_in_flight >= TRACKS);
}

#[test]
fn full_cache_with_lru_headroom_installs_ready_prefetch_during_pending_pump() {
    let key = source();
    // 16-page pool (max_cached_pages = 15): fill the cache completely, pin the
    // current reading page (14), leaving 14 unpinned LRU pages of headroom.
    let mut worker = SlowWorker::new(16, key);
    for page_index in 0..15 {
        assert!(
            worker
                .endpoint
                .insert_ready_with_mask(full_page(key, page_index), 0)
        );
    }
    let current = [crate::StreamResourceExtent {
        source: key.into(),
        page_index: 14,
        start: 0,
        end: 1,
    }];
    worker.endpoint.protect_present(16, &current);

    // Queue a single speculative prefetch (pending_count == 1) and complete it.
    worker.endpoint.prefetch_page(key, 15);
    assert_eq!(worker.requests.pop().unwrap().0.page_index, 15);
    assert!(worker.ready.push(full_page(key, 15)).is_ok());

    // With ample unpinned LRU headroom and no missing demand, pumping during
    // readiness service must install page 15 into the cache and clear its
    // pending slot so adaptive lookahead can immediately queue page 16.
    assert_eq!(
        worker
            .endpoint
            .pump_ready_for_pending(16, &[(16, &current)]),
        1,
        "full cache with ample unpinned headroom must not trap ready lookahead in ready_rx"
    );
    assert!(worker.endpoint.has_extent(crate::StreamResourceExtent {
        source: key.into(),
        page_index: 15,
        start: 0,
        end: 1,
    }));
    assert!(worker.endpoint.prefetch_keys.is_empty());

    // Follow-up lookahead for page 16 must now be accepted immediately.
    worker.endpoint.prefetch_page(key, 16);
    assert_eq!(worker.requests.pop().unwrap().0.page_index, 16);
}

#[test]
fn prefetch_hit_refreshes_lru_position_before_eviction() {
    let key = source();
    let mut worker = SlowWorker::new(8, key);
    for page_index in 0..7 {
        assert!(
            worker
                .endpoint
                .insert_ready_with_mask(full_page(key, page_index), 0)
        );
    }
    let current = [crate::StreamResourceExtent {
        source: key.into(),
        page_index: 6,
        start: 0,
        end: 1,
    }];
    worker.endpoint.protect_present(16, &current);
    // Page 0 is currently at the LRU head (oldest). Touching it via prefetch
    // (as upcoming loop-wrap lookahead does) must move it to MRU so the next
    // eviction reclaims page 1 instead of page 0.
    worker.endpoint.prefetch_page(key, 0);
    assert_eq!(worker.endpoint.stats().prefetched_requests, 0);
    worker.endpoint.prefetch_page(key, 7);
    assert_eq!(worker.requests.pop().unwrap().0.page_index, 7);
    assert!(worker.ready.push(full_page(key, 7)).is_ok());
    assert_eq!(
        worker.endpoint.pump_ready_for_pending(8, &[(16, &current)]),
        1
    );
    assert!(
        worker.endpoint.has_extent(crate::StreamResourceExtent {
            source: key.into(),
            page_index: 0,
            start: 0,
            end: 1,
        }),
        "LRU-refreshed upcoming page 0 must survive eviction"
    );
    assert!(!worker.endpoint.has_extent(crate::StreamResourceExtent {
        source: key.into(),
        page_index: 1,
        start: 0,
        end: 1,
    }));
}

#[test]
fn cancelling_readiness_originated_demand_decrements_demand_pending_count() {
    let key = source();
    let mut worker = SlowWorker::new(8, key);
    let page0 = ResourcePageKey {
        source: key.into(),
        page_index: 0,
    };
    let page1 = ResourcePageKey {
        source: key.into(),
        page_index: 1,
    };
    // Queue a readiness-only demand (no direct demand flag, mask = 1).
    worker.endpoint.queue_readiness_demand(page0, 1);
    assert_eq!(worker.endpoint.demand_pending_count, 1);
    // While demand_pending_count > 0, speculative prefetch is blocked.
    worker.endpoint.prefetch_page(key, 1);
    assert_eq!(worker.endpoint.stats().prefetched_requests, 0);

    // Cancelling the sole readiness mask must decrement demand_pending_count to 0
    // so speculative lookahead is immediately unblocked.
    worker.endpoint.cancel_readiness_demand(1);
    assert_eq!(worker.endpoint.demand_pending_count, 0);
    worker.endpoint.prefetch_page(key, page1.page_index);
    assert_eq!(worker.endpoint.stats().prefetched_requests, 1);
}
