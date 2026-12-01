use super::*;
use std::{hint::black_box, time::Instant};
struct Source {
    ids: Vec<ParameterId>,
    dense: bool,
}
impl NativeParameterAutomation for Source {
    fn parameter_ids(&self) -> &[ParameterId] {
        &self.ids
    }
    fn value_at(
        &self,
        id: ParameterId,
        offset: usize,
    ) -> Option<hex_lattice_contract::ParameterValue> {
        let t = if self.dense {
            offset as f32 / 128.0
        } else {
            0.5
        };
        if [
            p::LO_CUT,
            p::HI_CUT,
            p::SPIN,
            p::HIGH,
            p::LOW,
            p::CHORUS,
            p::FREEZE,
            p::FLAT,
            p::CUT,
        ]
        .contains(&id)
        {
            return Some(hex_lattice_contract::ParameterValue::Bool(
                !self.dense || (offset / 17).is_multiple_of(2),
            ));
        }
        if id == p::SMOOTH {
            return Some(hex_lattice_contract::ParameterValue::Choice(
                if self.dense {
                    ((offset / 17) % 3) as u32
                } else {
                    1
                },
            ));
        }
        if id == p::DENSITY {
            return Some(hex_lattice_contract::ParameterValue::Choice(
                if self.dense {
                    ((offset / 17) % 3) as u32
                } else {
                    1
                },
            ));
        }
        Some(hex_lattice_contract::ParameterValue::Float(match id {
            p::DECAY => 0.1 + 59.9 * t,
            p::SIZE => 1.0 + 199.0 * t,
            p::HIGH_RATIO | p::LOW_RATIO => 0.1 + 1.9 * t,
            p::DRY_WET => 25.0 + 50.0 * t,
            p::LO_FREQ | p::HI_FREQ | p::HIGH_FREQ | p::LOW_FREQ => 20.0 + 19980.0 * t,
            p::LO_Q | p::HI_Q => 0.1 + 9.9 * t,
            p::PREDELAY => 250.0 * t,
            p::SPIN_AMOUNT => 100.0 * t,
            p::SPIN_RATE | p::CHORUS_RATE => 0.01 + 9.99 * t,
            p::SHAPE => t,
            p::SCALE | p::DIFFUSION => 100.0 * t,
            p::CHORUS_AMOUNT => 4.0 * t,
            p::STEREO => 120.0 * t,
            p::REFLECT => -12.0 + 12.0 * t,
            p::DIFFUSE => -6.0 * t,
            _ => return None,
        }))
    }
}
// The pre-adapter scalar delivery body, measured against the same current
// DSP/ring implementation. This is a loop baseline, not an old-binary run.
fn legacy(runtime: &mut ReverbRuntime, frames: &mut [StereoFrame], source: &Source) {
    for (offset, frame) in frames.iter_mut().enumerate() {
        let mut values = [None];
        source.values_at(offset, &mut values).unwrap();
        let wet = match values[0] {
            Some(hex_lattice_contract::ParameterValue::Float(v)) if (0.0..=100.0).contains(&v) => {
                Some(v)
            }
            None => None,
            _ => panic!("bounded benchmark source"),
        };
        runtime.frame(frame, wet);
    }
}
// The pre-fix ordinary process_block body, paired with the repaired path
// in one run to reduce machine-load differences between source revisions.
fn previous_canonical(runtime: &mut ReverbRuntime, frames: &mut [StereoFrame]) {
    for frame in frames {
        if runtime.tail_controls_frozen {
            runtime.frame_outputs(frame, runtime.speculative.automated_values);
        } else {
            runtime.frame(frame, None);
        }
    }
}
#[test]
#[ignore = "release-only targeted delivery microbenchmark"]
fn output_delivery_cost_against_legacy_scalar_loop() {
    assert!(!black_box(cfg!(debug_assertions)), "run with --release");
    for mode in 0..6 {
        let source = Source {
            ids: if mode < 2 {
                vec![p::DRY_WET]
            } else {
                BINDINGS.iter().map(|b| b.descriptor.id).collect()
            },
            dense: mode == 3,
        };
        let mut runtime = PreparedReverb::new(48000, Settings::default_values())
            .unwrap()
            .with_automation(&[p::DECAY, p::SMOOTH, p::FREEZE])
            .runtime()
            .unwrap();
        // Excite the room before held freeze+cut can suppress new input.
        // Construction and this seed are outside every timed interval.
        runtime.begin_block();
        runtime.process_block(
            &mut [[0.125, -0.25]; 8192],
            &hex_lattice::EMPTY_DEVICE_RESOURCES,
        );
        runtime.commit_block();
        let mut block = [[0.125, -0.25]; 128];
        let mut run = || {
            for _ in 0..128 {
                block.fill([0.125, -0.25]);
                runtime.begin_block();
                match mode {
                    0 => legacy(&mut runtime, &mut block, &source),
                    1..=3 => runtime
                        .process_automation(&mut block, &source, false)
                        .unwrap(),
                    4 => runtime.process_block(&mut block, &hex_lattice::EMPTY_DEVICE_RESOURCES),
                    5 => previous_canonical(&mut runtime, &mut block),
                    _ => panic!("bounded benchmark mode"),
                }
                runtime.commit_block();
                black_box(&block);
            }
        };
        for _ in 0..4 {
            run();
        }
        let mut timings = Vec::with_capacity(7);
        for _ in 0..7 {
            let start = Instant::now();
            run();
            timings.push(start.elapsed().as_nanos());
        }
        timings.sort_unstable();
        println!(
            "mode={mode} rate=48000 block=128 frames=16384 warmup=4 repeats=7 median_ns_per_frame={:.3}",
            timings[3] as f64 / 16384.0
        );
    }
}
