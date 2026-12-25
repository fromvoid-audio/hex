//! Playback while other programs use every core. No audio device runs: a paced
//! thread stands in for the callback, with the same scheduling class and group.
//!
//! `cargo test --release -p hex-audio --lib pressure -- --ignored --nocapture`
use super::*;
use cpal::traits::HostTrait;

const RATE: u32 = 48_000;
const FRAMES: usize = 128;
const CALLBACKS: usize = 1_500;
const PERIOD: Duration = Duration::from_nanos(1_000_000_000 * FRAMES as u64 / RATE as u64);

#[derive(Default)]
struct Leg {
    render_ns: Vec<u64>,
    /// Longest time a worker held a task without running, per late callback.
    late_worker_paused_ns: Vec<u64>,
    late_callback_paused_ns: Vec<u64>,
}

impl Leg {
    fn report(&mut self, label: &str) {
        self.render_ns.sort_unstable();
        let at = |part: f64| {
            let last = self.render_ns.len() - 1;
            self.render_ns[(last as f64 * part) as usize] as f64 / 1e3
        };
        println!(
            "{label}: median={:.0} p99={:.0} p99.9={:.0} max={:.0} us, late={} of {}, worker paused in late ones={:?} us, callback paused={:?} us",
            at(0.5),
            at(0.99),
            at(0.999),
            at(1.),
            self.late_worker_paused_ns.len(),
            self.render_ns.len(),
            self.late_worker_paused_ns
                .iter()
                .map(|ns| ns / 1_000)
                .collect::<Vec<_>>(),
            self.late_callback_paused_ns
                .iter()
                .map(|ns| ns / 1_000)
                .collect::<Vec<_>>(),
        );
    }
}

/// Render one leg on a new thread scheduled like the device callback.
fn play(revision: &Arc<PreparedRevision>, group: &DeviceWorkgroup, join: bool, leg: &mut Leg) {
    thread::scope(|scope| {
        scope.spawn(|| {
            let mut pool =
                AudioWorkerPool::with_period(MAX_WORKERS, RATE, PERIOD, join.then_some(group))
                    .unwrap();
            let mut playback =
                Playback::try_from_prepared_with_session(Arc::clone(revision)).unwrap();
            playback.apply(PlaybackCommand::PlayFrom(0));
            let mut callback = WorkerDeadline::for_current_thread(PERIOD, Some(group.clone()));
            callback.enter();
            let clock = CallbackClock::prewarm_monotonic();
            let mut block = [[0.0; 2]; FRAMES];
            let begin = Instant::now();
            for index in 0..CALLBACKS as u32 {
                let due = begin + PERIOD * index;
                thread::sleep(due.saturating_duration_since(Instant::now()));
                pool.begin_callback_timing(Some(clock));
                let cpu = crate::callback_clock::thread_cpu_ns();
                let start = clock.try_now_ns();
                playback
                    .render_with_wave_executor(&mut block, &mut pool)
                    .unwrap();
                let elapsed = clock.try_elapsed_ns(start).unwrap();
                let cpu = crate::callback_clock::checked_elapsed_ns(
                    cpu,
                    crate::callback_clock::thread_cpu_ns(),
                );
                // The first blocks teach the pool what each track costs.
                if index < 50 {
                    continue;
                }
                leg.render_ns.push(elapsed);
                if u128::from(elapsed) > PERIOD.as_nanos() {
                    let timing = pool.callback_timing().unwrap();
                    leg.late_worker_paused_ns
                        .push(timing.worker_paused_ns.unwrap_or(0));
                    leg.late_callback_paused_ns
                        .push(elapsed.saturating_sub(cpu.unwrap_or(elapsed)));
                }
            }
            callback.leave();
        });
    });
}

#[test]
#[ignore = "measurement: loads every core for about a minute"]
fn late_blocks_while_other_programs_use_every_core() {
    let device = cpal::default_host().default_output_device().unwrap();
    let group = device_workgroup_on_control(&device).expect("device workgroup");
    let revision = dense_revision_of(64, true, FRAMES * (CALLBACKS + 4));
    let cores = thread::available_parallelism().unwrap().get();
    for load in [Load::Idle, Load::Compute, Load::Memory] {
        let stop = AtomicBool::new(false);
        let mut legs = [Leg::default(), Leg::default()];
        thread::scope(|scope| {
            for seed in 0..load.threads(cores) {
                let stop = &stop;
                scope.spawn(move || {
                    while !stop.load(Relaxed) {
                        load.work(seed as u64);
                    }
                });
            }
            // Alternate, so a change on the machine reaches both.
            for round in 0..6 {
                play(&revision, &group, round % 2 == 1, &mut legs[round % 2]);
            }
            stop.store(true, Relaxed);
        });
        println!("{load:?} on {cores} cores");
        legs[0].report("  without workgroup");
        legs[1].report("  with workgroup   ");
    }
}

#[derive(Clone, Copy, Debug)]
enum Load {
    Idle,
    /// Twice as many busy threads as cores.
    Compute,
    /// Map, touch and unmap large blocks, as preparing a graph does.
    Memory,
}

impl Load {
    fn threads(self, cores: usize) -> usize {
        match self {
            Self::Idle => 0,
            Self::Compute => cores * 2,
            Self::Memory => 4,
        }
    }

    fn work(self, seed: u64) {
        match self {
            Self::Idle => {}
            Self::Compute => {
                let mut data = [seed | 1; 1 << 12];
                for _ in 0..64 {
                    for index in 1..data.len() {
                        data[index] = data[index - 1].wrapping_mul(0x9E37_79B9) ^ data[index];
                    }
                }
                std::hint::black_box(&data);
            }
            Self::Memory => {
                std::hint::black_box(vec![seed | 1; 1 << 22]);
            }
        }
    }
}
