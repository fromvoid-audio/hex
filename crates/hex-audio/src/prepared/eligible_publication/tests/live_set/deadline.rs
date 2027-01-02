//! Test-only attribution. The wall clock covers the entire allocation probe.
//! Read process page-in counters outside the callback. These are simultaneous
//! process events, so the count cannot assign a particular fault to rendering.
use crate::audio_diagnostics::process_page_ins_on_control;
use crate::callback_clock::{checked_elapsed_ns, thread_cpu_ns};
use std::time::Instant;

pub(super) struct Timer {
    frame: u64,
    pages: Option<u32>,
    cpu: Option<u64>,
    pub(super) start: Instant,
    pub(super) begun: u128,
    pub(super) rendered: u128,
}

pub(super) struct Sample {
    frame: u64,
    cpu: Option<u64>,
    pages: Option<u32>,
    pub(super) wall: u128,
    begun: u128,
    rendered: u128,
    pub(super) wait: u128,
}

impl Timer {
    pub(super) fn begin(frame: u64) -> Self {
        Self {
            frame,
            pages: process_page_ins_on_control(),
            cpu: thread_cpu_ns(),
            start: Instant::now(),
            begun: 0,
            rendered: 0,
        }
    }

    pub(super) fn finish(self) -> Sample {
        let wall = self.start.elapsed().as_nanos();
        let cpu = checked_elapsed_ns(self.cpu, thread_cpu_ns());
        let pages = process_page_ins_on_control()
            .zip(self.pages)
            .and_then(|(end, start)| end.checked_sub(start));
        Sample {
            frame: self.frame,
            cpu,
            pages,
            wall,
            begun: self.begun,
            rendered: self.rendered,
            wait: 0,
        }
    }
}

impl Sample {
    fn detail(&self, name: &str, rate: u32) {
        let mut line = format!(
            "{name} rate={rate} frame={} wall_ns={} begin_ns={} render_ns={} finish_ns={} wait_ns={}",
            self.frame,
            self.wall,
            self.begun,
            self.rendered - self.begun,
            self.wall - self.rendered,
            self.wait
        );
        if let Some(cpu) = self.cpu {
            line.push_str(&format!(" cpu_ns={cpu}"));
        }
        if let Some(pages) = self.pages {
            line.push_str(&format!(" page_ins={pages}"));
        }
        eprintln!("{line}");
    }
}

/// Only the opt-in performance tests impose elapsed-time deadlines. Always
/// finish both rates and retire the workers before failing a measurement.
pub(super) fn qualify(play: impl Fn(u32, usize, u64) -> usize) {
    // The compressed headless test runs on a libtest thread. Request the
    // same latency-sensitive class as our transport worker, without claiming
    // the realtime policy or cadence of a physical device callback.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    qos_threads::set_current_thread(qos_threads::Qos::High)
        .expect("live mix requires the transport worker scheduling class");
    let misses = play(44_100, 128, 1_000) + play(48_000, 64, 1_000);
    assert_eq!(misses, 0, "live mix missed callback deadlines");
}

pub(super) fn report(rate: u32, quantum: usize, changes: u64, mut blocks: Vec<Sample>) -> usize {
    let first = blocks[0].wall;
    let budget = quantum as u128 * 1_000_000_000 / u128::from(rate);
    let mut misses = 0;
    for block in &blocks {
        if block.wall > budget {
            block.detail("live_late", rate);
            misses += 1;
        }
    }
    blocks.sort_unstable_by_key(|sample| sample.wall);
    let peak = blocks.last().unwrap();
    peak.detail("live_peak", rate);
    let percentile = |p: usize| blocks[(blocks.len() * p).div_ceil(1000) - 1].wall;
    eprintln!(
        "live_set rate={rate} frames={quantum} scenes={changes} blocks={} first_ns={first} p50_ns={} p99_ns={} p999_ns={} max_ns={} budget_ns={budget} misses={misses}",
        blocks.len(),
        percentile(500),
        percentile(990),
        percentile(999),
        peak.wall
    );
    misses
}

// The compressed signal oracle can wait for a worker. This additional run
// uses an absolute device cadence and never extends a block to let it catch up.
pub(super) fn qualify_continuous(play: impl Fn(u32, usize, u64) -> usize) {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    qos_threads::set_current_thread(qos_threads::Qos::High).unwrap();
    let missed = play(44_100, 128, 16) + play(48_000, 64, 16);
    assert_eq!(missed, 0, "continuous output delivery failed");
}

pub(super) struct Consumer {
    period: std::time::Duration,
    rate: u32,
    frames: usize,
    origin: Option<Instant>,
    target: Option<Instant>,
    blocks: usize,
    late_starts: usize,
    late_outputs: usize,
    peak: u128,
    checked: usize,
    missing: usize,
    pub(super) concealed: usize,
}

impl Consumer {
    pub(super) fn new(rate: u32, frames: usize) -> Self {
        Self {
            rate,
            frames,
            period: std::time::Duration::from_nanos(
                frames as u64 * 1_000_000_000 / u64::from(rate),
            ),
            origin: None,
            target: None,
            blocks: 0,
            late_starts: 0,
            late_outputs: 0,
            peak: 0,
            checked: 0,
            missing: 0,
            concealed: 0,
        }
    }

    pub(super) fn next(&mut self) {
        use std::time::Duration;
        let origin = *self.origin.get_or_insert_with(Instant::now);
        let target = origin
            + Duration::from_nanos(
                (self.blocks * self.frames) as u64 * 1_000_000_000 / u64::from(self.rate),
            );
        if let Some(wait) = target
            .saturating_duration_since(Instant::now())
            .checked_sub(Duration::from_micros(150))
        {
            std::thread::sleep(wait);
        }
        while Instant::now() < target {
            std::hint::spin_loop();
        }
        self.target = Some(target);
    }

    pub(super) fn observe(&mut self, ready: bool) {
        self.checked += 1;
        self.missing += usize::from(!ready);
    }

    pub(super) fn delivered(&mut self, began: Instant) {
        let target = self.target.take().unwrap();
        let elapsed = target.elapsed();
        self.peak = self.peak.max(elapsed.as_nanos());
        self.late_starts += usize::from(began.duration_since(target) >= self.period);
        self.late_outputs += usize::from(elapsed > self.period);
        self.blocks += 1;
    }

    pub(super) fn report(self, bridge: usize) -> usize {
        assert_eq!(self.blocks, self.rate as usize / self.frames);
        assert_eq!(self.checked, self.blocks - bridge.saturating_sub(1));
        eprintln!(
            "live_delivery rate={} frames={} blocks={} bridge={bridge} checked={} late_starts={} late_outputs={} missing={} concealed={} max_ns={}",
            self.rate,
            self.frames,
            self.blocks,
            self.checked,
            self.late_starts,
            self.late_outputs,
            self.missing,
            self.concealed,
            self.peak
        );
        self.late_starts + self.late_outputs + self.missing + self.concealed
    }
}

#[test]
fn every_late_block_counts_including_tied_peaks() {
    let budget = 64 * 1_000_000_000u128 / 48_000;
    let blocks = [budget, budget + 7, budget - 1, budget + 3, budget + 7]
        .into_iter()
        .enumerate()
        .map(|(i, wall)| Sample {
            frame: (i as u64 + 1) * 64,
            cpu: Some(50_000),
            pages: Some(0),
            wall,
            begun: 1,
            rendered: wall - 1,
            wait: 0,
        })
        .collect();
    assert_eq!(report(48_000, 64, 1, blocks), 3);
}
