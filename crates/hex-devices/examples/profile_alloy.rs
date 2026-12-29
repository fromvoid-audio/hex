//! Run with cargo run --release -p hex-devices --example profile_alloy.
use hex_devices::alloy::{Resonator, Settings};
use std::hint::black_box;
use std::time::Instant;

fn main() {
    for quality in 0..=2 {
        let p = Settings {
            quality,
            coupling: 0.6,
            lfo_depth: 1.,
            filter: true,
            ..Settings::default()
        };
        let mut engine = Resonator::new(44_100);
        let mut times = [0u128; 2000];
        let mut frame = 0;
        for t in &mut times {
            let start = Instant::now();
            for _ in 0..128 {
                let input = if frame % 503 == 0 {
                    [0.3, -0.5]
                } else {
                    [0.; 2]
                };
                black_box(engine.tick(black_box(input), p, 2.0));
                frame += 1;
            }
            *t = start.elapsed().as_nanos();
        }
        times.sort_unstable();
        println!(
            "quality {quality}, stereo 128 frames at 44100 Hz, median {} ns, p95 {} ns",
            times[1000], times[1900]
        );
    }
}
