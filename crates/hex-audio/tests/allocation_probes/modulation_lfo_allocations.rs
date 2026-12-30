//! Isolated source probe; this does not exercise a native audio callback.
#[path = "../../../hex-dsp/src/modulation_lfo.rs"]
mod modulation_lfo;

use modulation_lfo::{LfoRate, ModulationLfo};
use std::hint::black_box;

#[test]
fn rendering_reusable_source_samples_does_not_allocate_or_free() {
    let rate = LfoRate::tempo(48_000.0, 120.0, 4.0).unwrap();
    let mut source = ModulationLfo::new(rate, 0.0).unwrap();
    source.set_shape(-0.75, false, 1_024).unwrap();
    let mut samples = [0.0; 257];
    let info = allocation_counter::measure(|| {
        source.note_on(Some(111));
        source.align(rate.cycles_per_frame() * 96_000.).unwrap();
        source.note_on(None);
        for chunk in 1..=32 {
            source.render(black_box(&mut samples));
            // Four beats at 120 BPM take 96,000 frames. Observe the frame
            // that produced the last sample, before the next advance.
            let expected = (chunk * samples.len() - 1) as f32 / 96_000.;
            assert!((source.last_phase() - expected).abs() < 1e-7);
            black_box(&samples);
        }
    });
    assert_eq!(info.count_total, 0);
    assert_eq!(info.bytes_total, 0);
    assert_eq!(info.count_current, 0);
    assert_eq!(info.bytes_current, 0);
}

#[test]
fn overlapping_modulation_voices_use_only_caller_storage() {
    let rate = LfoRate::free(48_000., 1.5).unwrap();
    let mut lfo = ModulationLfo::new(rate, 0.25).unwrap();
    lfo.set_shape(0.5, true, 240).unwrap();
    let mut random = hex_dsp::RandomHold::new(17, 48_000, 1.5).unwrap();
    random.shape(0.5, false).unwrap();
    let info = allocation_counter::measure(|| {
        for id in 1..=16_u64 {
            for frame in 0..257 {
                let age = black_box(frame + id * 1931);
                let cycles = age as f64 * rate.cycles_per_frame();
                black_box(lfo.voice_sample(cycles, age, Some(id)).unwrap());
                black_box(random.voice_sample(cycles, id).unwrap());
            }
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
}
