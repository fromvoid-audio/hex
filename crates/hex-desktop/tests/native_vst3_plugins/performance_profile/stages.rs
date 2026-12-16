//! Opt-in callback observations. CPU excludes time descheduled, but a
//! wall/CPU gap alone cannot identify the cause of an interruption.
use super::WARMUP;
use hex_audio::worker_fixture::HeadlessBackend;
use nix::time::{ClockId, clock_gettime};
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
struct Stamp {
    wall: Instant,
    cpu: Duration,
}

impl Stamp {
    fn now() -> Self {
        Self {
            wall: Instant::now(),
            cpu: clock_gettime(ClockId::CLOCK_THREAD_CPUTIME_ID)
                .unwrap()
                .into(),
        }
    }
}

pub(super) struct Sample([Stamp; 4]);

impl Sample {
    pub(super) fn begin(&self) -> Instant {
        self.0[0].wall
    }

    pub(super) fn elapsed(&self) -> Duration {
        self.0[3].wall - self.begin()
    }

    fn cpu(&self) -> Duration {
        self.0[3].cpu - self.0[0].cpu
    }
}

pub(super) fn measure(
    callback: &mut HeadlessBackend,
    frames: &mut [hex_engine::Frame],
    host: &mut [f32],
) -> Sample {
    let mut stamps = [Stamp::now(); 4];
    let mut boundary = 1;
    let counts = allocation_counter::measure(|| {
        stamps[0] = Stamp::now();
        callback
            .render_native_direct_with_probe(frames, host, || {
                stamps[boundary] = Stamp::now();
                boundary += 1;
            })
            .unwrap();
        stamps[3] = Stamp::now();
    });
    assert_eq!(boundary, 3);
    assert_eq!(
        (
            counts.count_total,
            counts.bytes_total,
            counts.count_current,
            counts.bytes_current
        ),
        (0, 0, 0, 0)
    );
    Sample(stamps)
}

pub(super) fn report(samples: &[Sample], budget: Duration) {
    let steady = &samples[WARMUP as usize..];
    let mut cpu: Vec<_> = steady.iter().map(Sample::cpu).collect();
    cpu.sort_unstable();
    let worst = steady.iter().map(Sample::elapsed).max().unwrap();
    println!(
        "dense_cpu samples={} cpu_p99_ns={} cpu_max_ns={} callback_allocations=0",
        cpu.len(),
        cpu[(cpu.len() - 1) * 99 / 100].as_nanos(),
        cpu.last().unwrap().as_nanos()
    );
    for (index, sample) in samples.iter().enumerate() {
        let warmup = index < WARMUP as usize;
        if sample.elapsed() <= budget && (warmup || sample.elapsed() != worst) {
            continue;
        }
        let [start, ready, rendered, end] = sample.0;
        println!(
            "dense_stage callback={index} warmup={warmup} wall_ns={} cpu_ns={} setup_wall_ns={} setup_cpu_ns={} render_wall_ns={} render_cpu_ns={} host_wall_ns={} host_cpu_ns={}",
            sample.elapsed().as_nanos(),
            sample.cpu().as_nanos(),
            (ready.wall - start.wall).as_nanos(),
            (ready.cpu - start.cpu).as_nanos(),
            (rendered.wall - ready.wall).as_nanos(),
            (rendered.cpu - ready.cpu).as_nanos(),
            (end.wall - rendered.wall).as_nanos(),
            (end.cpu - rendered.cpu).as_nanos(),
        );
    }
}
