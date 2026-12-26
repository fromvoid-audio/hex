use super::super::{
    ANALYSIS_INTERVAL, CaptureOutcome, MAX_CAPTURE_FRAMES, SpectrumFrame, SpectrumWorkerError,
};
#[cfg(feature = "allocation-probe")]
use super::capture::ProjectPacket;
use super::worker::{MAX_PROJECT_LAYERS_PER_POLL, channel_with_return_capacity};
use super::*;
use crate::spectrum::FFT_SIZE;
use hex_engine::{Frame, ProjectSignal};
#[cfg(feature = "allocation-probe")]
use rtrb::RingBuffer;
use std::sync::Arc;
use std::sync::atomic::Ordering::SeqCst;
use std::time::{Duration, Instant};

fn selected(ids: &[u64]) -> ProjectSelection {
    ProjectSelectionMailbox::default()
        .select(ids, 7, 11, 48_000)
        .unwrap()
}
fn observe(
    capture: &mut ProjectCapture,
    selection: ProjectSelection,
    sequence: usize,
    now: Instant,
) {
    capture.begin(Some(selection), MAX_CAPTURE_FRAMES, true);
    let a: [Frame; MAX_CAPTURE_FRAMES] = std::array::from_fn(|i| {
        let v = (std::f32::consts::TAU * 32.0 * (sequence * MAX_CAPTURE_FRAMES + i) as f32
            / FFT_SIZE as f32)
            .sin()
            * 0.5;
        [v, -v]
    });
    let b: [Frame; MAX_CAPTURE_FRAMES] = std::array::from_fn(|i| {
        let v = (std::f32::consts::TAU * 128.0 * (sequence * MAX_CAPTURE_FRAMES + i) as f32
            / FFT_SIZE as f32)
            .sin()
            * 0.125;
        [v, v]
    });
    let master: [Frame; MAX_CAPTURE_FRAMES] =
        std::array::from_fn(|i| [a[i][0] + b[i][0], a[i][1] + b[i][1]]);
    capture.observe(ProjectSignal::Track(1), 0, &a);
    capture.observe(ProjectSignal::Track(6), 0, &b);
    capture.observe(ProjectSignal::Master, 0, &master);
    assert!(matches!(
        capture.finish(now, 11, true),
        Some(CaptureOutcome::Queued { .. })
    ));
}
#[test]
fn insufficient_constructor_return_capacity_refuses_without_panicking() {
    assert!(matches!(
        channel_with_return_capacity(48_000, 1),
        Err(SpectrumWorkerError::PoolCapacity)
    ));
}
#[cfg(feature = "allocation-probe")]
#[test]
fn return_backpressure_retains_exact_owner_and_resumes_without_allocating_or_dropping() {
    let (mut capture, _reader, mut worker) = channel(48_000).unwrap();
    let (returned, mut free) = RingBuffer::new(1);
    worker.returned = returned;
    let blocker = capture.returned.pop().unwrap();
    assert!(worker.returned.push(blocker).is_ok());
    let now = Instant::now();
    let selection = selected(&[1, 6]);
    let original = capture.packet.as_deref().unwrap() as *const ProjectPacket;
    observe(&mut capture, selection, 0, now);
    let info = allocation_counter::measure(|| {
        assert_eq!(worker.poll(now), 1);
        assert_eq!(
            worker.pending_return.as_deref().unwrap() as *const ProjectPacket,
            original
        );
        assert_eq!(
            worker.core.filled, 0,
            "failed handoff invalidates the partial window"
        );
        for _ in 0..4 {
            assert_eq!(worker.poll(now), 0);
        }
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
    let _blocker = free.pop().unwrap();
    let info = allocation_counter::measure(|| {
        assert_eq!(worker.poll(now), 0);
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
    assert!(worker.pending_return.is_none());
    let recovered = free.pop().unwrap();
    assert_eq!(
        recovered.as_ref() as *const ProjectPacket,
        original,
        "same packet, no replacement owner"
    );
    for sequence in 1..=16 {
        observe(&mut capture, selection, sequence, now);
        worker.poll(now);
        let _ = free.pop();
    }
    assert!(
        worker.core.filled > 0,
        "capture/analysis resumes on a new valid window"
    );
}
#[test]
fn mailbox_reads_only_selected_prefix_and_refuses_concurrent_publication() {
    let mailbox = ProjectSelectionMailbox::default();
    for count in [0, 1, 2, MAX_PROJECT_TRACKS] {
        let ids: Vec<_> = (1..=count as u64).collect();
        mailbox.select(&ids, 7, 11, 48_000).unwrap();
        let mut reads = 0;
        let selection = mailbox
            .read_using(|id| {
                reads += 1;
                id.load(SeqCst)
            })
            .unwrap();
        assert_eq!(selection.tracks(), ids);
        assert_eq!(reads, count, "no unused ID atomic reads");
        assert!(selection.tracks[count..].iter().all(|id| *id == 0));
    }
    mailbox.clear().unwrap();
    let cleared = mailbox
        .read_using(|_| panic!("collapsed mailbox must not load any ID"))
        .unwrap();
    assert!(!cleared.active);
    assert!(cleared.tracks().is_empty());
    mailbox.select(&[1], 7, 11, 48_000).unwrap();
    assert!(
        mailbox
            .read_using(|id| {
                mailbox.version.fetch_add(2, SeqCst);
                id.load(SeqCst)
            })
            .is_none(),
        "no retry or stale snapshot after racing publication"
    );
}
#[test]
fn selection_preserves_every_identity_and_refuses_partial_or_wrapped_snapshots() {
    let mailbox = ProjectSelectionMailbox::default();
    assert!(mailbox.read().is_none());
    let ids: Vec<_> = (1..=MAX_PROJECT_TRACKS as u64).collect();
    let first = mailbox.select(&ids, 7, 11, 48_000).unwrap();
    assert_eq!(first.tracks(), ids);
    assert_eq!(first.layer_count(), MAX_PROJECT_LAYERS);
    assert_eq!(
        mailbox.select(&ids, 7, 12, 48_000).unwrap(),
        first,
        "ordinary revisions do not reset a fixed selection"
    );
    assert!(mailbox.select(&[6, 1], 7, 11, 48_000).is_err());
    assert!(mailbox.select(&[1, 1], 7, 11, 48_000).is_err());
    assert!(mailbox.select(&[0], 7, 11, 48_000).is_err());
    assert!(
        mailbox
            .select(&[1; MAX_PROJECT_TRACKS + 1], 7, 11, 48_000)
            .is_err()
    );
    mailbox.version.store(first.token + 1, SeqCst);
    assert!(mailbox.read().is_none());
    mailbox.version.store(first.token, SeqCst);
    mailbox.clear().unwrap();
    assert!(!mailbox.read().unwrap().active);
    let reopened = mailbox.select(&ids, 7, 11, 48_000).unwrap();
    assert!(!first.same_stream(&reopened));
    assert_ne!(
        mailbox.select(&[], 8, 20, 48_000).unwrap().token,
        first.token
    );
    mailbox.version.store(u64::MAX - 1, SeqCst);
    assert!(mailbox.clear().is_err());
    assert_eq!(mailbox.token(), u64::MAX);
    assert!(mailbox.read().is_none());
}
#[test]
fn routed_layers_sum_at_final_arrival_across_capture_packets() {
    let (mut capture, mut reader, mut worker) = channel(48_000).unwrap();
    let selection = selected(&[1, 6]);
    let now = Instant::now();
    // The grouped kick still has 671 frames of transit after its tap.
    // The direct track has already passed through its alignment delay.
    capture.source_validated(selection, 11, |id| if id == 1 { 671 } else { 0 });
    for start in (0..FFT_SIZE).step_by(MAX_CAPTURE_FRAMES) {
        let signal = |frame, level, bed| -> [Frame; MAX_CAPTURE_FRAMES] {
            std::array::from_fn(|i| [if start + i == frame { level } else { bed }; 2])
        };
        // Change routing while the second hit is still in flight.
        if start == 1536 {
            capture.source_validated(selection, 12, |_| 0);
        }
        capture.begin(Some(selection), MAX_CAPTURE_FRAMES, true);
        let hit = if start < 1024 { 128 } else { 1450 };
        capture.observe(ProjectSignal::Track(1), 0, &signal(hit, 0.4, 0.));
        capture.observe(ProjectSignal::Track(6), 0, &signal(799, 0.2, 0.));
        capture.observe(
            ProjectSignal::PreMain {
                main_latency_frames: 1,
            },
            0,
            &signal(799, 0.7, 0.1),
        );
        capture.observe(ProjectSignal::Master, 0, &signal(800, 0.35, 0.05));
        assert!(matches!(
            capture.finish(now, if start < 1536 { 11 } else { 12 }, true),
            Some(CaptureOutcome::Queued { .. })
        ));
        worker.poll(now);
    }
    let result = reader.latest_at(now, selection).unwrap();
    let columns = result.main_insight.waveform_columns();
    for (index, column) in columns.iter().enumerate() {
        let expected = if index == 2 { 0.3 } else { 0. };
        assert!(
            (column.selected_peak_l - expected).abs() < 1e-5,
            "{index}: {column:?}"
        );
    }
    assert_eq!(columns[2].peak_l, 0.35);
}

#[test]
fn real_independent_tones_keep_stereo_power_and_master_on_one_window() {
    let (mut capture, mut reader, mut worker) = channel(48_000).unwrap();
    let selection = selected(&[1, 6]);
    let now = Instant::now();
    for sequence in 0..16 {
        observe(&mut capture, selection, sequence, now);
        worker.poll(now);
    }
    let result = reader
        .latest_at(now, selection)
        .expect("complete aligned window");
    assert_eq!(result.frames().len(), 3);
    let peak = |frame: &SpectrumFrame| {
        crate::spectrum::without_default_slope(frame)
            .iter()
            .copied()
            .fold(f32::NEG_INFINITY, f32::max)
    };
    assert!(
        (peak(&result.frames()[1]) + 6.0206).abs() < 0.02,
        "anti-phase stereo retains power"
    );
    assert!((peak(&result.frames()[2]) + 18.0618).abs() < 0.02);
    let index = |frame: &SpectrumFrame| {
        frame
            .bins_dbfs
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| a.total_cmp(b))
            .unwrap()
            .0
    };
    assert_ne!(index(&result.frames()[1]), index(&result.frames()[2]));
    assert!(
        worker
            .core
            .analyze_if_due(now + Duration::from_secs(1))
            .is_none(),
        "idle time cannot invent fresh capture"
    );
    assert!(
        reader
            .latest_at(
                now + selection.stale_after() + Duration::from_millis(1),
                selection
            )
            .is_none()
    );
    let next = ProjectSelectionMailbox::default()
        .select(&[1], 8, 12, 48_000)
        .unwrap();
    assert!(
        reader.latest_at(now, next).is_none(),
        "old generation/selection never survives"
    );
}
#[test]
fn master_and_reference_publish_independent_tonal_balance_and_clear_inactive_reference() {
    let (mut capture, mut reader, mut worker) = channel(48_000).unwrap();
    let selection = selected(&[]);
    let now = Instant::now();
    for sequence in 0..FFT_SIZE / MAX_CAPTURE_FRAMES {
        let tone: [Frame; MAX_CAPTURE_FRAMES] = std::array::from_fn(|i| {
            let phase = (sequence * MAX_CAPTURE_FRAMES + i) as f32 * std::f32::consts::TAU * 64.0
                / FFT_SIZE as f32;
            [phase.sin() * 0.5; 2]
        });
        capture.begin(Some(selection), MAX_CAPTURE_FRAMES, true);
        capture.observe(ProjectSignal::Master, 0, &tone);
        capture.observe_reference(0, &tone.map(|frame| [frame[0] * 0.25; 2]));
        capture.finish(now, 11, true);
        worker.poll(now);
    }
    let result = reader.latest_at(now, selection).unwrap();
    let peak = |insight: &MainInsight| {
        insight
            .rms_dbfs
            .iter()
            .copied()
            .fold(f32::NEG_INFINITY, f32::max)
    };
    let main = peak(&result.main_insight);
    let reference = peak(result.reference_insight.as_deref().unwrap());
    assert!((main - reference - 12.0412).abs() < 0.01);
    assert!(
        result.main_insight.bass.is_none(),
        "bass window still warming up"
    );
    let mut next = now;
    for block in 0..5 * FFT_SIZE / MAX_CAPTURE_FRAMES {
        next += selection.analysis_interval();
        let tone = |hz: f32| {
            std::array::from_fn::<_, MAX_CAPTURE_FRAMES, _>(|i| {
                let phase =
                    (block * MAX_CAPTURE_FRAMES + i) as f32 * std::f32::consts::TAU * hz / 48000.;
                [phase.sin() * 0.5; 2]
            })
        };
        capture.begin(Some(selection), MAX_CAPTURE_FRAMES, true);
        capture.observe(ProjectSignal::Master, 0, &tone(45.));
        capture.observe_reference(0, &tone(65.));
        capture.finish(next, 11, true);
        worker.poll(next);
    }
    let result = reader.latest_at(next, selection).unwrap();
    let hz = |insight: &MainInsight| insight.bass.unwrap().fundamental.unwrap().hz;
    assert!((hz(&result.main_insight) - 45.).abs() < 1.);
    assert!((hz(result.reference_insight.as_deref().unwrap()) - 65.).abs() < 1.);
    let main = peak(&result.main_insight);
    next += selection.analysis_interval();
    capture.begin(Some(selection), MAX_CAPTURE_FRAMES, true);
    capture.observe(ProjectSignal::Master, 0, &[[0.0; 2]; MAX_CAPTURE_FRAMES]);
    capture.finish(next, 11, true);
    worker.poll(next);
    let result = reader.latest_at(next, selection).unwrap();
    assert!(result.reference_insight.is_none());
    assert!(peak(&result.main_insight) > main - 3.0);
}

#[test]
fn rates_silence_nonfinite_and_wrong_publication_reset_every_layer() {
    for rate in [8_000, 44_100, 48_000, 96_000, 192_000] {
        let (mut capture, mut reader, mut worker) = channel(rate).unwrap();
        let selection = ProjectSelectionMailbox::default()
            .select(&[1], 7, 11, rate)
            .unwrap();
        let now = Instant::now();
        let silence = [[0.0; 2]; MAX_CAPTURE_FRAMES];
        let send = |capture: &mut ProjectCapture,
                    worker: &mut ProjectWorker,
                    samples: &[Frame],
                    revision| {
            capture.begin(Some(selection), MAX_CAPTURE_FRAMES, true);
            capture.observe(ProjectSignal::Master, 0, samples);
            capture.observe(ProjectSignal::Track(1), 0, samples);
            capture.finish(now, revision, true).unwrap();
            worker.poll(now);
        };
        for _ in 0..16 {
            send(&mut capture, &mut worker, &silence, 11);
        }
        let result = reader
            .latest_at(now, selection)
            .expect("silence is a real full window");
        assert_eq!(result.frames().len(), 2);
        assert!(result.frames().iter().all(|f| {
            f.sample_rate_hz == rate
                && f.bins_dbfs
                    .iter()
                    .all(|v| *v == crate::spectrum::FLOOR_DBFS)
        }));
        let mut invalid = silence;
        invalid[31][1] = f32::NAN;
        send(&mut capture, &mut worker, &invalid, 11);
        assert_eq!(
            worker.core.filled, 0,
            "nonfinite sample invalidates all layers"
        );
        assert!(worker.core.pending.is_none());
        for _ in 0..16 {
            send(&mut capture, &mut worker, &silence, 11);
        }
        send(&mut capture, &mut worker, &silence, 10);
        assert_eq!(
            worker.core.filled, 0,
            "below-floor publication cannot join a window"
        );
        let wrong = ProjectSelection {
            sample_rate_hz: if rate == 48_000 { 44_100 } else { 48_000 },
            ..selection
        };
        capture.begin(Some(wrong), MAX_CAPTURE_FRAMES, true);
        capture.observe(ProjectSignal::Master, 0, &silence);
        capture.observe(ProjectSignal::Track(1), 0, &silence);
        capture.finish(now, 11, true).unwrap();
        worker.poll(now);
        assert_eq!(
            worker.core.filled, 0,
            "wrong-rate publication cannot join a window"
        );
    }
}

#[test]
fn full_packet_pool_recovers_without_joining_windows_across_loss() {
    let (mut capture, _reader, mut worker) = channel(48_000).unwrap();
    let selection = selected(&[]);
    let now = Instant::now();
    let block = [[0.25, -0.25]; MAX_CAPTURE_FRAMES];
    for sequence in 0..PROJECT_CAPTURE_QUEUE_CAPACITY {
        capture.begin(Some(selection), MAX_CAPTURE_FRAMES, true);
        capture.observe(ProjectSignal::Master, 0, &block);
        assert_eq!(
            capture.finish(now, 11, true),
            Some(CaptureOutcome::Queued {
                sequence: sequence as u64
            })
        );
    }
    capture.begin(Some(selection), MAX_CAPTURE_FRAMES, true);
    capture.observe(ProjectSignal::Master, 0, &block);
    assert_eq!(
        capture.finish(now, 11, true),
        Some(CaptureOutcome::QueueFull { sequence: 32 })
    );
    for _ in 0..PROJECT_CAPTURE_QUEUE_CAPACITY {
        worker.poll(now);
    }
    capture.begin(Some(selection), MAX_CAPTURE_FRAMES, true);
    capture.observe(ProjectSignal::Master, 0, &block);
    assert_eq!(
        capture.finish(now, 11, true),
        Some(CaptureOutcome::Queued { sequence: 33 })
    );
    worker.poll(now + ANALYSIS_INTERVAL);
    assert_eq!(
        worker.core.filled, MAX_CAPTURE_FRAMES,
        "loss discards the entire prior window"
    );
    assert!(worker.storage(&capture).unwrap().data_bytes < MAX_PROJECT_PAYLOAD_BYTES);
    capture.begin(Some(selection), MAX_CAPTURE_FRAMES, true);
    capture.observe(ProjectSignal::Master, 0, &block[..128]);
    assert_eq!(
        capture.finish(now, 11, true),
        Some(CaptureOutcome::Skipped { sequence: 34 })
    );
    capture.begin(Some(selection), MAX_CAPTURE_FRAMES, true);
    capture.observe(ProjectSignal::Master, 0, &block);
    capture.observe(ProjectSignal::Master, 0, &block);
    assert_eq!(
        capture.finish(now, 11, true),
        Some(CaptureOutcome::Skipped { sequence: 35 })
    );
}
#[test]
fn incremental_maximum_analysis_freezes_one_window_and_bounds_each_worker_turn() {
    let (mut capture, mut reader, mut worker) = channel(48_000).unwrap();
    let ids: Vec<_> = (1..=MAX_PROJECT_TRACKS as u64).collect();
    let selection = selected(&ids);
    let now = Instant::now();
    let tone: [Frame; MAX_CAPTURE_FRAMES] = std::array::from_fn(|i| {
        let v = (std::f32::consts::TAU * 64.0 * i as f32 / FFT_SIZE as f32).sin() * 0.25;
        [v, -v]
    });
    for _ in 0..16 {
        capture.begin(Some(selection), MAX_CAPTURE_FRAMES, true);
        capture.observe(ProjectSignal::Master, 0, &tone);
        for id in &ids {
            let track = tone.map(|frame| frame.map(|sample| sample * (*id as f32 / 256.0)));
            capture.observe(ProjectSignal::Track(*id), 0, &track);
        }
        assert!(matches!(
            capture.finish(now, 11, true),
            Some(CaptureOutcome::Queued { .. })
        ));
    }
    for _ in 0..8 {
        worker.poll(now);
    }
    assert_eq!(
        worker.core.pending.as_ref().unwrap().next_layer,
        MAX_PROJECT_LAYERS_PER_POLL
    );
    let frozen = worker.core.write;
    capture.begin(Some(selection), MAX_CAPTURE_FRAMES, true);
    capture.observe(ProjectSignal::Master, 0, &[[0.9; 2]; MAX_CAPTURE_FRAMES]);
    capture.finish(now, 11, true).unwrap();
    for _ in 0..MAX_PROJECT_LAYERS {
        let before = worker
            .core
            .pending
            .as_ref()
            .map(|p| p.next_layer)
            .unwrap_or(MAX_PROJECT_LAYERS);
        if before == MAX_PROJECT_LAYERS {
            break;
        }
        worker.poll(now);
        assert_eq!(
            worker.core.write, frozen,
            "queued samples cannot alter a partially analyzed window"
        );
        let after = worker
            .core
            .pending
            .as_ref()
            .map(|p| p.next_layer)
            .unwrap_or(MAX_PROJECT_LAYERS);
        assert!(after - before <= MAX_PROJECT_LAYERS_PER_POLL);
    }
    let result = reader.latest_at(now, selection).unwrap();
    assert_eq!(result.frames().len(), MAX_PROJECT_LAYERS);
    let peak = |f: &SpectrumFrame| {
        crate::spectrum::without_default_slope(f)
            .iter()
            .copied()
            .fold(f32::NEG_INFINITY, f32::max)
    };
    let master = peak(&result.frames()[0]);
    assert!((master + 12.0412).abs() < 0.02);
    for id in &ids {
        let expected = master + 20.0 * (*id as f32 / 256.0).log10();
        assert!(
            (peak(&result.frames()[*id as usize]) - expected).abs() < 0.02,
            "independent layer{id}"
        );
    }
    let bytes = worker.storage(&capture).unwrap().data_bytes;
    eprintln!(
        "project spectrum bounded payload={bytes} bytes; published={} reader={} worker={} bytes",
        std::mem::size_of::<PublishedProjectSpectrum>(),
        std::mem::size_of::<ProjectReader>(),
        std::mem::size_of::<ProjectWorker>()
    );
    assert!(worker.storage_with_limit(&capture, bytes).is_some());
    assert!(worker.storage_with_limit(&capture, bytes - 1).is_none());
    assert!(bytes < MAX_PROJECT_PAYLOAD_BYTES);
}

#[test]
fn contribution_budget_rejects_a_whole_window_instead_of_partial_track_layers() {
    let (mut capture, _reader, _worker) = channel(48_000).unwrap();
    let selection = selected(&[1]);
    let block = [[0.25, -0.25]; MAX_CAPTURE_FRAMES];
    let now = Instant::now();
    capture.begin(Some(selection), MAX_CAPTURE_FRAMES, true);
    for _ in 0..MAX_PROJECT_CONTRIBUTION_FRAMES / MAX_CAPTURE_FRAMES + 1 {
        capture.observe(ProjectSignal::Track(1), 0, &block);
    }
    capture.observe(ProjectSignal::Master, 0, &block);
    assert_eq!(
        capture.finish(now, 11, true),
        Some(CaptureOutcome::Skipped { sequence: 0 })
    );
    capture.begin(Some(selection), MAX_CAPTURE_FRAMES, true);
    capture.observe(ProjectSignal::Track(1), 0, &block);
    capture.observe(ProjectSignal::Master, 0, &block);
    assert_eq!(
        capture.finish(now, 11, true),
        Some(CaptureOutcome::Queued { sequence: 1 })
    );
}

#[cfg(feature = "allocation-probe")]
#[test]
fn maximum_selection_capture_and_queue_pressure_allocate_and_free_nothing() {
    let (mut capture, _reader, mut worker) = channel(48_000).unwrap();
    let ids: Vec<_> = (1..=MAX_PROJECT_TRACKS as u64).collect();
    let selection = selected(&ids);
    let block = [[0.25, -0.25]; MAX_CAPTURE_FRAMES];
    let now = Instant::now();
    let info = allocation_counter::measure(|| {
        for _ in 0..PROJECT_PACKET_OWNERS + 1 {
            capture.begin(Some(selection), MAX_CAPTURE_FRAMES, true);
            for id in &ids {
                capture.observe(ProjectSignal::Track(*id), 0, &block);
            }
            capture.observe(ProjectSignal::Master, 0, &block);
            let _ = capture.finish(now, 11, true);
        }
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
    worker.poll(now);
    let info = allocation_counter::measure(|| {
        capture.begin(Some(selection), MAX_CAPTURE_FRAMES, true);
        capture.observe(ProjectSignal::Master, 0, &block);
        let _ = capture.finish(now, 11, true);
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
}
#[cfg(feature = "allocation-probe")]
#[test]
#[ignore = "optimized source profile; run explicitly, not a timing correctness gate"]
fn profile_project_spectrum_maximum() {
    let windows: Vec<Vec<Frame>> = (0..MAX_PROJECT_LAYERS)
        .map(|layer| {
            (0..FFT_SIZE)
                .map(|i| {
                    let value =
                        (std::f64::consts::TAU * (1 + (layer * 11) % 1800) as f64 * i as f64
                            / FFT_SIZE as f64)
                            .sin() as f32
                            * 0.5;
                    [value, -value]
                })
                .collect()
        })
        .collect();
    for count in [0, 32, 128, 256] {
        let ids: Vec<_> = (1..=count as u64).collect();
        let selection = selected(&ids);
        let mut totals = Vec::new();
        let mut turns = Vec::new();
        let mut captures = Vec::new();
        let mut known_bytes = 0;
        for trial in 0..7 {
            let (mut capture, mut reader, mut worker) = channel(48_000).unwrap();
            known_bytes = worker.storage(&capture).unwrap().data_bytes;
            for block in 0..16 {
                let begin = Instant::now();
                capture.begin(Some(selection), MAX_CAPTURE_FRAMES, true);
                let range = block * MAX_CAPTURE_FRAMES..(block + 1) * MAX_CAPTURE_FRAMES;
                capture.observe(ProjectSignal::Master, 0, &windows[0][range.clone()]);
                for id in &ids {
                    capture.observe(
                        ProjectSignal::Track(*id),
                        0,
                        &windows[*id as usize][range.clone()],
                    );
                }
                capture.finish(begin, 11, true).unwrap();
                let elapsed = begin.elapsed().as_secs_f64() * 1_000_000.0;
                if trial >= 2 {
                    captures.push(elapsed);
                }
            }
            let begin = Instant::now();
            let mut max_turn = 0.0_f64;
            let mut complete = false;
            for _ in 0..MAX_PROJECT_LAYERS * 2 {
                let step = Instant::now();
                worker.poll(step);
                max_turn = max_turn.max(step.elapsed().as_secs_f64() * 1000.0);
                if let Some(result) = reader.latest_at(Instant::now(), selection) {
                    assert_eq!(result.frames().len(), count + 1);
                    std::hint::black_box(result);
                    complete = true;
                    break;
                }
            }
            assert!(
                complete,
                "actual incremental worker must complete a fresh full window"
            );
            if trial >= 2 {
                totals.push(begin.elapsed().as_secs_f64() * 1000.0);
                turns.push(max_turn);
            }
        }
        totals.sort_by(f64::total_cmp);
        turns.sort_by(f64::total_cmp);
        captures.sort_by(f64::total_cmp);
        println!(
            "project-profile selected={count} layers={} known_bytes={known_bytes} worker_median_ms={:.4} worker_max_ms={:.4} turn_max_ms={:.4} capture_median_us={:.4} capture_max_us={:.4}",
            count + 1,
            totals[totals.len() / 2],
            totals[totals.len() - 1],
            turns[turns.len() - 1],
            captures[captures.len() / 2],
            captures[captures.len() - 1]
        );
    }
}

#[test]
fn track_switch_keeps_master_live_while_the_new_track_fills_its_window() {
    let (mut capture, mut reader, mut worker) = channel(48_000).unwrap();
    let mailbox = ProjectSelectionMailbox::default();
    let first = mailbox.select(&[1], 7, 11, 48_000).unwrap();
    let now = Instant::now();
    let blocks = FFT_SIZE / MAX_CAPTURE_FRAMES;
    for block in 0..blocks {
        observe(&mut capture, first, block, now);
        worker.poll(now);
    }
    let before = reader.latest_at(now, first).unwrap();
    let next = mailbox.select(&[6], 7, 11, 48_000).unwrap();
    let later = now + next.analysis_interval();
    observe(&mut capture, next, blocks, later);
    worker.poll(later);
    let switching = reader
        .latest_at(later, next)
        .expect("master missed a frame");
    assert_eq!(switching.captured_at, later);
    assert_ne!(switching.frames()[0], SpectrumFrame::silent(48_000));
    assert_eq!(switching.frames()[1], SpectrumFrame::silent(48_000));
    assert!(switching.main_insight.column_cursor >= before.main_insight.column_cursor);
    let ready = later + next.analysis_interval();
    for block in blocks + 1..2 * blocks {
        observe(&mut capture, next, block, ready);
        worker.poll(ready);
    }
    worker.poll(ready + next.analysis_interval());
    let published = reader
        .latest_at(ready + next.analysis_interval(), next)
        .unwrap();
    assert_ne!(published.frames()[1], SpectrumFrame::silent(48_000));
    assert_ne!(published.frames()[1], before.frames()[1]);

    // A rapid round trip can change the token without the worker ever
    // observing the intermediate selection. The captured stream is continuous.
    mailbox.select(&[1], 7, 11, 48_000).unwrap();
    let back = mailbox.select(&[6], 7, 11, 48_000).unwrap();
    let returned_at = ready + next.analysis_interval() * 2;
    assert!(published.can_bridge_selection(&back, returned_at));
    assert!(!published.can_bridge_selection(&next, returned_at));
    assert!(!published.can_bridge_selection(&back, returned_at + back.stale_after()));
    observe(&mut capture, back, 2 * blocks, returned_at);
    worker.poll(returned_at);
    let returned = reader
        .latest_at(returned_at, back)
        .expect("master missed the round trip");
    assert_ne!(returned.frames()[0], SpectrumFrame::silent(48_000));
}

#[test]
fn fast_cadence_and_shared_sized_frames_avoid_full_payload_copies() {
    assert_eq!(
        selected(&[]).analysis_interval(),
        PROJECT_FAST_ANALYSIS_INTERVAL
    );
    let eight: Vec<u64> = (1..=8).collect();
    assert_eq!(
        selected(&eight).analysis_interval(),
        PROJECT_FAST_ANALYSIS_INTERVAL
    );
    let nine: Vec<u64> = (1..=9).collect();
    assert_eq!(selected(&nine).analysis_interval(), ANALYSIS_INTERVAL);
    let thirty_three: Vec<u64> = (1..=33).collect();
    assert_eq!(
        selected(&thirty_three).analysis_interval(),
        Duration::from_millis(100)
    );
    let large: Vec<u64> = (1..=129).collect();
    assert_eq!(
        selected(&large).analysis_interval(),
        Duration::from_millis(200)
    );

    let (mut capture, mut reader, mut worker) = channel(48_000).unwrap();
    let selection = selected(&[1, 2]);
    let now = Instant::now();
    for sequence in 0..16 {
        observe(&mut capture, selection, sequence, now);
    }
    for _ in 0..8 {
        worker.poll(now);
    }
    let first = reader.latest_at(now, selection).unwrap();
    assert_eq!(
        first.frames.len(),
        3,
        "sized strictly to active layer count"
    );
    let second = reader.latest_at(now, selection).unwrap();
    assert!(
        Arc::ptr_eq(&first.frames, &second.frames),
        "steady-state reader polls share the frame slice without copying"
    );
    // Next frame becomes due at 60 Hz (16.67 ms), not 33.3 ms.
    observe(
        &mut capture,
        selection,
        16,
        now + PROJECT_FAST_ANALYSIS_INTERVAL,
    );
    worker.poll(now + PROJECT_FAST_ANALYSIS_INTERVAL);
    let next = reader
        .latest_at(now + PROJECT_FAST_ANALYSIS_INTERVAL, selection)
        .unwrap();
    assert!(!Arc::ptr_eq(&first.frames, &next.frames));
}

#[test]
fn latest_wins_publication_never_drops_newer_frame_behind_unread_older_frame() {
    let (mut capture, mut reader, mut worker) = channel(48_000).unwrap();
    let selection = selected(&[]);
    let now = Instant::now();
    for sequence in 0..16 {
        observe(&mut capture, selection, sequence, now);
    }
    for _ in 0..8 {
        worker.poll(now);
    }
    // Deliberately do NOT read the first frame yet. Produce a second frame one
    // fast interval later and verify the unread older frame is overwritten.
    let second_at = now + PROJECT_FAST_ANALYSIS_INTERVAL;
    observe(&mut capture, selection, 16, second_at);
    worker.poll(second_at);
    let latest = reader.latest_at(second_at, selection).unwrap();
    assert_eq!(
        latest.captured_at, second_at,
        "reader must receive the newest analyzed frame instead of dropping it behind an unread slot"
    );
    assert!(latest.main_insight.column_cursor >= 10);
    assert!((0.0..1.0).contains(&latest.main_insight.sub_column_phase));
}

#[test]
fn terrain_pairs_measured_tracks_with_their_arrival_at_main() {
    let (mut capture, reader, mut worker) = channel(48_000).unwrap();
    let selection = selected(&[1, 6]);
    let tap = reader.terrain_tap(selection.generation);
    let now = Instant::now();
    capture.source_validated(selection, 11, |id| if id == 1 { 671 } else { 0 });
    for index in 0..FFT_SIZE / MAX_CAPTURE_FRAMES {
        observe(&mut capture, selection, index, now);
        worker.poll(now);
    }
    let mut samples = Vec::new();
    let (gap, layers) = tap.drain_layers(&mut samples);
    assert!(gap);
    assert_eq!(samples.len(), FFT_SIZE);
    let layers = layers.unwrap();
    let mut tracks = layers.tracks();
    let (first, low_time, low) = tracks.next().unwrap();
    let (second, high_time, high) = tracks.next().unwrap();
    assert!(tracks.next().is_none());
    assert_eq!((first, second), (1, 6));
    assert_eq!(high_time, FFT_SIZE as u64 / 2);
    assert_eq!(low_time, high_time + 671);
    let peak = |frame: &SpectrumFrame| {
        frame
            .bins_dbfs
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .unwrap()
            .0
    };
    assert!(peak(low) < peak(high));
}

#[test]
fn terrain_receives_only_contiguous_master_frames_while_subscribed() {
    let (mut capture, reader, mut worker) = channel(48_000).unwrap();
    let selection = selected(&[1]);
    let tap = reader.terrain_tap(selection.generation);
    let now = Instant::now();
    let mut frames = Vec::new();
    for index in 0..4 {
        capture.begin(Some(selection), 128, true);
        let master = [[0.25, -0.5]; 128];
        capture.observe(ProjectSignal::Master, 0, &master);
        capture.observe(ProjectSignal::Track(1), 0, &[[1.0; 2]; 128]);
        capture.observe_reference(0, &[[0.75; 2]; 128]);
        capture.finish(now, 11, index != 2);
        worker.poll(now);
        if index != 2 {
            assert_eq!(tap.drain(&mut frames), index != 1);
            assert_eq!(frames, master);
        }
    }
    drop(tap);
    let fresh = reader.terrain_tap(selection.generation + 1);
    observe(&mut capture, selection, 10, now);
    worker.poll(now);
    fresh.drain(&mut frames);
    assert!(frames.is_empty());
}
