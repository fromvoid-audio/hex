use super::*;
use hex_lattice::{
    LfoTrigger, ModulationRoute, ModulationSourceId, ModulationTarget, PreparedModulation,
    PreparedModulationSource, PreparedModulationState, RandomTrigger,
};

struct Tempo(usize);
impl NativeInstrumentClock for Tempo {
    fn beat_at_offset(&self, _: usize) -> Option<u64> {
        None
    }
    fn tempo_micro_bpm_at_offset(&self, offset: usize) -> Option<u32> {
        Some(if self.0 + offset < 7 {
            120_000_000
        } else {
            60_000_000
        })
    }
}

fn program() -> PreparedModulationState {
    let osc =
        PreparedModulationSource::tempo(ModulationSourceId::new(1).unwrap(), 8000., 90., 0.004, 0.)
            .unwrap()
            .with_lfo_trigger(LfoTrigger::Note)
            .unwrap()
            .with_per_voice()
            .unwrap();
    let random =
        PreparedModulationSource::random_hold(ModulationSourceId::new(2).unwrap(), 8000, 7, 500.)
            .unwrap()
            .with_random_shape(0.5, true, RandomTrigger::Note)
            .unwrap()
            .with_per_voice()
            .unwrap();
    let target = |id, base| ModulationTarget {
        descriptor: DESCRIPTORS[parameter_index(id).unwrap()],
        semantics: parameter_semantics(id).unwrap(),
        base: ParameterValue::Float(base),
    };
    let route = |source, target, amount| ModulationRoute {
        source,
        target,
        amount,
        range: [-1., 1.],
    };
    let program = PreparedModulation::new(
        &[target(GAIN, 1.), target(PAN, 0.)],
        &[route(0, PAN, 0.3), route(1, GAIN, 0.08)],
        2,
    )
    .unwrap();
    PreparedModulationState::new(vec![osc, random], program, 32).unwrap()
}

fn render(notes: [bool; 2], blocks: &[usize], retry: bool, voices: usize) -> Vec<StereoFrame> {
    let pcm = [0.2; 128];
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let mut settings = Settings::new(Region { start: 0, end: 128 });
    settings.mode = Mode::OneShot {
        gate: GateMode::Gate,
    };
    settings.envelope.release_seconds = 0.1;
    let factory = prepare_retarget_settings(views[0], settings, voices, 259, &ratio_tuning(1.))
        .with_sample_rate_gain();
    let mut sampler = pair(&factory);
    let mut modulation = program().prepare().unwrap();
    let mut out = Vec::new();
    for &frames in blocks {
        let start = out.len();
        let clock = Tempo(start);
        let mut events = Vec::new();
        let first_off = if voices == 1 { 2 } else { 9 };
        let mut schedule = [
            (0, 0, true),
            (4, 1, true),
            (first_off, 0, false),
            (14, 1, false),
        ];
        schedule.sort_by_key(|event| event.0);
        for (frame, key, down) in schedule {
            if notes[key] && (start..start + frames).contains(&frame) {
                let id = key as u64 + 1;
                events.push(if down {
                    on(frame - start, id, 60)
                } else {
                    off(frame - start, id)
                });
            }
        }
        let mut chunk = vec![[0.; 2]; frames];
        for attempt in 0..=usize::from(retry) {
            chunk.fill([0.; 2]);
            sampler.begin_block();
            modulation.begin();
            modulation
                .render_instrument_chunk(frames, None, Some(&clock), &events, |values| {
                    sampler
                        .process_block_with_clock_and_automation(
                            &events,
                            &mut chunk,
                            Some(&clock),
                            &[],
                            values,
                            &resources,
                        )
                        .unwrap();
                    Ok(())
                })
                .unwrap();
            if retry && attempt == 0 {
                sampler.rollback_block();
                modulation.rollback();
            } else {
                sampler.commit_block();
                modulation.commit().unwrap();
            }
        }
        out.extend(chunk);
    }
    out
}

#[test]
fn sampler_overlapping_voice_modulation_matches_separate_notes_and_split_retries() {
    let both = render([true, true], &[24], false, 2);
    let a = render([true, false], &[24], false, 2);
    let b = render([false, true], &[24], false, 2);
    assert!(a[4][1] > a[4][0] && a[4][0] > 0.);
    assert_eq!(b[4][0], b[4][1]);
    for frame in 0..24 {
        for side in 0..2 {
            let expected = a[frame][side] + b[frame][side];
            assert!(
                (both[frame][side] - expected).abs() < 2e-6,
                "frame {frame}, side {side}, mixed {} expected {expected}",
                both[frame][side]
            );
        }
    }
    assert_eq!(both, render([true, true], &[3, 1, 5, 2, 7, 6], true, 2));
}

#[test]
fn stolen_voice_retains_its_own_movement_until_the_end_of_the_declick() {
    // At 8 kHz the one millisecond forced fade is eight output frames.
    let both = render([true, true], &[4, 3, 7, 10], true, 1);
    let a = render([true, false], &[24], false, 1);
    let b = render([false, true], &[24], false, 1);
    assert!(a[11][0] > 0.);
    for frame in 4..24 {
        let fade = (1. - (frame - 4) as f32 / 8.).max(0.);
        for side in 0..2 {
            let expected = a[frame][side] * fade + b[frame][side];
            assert!(
                (both[frame][side] - expected).abs() < 2e-6,
                "frame {frame}, side {side}, mixed {} expected {expected}",
                both[frame][side]
            );
        }
    }
}

#[test]
fn per_voice_pitch_preflight_reserves_the_slot_to_the_actual_last_sample() {
    struct LowerFirst;
    impl NativeParameterAutomation for LowerFirst {
        fn parameter_ids(&self) -> &[ParameterId] {
            &[TRANSPOSE]
        }
        fn has_voice_modulation(&self) -> bool {
            true
        }
        fn has_sample_rate_modulation(&self, _: ParameterId) -> bool {
            true
        }
        fn value_at(&self, _: ParameterId, _: usize) -> Option<ParameterValue> {
            Some(ParameterValue::Float(0.))
        }
        fn voice_value_at(
            &self,
            _: ParameterId,
            _: usize,
            voice: hex_lattice::ModulationVoice,
        ) -> Option<ParameterValue> {
            Some(ParameterValue::Float(if voice.occurrence_id == 1 {
                -12.
            } else {
                0.
            }))
        }
    }
    let pcm = [0.25; 8];
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let factory = prepare_retarget_settings(
        views[0],
        Settings::new(Region { start: 0, end: 8 }),
        1,
        259,
        &ratio_tuning(1.),
    )
    .with_sample_rate_gain();
    let mut sampler = pair(&factory);
    let mut out = [[0.; 2]; 24];
    sampler.begin_block();
    assert_eq!(
        sampler.process_block_with_clock_and_automation(
            &[on(0, 1, 60), on(15, 2, 60)],
            &mut out,
            None,
            &[],
            &LowerFirst,
            &resources,
        ),
        Err(Error::EventCapacityExceeded)
    );
    assert_eq!(out, [[0.; 2]; 24]);
    sampler.rollback_block();
    sampler.begin_block();
    sampler
        .process_block_with_clock_and_automation(
            &[on(0, 1, 60), on(16, 2, 60)],
            &mut out,
            None,
            &[],
            &LowerFirst,
            &resources,
        )
        .unwrap();
    sampler.commit_block();
    assert!(out.iter().all(|frame| frame[0] > 0.));
    assert!(sampler.committed_is_quiescent());
}

#[test]
fn voice_targets_are_limited_to_independent_controls() {
    for descriptor in DESCRIPTORS {
        let id = descriptor.id;
        assert_eq!(
            super::super::super::catalog::supports_voice_modulation(id),
            matches!(
                id,
                GAIN | PAN | TRANSPOSE | DETUNE | FILTER_CUTOFF | FILTER_RESONANCE
            )
        );
    }
}
