use super::*;
use hex_project::{Command, Created, Editor, Project};
use rtrb::RingBuffer;
use std::collections::BTreeMap;

fn source() -> StreamSourceKey {
    let mut editor = Editor::new(Project::new(48_000).expect("project"), 4).expect("editor");
    match editor
        .execute(Command::from(hex_project::ClipCommand::AddAsset {
            path: "endpoint-test.wav".into(),
            sample_rate: 48_000,
            frames: 4096,
        }))
        .expect("asset")
    {
        Created::Asset(asset) => StreamSourceKey::new(73, asset),
        other => panic!("unexpected asset result: {other:?}"),
    }
}

struct TestEndpoint {
    endpoint: Endpoint,
    requests: Consumer<PageRequest>,
    ready: Producer<Box<PageBuffer>>,
    returns: Consumer<Box<PageBuffer>>,
    #[cfg(feature = "allocation-probe")]
    failures: Producer<StreamFailure>,
}

fn endpoint(cache_pages: usize, request_capacity: usize, return_capacity: usize) -> TestEndpoint {
    let key = source();
    let (request_tx, requests) = RingBuffer::new(request_capacity);
    let (ready, ready_rx) = RingBuffer::new(cache_pages);
    let (return_tx, returns) = RingBuffer::new(return_capacity);
    let (failures, failure_rx) = RingBuffer::new(request_capacity.max(1));
    #[cfg(not(feature = "allocation-probe"))]
    let _ = failures;
    let endpoint = Endpoint::new(
        cache_pages,
        request_capacity,
        vec![key.into()],
        EndpointQueues {
            request_tx,
            ready_rx,
            return_tx,
            failure_rx,
        },
    )
    .expect("preallocated endpoint");
    TestEndpoint {
        endpoint,
        requests,
        ready,
        returns,
        #[cfg(feature = "allocation-probe")]
        failures,
    }
}

fn colliding_pages(source: StreamSourceKey, mask: usize, count: usize) -> Vec<PageKey> {
    let mut by_slot = BTreeMap::<usize, Vec<PageKey>>::new();
    for page_index in 0..100_000_u64 {
        let key = PageKey { source, page_index };
        let group = by_slot.entry(page_slot(key, mask)).or_default();
        group.push(key);
        if group.len() == count {
            return group.clone();
        }
    }
    panic!("could not produce deterministic hash collisions");
}

fn colliding_at_home(
    source: StreamSourceKey,
    mask: usize,
    home: usize,
    count: usize,
) -> Vec<PageKey> {
    let mut keys = Vec::with_capacity(count);
    for page_index in 0..100_000_u64 {
        let key = PageKey { source, page_index };
        if page_slot(key, mask) == home {
            keys.push(key);
            if keys.len() == count {
                return keys;
            }
        }
    }
    panic!("could not produce enough deterministic wraparound collisions");
}

fn page(key: PageKey) -> Box<PageBuffer> {
    let mut page = PageBuffer::new().expect("page buffer");
    page.key = Some(key.into());
    page.valid_frames = 1;
    page.frames[0] = [key.page_index as f32, -(key.page_index as f32)];
    page
}

#[test]
fn fade_lookahead_only_accepts_its_exact_reply_and_never_evicts() {
    let mut test = endpoint(3, 4, 4);
    let source = source();
    let key = |page_index| PageKey { source, page_index };
    let extent = |page_index| crate::StreamResourceExtent {
        source: source.into(),
        page_index,
        start: 0,
        end: 1,
    };
    assert!(test.endpoint.insert_ready(page(key(0))));
    test.endpoint.replace_protection(1, &[extent(0)]);
    assert!(!test.endpoint.prewarm_fade_extent(extent(1), None, 1));
    assert_eq!(test.requests.pop().unwrap().0, key(1).into());
    assert!(test.ready.push(page(key(1))).is_ok());
    assert!(!test.endpoint.prewarm_fade_extent(extent(2), None, 1));
    assert!(!test.endpoint.has_extent(extent(1)));
    assert!(test.requests.pop().is_err());
    assert!(test.endpoint.prewarm_fade_extent(extent(1), None, 1));
    assert!(!test.endpoint.prewarm_fade_extent(extent(2), None, 1));
    assert!(test.endpoint.has_extent(extent(0)));
    assert!(test.requests.pop().is_err());
    test.endpoint.reclaim_for_missing(1, 1);
    assert!(test.endpoint.has_extent(extent(0)));
    assert!(
        !test.endpoint.has_extent(extent(1)),
        "unclaimed lookahead stays evictable"
    );
}

#[test]
fn full_cache_fade_lookahead_preserves_pins_and_other_wanted_extents() {
    let mut test = endpoint(5, 4, 4);
    let source = source();
    let key = |page_index| PageKey { source, page_index };
    let extent = |page_index| crate::StreamResourceExtent {
        source: source.into(),
        page_index,
        start: 0,
        end: 1,
    };
    for index in 0..4 {
        assert!(test.endpoint.insert_ready(page(key(index))));
    }
    test.endpoint
        .replace_protection(RENDER_HOLD_PIN, &[extent(0)]);
    test.endpoint.replace_protection(2, &[extent(1)]);
    let projected = [extent(2), extent(4)];
    let pending = [extent(3)];
    assert!(
        !test
            .endpoint
            .prewarm_fade_extent(extent(4), Some(&[&projected, &pending]), 1)
    );
    assert!(test.requests.pop().is_err());
    assert!((0..4).all(|index| test.endpoint.has_extent(extent(index))));
    assert!(
        !test
            .endpoint
            .prewarm_fade_extent(extent(4), Some(&[&projected]), 1)
    );
    assert_eq!(test.requests.pop().unwrap().0, key(4).into());
    assert!((0..3).all(|index| test.endpoint.has_extent(extent(index))));
    assert!(!test.endpoint.has_extent(extent(3)));
    assert!(test.ready.push(page(key(4))).is_ok());
    assert!(
        test.endpoint
            .prewarm_fade_extent(extent(4), Some(&[&projected]), 1)
    );
}

#[test]
#[cfg(feature = "allocation-probe")]
fn outgoing_prefetch_failure_keeps_only_the_revision_that_queued_it() {
    let mut test = endpoint(3, 4, 4);
    let source = source();
    let key = |page_index| PageKey { source, page_index };
    let failure = |page_index| StreamFailure {
        key: source.into(),
        page_index,
        kind: crate::StreamFailureKind::DecodeFailed,
    };
    let extent = crate::StreamResourceExtent {
        source: source.into(),
        page_index: 1,
        start: 0,
        end: 1,
    };
    assert!(!test.endpoint.prewarm_fade_extent(extent, None, 17));
    assert_eq!(test.requests.pop().unwrap().0, key(1).into());
    assert!(!test.endpoint.prewarm_fade_extent(extent, None, 18));
    assert!(test.requests.pop().is_err());
    assert!(test.failures.push(failure(2)).is_ok());
    assert_eq!(
        test.endpoint.take_failure_with_outgoing_revision(),
        Some((failure(2), None))
    );
    assert!(test.failures.push(failure(1)).is_ok());
    assert_eq!(
        test.endpoint.take_failure_with_outgoing_revision(),
        Some((failure(1), Some(17)))
    );
    test.endpoint.request_page(source, 1);
    assert_eq!(test.requests.pop().unwrap().0, key(1).into());
    assert!(test.failures.push(failure(1)).is_ok());
    assert_eq!(
        test.endpoint.take_failure_with_outgoing_revision(),
        Some((failure(1), None))
    );
}

#[test]
fn same_asset_derived_identities_do_not_alias_in_page_cache() {
    let mut test = endpoint(8, 8, 8);
    let raw = source();
    let up =
        StreamSourceKey::plain_pitch(73, raw.asset(), 700, hex_project::WarpResampler::V2).unwrap();
    let down = StreamSourceKey::plain_pitch(73, raw.asset(), -700, hex_project::WarpResampler::V2)
        .unwrap();
    let metadata = hex_engine::StreamedSourceMetadata::new(
        raw,
        48_000,
        48_000,
        4096,
        4096,
        hex_project::IDENTITY_CONVERSION,
        [7; 32],
    )
    .unwrap();
    let map = |source_end| {
        hex_warp::TimeMap::new(
            vec![hex_warp::MapSegment {
                output_start: 0,
                output_end: 4096,
                source_start_q32: 0,
                source_end_q32: source_end,
            }],
            4096,
        )
        .unwrap()
    };
    let a = hex_engine::RepitchStreamIdentity::new(
        &metadata,
        &map(4096_i128 << 32),
        hex_warp::Resampler::V2,
    )
    .unwrap();
    let b = hex_engine::RepitchStreamIdentity::new(
        &metadata,
        &map(2048_i128 << 32),
        hex_warp::Resampler::V2,
    )
    .unwrap();
    let warped = StreamSourceKey::repitch(a);
    let other_warp = StreamSourceKey::repitch(b);
    let entries = [
        (raw, 1.0),
        (up, 2.0),
        (down, 3.0),
        (warped, 4.0),
        (other_warp, 5.0),
    ];
    test.endpoint.source_keys = entries.iter().map(|(key, _)| (*key).into()).collect();
    test.endpoint.source_keys.sort_unstable();
    for (key, _) in entries {
        test.endpoint.request_page(key, 0);
    }
    for (key, _) in entries {
        assert_eq!(
            test.requests.pop().unwrap().0,
            PageKey {
                source: key,
                page_index: 0
            }
            .into()
        );
    }
    assert!(test.requests.pop().is_err());
    for (key, value) in entries {
        let mut buffer = page(PageKey {
            source: key,
            page_index: 0,
        });
        buffer.frames[0] = [value, -value];
        assert!(test.endpoint.insert_ready(buffer));
    }
    for (key, value) in entries {
        assert_eq!(
            test.endpoint.page(key, 0).unwrap().frames,
            &[[value, -value]]
        );
    }
}

#[test]
fn cache_open_addressing_preserves_colliding_pages() {
    let mut test = endpoint(4, 4, 4);
    let StreamResourceKey::Audio(source) = test.endpoint.source_keys[0] else {
        panic!("audio fixture")
    };
    let keys = colliding_pages(source, test.endpoint.cache.len() - 1, 3);
    for key in &keys {
        assert!(test.endpoint.insert_ready(page(*key)));
    }
    for key in keys.iter().copied() {
        assert!(test.endpoint.cache_lookup(key).is_some());
        let found = test
            .endpoint
            .page(key.source, key.page_index)
            .expect("colliding cached page");
        assert_eq!(
            found.frames[0],
            [key.page_index as f32, -(key.page_index as f32)]
        );
    }
}

#[test]
fn backward_shift_preserves_pending_coalescing_and_full_request_queue_can_retry() {
    let mut test = endpoint(4, 4, 4);
    let StreamResourceKey::Audio(source) = test.endpoint.source_keys[0] else {
        panic!("audio fixture")
    };
    let keys = colliding_pages(source, test.endpoint.pending_mask, 3);
    for key in &keys {
        test.endpoint.request_page(key.source, key.page_index);
    }
    test.endpoint.pending_remove(keys[1]);
    test.endpoint
        .request_page(keys[2].source, keys[2].page_index);
    assert_eq!(test.endpoint.stats().coalesced_requests, 1);
    assert_eq!(
        test.requests.pop().expect("first request").0,
        keys[0].into()
    );
    assert_eq!(
        test.requests.pop().expect("middle original request").0,
        keys[1].into()
    );
    assert_eq!(
        test.requests.pop().expect("third original request").0,
        keys[2].into()
    );
    assert!(test.requests.pop().is_err());

    // The home slot is the last index, so this cluster crosses the end of
    // the table. Repeated middle deletion must keep the later key
    // discoverable without leaving tombstones behind.
    let mut turnover = endpoint(3, 8, 2);
    let StreamResourceKey::Audio(source) = turnover.endpoint.source_keys[0] else {
        panic!("audio fixture")
    };
    let mask = turnover.endpoint.pending_mask;
    let keys = colliding_at_home(source, mask, mask, 3);
    for _ in 0..512 {
        for key in &keys {
            turnover.endpoint.request_page(key.source, key.page_index);
        }
        turnover.endpoint.pending_remove(keys[1]);
        let before = turnover.endpoint.stats().coalesced_requests;
        turnover
            .endpoint
            .request_page(keys[2].source, keys[2].page_index);
        assert_eq!(turnover.endpoint.stats().coalesced_requests, before + 1);
        for key in &keys {
            assert_eq!(
                turnover.requests.pop().expect("queued request").0,
                (*key).into()
            );
        }
        turnover.endpoint.pending_remove(keys[0]);
        turnover.endpoint.pending_remove(keys[2]);
        assert!(
            turnover
                .endpoint
                .pending
                .iter()
                .all(|slot| matches!(slot, PendingSlot::Empty))
        );
    }
    turnover.endpoint.pending_probe_count.set(0);
    let fresh = PageKey {
        source,
        page_index: 999_999,
    };
    turnover
        .endpoint
        .request_page(fresh.source, fresh.page_index);
    assert_eq!(turnover.endpoint.pending_probe_count.get(), 1);
    assert_eq!(
        turnover.requests.pop().expect("fresh request").0,
        fresh.into()
    );

    let mut full = endpoint(3, 1, 2);
    let StreamResourceKey::Audio(full_source) = full.endpoint.source_keys[0] else {
        panic!("audio fixture")
    };
    let first = PageKey {
        source: full_source,
        page_index: 0,
    };
    let second = PageKey {
        source: full_source,
        page_index: 1,
    };
    full.endpoint.request_page(first.source, first.page_index);
    full.endpoint.request_page(second.source, second.page_index);
    assert_eq!(full.endpoint.stats().queued_requests, 1);
    assert_eq!(full.endpoint.stats().rejected_requests, 1);
    assert_eq!(
        full.requests.pop().expect("drain bounded request").0,
        first.into()
    );
    full.endpoint.request_page(second.source, second.page_index);
    assert_eq!(full.endpoint.stats().queued_requests, 2);
    assert_eq!(
        full.requests.pop().expect("retry after drain").0,
        second.into()
    );
}

#[test]
fn cache_backward_shift_survives_wraparound_turnover_without_dead_entries() {
    let mut test = endpoint(5, 4, 8);
    let StreamResourceKey::Audio(source) = test.endpoint.source_keys[0] else {
        panic!("audio fixture")
    };
    let mask = test.endpoint.cache.len() - 1;
    let keys = colliding_at_home(source, mask, mask, 517);
    let mut live = keys[..4].to_vec();
    for key in &live {
        assert!(test.endpoint.insert_ready(page(*key)));
    }

    for incoming in keys[4..516].iter().copied() {
        assert!(test.endpoint.insert_ready(page(incoming)));
        assert_eq!(test.endpoint.cache_count, 4);
        assert!(test.endpoint.cache_lookup(incoming).is_some());
        live.retain(|key| test.endpoint.cache_lookup(*key).is_some());
        live.push(incoming);
        assert_eq!(live.len(), 4);
        while let Ok(_returned) = test.returns.pop() {}
    }

    for key in &live {
        assert!(test.endpoint.cache_lookup(*key).is_some());
    }
    test.endpoint.cache_probe_count.set(0);
    let absent = keys[516];
    assert!(test.endpoint.cache_lookup(absent).is_none());
    assert_eq!(test.endpoint.cache_probe_count.get(), 5);

    assert_eq!(test.endpoint.return_cached_pages(), 4);
    while let Ok(_returned) = test.returns.pop() {}
    assert_eq!(test.endpoint.cache_count, 0);
    assert!(
        test.endpoint
            .cache
            .iter()
            .all(|slot| matches!(slot, CacheSlot::Empty))
    );
}

#[test]
fn longer_duplicate_can_satisfy_overlapping_pending_extents() {
    let mut test = endpoint(3, 4, 4);
    let StreamResourceKey::Audio(source) = test.endpoint.source_keys[0] else {
        panic!("audio fixture")
    };
    let key = PageKey {
        source,
        page_index: 0,
    };
    let shorter = crate::StreamPageExtent {
        source,
        page_index: 0,
        start: 0,
        end: 7,
    };
    let longer = crate::StreamPageExtent { end: 8, ..shorter };
    let mut first = page(key);
    first.valid_frames = 7;
    assert!(test.endpoint.insert_ready(first));
    test.endpoint.protect_present(16, &[shorter.into()]);
    let mut complete = page(key);
    complete.valid_frames = 8;
    assert!(test.ready.push(complete).is_ok());
    let a = [shorter.into()];
    let b = [longer.into()];
    assert_eq!(
        test.endpoint
            .pump_ready_for_pending(1, &[(16, &a), (32, &b)]),
        1
    );
    assert!(test.endpoint.has_extent(shorter));
    assert!(test.endpoint.has_extent(longer));
    assert!(
        matches!(&test.endpoint.cache[test.endpoint.cache_lookup(key).unwrap()], CacheSlot::Occupied { pinned, .. } if pinned & 48 == 48)
    );
}

#[test]
fn pending_ready_page_survives_later_insertion_in_same_pump() {
    let mut test = endpoint(3, 4, 4);
    let StreamResourceKey::Audio(source) = test.endpoint.source_keys[0] else {
        panic!("audio fixture")
    };
    let key = |page_index| PageKey { source, page_index };
    assert!(test.endpoint.insert_ready(page(key(0))));
    assert!(test.endpoint.insert_ready(page(key(1))));
    let active = crate::StreamPageExtent {
        source,
        page_index: 0,
        start: 0,
        end: 1,
    };
    let pending = crate::StreamPageExtent {
        page_index: 2,
        ..active
    };
    test.endpoint.replace_protection(1, &[active.into()]);
    assert!(test.ready.push(page(key(2))).is_ok());
    assert!(test.ready.push(page(key(3))).is_ok());
    let desired = [pending.into()];
    #[cfg(feature = "allocation-probe")]
    let mut installed = 0;
    #[cfg(feature = "allocation-probe")]
    let allocations = allocation_counter::measure(|| {
        installed = test.endpoint.pump_ready_for_pending(2, &[(16, &desired)])
    });
    #[cfg(not(feature = "allocation-probe"))]
    let installed = test.endpoint.pump_ready_for_pending(2, &[(16, &desired)]);
    #[cfg(feature = "allocation-probe")]
    assert_eq!(
        (
            allocations.count_total,
            allocations.bytes_total,
            allocations.count_current,
            allocations.bytes_current
        ),
        (0, 0, 0, 0)
    );
    assert_eq!(installed, 1);
    assert!(test.endpoint.has_extent(active));
    assert!(test.endpoint.has_extent(pending));
    assert!(test.endpoint.cache_lookup(key(3)).is_none());
    assert!(test.returns.pop().is_ok());
    assert!(test.returns.pop().is_ok());
}

#[test]
fn reclaim_missing_pages_returns_only_unprotected_victims_with_a_bounded_limit() {
    let mut test = endpoint(5, 8, 8);
    let StreamResourceKey::Audio(source) = test.endpoint.source_keys[0] else {
        panic!("audio fixture")
    };
    let keys: Vec<_> = (0..4)
        .map(|page_index| PageKey { source, page_index })
        .collect();
    for key in &keys {
        assert!(test.endpoint.insert_ready(page(*key)));
    }
    let active = crate::StreamPageExtent {
        source,
        page_index: 0,
        start: 0,
        end: 1,
    };
    let pending = crate::StreamPageExtent {
        page_index: 1,
        ..active
    };
    test.endpoint.replace_protection(1, &[active.into()]);
    test.endpoint.protect_present(16, &[pending.into()]);
    #[cfg(feature = "allocation-probe")]
    let allocations = allocation_counter::measure(|| test.endpoint.reclaim_for_missing(2, 1));
    #[cfg(not(feature = "allocation-probe"))]
    test.endpoint.reclaim_for_missing(2, 1);
    #[cfg(feature = "allocation-probe")]
    assert_eq!(
        (
            allocations.count_total,
            allocations.bytes_total,
            allocations.count_current,
            allocations.bytes_current
        ),
        (0, 0, 0, 0)
    );
    assert_eq!(test.endpoint.cache_count, 3);
    assert!(test.endpoint.has_extent(active));
    assert!(test.endpoint.has_extent(pending));
    assert!(test.returns.pop().is_ok());
    test.endpoint.reclaim_for_missing(2, 1);
    assert_eq!(test.endpoint.cache_count, 2);
    assert!(test.endpoint.has_extent(active));
    assert!(test.endpoint.has_extent(pending));
    assert!(test.returns.pop().is_ok());
    test.endpoint.reclaim_for_missing(3, 8);
    assert_eq!(test.endpoint.cache_count, 2);
    assert!(test.returns.pop().is_err());
}

#[test]
fn exact_extent_and_role_checks_refuse_short_wrong_pages_without_replacing_protected_pcm() {
    let mut test = endpoint(3, 4, 4);
    let StreamResourceKey::Audio(source) = test.endpoint.source_keys[0] else {
        panic!("audio fixture")
    };
    let key = PageKey {
        source,
        page_index: 0,
    };
    let extent = crate::StreamPageExtent {
        source,
        page_index: 0,
        start: 0,
        end: 8,
    };
    let mut short = page(key);
    short.valid_frames = 7;
    assert!(test.endpoint.insert_ready(short));
    assert!(!test.endpoint.has_extent(extent));
    assert!(!test.endpoint.has_extent(crate::StreamPageExtent {
        page_index: 1,
        ..extent
    }));
    let mut complete = page(key);
    complete.valid_frames = 8;
    assert!(test.endpoint.insert_ready(complete));
    assert!(test.endpoint.has_extent(extent));
    let index = test.endpoint.cache_lookup(key).unwrap();
    let original = match &test.endpoint.cache[index] {
        CacheSlot::Occupied { page, .. } => page.frames.as_ptr(),
        CacheSlot::Empty => panic!("page"),
    };
    test.endpoint.replace_protection(1, &[extent.into()]);
    test.endpoint.replace_protection(2, &[extent.into()]);
    test.endpoint.replace_protection(1, &[]);
    assert!(matches!(
        test.endpoint.cache[index],
        CacheSlot::Occupied { pinned: 2, .. }
    ));
    let mut short = page(key);
    short.valid_frames = 7;
    assert!(!test.endpoint.insert_ready(short));
    assert!(test.endpoint.has_extent(extent));
    assert!(
        matches!(&test.endpoint.cache[index], CacheSlot::Occupied { page, .. } if page.frames.as_ptr() == original)
    );
    test.endpoint.replace_protection(2, &[]);
    assert!(matches!(
        test.endpoint.cache[index],
        CacheSlot::Occupied { pinned: 0, .. }
    ));
    test.endpoint
        .replace_protection(RENDER_HOLD_PIN, &[extent.into()]);
    let mut longer = page(key);
    longer.valid_frames = 9;
    assert!(!test.endpoint.insert_ready_with_mask(longer, 16));
    assert!(
        matches!(&test.endpoint.cache[index], CacheSlot::Occupied { page, pinned, .. } if page.frames.as_ptr() == original && *pinned == RENDER_HOLD_PIN)
    );
    test.endpoint.replace_protection(RENDER_HOLD_PIN, &[]);
}

#[test]
fn pinned_pages_refuse_replacement_and_full_return_ring_uses_held_slot() {
    let mut test = endpoint(2, 2, 1);
    let StreamResourceKey::Audio(source) = test.endpoint.source_keys[0] else {
        panic!("audio fixture")
    };
    let first = PageKey {
        source,
        page_index: 1,
    };
    let second = PageKey {
        source,
        page_index: 2,
    };
    assert!(test.endpoint.insert_ready(page(first)));
    assert!(test.endpoint.pin_pages(&[first]));
    assert!(test.ready.push(page(second)).is_ok());
    assert_eq!(test.endpoint.pump_ready(1), 0);
    assert!(test.endpoint.cache_lookup(first).is_some());
    assert!(test.endpoint.cache_lookup(second).is_none());
    assert_eq!(
        test.returns.pop().expect("refused page returned").key,
        Some(second.into())
    );

    assert!(test.ready.push(page(second)).is_ok());
    test.endpoint.unpin_all();
    assert_eq!(test.endpoint.pump_ready(1), 1);
    assert!(test.endpoint.cache_lookup(second).is_some());
    let _ = test.returns.pop().expect("evicted first page returned");

    // Keep the return queue full while cached ownership is retired. The
    // bounded held slot must preserve the page until control drains it.
    let sentinel = page(PageKey {
        source,
        page_index: 99,
    });
    assert!(test.endpoint.return_tx.push(sentinel).is_ok());
    assert_eq!(test.endpoint.return_cached_pages(), 1);
    assert_eq!(test.endpoint.held_returns.len(), 1);
    let _ = test.returns.pop().expect("remove return sentinel");
    test.endpoint.flush_held_returns();
    assert_eq!(test.endpoint.held_returns.len(), 0);
    assert_eq!(
        test.returns.pop().expect("held return flushed").key,
        Some(second.into())
    );
}

#[cfg(feature = "allocation-probe")]
fn assert_zero_probe(info: allocation_counter::AllocationInfo) {
    assert_eq!(info.count_total, 0);
    assert_eq!(info.bytes_total, 0);
    assert_eq!(info.count_current, 0);
    assert_eq!(info.bytes_current, 0);
}

#[cfg(feature = "allocation-probe")]
#[test]
fn endpoint_request_failure_retry_install_eviction_and_pins_are_allocation_free() {
    use allocation_counter::measure;

    let mut pending = endpoint(4, 4, 4);
    let StreamResourceKey::Audio(source) = pending.endpoint.source_keys[0] else {
        panic!("audio fixture")
    };
    let keys = colliding_at_home(
        source,
        pending.endpoint.pending_mask,
        pending.endpoint.pending_mask,
        3,
    );
    for key in keys.iter().copied() {
        let info = measure(|| pending.endpoint.request_page(key.source, key.page_index));
        assert_zero_probe(info);
    }
    for key in &keys {
        assert_eq!(
            pending.requests.pop().expect("queued page").0,
            (*key).into()
        );
    }
    let failure = StreamFailure {
        key: source.into(),
        page_index: keys[1].page_index,
        kind: crate::types::StreamFailureKind::SourceChanged,
    };
    assert!(pending.failures.push(failure).is_ok());
    let mut failure_output = [failure; 1];
    let mut taken = 0;
    let info = measure(|| taken = pending.endpoint.take_failures(&mut failure_output));
    assert_zero_probe(info);
    assert_eq!(taken, 1);
    assert_eq!(failure_output, [failure]);

    let coalesced_before = pending.endpoint.stats().coalesced_requests;
    let info = measure(|| {
        pending
            .endpoint
            .request_page(keys[2].source, keys[2].page_index);
    });
    assert_zero_probe(info);
    assert_eq!(
        pending.endpoint.stats().coalesced_requests,
        coalesced_before + 1
    );

    let info = measure(|| {
        pending
            .endpoint
            .request_page(keys[1].source, keys[1].page_index)
    });
    assert_zero_probe(info);
    assert_eq!(
        pending.requests.pop().expect("retried failure").0,
        keys[1].into()
    );

    let mut ready = endpoint(4, 4, 4);
    let StreamResourceKey::Audio(source) = ready.endpoint.source_keys[0] else {
        panic!("audio fixture")
    };
    let initial = [
        PageKey {
            source,
            page_index: 1,
        },
        PageKey {
            source,
            page_index: 2,
        },
        PageKey {
            source,
            page_index: 3,
        },
    ];
    for key in initial {
        assert!(ready.endpoint.insert_ready(page(key)));
    }
    for index in 100..104 {
        assert!(
            ready
                .endpoint
                .return_tx
                .push(page(PageKey {
                    source,
                    page_index: index,
                }))
                .is_ok()
        );
    }
    let incoming = [
        PageKey {
            source,
            page_index: 20,
        },
        PageKey {
            source,
            page_index: 21,
        },
        PageKey {
            source,
            page_index: 22,
        },
        PageKey {
            source,
            page_index: 23,
        },
    ];
    for key in incoming {
        assert!(ready.ready.push(page(key)).is_ok());
    }
    let mut installed = 0;
    let info = measure(|| installed = ready.endpoint.pump_ready(1));
    assert_zero_probe(info);
    assert_eq!(installed, 1);
    assert_eq!(ready.endpoint.held_returns.len(), 1);
    assert!(ready.endpoint.cache_lookup(incoming[0]).is_some());
    assert_eq!(ready.endpoint.cache_count, 3);

    for _ in 0..4 {
        let _ = ready.returns.pop().expect("drain full return ring");
    }
    let info = measure(|| ready.endpoint.flush_held_returns());
    assert_zero_probe(info);
    assert!(ready.endpoint.held_returns.is_empty());
    let returned_key = ready
        .returns
        .pop()
        .expect("held victim returned")
        .key
        .expect("cached page key");
    assert!(
        initial
            .iter()
            .any(|key| ResourcePageKey::from(*key) == returned_key)
    );

    let resident_keys = ready
        .endpoint
        .cache
        .iter()
        .filter_map(|slot| match slot {
            CacheSlot::Occupied { page, .. } => page.key.map(|key| {
                let StreamResourceKey::Audio(source) = key.source else {
                    panic!("PCM pin fixture")
                };
                PageKey {
                    source,
                    page_index: key.page_index,
                }
            }),
            CacheSlot::Empty => None,
        })
        .collect::<Vec<_>>();
    let mut pinned = false;
    let info = measure(|| pinned = ready.endpoint.pin_pages(&resident_keys));
    assert_zero_probe(info);
    assert!(pinned);
    let info = measure(|| ready.endpoint.unpin_all());
    assert_zero_probe(info);

    // The probe itself must notice an allocation that is freed before its
    // measurement scope ends, so a false-zero result cannot pass silently.
    let observed = measure(|| {
        let value = std::hint::black_box(Box::new(std::hint::black_box(42_u64)));
        std::hint::black_box(&value);
        drop(value);
    });
    assert_eq!(observed.count_total, 1);
    assert_eq!(observed.count_current, 0);
    assert_eq!(observed.bytes_total, 8);
    assert_eq!(observed.bytes_current, 0);
}

#[test]
fn lru_eviction_keeps_recently_read_page_over_newer_unused_page() {
    let source = source();
    let (request_tx, _requests) = RingBuffer::new(8);
    let (mut ready, ready_rx) = RingBuffer::new(4);
    let (return_tx, _returns) = RingBuffer::new(8);
    let (_failures, failure_rx) = RingBuffer::new(4);
    let mut endpoint = Endpoint::new(
        3,
        8,
        vec![source.into()],
        EndpointQueues {
            request_tx,
            ready_rx,
            return_tx,
            failure_rx,
        },
    )
    .expect("pcm endpoint");
    let make_page = |page_index: u64| {
        let mut buf = PageBuffer::new().expect("page buffer");
        buf.key = Some(ResourcePageKey {
            source: source.into(),
            page_index,
        });
        buf.valid_frames = 16;
        buf
    };
    assert!(ready.push(make_page(0)).is_ok());
    assert!(ready.push(make_page(1)).is_ok());
    assert_eq!(endpoint.pump_ready(2), 2);
    assert!(endpoint.page(source, 0).is_some());
    assert!(endpoint.page(source, 1).is_some());

    // Re-reading page 0 must refresh its LRU access stamp ahead of page 1.
    assert!(endpoint.page(source, 0).is_some());
    assert!(endpoint.page(source, 0).is_some());

    // Inserting page 2 with cache capacity 2 must evict unused page 1, not page 0.
    assert!(ready.push(make_page(2)).is_ok());
    assert_eq!(endpoint.pump_ready(1), 1);
    assert!(
        endpoint.page(source, 0).is_some(),
        "frequently read page 0 must outlive newer unused page 1"
    );
    assert!(
        endpoint.page(source, 1).is_none(),
        "least-recently-used page 1 should have been evicted"
    );
    assert!(endpoint.page(source, 2).is_some());

    // Verify scalar_page also updates LRU stamps on hits.
    let scalar_source = ScalarSourceKey::new(73, 1, 1).expect("scalar source");
    let (request_tx, _requests) = RingBuffer::new(8);
    let (mut scalar_ready, ready_rx) = RingBuffer::new(4);
    let (return_tx, _returns) = RingBuffer::new(8);
    let (_failures, failure_rx) = RingBuffer::new(4);
    let mut scalar_ep = Endpoint::new(
        3,
        8,
        vec![scalar_source.into()],
        EndpointQueues {
            request_tx,
            ready_rx,
            return_tx,
            failure_rx,
        },
    )
    .expect("scalar endpoint");
    let make_scalar_page = |page_index: u64| {
        let mut buf = PageBuffer::new().expect("scalar page buffer");
        buf.key = Some(ResourcePageKey {
            source: scalar_source.into(),
            page_index,
        });
        buf.scalar = Some(Box::new(ScalarPayload {
            values: vec![0.0; 16].into_boxed_slice(),
            coverage: vec![0u64; 1].into_boxed_slice(),
        }));
        buf.valid_frames = 16;
        buf
    };
    assert!(scalar_ready.push(make_scalar_page(10)).is_ok());
    assert!(scalar_ready.push(make_scalar_page(11)).is_ok());
    assert_eq!(scalar_ep.pump_ready(2), 2);
    assert!(scalar_ep.scalar_page(scalar_source, 10).is_some());
    assert!(scalar_ep.scalar_page(scalar_source, 11).is_some());
    assert!(scalar_ep.scalar_page(scalar_source, 10).is_some());
    assert!(scalar_ready.push(make_scalar_page(12)).is_ok());
    assert_eq!(scalar_ep.pump_ready(1), 1);
    assert!(scalar_ep.scalar_page(scalar_source, 10).is_some());
    assert!(scalar_ep.scalar_page(scalar_source, 11).is_none());
    assert!(scalar_ep.scalar_page(scalar_source, 12).is_some());
}

#[test]
fn o1_intrusive_lru_victim_and_prefetch_avoid_linear_scans_at_1024_page_scale() {
    let source = source();
    // 1,024-page pool -> 2,048 hash slots, max_cached_pages = 1,023.
    let (request_tx, mut requests) = RingBuffer::new(128);
    let (mut ready, ready_rx) = RingBuffer::new(1024);
    let (return_tx, mut returns) = RingBuffer::new(1024);
    let (_failures, failure_rx) = RingBuffer::new(16);
    let mut endpoint = Endpoint::new(
        1024,
        128,
        vec![source.into()],
        EndpointQueues {
            request_tx,
            ready_rx,
            return_tx,
            failure_rx,
        },
    )
    .expect("1024-page endpoint");
    assert_eq!(endpoint.cache.len(), 2048);
    assert_eq!(endpoint.max_cached_pages, 1023);
    assert_eq!(std::mem::size_of::<CacheSlot>(), 16);

    let make_page = |page_index: u64| {
        let mut buf = PageBuffer::new().expect("page buffer");
        buf.key = Some(ResourcePageKey {
            source: source.into(),
            page_index,
        });
        buf.valid_frames = 16;
        buf
    };
    for p in 0..1023u64 {
        assert!(ready.push(make_page(p)).is_ok());
    }
    assert_eq!(endpoint.pump_ready(1023), 1023);
    assert_eq!(endpoint.cache_count, 1023);
    assert_eq!(endpoint.unpinned_count, 1023);

    // Pin page 0 so page 1 becomes the oldest unpinned LRU victim.
    assert!(endpoint.pin_pages(&[PageKey {
        source,
        page_index: 0,
    }]));
    assert_eq!(endpoint.unpinned_count, 1022);

    // Touch page 1 -> page 2 becomes the oldest unpinned victim.
    assert!(endpoint.page(source, 1).is_some());

    endpoint.victim_scan_count.set(0);
    assert!(ready.push(make_page(2000)).is_ok());
    assert_eq!(endpoint.pump_ready(1), 1);
    assert!(
        endpoint.victim_scan_count.get() <= 2,
        "eviction must be O(1), scanned {} slots",
        endpoint.victim_scan_count.get()
    );
    assert!(endpoint.page(source, 0).is_some(), "pinned page 0 kept");
    assert!(endpoint.page(source, 1).is_some(), "touched page 1 kept");
    assert!(endpoint.page(source, 2).is_none(), "oldest page 2 evicted");
    assert!(returns.pop().is_ok());

    // Prefetch victim check and eviction at full 1,024-page cache must stay O(1).
    endpoint.victim_scan_count.set(0);
    endpoint.prefetch_page(source, 2001);
    assert!(
        endpoint.victim_scan_count.get() <= 2,
        "prefetch victim selection must be O(1), scanned {} slots",
        endpoint.victim_scan_count.get()
    );
    assert!(requests.pop().is_ok());
}

#[test]
fn targeted_protection_updates_preserve_pins_and_lru_in_ok_probes() {
    let source = source();
    let mut test = endpoint(1024, 64, 1024);
    for page_index in 0..32_u64 {
        let mut buf = PageBuffer::new().expect("page buffer");
        buf.key = Some(ResourcePageKey {
            source: source.into(),
            page_index,
        });
        buf.valid_frames = STREAM_PAGE_FRAMES;
        assert!(test.endpoint.insert_ready(buf));
    }
    assert_eq!(test.endpoint.unpinned_count, 32);

    let ext = |page_index: u64| crate::StreamResourceExtent {
        source: source.into(),
        page_index,
        start: 0,
        end: STREAM_PAGE_FRAMES,
    };
    let set_a = [ext(1), ext(2), ext(3), ext(4)];
    let set_b = [ext(2), ext(3), ext(4), ext(5)];

    test.endpoint.replace_protection_sorted(1, &[], &set_a);
    assert_eq!(test.endpoint.unpinned_count, 28);

    // Identical sorted sets perform zero cache lookups.
    test.endpoint.cache_probe_count.set(0);
    test.endpoint.replace_protection_sorted(1, &set_a, &set_a);
    assert_eq!(test.endpoint.cache_probe_count.get(), 0);
    assert_eq!(test.endpoint.unpinned_count, 28);

    // Shifting [1,2,3,4] -> [2,3,4,5] probes only the two changed keys (1 and 5).
    test.endpoint.cache_probe_count.set(0);
    test.endpoint.replace_protection_sorted(1, &set_a, &set_b);
    assert!(
        test.endpoint.cache_probe_count.get() <= 8,
        "expected O(delta) probes, got {}",
        test.endpoint.cache_probe_count.get()
    );
    assert_eq!(test.endpoint.unpinned_count, 28);

    // Overlapping render holds: protect current [2,3] and fade [3,6], then release current.
    let current = [ext(2), ext(3)];
    let fade = [ext(3), ext(6)];
    test.endpoint.protect_present(RENDER_HOLD_PIN, &current);
    test.endpoint.protect_present(RENDER_HOLD_PIN, &fade);
    assert_eq!(test.endpoint.unpinned_count, 27); // page 6 became pinned

    test.endpoint
        .clear_protection_excluding_sorted(RENDER_HOLD_PIN, &current, &fade);
    // Page 3 keeps both role-1 and RENDER_HOLD_PIN; page 2 keeps role-1; page 6 keeps RENDER_HOLD_PIN.
    let pinned_of = |endpoint: &Endpoint, p| {
        let slot = endpoint
            .cache_lookup(PageKey {
                source,
                page_index: p,
            })
            .unwrap();
        match endpoint.cache[slot] {
            CacheSlot::Occupied { pinned, .. } => pinned,
            CacheSlot::Empty => panic!("missing page {p}"),
        }
    };
    assert_eq!(pinned_of(&test.endpoint, 1), 0);
    assert_eq!(pinned_of(&test.endpoint, 2), 1);
    assert_eq!(pinned_of(&test.endpoint, 3), 1 | RENDER_HOLD_PIN);
    assert_eq!(pinned_of(&test.endpoint, 5), 1);
    assert_eq!(pinned_of(&test.endpoint, 6), RENDER_HOLD_PIN);

    // Clearing fade and role-1 returns all pages to unpinned LRU cleanly.
    test.endpoint.clear_protection_for(RENDER_HOLD_PIN, &fade);
    test.endpoint.clear_protection_for(1, &set_b);
    assert_eq!(test.endpoint.unpinned_count, 32);
    for p in 0..32_u64 {
        assert_eq!(pinned_of(&test.endpoint, p), 0);
    }
}

#[test]
fn request_pages_bounded_evicts_unpinned_victims_and_caps_committed_buffers() {
    let source = source();
    let (request_tx, mut requests) = RingBuffer::new(16);
    let (mut ready, ready_rx) = RingBuffer::new(16);
    let (return_tx, returns) = RingBuffer::new(16);
    let (_failures, failure_rx) = RingBuffer::new(8);
    // Pool has 4 buffers total: max_cached_pages = 3 plus 1 turnover buffer.
    let mut endpoint = Endpoint::new(
        4,
        16,
        vec![source.into()],
        EndpointQueues {
            request_tx,
            ready_rx,
            return_tx,
            failure_rx,
        },
    )
    .expect("endpoint");
    let make_page = |page_index: u64| {
        let mut buf = PageBuffer::new().expect("page buffer");
        buf.key = Some(ResourcePageKey {
            source: source.into(),
            page_index,
        });
        buf.valid_frames = STREAM_PAGE_FRAMES;
        buf
    };
    // Fill cache to capacity (3 pages) and pin page 0.
    for p in 0..3_u64 {
        assert!(ready.push(make_page(p)).is_ok());
    }
    assert_eq!(endpoint.pump_ready(3), 3);
    assert!(endpoint.pin_pages(&[PageKey {
        source,
        page_index: 0
    }]));
    assert_eq!(endpoint.cache_count, 3);
    assert_eq!(endpoint.unpinned_count, 2);

    // Queue a speculative prefetch for page 5 (uses the 1 reserved turnover
    // buffer, leaving 0 uncommitted worker buffers) and simulate the worker
    // completing it into `ready_rx` before the next demand batch arrives.
    endpoint.prefetch(PageKey {
        source,
        page_index: 5,
    });
    let prefetched = requests.pop().expect("prefetch request");
    assert_eq!(prefetched.0.page_index, 5);
    assert!(ready.push(make_page(5)).is_ok());

    // Demand 4 pages [0 (pinned), 5 (already pending prefetch), 6, 7, 8].
    // Page 0 is cached, page 5 must be promoted in-place (not discarded from
    // `ready_rx`), pages 6 and 7 reclaim the 2 unpinned cache pages (1 and 2)
    // into `return_tx`, and page 8 must defer because all 4 pool buffers are
    // now committed (1 pinned cached + 3 pending: 5, 6, 7).
    let batch = [
        PageKey {
            source,
            page_index: 0,
        },
        PageKey {
            source,
            page_index: 5,
        },
        PageKey {
            source,
            page_index: 6,
        },
        PageKey {
            source,
            page_index: 7,
        },
        PageKey {
            source,
            page_index: 8,
        },
    ];
    assert!(endpoint.request_pages_bounded(&batch));

    // Pinned page 0 stayed resident; unpinned pages 1 and 2 were returned.
    assert!(endpoint.page(source, 0).is_some());
    assert!(endpoint.page(source, 1).is_none());
    assert!(endpoint.page(source, 2).is_none());
    assert_eq!(returns.slots(), 2);
    // Exactly pages 6 and 7 were pushed to `request_tx` (page 5 was promoted
    // in place, page 8 deferred so worker buffers are never overcommitted).
    assert_eq!(requests.slots(), 2);
    assert_eq!(requests.pop().unwrap().0.page_index, 6);
    assert_eq!(requests.pop().unwrap().0.page_index, 7);
    assert_eq!(
        endpoint.cache_count + endpoint.held_returns.len() + endpoint.pending_count,
        4,
        "committed buffers must never exceed total pool_buffers"
    );
    // Page 5's already-decoded buffer remained in `ready_rx` and installs on pump.
    assert_eq!(endpoint.pump_ready(1), 1);
    assert!(endpoint.page(source, 5).is_some());
}
