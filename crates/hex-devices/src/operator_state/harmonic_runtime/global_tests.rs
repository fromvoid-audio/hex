use super::*;
use hex_lattice::NativeInstrumentExpression;

#[test]
fn expression_snapshot_reserves_three_events_without_reducing_note_capacity() {
    let mut r = runtime(settings());
    let mut events = vec![
        NativeInstrumentEvent::Expression {
            frame_offset: 0,
            expression: NativeInstrumentExpression::ChannelPressure(0),
        },
        NativeInstrumentEvent::Expression {
            frame_offset: 0,
            expression: NativeInstrumentExpression::PitchBend(0),
        },
        NativeInstrumentEvent::Expression {
            frame_offset: 0,
            expression: NativeInstrumentExpression::ModWheel(0),
        },
    ];
    for id in 1..=128 {
        events.push(on(id, 60));
        events.push(off(id));
    }
    assert_eq!(r.factory.max_events_per_block(), 259);
    assert_eq!(events.len(), 259);
    process(&mut r, &events, 1);
    events.push(NativeInstrumentEvent::Expression {
        frame_offset: 0,
        expression: NativeInstrumentExpression::ModWheel(1),
    });
    assert_eq!(
        r.preflight_events(&events, 1, &hex_lattice::EMPTY_DEVICE_RESOURCES),
        Err(Error::EventCapacityExceeded)
    );
}

#[test]
fn repeated_controller_snapshot_keeps_held_filter_transition_and_pcm() {
    let mut s = settings();
    s.filter
        .patch(ParameterId::from_static(20001), ParameterValue::Bool(true))
        .unwrap();
    s.modulation
        .patch(ParameterId::from_static(628), ParameterValue::Choice(5))
        .unwrap();
    s.modulation
        .patch(ParameterId::from_static(629), ParameterValue::Float(25.0))
        .unwrap();
    let mut source = runtime(s);
    let pressure = NativeInstrumentEvent::Expression {
        frame_offset: 0,
        expression: NativeInstrumentExpression::ChannelPressure(64),
    };
    process(&mut source, &[on(1, 60)], 80);
    process(&mut source, &[pressure], 17);
    let mut repeated = runtime(s);
    repeated.copy_history_from(&source);
    assert_eq!(
        process(&mut source, &[], 128),
        process(&mut repeated, &[pressure], 128)
    );
}
fn settings() -> OperatorSettings {
    let mut s = super::super::tests::legacy_settings();
    s.global = global::Settings::default();
    for i in 0..4 {
        let base = CORE_FIELDS + i * ENVELOPE_FIELDS;
        s.fields[base..base + 6].copy_from_slice(&[1.0, 1.0, 1.0, 0.0, 0.001, 0.001]);
    }
    s
}
fn runtime(settings: OperatorSettings) -> Runtime {
    let factory = Factory::new(
        settings,
        settings.prepare_configuration(48000).unwrap(),
        crate::shared_sine_table(),
        48000,
    )
    .unwrap();
    Runtime {
        source: factory.target,
        filter: factory.filter,
        edits: LiveEdits::EMPTY,
        last_targets: automation::base_target_values(&factory.settings),
        factory,
        voices: [Voice::default(); VOICES],
        voice_scan_end: VOICES,
        fading: [StealFade::default(); STEAL_FADE_SLOTS],
        elapsed: 1,
        frames: 1,
        parameters: None,
        phase: (0.0, 0),
        local_frame: 0,
        ledger: Ledger::default(),
        expression: [0.0; 3],
        channel_pitch_bend: 0,
        cc_timbre: 0,
        tone_filter: performance::ToneFilter::default(),
        last_note_pitch: None,
        spread_stage: pitch_perf::SpreadStage::default(),
    }
}
fn on(id: u64, pitch: u8) -> NativeInstrumentEvent {
    NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: id,
        pitch,
        velocity: 100,
    }
}
fn off(id: u64) -> NativeInstrumentEvent {
    NativeInstrumentEvent::NoteOff {
        frame_offset: 0,
        occurrence_id: id,
    }
}
fn process(r: &mut Runtime, events: &[NativeInstrumentEvent], frames: usize) -> Vec<StereoFrame> {
    r.preflight_events(events, frames, &hex_lattice::EMPTY_DEVICE_RESOURCES)
        .unwrap();
    let mut out = vec![[0.0; 2]; frames];
    r.process_block(events, &mut out, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    out
}
fn active(r: &Runtime) -> Vec<u64> {
    let mut ids: Vec<_> = r
        .voices
        .iter()
        .filter(|v| v.id != 0)
        .map(|v| v.id)
        .collect();
    ids.sort_unstable();
    ids
}

#[test]
fn uniform_ordinary_envelopes_match_independent_render_across_handoff_and_release() {
    for global in [false, true] {
        let mut s = settings();
        s.global.active = global;
        for i in 0..4 {
            let base = CORE_FIELDS + i * ENVELOPE_FIELDS;
            s.fields[base..base + 6].copy_from_slice(&[0.1, 1.0, 0.3, 0.001, 0.002, 0.003]);
        }
        let mut fast = runtime(s);
        let mut reference = runtime(s);
        assert!(fast.factory.uniform_envelopes);
        assert!(!fast.factory.companion_active);
        reference.factory.uniform_envelopes = false;
        assert_eq!(
            process(&mut fast, &[on(1, 60)], 128),
            process(&mut reference, &[on(1, 60)], 128)
        );
        let mut handoff = runtime(s);
        handoff.copy_history_from(&fast);
        assert_eq!(
            process(&mut handoff, &[off(1)], 512),
            process(&mut reference, &[off(1)], 512)
        );
        s.fields[CORE_FIELDS + 3 * ENVELOPE_FIELDS + 2] = 0.5;
        assert!(!runtime(s).factory.uniform_envelopes);
    }
}

#[test]
fn edited_single_carrier_keeps_bounded_envelope_work_and_matches_full_render() {
    let mut s = OperatorSettings::defaults();
    s.fields[CORE_FIELDS..CORE_FIELDS + ENVELOPE_FIELDS]
        .copy_from_slice(&[0.0, 0.9, 0.6, 0.001, 0.002, 0.003]);
    let mut fast = runtime(s);
    let mut reference = runtime(s);
    assert!(!fast.factory.uniform_envelopes);
    let amount = automation::target_index(parameter::LFO_AMOUNT).unwrap();
    let mut heard = false;
    for (events, count) in [(&[on(1, 60)][..], 128), (&[][..], 65), (&[off(1)][..], 256)] {
        render::GENERAL_VOICE_FRAMES.set(0);
        let actual = process(&mut fast, events, count);
        assert_eq!(render::GENERAL_VOICE_FRAMES.get(), 0);
        // An unchanged LFO amount lane forces the general per-frame renderer.
        let mut expected = vec![[0.0; 2]; count];
        reference
            .preflight_events(events, count, &hex_lattice::EMPTY_DEVICE_RESOURCES)
            .unwrap();
        reference.process_inner(events, &mut expected, None, &[], None, 1 << amount);
        assert_eq!(render::GENERAL_VOICE_FRAMES.get(), count);
        heard |= actual.iter().any(|frame| *frame != [0.0; 2]);
        for (frame, baseline) in actual.iter().zip(expected) {
            assert_eq!(frame.map(f32::to_bits), baseline.map(f32::to_bits));
        }
        assert_eq!(fast.voices[0].phases, reference.voices[0].phases);
        assert_eq!(fast.voices[0].previous, reference.voices[0].previous);
    }
    assert!(heard);

    // A nonzero modulator must restore the full graph even if it is not a carrier.
    s.fields[4] = 0.5;
    let mut modulated = runtime(s);
    render::GENERAL_VOICE_FRAMES.set(0);
    process(&mut modulated, &[on(1, 60)], 128);
    assert_eq!(render::GENERAL_VOICE_FRAMES.get(), 128);
    assert_ne!(modulated.voices[0].previous[1], 0.0);
}

#[test]
fn sparse_voice_history_skips_unused_slots_and_clears_stale_twins() {
    let mut source = runtime(settings());
    let mut scratch = runtime(settings());
    process(&mut source, &[on(1, 60)], 128);
    process(&mut scratch, &[on(2, 60), on(3, 64), on(4, 67)], 128);
    scratch.copy_history_from(&source);
    assert_eq!(active(&scratch), [1]);
    runtime_impl::HISTORY_VISITS.set(0);
    scratch.copy_history_from(&source);
    assert_eq!(runtime_impl::HISTORY_VISITS.get(), 1);
    let events = [off(1), on(5, 65)];
    assert_eq!(
        process(&mut source, &events, 128),
        process(&mut scratch, &events, 128)
    );
    process(&mut source, &[], 4608);
    scratch.copy_history_from(&source);
    assert_eq!(active(&scratch), [5]);
    assert!(!scratch.is_quiescent());
    assert_eq!(
        process(&mut source, &[], 128),
        process(&mut scratch, &[], 128)
    );
}

#[test]
fn held_voice_preflight_rejects_frame_and_age_overflow() {
    for global in [false, true] {
        let mut s = settings();
        s.global.active = global;
        let mut r = runtime(s);
        process(&mut r, &[on(1, 60)], 1);
        let voice = r.voices.iter_mut().find(|voice| voice.id == 1).unwrap();
        voice.age = u64::MAX - 1;
        assert!(
            r.preflight_events(&[], 1, &hex_lattice::EMPTY_DEVICE_RESOURCES)
                .is_ok()
        );
        assert_eq!(
            r.preflight_events(&[], 2, &hex_lattice::EMPTY_DEVICE_RESOURCES),
            Err(Error::InvalidEventBatch)
        );
        r.voices.iter_mut().find(|voice| voice.id == 1).unwrap().age = 1;
        r.local_frame = u64::MAX - 1;
        assert_eq!(
            r.preflight_events(&[], 2, &hex_lattice::EMPTY_DEVICE_RESOURCES),
            Err(Error::InvalidEventBatch)
        );
    }
}

#[test]
fn releasing_voice_can_retire_before_its_age_would_overflow() {
    let mut r = runtime(settings());
    process(&mut r, &[on(1, 60)], 1);
    let voice = r.voices.iter_mut().find(|voice| voice.id == 1).unwrap();
    voice.age = u64::MAX - 1;
    voice.gate = Some(0);
    voice.envelope_gate = Some(0);
    voice.envelope_age = u64::MAX as f64;
    voice.drain = quality::TAIL as u32 - 1;
    assert!(
        r.preflight_events(&[], 2, &hex_lattice::EMPTY_DEVICE_RESOURCES)
            .is_ok()
    );
}

#[test]
fn note_added_in_later_slot_mid_block_matches_partitioned_render() {
    for global in [false, true] {
        let mut s = settings();
        s.global.active = global;
        let mut whole = runtime(s);
        let mut partitioned = runtime(s);
        let mut one_voice = runtime(s);
        assert_eq!(
            process(&mut whole, &[on(1, 60)], 64),
            process(&mut partitioned, &[on(1, 60)], 64)
        );
        process(&mut one_voice, &[on(1, 60)], 64);
        let without_new_voice = process(&mut one_voice, &[], 128);
        let delayed = NativeInstrumentEvent::NoteOn {
            frame_offset: 33,
            occurrence_id: 2,
            pitch: 67,
            velocity: 100,
        };
        let actual = process(&mut whole, &[delayed], 128);
        let mut expected = process(&mut partitioned, &[], 33);
        expected.extend(process(&mut partitioned, &[on(2, 67)], 95));
        assert_eq!(actual, expected);
        assert_ne!(actual, without_new_voice);
    }
}

#[test]
fn held_voice_release_inside_block_matches_partitioned_render() {
    for global in [false, true] {
        let mut s = settings();
        s.global.active = global;
        let mut whole = runtime(s);
        let mut partitioned = runtime(s);
        assert_eq!(
            process(&mut whole, &[on(1, 60)], 128),
            process(&mut partitioned, &[on(1, 60)], 128)
        );
        let delayed_off = NativeInstrumentEvent::NoteOff {
            frame_offset: 33,
            occurrence_id: 1,
        };
        let actual = process(&mut whole, &[delayed_off], 256);
        let mut expected = process(&mut partitioned, &[], 33);
        expected.extend(process(&mut partitioned, &[off(1)], 223));
        assert_eq!(actual, expected);
        assert_eq!(
            process(&mut whole, &[], 5000),
            process(&mut partitioned, &[], 5000)
        );
        assert!(whole.is_quiescent());
        assert!(partitioned.is_quiescent());
    }
}

#[test]
fn uniform_companion_matches_independent_machines_through_handoff_and_release() {
    struct Clock(u64);
    impl NativeInstrumentClock for Clock {
        fn beat_at_offset(&self, offset: usize) -> Option<u64> {
            let frame = self.0 + offset as u64;
            Some(frame * (1 << 25) + if frame >= 40 { 1000 << 32 } else { 0 })
        }
        fn performance_frame_at_offset(&self, offset: usize) -> Option<u64> {
            Some(self.0 + offset as u64)
        }
        fn transport_is_running(&self) -> Option<bool> {
            Some(true)
        }
    }
    fn render(
        r: &mut Runtime,
        events: &[NativeInstrumentEvent],
        frames: usize,
        at: u64,
    ) -> Vec<StereoFrame> {
        let clock = Clock(at);
        r.preflight_events(events, frames, &hex_lattice::EMPTY_DEVICE_RESOURCES)
            .unwrap();
        r.preflight_clock(Some(&clock), frames, &hex_lattice::EMPTY_DEVICE_RESOURCES)
            .unwrap();
        let mut output = vec![[0.0; 2]; frames];
        r.process_block_with_clock(
            events,
            &mut output,
            Some(&clock),
            &hex_lattice::EMPTY_DEVICE_RESOURCES,
        );
        output
    }
    for mode in 1..=4 {
        for global in [false, true] {
            let mut s = settings();
            s.global.active = global;
            for row in &mut s.companion.words {
                row[5] = mode;
                row[6] = 0.001_f32.to_bits();
                row[7] = 0;
            }
            let mut fast = runtime(s);
            let mut reference = runtime(s);
            assert!(fast.factory.uniform_companion);
            reference.factory.uniform_companion = false;
            assert_eq!(
                render(&mut fast, &[on(1, 60)], 128, 0),
                render(&mut reference, &[on(1, 60)], 128, 0)
            );
            let mut fast_handoff = runtime(s);
            let mut reference_handoff = runtime(s);
            reference_handoff.factory.uniform_companion = false;
            assert!(fast_handoff.can_copy_history_from(&fast));
            fast_handoff.copy_history_from(&fast);
            reference_handoff.copy_history_from(&reference);
            let mut retargeted = runtime(s);
            let mut reference_retargeted = runtime(s);
            reference_retargeted.factory.uniform_companion = false;
            let InstrumentHistoryRetargetPreparation::Prepared(proof) = retargeted
                .factory
                .prepare_history_retarget_target()
                .unwrap()
            else {
                panic!("prepared target")
            };
            let InstrumentHistoryRetargetPreparation::Prepared(reference_proof) =
                reference_retargeted
                    .factory
                    .prepare_history_retarget_target()
                    .unwrap()
            else {
                panic!("prepared target")
            };
            assert!(retargeted.can_retarget_history_from(&fast, proof.as_ref()));
            assert!(
                reference_retargeted
                    .can_retarget_history_from(&reference, reference_proof.as_ref())
            );
            retargeted.retarget_history_from(&fast, proof.as_ref());
            reference_retargeted.retarget_history_from(&reference, reference_proof.as_ref());
            assert_eq!(
                render(&mut fast_handoff, &[off(1)], 128, 128),
                render(&mut reference_handoff, &[off(1)], 128, 128)
            );
            assert_eq!(
                render(&mut retargeted, &[off(1)], 128, 128),
                render(&mut reference_retargeted, &[off(1)], 128, 128)
            );
            assert_eq!(
                render(&mut fast_handoff, &[], 5000, 256),
                render(&mut reference_handoff, &[], 5000, 256)
            );
            assert!(fast_handoff.is_quiescent());
            assert!(reference_handoff.is_quiescent());
        }
    }
}

#[test]
fn partial_companion_groups_match_independent_machines_across_lifecycle() {
    struct Clock(u64);
    impl NativeInstrumentClock for Clock {
        fn beat_at_offset(&self, offset: usize) -> Option<u64> {
            let frame = self.0 + offset as u64;
            Some(frame * (1 << 25) + if frame >= 40 { 1000 << 32 } else { 0 })
        }
        fn performance_frame_at_offset(&self, offset: usize) -> Option<u64> {
            Some(self.0 + offset as u64)
        }
        fn transport_is_running(&self) -> Option<bool> {
            Some(true)
        }
    }
    fn render(
        r: &mut Runtime,
        events: &[NativeInstrumentEvent],
        frames: usize,
        at: u64,
    ) -> Vec<StereoFrame> {
        let clock = Clock(at);
        r.preflight_events(events, frames, &hex_lattice::EMPTY_DEVICE_RESOURCES)
            .unwrap();
        r.preflight_clock(Some(&clock), frames, &hex_lattice::EMPTY_DEVICE_RESOURCES)
            .unwrap();
        let mut output = vec![[0.0; 2]; frames];
        r.process_block_with_clock(
            events,
            &mut output,
            Some(&clock),
            &hex_lattice::EMPTY_DEVICE_RESOURCES,
        );
        output
    }
    let partitions = [
        [0, 0, 0, 0],
        [0, 0, 0, 1],
        [0, 0, 1, 0],
        [0, 0, 1, 1],
        [0, 0, 1, 2],
        [0, 1, 0, 0],
        [0, 1, 0, 1],
        [0, 1, 0, 2],
        [0, 1, 1, 0],
        [0, 1, 1, 1],
        [0, 1, 1, 2],
        [0, 1, 2, 0],
        [0, 1, 2, 1],
        [0, 1, 2, 2],
        [0, 1, 2, 3],
    ];
    for (index, pattern) in partitions.into_iter().enumerate() {
        for mode in 0..=if index == 1 || index == 6 { 4 } else { 1 } {
            for global in [false, true] {
                let mut s = settings();
                s.global.active = global;
                for (operator, group) in pattern.into_iter().enumerate() {
                    s.fields[28 + operator] = 0.25;
                    s.fields[CORE_FIELDS + operator * ENVELOPE_FIELDS + 2] =
                        [0.2, 0.4, 0.6, 0.8][group];
                    s.companion.words[operator][5] = mode;
                    s.companion.words[operator][4] = 0.1_f32.to_bits();
                    s.companion.words[operator][6] = 0.001_f32.to_bits();
                    s.companion.words[operator][7] = 0;
                }
                let mut fast = runtime(s);
                let mut reference = runtime(s);
                if pattern == [0, 0, 0, 0] {
                    assert!(fast.factory.uniform_companion);
                } else if pattern == [0, 1, 2, 3] {
                    assert!(!fast.factory.uniform_companion && !fast.factory.partial_companion);
                    assert_eq!(fast.factory.shared_loop_timing, mode == 1);
                } else {
                    assert!(fast.factory.partial_companion);
                }
                reference.factory.uniform_companion = false;
                reference.factory.partial_companion = false;
                reference.factory.shared_loop_timing = false;
                assert_eq!(
                    render(&mut fast, &[on(1, 60)], 128, 0),
                    render(&mut reference, &[on(1, 60)], 128, 0),
                    "pattern={pattern:?} mode={mode} global={global}"
                );
                let mut fast_handoff = runtime(s);
                let mut reference_handoff = runtime(s);
                reference_handoff.factory.uniform_companion = false;
                reference_handoff.factory.partial_companion = false;
                reference_handoff.factory.shared_loop_timing = false;
                assert!(fast_handoff.can_copy_history_from(&fast));
                fast_handoff.copy_history_from(&fast);
                reference_handoff.copy_history_from(&reference);
                if index == 1 || index == 6 || index == 14 {
                    let mut retargeted = runtime(s);
                    let mut reference_retargeted = runtime(s);
                    reference_retargeted.factory.uniform_companion = false;
                    reference_retargeted.factory.partial_companion = false;
                    reference_retargeted.factory.shared_loop_timing = false;
                    let InstrumentHistoryRetargetPreparation::Prepared(proof) = retargeted
                        .factory
                        .prepare_history_retarget_target()
                        .unwrap()
                    else {
                        panic!("prepared target")
                    };
                    let InstrumentHistoryRetargetPreparation::Prepared(reference_proof) =
                        reference_retargeted
                            .factory
                            .prepare_history_retarget_target()
                            .unwrap()
                    else {
                        panic!("prepared target")
                    };
                    assert!(retargeted.can_retarget_history_from(&fast, proof.as_ref()));
                    assert!(
                        reference_retargeted
                            .can_retarget_history_from(&reference, reference_proof.as_ref())
                    );
                    retargeted.retarget_history_from(&fast, proof.as_ref());
                    reference_retargeted
                        .retarget_history_from(&reference, reference_proof.as_ref());
                    assert_eq!(
                        render(&mut retargeted, &[off(1)], 128, 128),
                        render(&mut reference_retargeted, &[off(1)], 128, 128)
                    );
                }
                assert_eq!(
                    render(&mut fast_handoff, &[off(1)], 128, 128),
                    render(&mut reference_handoff, &[off(1)], 128, 128),
                    "pattern={pattern:?} mode={mode} global={global}"
                );
                let tail = if index == 1 || index == 6 || index == 14 {
                    5000
                } else {
                    256
                };
                assert_eq!(
                    render(&mut fast_handoff, &[], tail, 256),
                    render(&mut reference_handoff, &[], tail, 256),
                    "pattern={pattern:?} mode={mode} global={global}"
                );
                if tail == 5000 {
                    assert!(fast_handoff.is_quiescent());
                    assert!(reference_handoff.is_quiescent());
                }
            }
        }
    }
}

#[test]
fn shared_loop_timing_requires_matching_prepared_timing_inputs() {
    let mut s = settings();
    for i in 0..4 {
        s.companion.words[i][5] = 1;
        s.fields[CORE_FIELDS + i * ENVELOPE_FIELDS + 2] = 0.1 + i as f32 * 0.2;
    }
    assert!(runtime(s).factory.shared_loop_timing);
    for word in [3, 5, 6] {
        let mut different = s;
        different.companion.words[3][word] ^= 1;
        assert!(!runtime(different).factory.shared_loop_timing);
    }
    for field in [3, 4] {
        let mut different = s;
        different.fields[CORE_FIELDS + 3 * ENVELOPE_FIELDS + field] = 0.1;
        assert!(!runtime(different).factory.shared_loop_timing);
    }
}

#[test]
fn uniform_companion_requires_bit_identical_authored_laws() {
    let mut s = settings();
    for row in &mut s.companion.words {
        row[5] = 1;
    }
    assert!(runtime(s).factory.uniform_companion);
    s.companion.words[3][5] = 4;
    assert!(!runtime(s).factory.uniform_companion);
    s.fields[31] = 1.0;
    let mut independent = runtime(s);
    let mut incorrectly_shared = runtime(s);
    incorrectly_shared.factory.uniform_companion = true;
    assert_ne!(
        process(&mut independent, &[on(1, 60)], 512),
        process(&mut incorrectly_shared, &[on(1, 60)], 512)
    );
    s.companion.words[3][5] = 1;
    let mut different_law = s;
    different_law.fields[CORE_FIELDS + 3 * ENVELOPE_FIELDS + 2] = 0.8;
    let mut previous = runtime(different_law);
    process(&mut previous, &[on(1, 60)], 64);
    let mut target = runtime(s);
    let InstrumentHistoryRetargetPreparation::Prepared(proof) =
        target.factory.prepare_history_retarget_target().unwrap()
    else {
        panic!("prepared target")
    };
    // A live edit can converge to identical settings without permitting
    // the holder's distinct histories to alias.
    assert!(target.can_retarget_history_from(&previous, proof.as_ref()));
    target.retarget_history_from(&previous, proof.as_ref());
    assert!(target.voices[0].independent_machines);
    assert_eq!(process(&mut target, &[], 1), process(&mut previous, &[], 1));
    for i in 0..4 {
        s.fields[CORE_FIELDS + i * ENVELOPE_FIELDS] = 0.0;
    }
    s.fields[CORE_FIELDS] = -0.0;
    assert!(!runtime(s).factory.uniform_companion);
}
#[test]
fn oldest_stealing_keeps_64_occurrence_admission_and_silent_noteoffs() {
    let mut s = settings();
    s.global.voices = 1;
    let mut r = runtime(s);
    process(&mut r, &[on(1, 60), on(2, 62), on(3, 64)], 1);
    assert_eq!(active(&r), vec![2, 3]);
    assert_eq!(r.factory.max_active_occurrences(), 64);
    assert_eq!(r.ledger.held.iter().filter(|h| h.id != 0).count(), 3);
    process(&mut r, &[off(1)], 1);
    assert_eq!(active(&r), vec![2, 3]);
    assert!(
        r.preflight_events(&[off(1)], 1, &hex_lattice::EMPTY_DEVICE_RESOURCES)
            .is_err()
    );
    assert!(
        r.preflight_events(&[on(2, 60)], 1, &hex_lattice::EMPTY_DEVICE_RESOURCES)
            .is_err()
    );
    let mut full = runtime(s);
    let events: Vec<_> = (1..=64).map(|id| on(id, 60 + (id % 12) as u8)).collect();
    process(&mut full, &events, 1);
    assert_eq!(
        full.preflight_events(&[on(65, 60)], 1, &hex_lattice::EMPTY_DEVICE_RESOURCES),
        Err(Error::EventCapacityExceeded)
    );
    let offs: Vec<_> = (1..=64).map(off).collect();
    process(&mut full, &offs, 5000);
    assert!(full.is_quiescent());
}
#[test]
fn same_pitch_retrigger_displaces_only_sound_and_mono_legato_returns_latest_held() {
    let mut s = settings();
    s.global.voices = 2;
    let mut r = runtime(s);
    process(&mut r, &[on(1, 60)], 80);
    process(&mut r, &[on(2, 60)], 1);
    assert_eq!(active(&r), vec![2]);
    assert_eq!(r.voices[0].age, 1);
    process(&mut r, &[off(1)], 1);
    assert_eq!(active(&r), vec![2]);
    s.global.voices = 0;
    s.global.retrigger = false;
    let mut r = runtime(s);
    process(&mut r, &[on(1, 60)], 80);
    let previous = r.voices[0];
    process(&mut r, &[on(2, 64)], 1);
    assert_eq!(r.voices[0].age, 81);
    assert_ne!(r.voices[0].phases, [0; 4]);
    assert_eq!(r.voices[0].envelope_age, previous.envelope_age + 1.0);
    process(&mut r, &[on(3, 67)], 1);
    process(&mut r, &[off(3)], 1);
    assert_eq!(active(&r), vec![2]);
    assert_eq!(r.voices[0].note.midi_origin(), (64, 100));
    process(&mut r, &[off(2)], 1);
    assert_eq!(active(&r), vec![1]);
    process(&mut r, &[off(1)], 5000);
    assert!(r.is_quiescent());
}
#[test]
fn shrink_pan_quality_expression_and_clock_survive_live_retarget_copy_reset() {
    let mut s = settings();
    s.global.retrigger = false;
    s.global.random = 80.0;
    let mut source = runtime(s);
    process(&mut source, &[on(1, 60), on(2, 64), on(3, 67)], 123);
    let mut target_settings = s;
    target_settings.global.voices = 0;
    target_settings.global.pan = 50.0;
    target_settings.global.antialias = false;
    target_settings.global.interpolation = false;
    let mut target = runtime(target_settings);
    let InstrumentHistoryRetargetPreparation::Prepared(proof) =
        target.factory.prepare_history_retarget_target().unwrap()
    else {
        panic!("proof")
    };
    assert!(target.can_retarget_history_from(&source, proof.as_ref()));
    target.retarget_history_from(&source, proof.as_ref());
    assert_eq!(active(&target), vec![3]);
    assert_eq!(target.ledger.held.iter().filter(|h| h.id != 0).count(), 3);
    let pcm = process(&mut target, &[], 100);
    assert!(pcm.iter().all(|frame| frame[0] == 0.0));
    assert!(pcm.iter().any(|frame| frame[1] != 0.0));
    process(&mut target, &[off(3)], 1);
    assert_eq!(active(&target), vec![2]);
    let mut copy = runtime(target_settings);
    assert!(copy.can_copy_history_from(&target));
    copy.copy_history_from(&target);
    assert_eq!(process(&mut target, &[], 100), process(&mut copy, &[], 100));
    copy.reset();
    assert!(copy.is_quiescent());
    assert!(
        copy.preflight_events(&[off(1)], 1, &hex_lattice::EMPTY_DEVICE_RESOURCES)
            .is_err()
    );
}
#[test]
fn expression_modulates_held_pitch_pan_and_time_without_editing_authored_state() {
    let mut s = settings();
    s.modulation
        .patch(ParameterId::from_static(628), ParameterValue::Choice(11))
        .unwrap();
    s.modulation
        .patch(ParameterId::from_static(629), ParameterValue::Float(100.0))
        .unwrap();
    s.modulation
        .patch(ParameterId::from_static(636), ParameterValue::Choice(13))
        .unwrap();
    s.modulation
        .patch(ParameterId::from_static(637), ParameterValue::Float(25.0))
        .unwrap();
    let mut r = runtime(s);
    process(&mut r, &[on(1, 60)], 100);
    let age = r.voices[0].envelope_age;
    let events = [
        NativeInstrumentEvent::Expression {
            frame_offset: 0,
            expression: NativeInstrumentExpression::ChannelPressure(127),
        },
        NativeInstrumentEvent::Expression {
            frame_offset: 0,
            expression: NativeInstrumentExpression::PitchBend(8191),
        },
        NativeInstrumentEvent::Expression {
            frame_offset: 0,
            expression: NativeInstrumentExpression::ModWheel(127),
        },
    ];
    let pcm = process(&mut r, &events, 10);
    assert!(pcm.iter().all(|frame| frame[0] == 0.0));
    assert_eq!(r.voices[0].effective.pitch_semitones, 5.0);
    assert_eq!(r.voices[0].envelope_age, age + 20.0);
    assert_eq!(r.factory.settings, s);
    assert!(
        r.preflight_events(
            &[NativeInstrumentEvent::Expression {
                frame_offset: 0,
                expression: NativeInstrumentExpression::PitchBend(8192)
            }],
            1,
            &hex_lattice::EMPTY_DEVICE_RESOURCES,
        )
        .is_err()
    );
    let mut legacy = s;
    legacy.global = global::Settings::legacy();
    assert!(
        runtime(legacy)
            .preflight_events(&events, 10, &hex_lattice::EMPTY_DEVICE_RESOURCES)
            .is_err()
    );
}
#[test]
fn global_pcm_and_expression_are_partition_independent() {
    fn render(partition: usize) -> Vec<StereoFrame> {
        let mut s = settings();
        s.global.voices = 1;
        s.global.random = 50.0;
        s.global.key = 20.0;
        let mut r = runtime(s);
        let timeline = [
            (0, on(1, 60)),
            (17, on(2, 64)),
            (40, on(3, 67)),
            (55, off(1)),
            (
                70,
                NativeInstrumentEvent::Expression {
                    frame_offset: 0,
                    expression: NativeInstrumentExpression::PitchBend(-4000),
                },
            ),
            (120, off(2)),
            (200, off(3)),
        ];
        let mut out = Vec::new();
        for start in (0..4800).step_by(partition) {
            let end = (start + partition).min(4800);
            let events: Vec<_> = timeline
                .iter()
                .filter(|(at, _)| *at >= start && *at < end)
                .map(|(at, event)| match *event {
                    NativeInstrumentEvent::NoteOn {
                        occurrence_id,
                        pitch,
                        velocity,
                        ..
                    } => NativeInstrumentEvent::NoteOn {
                        frame_offset: at - start,
                        occurrence_id,
                        pitch,
                        velocity,
                    },
                    NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                        NativeInstrumentEvent::NoteOff {
                            frame_offset: at - start,
                            occurrence_id,
                        }
                    }
                    NativeInstrumentEvent::NotePressure { .. }
                    | NativeInstrumentEvent::NotePitchBend { .. }
                    | NativeInstrumentEvent::NoteTimbre { .. }
                    | NativeInstrumentEvent::ControlChange { .. }
                    | NativeInstrumentEvent::PitchBend { .. } => {
                        panic!("unexpected test note expression")
                    }
                    NativeInstrumentEvent::Expression { expression, .. } => {
                        NativeInstrumentEvent::Expression {
                            frame_offset: at - start,
                            expression,
                        }
                    }
                })
                .collect();
            out.extend(process(&mut r, &events, end - start));
        }
        assert!(r.is_quiescent());
        out
    }
    let expected = render(1);
    for partition in [17, 64, 127, 256] {
        assert_eq!(expected, render(partition));
    }
}
#[test]
fn decimator_rejects_folded_high_band_and_retains_low_band_and_finite_tail() {
    fn rms(frequency: f64) -> f64 {
        let mut d = quality::Decimator::default();
        let mut energy = 0.0;
        for at in 0..8192 {
            let sample = d.sample((std::f64::consts::TAU * frequency * at as f64).sin() as f32);
            if at >= 4096 {
                energy += f64::from(sample).powi(2);
            }
        }
        (energy / 4096.0).sqrt()
    }
    assert!(rms(0.03) > 0.7);
    assert!(rms(0.4) < 0.001, "high band must be attenuated by over56dB");
    let mut d = quality::Decimator::default();
    d.sample(1.0);
    for _ in 0..8192 {
        d.sample(0.0);
    }
    assert!(d.quiet());
}
#[test]
fn interpolation_and_antialias_switch_actual_held_pcm() {
    let s = settings();
    let mut r = runtime(s);
    process(&mut r, &[on(1, 69)], 80);
    let mut altered = s;
    altered.global.interpolation = false;
    altered.global.antialias = false;
    let mut target = runtime(altered);
    let InstrumentHistoryRetargetPreparation::Prepared(proof) =
        target.factory.prepare_history_retarget_target().unwrap()
    else {
        panic!("proof")
    };
    target.retarget_history_from(&r, proof.as_ref());
    assert_ne!(process(&mut r, &[], 128), process(&mut target, &[], 128));
}
#[test]
fn mono_different_pitch_is_legato_with_retrigger_enabled() {
    let mut s = settings();
    s.global.voices = 0;
    assert!(s.global.retrigger);
    let mut r = runtime(s);
    process(&mut r, &[on(1, 60)], 80);
    process(&mut r, &[on(2, 64)], 1);
    assert_eq!(r.voices[0].age, 81);
    assert_eq!(r.voices[0].envelope_age, 81.0);
    process(&mut r, &[off(2)], 1);
    assert_eq!(r.voices[0].age, 82);
    assert_eq!(r.voices[0].note.midi_origin(), (60, 100));
}
#[test]
fn fm_sideband_fold_is_reduced_by_decimator() {
    fn render(antialias: bool) -> Vec<StereoFrame> {
        let mut s = settings();
        s.fields[3] = 16.0;
        s.fields[4] = 4.0;
        s.fields[16] = 0.25;
        s.global.antialias = antialias;
        let mut r = runtime(s);
        process(&mut r, &[on(1, 69)], 1024);
        process(&mut r, &[], 48000)
    }
    fn amplitude(frames: &[StereoFrame], hz: f64) -> f64 {
        let (real, imaginary) =
            frames
                .iter()
                .enumerate()
                .fold((0.0, 0.0), |(r, i), (at, frame)| {
                    let angle = std::f64::consts::TAU * hz * at as f64 / 48000.0;
                    (
                        r + f64::from(frame[0]) * angle.cos(),
                        i + f64::from(frame[0]) * angle.sin(),
                    )
                });
        2.0 * real.hypot(imaginary) / frames.len() as f64
    }
    let naive = render(false);
    let filtered = render(true);
    let before = amplitude(&naive, 19400.0);
    let after = amplitude(&filtered, 19400.0);
    assert!(before > 0.05, "sideband fixture {before}");
    assert!(after < before * 0.1, "FM fold {before} -> {after}");
}
#[test]
fn filters_and_quality_are_finite_at_supported_sample_rate_extremes() {
    for rate in [8000, 48000, 192000] {
        let mut s = settings();
        s.filter
            .patch(ParameterId::from_static(20001), ParameterValue::Bool(true))
            .unwrap();
        s.modulation
            .patch(ParameterId::from_static(620), ParameterValue::Choice(5))
            .unwrap();
        s.modulation
            .patch(ParameterId::from_static(621), ParameterValue::Float(100.0))
            .unwrap();
        let factory = Factory::new(
            s,
            s.prepare_configuration(rate).unwrap(),
            crate::shared_sine_table(),
            rate,
        )
        .unwrap();
        let mut runtime = factory.create_runtime();
        runtime
            .preflight_events(&[on(1, 48)], 1000, &hex_lattice::EMPTY_DEVICE_RESOURCES)
            .unwrap();
        let mut pcm = [[0.0; 2]; 1000];
        runtime.process_block(&[on(1, 48)], &mut pcm, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        assert!(pcm.iter().flatten().all(|v| v.is_finite()));
        assert!(pcm.iter().flatten().any(|v| *v != 0.0));
    }
}
#[test]
fn new_mutable_default_uses_serial_levels_as_the_fm_controls() {
    let baseline = OperatorSettings::defaults();
    assert!(baseline.global.active);
    assert_eq!(baseline.global.capacity(), 8);
    let mut first = runtime(baseline);
    let dry = process(&mut first, &[on(1, 60)], 512);
    assert!(dry.iter().any(|f| f[0] != 0.0));
    for operator in 1..4 {
        assert_eq!(baseline.fields[operator * 3 + 1], 0.0);
    }
    let mut enabled = baseline;
    enabled.fields[4] = 1.0;
    let mut second = runtime(enabled);
    let modulated = process(&mut second, &[on(1, 60)], 512);
    assert_ne!(dry, modulated);
    enabled.fields[1] = 0.0;
    let mut muted = runtime(enabled);
    assert!(
        process(&mut muted, &[on(1, 60)], 512)
            .iter()
            .all(|f| *f == [0.0; 2])
    );
}

#[test]
fn legacy_held_notes_opt_into_globals_with_original_midi_and_retire_stolen_ids() {
    let mut old = settings();
    old.global = global::Settings::legacy();
    let mut source = runtime(old);
    process(&mut source, &[on(40, 60), on(10, 64), on(30, 67)], 90);
    let mut new = old;
    new.global = global::Settings::default();
    new.global.voices = 0;
    new.global.key = 100.0;
    let mut target = runtime(new);
    let InstrumentHistoryRetargetPreparation::Prepared(proof) =
        target.factory.prepare_history_retarget_target().unwrap()
    else {
        panic!("proof")
    };
    assert!(target.can_retarget_history_from(&source, proof.as_ref()));
    target.retarget_history_from(&source, proof.as_ref());
    assert_eq!(
        active(&target),
        vec![40],
        "equal-age adoption has a stable occurrence-id tie break"
    );
    assert_eq!(target.voices[0].note.midi_origin(), (60, 100));
    assert_eq!(target.voices[0].envelope_age, 90.0);
    process(&mut target, &[off(40)], 1);
    assert_eq!(active(&target), vec![30]);
    process(&mut target, &[off(10), off(30)], 5000);
    assert!(target.is_quiescent());
}

#[test]
fn time_modulated_release_admission_matches_pcm_across_block_boundaries() {
    fn render(partition: usize) -> Vec<StereoFrame> {
        let mut s = settings();
        s.modulation
            .patch(ParameterId::from_static(620), ParameterValue::Choice(13))
            .unwrap();
        s.modulation
            .patch(ParameterId::from_static(621), ParameterValue::Float(-100.0))
            .unwrap();
        let mut r = runtime(s);
        process(&mut r, &[on(1, 60)], 10);
        process(&mut r, &[off(1)], 1);
        let mut pcm = Vec::new();
        for start in (0..4400).step_by(partition) {
            pcm.extend(process(&mut r, &[], partition.min(4400 - start)));
        }
        assert!(r.is_quiescent());
        r.preflight_events(&[on(1, 60)], 1, &hex_lattice::EMPTY_DEVICE_RESOURCES)
            .unwrap();
        pcm
    }
    assert_eq!(render(1), render(127));
}

#[test]
fn algorithm_retarget_changes_held_graph_without_resetting_note_history() {
    let mut before = settings();
    before.fields[12..32].copy_from_slice(&algorithms::CATALOG[0].routing_fields());
    let mut source = runtime(before);
    process(&mut source, &[on(1, 60)], 90);
    let voice = source.voices[0];
    let mut after = before;
    after.fields[12..32].copy_from_slice(&algorithms::CATALOG[10].routing_fields());
    let mut target = runtime(after);
    let InstrumentHistoryRetargetPreparation::Prepared(proof) =
        target.factory.prepare_history_retarget_target().unwrap()
    else {
        panic!("proof")
    };
    assert!(target.can_retarget_history_from(&source, proof.as_ref()));
    target.retarget_history_from(&source, proof.as_ref());
    assert_eq!(target.voices[0].phases, voice.phases);
    assert_eq!(target.voices[0].envelope_age, voice.envelope_age);
    assert_eq!(target.voices[0].age, voice.age);
    assert_eq!(target.voices[0].id, voice.id);
    assert_ne!(
        process(&mut source, &[], 512),
        process(&mut target, &[], 512)
    );
    let mut incompatible = after;
    incompatible.fields[0] = 2.0;
    assert!(!runtime(incompatible).can_retarget_history_from(&target, proof.as_ref()));
    let old = super::super::tests::legacy_state();
    let selected = OPERATOR_METADATA
        .patch_parameter(&old, parameter::ALGORITHM, ParameterValue::Choice(1))
        .unwrap();
    assert!(
        OperatorSettings::from_state(&selected)
            .unwrap()
            .global
            .active
    );
}

#[test]
fn cross_rate_retarget_and_active_to_legacy_history_are_refused() {
    let s = settings();
    let mut source = runtime(s);
    process(&mut source, &[on(1, 60)], 30);
    let other_factory = Factory::new(
        s,
        s.prepare_configuration(96000).unwrap(),
        crate::shared_sine_table(),
        96000,
    )
    .unwrap();
    let other = other_factory.create_runtime();
    let InstrumentHistoryRetargetPreparation::Prepared(proof) =
        other_factory.prepare_history_retarget_target().unwrap()
    else {
        panic!("proof")
    };
    assert!(!other.can_retarget_history_from(&source, proof.as_ref()));
    let mut old = s;
    old.global = global::Settings::legacy();
    let target = runtime(old);
    let InstrumentHistoryRetargetPreparation::Prepared(proof) =
        target.factory.prepare_history_retarget_target().unwrap()
    else {
        panic!("proof")
    };
    assert!(!target.can_retarget_history_from(&source, proof.as_ref()));
    source.reset();
    assert!(target.can_retarget_history_from(&source, proof.as_ref()));
    let state = s.to_state().unwrap();
    let legacy = OPERATOR_METADATA
        .patch_parameter(&state, parameter::GLOBAL_MODE, ParameterValue::Choice(0))
        .unwrap();
    assert_eq!(
        OPERATOR_METADATA
            .read_parameter(&legacy, parameter::GLOBAL_MODE)
            .unwrap(),
        ParameterValue::Choice(0)
    );
    for id in [601, 602, 603, 604, 605, 606, 607, 620, 621, 639] {
        assert!(
            !OPERATOR_METADATA
                .parameter_enabled(&legacy, ParameterId::from_static(id))
                .unwrap()
        );
    }
    assert!(
        OPERATOR_METADATA
            .parameter_enabled(&legacy, parameter::GLOBAL_MODE)
            .unwrap()
    );
    assert!(
        OPERATOR_METADATA
            .parameter_enabled(&legacy, parameter::ALGORITHM)
            .unwrap()
    );
}

#[test]
fn sparse_history_copy_matches_full_copy_after_voice_reuse() {
    for global in [false, true] {
        let mut settings = settings();
        settings.global.active = global;
        let mut source = runtime(settings);
        process(&mut source, &[on(1, 60), on(2, 64)], 80);
        process(&mut source, &[off(2)], 8);
        // A released slot can leave a hole before a retained voice.
        source.voices.swap(1, 3);
        // This synthetic move bypasses the normal event scan.
        source.voice_scan_end = VOICES;
        let mut actual = runtime(settings);
        let mut twin = runtime(settings);
        let mut full_copy = runtime(settings);
        for target in [&mut actual, &mut twin, &mut full_copy] {
            process(target, &[on(10, 48), on(11, 50), on(12, 52)], 24);
            target.copy_history_from(&source);
        }
        // Independent reference copies every slot, including empty ones.
        full_copy.voices.copy_from_slice(&source.voices);
        assert_eq!(active(&actual), active(&full_copy));
        assert_eq!(active(&twin), active(&full_copy));
        for events in [&[on(3, 67)][..], &[off(1)][..], &[][..]] {
            let expected = process(&mut full_copy, events, 128);
            assert_eq!(process(&mut actual, events, 128), expected);
            assert_eq!(process(&mut twin, events, 128), expected);
        }
    }
}

#[test]
fn zero_occurrence_noteoff_history_is_preserved_on_copy() {
    let mut s = settings();
    s.global.active = false;
    let mut source = runtime(s);
    process(&mut source, &[off(0)], 1);
    let mut target = runtime(s);
    target.copy_history_from(&source);
    let next = &[off(0)];
    assert_eq!(
        target.preflight_events(next, 1, &hex_lattice::EMPTY_DEVICE_RESOURCES),
        source.preflight_events(next, 1, &hex_lattice::EMPTY_DEVICE_RESOURCES)
    );
    let clean = runtime(s);
    target.copy_history_from(&clean);
    assert_eq!(
        target.preflight_events(next, 1, &hex_lattice::EMPTY_DEVICE_RESOURCES),
        clean.preflight_events(next, 1, &hex_lattice::EMPTY_DEVICE_RESOURCES)
    );
}

#[test]
fn channel_pitch_bend_and_cc_timbre_persist_across_block_commits_and_live_retargets() {
    use hex_lattice::{NativeInstrumentRuntimeLimits, NativeInstrumentRuntimePair};

    for global_active in [false, true] {
        let mut s = settings();
        s.global.active = global_active;
        // Enable modulator op 2 -> carrier op 1 via validated parameter patch so
        // CC74 timbre audibly boosts FM modulation depth.
        let patched_state = OPERATOR_METADATA
            .patch_parameter(
                &s.to_state().unwrap(),
                ParameterId::from_static(13 + 4),
                ParameterValue::Float(0.5),
            )
            .unwrap();
        let mut s = OperatorSettings::from_state(&patched_state).unwrap();
        s.global.active = global_active;
        let factory = Factory::new(
            s,
            s.prepare_configuration(48_000).unwrap(),
            crate::shared_sine_table(),
            48_000,
        )
        .unwrap();
        let limits = NativeInstrumentRuntimeLimits {
            max_pair_bytes: 512 * 1024,
            max_events_per_block: 512,
            max_active_occurrences: 64,
            max_tail_frames: 48_000 * 60,
        };
        let mut pair = NativeInstrumentRuntimePair::new(&factory, limits).unwrap();
        let mut reference = runtime(s);
        let mut baseline = runtime(s);

        let block0_events = [
            on(1, 60),
            NativeInstrumentEvent::PitchBend {
                frame_offset: 0,
                value: 8191,
            },
            NativeInstrumentEvent::ControlChange {
                frame_offset: 0,
                cc: 74,
                value: 127,
            },
        ];
        // Block 0: apply note-on, pitch wheel +2 semitones, and CC74=127.
        let mut pair_b0 = [[0.0; 2]; 128];
        pair.begin_block();
        pair.process_block(
            &block0_events,
            &mut pair_b0,
            &hex_lattice::EMPTY_DEVICE_RESOURCES,
        )
        .unwrap();
        pair.commit_block();
        let ref_b0 = process(&mut reference, &block0_events, 128);
        let _ = process(&mut baseline, &[on(1, 60)], 128);
        assert_eq!(pair_b0.as_slice(), ref_b0.as_slice());

        // Block 1 & Block 2: no events; pair's committed->scratch twin copy must
        // preserve both channel_pitch_bend and cc_timbre identically to continuous render.
        for block_idx in 1..=2 {
            let mut pair_out = [[0.0; 2]; 128];
            pair.begin_block();
            pair.process_block(&[], &mut pair_out, &hex_lattice::EMPTY_DEVICE_RESOURCES)
                .unwrap();
            pair.commit_block();
            let ref_out = process(&mut reference, &[], 128);
            let base_out = process(&mut baseline, &[], 128);
            assert_eq!(
                pair_out.as_slice(),
                ref_out.as_slice(),
                "global_active={global_active} block={block_idx}: pair lost pitch_bend/cc_timbre"
            );
            assert_ne!(
                pair_out.as_slice(),
                base_out.as_slice(),
                "global_active={global_active} block={block_idx}: pitch_bend/cc_timbre must affect PCM"
            );
        }

        // Live history retarget to a slightly edited Factory must also retain both fields.
        let mut edited = s;
        edited.fields[1] = 0.85;
        let mut retargeted = runtime(edited);
        let InstrumentHistoryRetargetPreparation::Prepared(proof) = retargeted
            .factory
            .prepare_history_retarget_target()
            .unwrap()
        else {
            panic!("expected prepared retarget proof");
        };
        assert!(retargeted.can_retarget_history_from(&reference, proof.as_ref()));
        retargeted.retarget_history_from(&reference, proof.as_ref());
        assert_eq!(retargeted.channel_pitch_bend, 8191);
        assert_eq!(retargeted.cc_timbre, 127);
    }
}

#[test]
fn voice_stealing_prefers_releasing_voices_over_held_and_declicks_steal_boundary() {
    let mut s = settings();
    s.global.voices = 1; // capacity = 2
    // Slow release so note 2 stays releasing when note 3 arrives.
    for i in 0..4 {
        let base = CORE_FIELDS + i * ENVELOPE_FIELDS;
        s.fields[base..base + 6].copy_from_slice(&[1.0, 1.0, 1.0, 0.0, 0.001, 0.25]);
    }
    let mut r = runtime(s);
    assert!(r.factory.declared_twin_bytes() <= 256 * 1024);

    // Hold note 1 (oldest), start note 2, release note 2 so it is releasing while note 1 is held.
    process(&mut r, &[on(1, 60)], 64);
    process(&mut r, &[on(2, 64)], 64);
    process(&mut r, &[off(2)], 32);
    assert_eq!(active(&r), vec![1, 2]);

    // Note 3 saturates polyphony: must steal releasing note 2 rather than held note 1.
    process(&mut r, &[on(3, 67)], 1);
    assert_eq!(
        active(&r),
        vec![1, 3],
        "stealing must prefer already-releasing voice 2 over older held voice 1"
    );
    assert!(
        r.fading.iter().any(|f| f.remaining > 0),
        "stolen releasing voice must enter the ~1 ms linear de-click fade pool"
    );

    // Now test click-free fade at a loud non-zero crest when stealing a held voice.
    let mut loud = settings();
    loud.global.voices = 1; // capacity = 2
    let mut r_steal = runtime(loud);
    let mut r_ref = runtime(loud);
    // Warm up two sustained notes until both are near full amplitude.
    let warm = process(&mut r_steal, &[on(1, 57), on(2, 64)], 200);
    let _ = process(&mut r_ref, &[on(1, 57), on(2, 64)], 200);
    let prev_sample = *warm.last().unwrap();
    // Steal voice 1 with a new silent-attack note (velocity 1) and verify no hard cut click.
    let steal_event = NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: 3,
        pitch: 72,
        velocity: 1,
    };
    let after_steal = process(&mut r_steal, &[steal_event], 128);
    let no_steal_next = process(&mut r_ref, &[], 1)[0];
    // On the very first frame of the steal, the stolen voice starts at gain 1.0 (not 0.0!),
    // so the jump from prev_sample stays smooth like the unstolen continuation.
    let jump_at_steal = (after_steal[0][0] - prev_sample[0]).abs();
    let natural_step = (no_steal_next[0] - prev_sample[0]).abs();
    assert!(
        (jump_at_steal - natural_step).abs() < 0.08,
        "steal boundary must not drop instantaneously: prev={prev_sample:?} after={:?} natural={no_steal_next:?}",
        after_steal[0]
    );
    assert!(r_steal.fading.iter().all(|f| f.remaining == 0));

    // After releasing all remaining held voices, runtime returns to quiescent.
    process(&mut r_steal, &[off(1), off(2), off(3)], 5000);
    assert!(r_steal.is_quiescent());
}

#[test]
fn cc121_resets_global_expression_and_recomputes_active_voices() {
    let mut s = settings();
    s.global.active = true;
    let mut r = runtime(s);
    // Engage ModWheel, PitchBend, and ChannelPressure while a note is active.
    let _ = process(
        &mut r,
        &[
            on(1, 60),
            NativeInstrumentEvent::ControlChange {
                frame_offset: 0,
                cc: 1,
                value: 127,
            },
            NativeInstrumentEvent::PitchBend {
                frame_offset: 0,
                value: 8191,
            },
            NativeInstrumentEvent::Expression {
                frame_offset: 0,
                expression: NativeInstrumentExpression::ChannelPressure(100),
            },
        ],
        64,
    );
    assert_ne!(
        r.expression, [0.0; 3],
        "modwheel/pitchbend/pressure should be active"
    );

    // Send MIDI CC 121 (Reset All Controllers) and verify expression resets to zero.
    let _ = process(
        &mut r,
        &[NativeInstrumentEvent::ControlChange {
            frame_offset: 0,
            cc: 121,
            value: 0,
        }],
        64,
    );
    assert_eq!(
        r.expression, [0.0; 3],
        "CC 121 must reset PitchBend, ModWheel, and ChannelPressure in global expression"
    );
    assert_eq!(r.cc_timbre, 0);
    assert_eq!(r.channel_pitch_bend, 0);
}

#[test]
fn mono_legato_resets_and_restores_per_note_mpe_pitch_and_timbre() {
    let mut s = settings();
    s.global.voices = 0; // mono (capacity == 1)
    s.global.retrigger = false;
    assert_eq!(s.global.capacity(), 1);
    let mut r = runtime(s);

    // Note 1 (pitch 60) with MPE bend +200 cents and timbre 90.
    let _ = process(
        &mut r,
        &[
            on(1, 60),
            NativeInstrumentEvent::NotePitchBend {
                frame_offset: 0,
                occurrence_id: std::num::NonZeroU64::new(1).unwrap(),
                cents: 200,
            },
            NativeInstrumentEvent::NoteTimbre {
                frame_offset: 0,
                occurrence_id: std::num::NonZeroU64::new(1).unwrap(),
                value: 90,
            },
        ],
        16,
    );
    assert_eq!(r.voices[0].id, 1);
    assert_eq!(r.voices[0].pitch_offset_cents, 200);
    assert_eq!(r.voices[0].timbre, 90);

    // Legato takeover by Note 2 (pitch 64) must start with fresh (0, 0) MPE state.
    let _ = process(&mut r, &[on(2, 64)], 16);
    assert_eq!(r.voices[0].id, 2);
    assert_eq!(r.voices[0].pitch_offset_cents, 0);
    assert_eq!(r.voices[0].timbre, 0);

    // Apply distinct MPE bend/timbre to Note 2, then release Note 2 while Note 1 is still held.
    let _ = process(
        &mut r,
        &[
            NativeInstrumentEvent::NotePitchBend {
                frame_offset: 0,
                occurrence_id: std::num::NonZeroU64::new(2).unwrap(),
                cents: -350,
            },
            NativeInstrumentEvent::NoteTimbre {
                frame_offset: 0,
                occurrence_id: std::num::NonZeroU64::new(2).unwrap(),
                value: 42,
            },
        ],
        16,
    );
    assert_eq!(r.voices[0].pitch_offset_cents, -350);
    assert_eq!(r.voices[0].timbre, 42);

    // Releasing Note 2 returns to held Note 1 and restores Note 1's own MPE state (+200, 90).
    let _ = process(&mut r, &[off(2)], 16);
    assert_eq!(r.voices[0].id, 1);
    assert_eq!(r.voices[0].pitch_offset_cents, 200);
    assert_eq!(r.voices[0].timbre, 90);
}

#[test]
fn free_running_lfo_matches_per_frame_render_across_idle_wrap_and_note_entry() {
    for (quality, retrigger) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut s = settings();
        s.global.active = quality;
        s.lfo
            .patch(parameter::LFO_RETRIGGER, ParameterValue::Bool(retrigger));
        s.lfo
            .patch(parameter::LFO_ENABLED, ParameterValue::Bool(true));
        s.lfo
            .patch(parameter::LFO_RATE, ParameterValue::Float(80.0));
        s.lfo
            .patch(parameter::LFO_AMOUNT, ParameterValue::Float(50.0));
        s.lfo
            .patch(parameter::LFO_SYNC, ParameterValue::Bool(false));
        let mut fast = runtime(s);
        let mut reference = runtime(s);
        fast.phase = (0.975, 1);
        reference.phase = fast.phase;
        let mut heard = false;
        for (events, count) in [
            (&[][..], 128),
            (&[on(1, 60)][..], 1),
            (&[], 17),
            (&[on(2, 67)], 64),
            (&[off(1)], 128),
            (&[off(2)], 128),
        ] {
            let actual = process(&mut fast, events, count);
            let mut expected = vec![[0.0; 2]; count];
            reference
                .preflight_events(events, count, &hex_lattice::EMPTY_DEVICE_RESOURCES)
                .unwrap();
            // The amount lane forces the per-frame path with the same base value.
            reference.process_inner(events, &mut expected, None, &[], None, 1 << 13);
            heard |= actual.iter().any(|frame| *frame != [0.0; 2]);
            assert_eq!(fast.phase, reference.phase);
            assert_eq!(fast.local_frame, reference.local_frame);
            assert_eq!(actual, expected);
        }
        assert!(heard);
    }
}

#[test]
fn lfo_release_matches_per_frame_synthesis_through_decimator_tail_and_reentry() {
    let mut s = settings();
    s.global.active = true;
    s.filter
        .patch(ParameterId::from_static(20001), ParameterValue::Bool(true))
        .unwrap();
    s.lfo
        .patch(parameter::LFO_ENABLED, ParameterValue::Bool(true));
    s.lfo
        .patch(parameter::LFO_RATE, ParameterValue::Float(40.0));
    s.lfo
        .patch(parameter::LFO_AMOUNT, ParameterValue::Float(65.0));
    let mut fast = runtime(s);
    let mut full = runtime(s);
    let mut heard_tail = false;
    for block in 0..38 {
        let events: &[_] = match block {
            0 => &[on(1, 60)],
            2 => &[off(1)],
            37 => &[on(2, 67)],
            _ => &[],
        };
        let actual = process(&mut fast, events, 128);
        let mut expected = [[0.0; 2]; 128];
        full.preflight_events(events, 128, &hex_lattice::EMPTY_DEVICE_RESOURCES)
            .unwrap();
        full.process_inner(events, &mut expected, None, &[], None, 1 << 13);
        assert_eq!(actual, expected, "block {block}");
        for (a, b) in fast.voices.iter().zip(&full.voices) {
            assert_eq!(
                (a.id, a.age, a.phases, a.lfo_cycle, a.lfo_fraction, a.drain),
                (b.id, b.age, b.phases, b.lfo_cycle, b.lfo_fraction, b.drain)
            );
        }
        if block == 2 {
            heard_tail = actual[48..].iter().any(|frame| *frame != [0.0; 2]);
        }
        if block == 36 {
            assert!(active(&fast).is_empty());
        }
        if block == 37 {
            assert!(actual.iter().any(|frame| *frame != [0.0; 2]));
        }
    }
    assert!(heard_tail);
}

#[test]
fn global_retrigger_reclaims_a_release_before_exceeding_identity_capacity() {
    let mut s = settings();
    s.global.voices = 1;
    let mut r = runtime(s);
    // Keep 63 gates, including silent displaced ones, plus one release.
    for id in 1..=64 {
        process(&mut r, &[on(id, if id == 64 { 62 } else { 60 })], 1);
    }
    process(&mut r, &[off(64)], 1);
    process(&mut r, &[on(65, 60)], 1);
    let mut ids = [0; 64];
    assert_eq!(r.active_occurrence_ids(&mut ids).unwrap(), 64);
    assert!(!ids.contains(&64));
    assert!(ids.contains(&65));
    assert_eq!(
        r.preflight_events(&[on(66, 64)], 1, &hex_lattice::EMPTY_DEVICE_RESOURCES),
        Err(Error::EventCapacityExceeded)
    );
}

#[test]
fn idle_live_controls_match_scalar_envelopes_without_per_sample_queries() {
    #[derive(Clone, Copy)]
    enum Sustain {
        Base,
        Fixed,
        Moving,
    }
    use Sustain::*;
    struct Controls<'a> {
        ids: &'a [ParameterId],
        reads: std::cell::Cell<usize>,
        prove_constant: bool,
        sustain: Sustain,
    }
    const SUSTAIN: ParameterId = parameter::envelope(1, parameter::EnvelopeField::Sustain);
    impl NativeParameterAutomation for Controls<'_> {
        fn parameter_ids(&self) -> &[ParameterId] {
            self.ids
        }
        fn value_at(&self, id: ParameterId, offset: usize) -> Option<ParameterValue> {
            self.reads.set(self.reads.get() + 1);
            match self.sustain {
                Fixed if id == SUSTAIN => Some(ParameterValue::Float(0.25)),
                Moving if id == SUSTAIN => Some(ParameterValue::Float(offset as f32 / 256.0)),
                _ => None,
            }
        }
        fn constant_block_values(
            &self,
            _: usize,
            output: &mut [Option<ParameterValue>],
        ) -> Result<bool, DeviceContractError> {
            assert_eq!(output.len(), self.ids.len());
            output.fill(None);
            if matches!(self.sustain, Fixed) {
                output[self.ids.binary_search(&SUSTAIN).unwrap()] =
                    Some(ParameterValue::Float(0.25));
            }
            Ok(self.prove_constant && !matches!(self.sustain, Moving))
        }
    }

    let ids = automation::WITH_ENVELOPES.map(|descriptor| descriptor.id);
    let mut fast = runtime(settings());
    let mut scalar = runtime(settings());
    for id in ids {
        fast.factory.configure_modulation_target(id);
        scalar.factory.configure_modulation_target(id);
    }
    for (events, sustain) in [
        (vec![on(1, 60)], Base),
        (vec![], Moving),
        (vec![], Fixed),
        (vec![], Base),
        (
            vec![NativeInstrumentEvent::NoteOff {
                frame_offset: 37,
                occurrence_id: 1,
            }],
            Base,
        ),
    ] {
        let render = |runtime: &mut Runtime, prove_constant| {
            let controls = Controls {
                ids: &ids,
                reads: std::cell::Cell::new(0),
                prove_constant,
                sustain,
            };
            let mut out = [[0.0; 2]; 128];
            InstrumentParameterRuntime::process(
                runtime,
                &events,
                &mut out,
                None,
                &[],
                &controls,
                &hex_lattice::EMPTY_DEVICE_RESOURCES,
            );
            (out, controls.reads.get())
        };
        let (expected, _) = render(&mut scalar, false);
        let (actual, reads) = render(&mut fast, true);
        assert_eq!(actual, expected);
        assert_eq!(fast.last_targets, scalar.last_targets);
        if matches!(sustain, Base) {
            assert_eq!(reads, 0, "proven idle controls must not be sampled");
        } else {
            assert_eq!(
                fast.last_targets[automation::target_index(SUSTAIN).unwrap()],
                if matches!(sustain, Fixed) {
                    0.25
                } else {
                    127.0 / 256.0
                }
            );
        }
    }
}

#[test]
fn legato_restarts_note_modulation_but_a_stolen_voice_keeps_its_age() {
    struct Positions(std::cell::RefCell<Vec<(u64, u64)>>);
    impl NativeParameterAutomation for Positions {
        fn parameter_ids(&self) -> &[ParameterId] {
            &automation::TARGET_IDS[1..2]
        }
        fn has_voice_modulation(&self) -> bool {
            true
        }
        fn value_at(&self, _: ParameterId, _: usize) -> Option<ParameterValue> {
            None
        }
        fn voice_value_at(
            &self,
            _: ParameterId,
            _: usize,
            voice: hex_lattice::ModulationVoice,
        ) -> Option<ParameterValue> {
            self.0
                .borrow_mut()
                .push((voice.occurrence_id, voice.age_frames));
            Some(ParameterValue::Float(0.5))
        }
    }
    let positions = Positions(Default::default());
    let observe = |r: &mut Runtime, event| {
        r.process_inner(
            &[event],
            &mut [[0.; 2]],
            None,
            &[],
            Some(&positions),
            1 << 1,
        );
        let mut samples = positions.0.take();
        samples.sort_unstable();
        samples.dedup();
        samples
    };
    let mut patch = settings();
    patch.global.voices = 0;
    patch.global.retrigger = false;
    let mut mono = runtime(patch);
    process(&mut mono, &[on(1, 60)], 80);
    assert_eq!(observe(&mut mono, on(2, 64)), [(2, 0)]);
    assert_eq!(mono.voices[0].age, 81);
    assert_eq!(observe(&mut mono, off(2)), [(1, 0)]);

    patch.global.voices = 2;
    patch.global.retrigger = true;
    let mut poly = runtime(patch);
    process(&mut poly, &[on(1, 60)], 80);
    assert_eq!(observe(&mut poly, on(2, 60)), [(1, 80), (2, 0)]);
}

struct LiveControl(ParameterId, Option<f32>);
impl NativeParameterAutomation for LiveControl {
    fn parameter_ids(&self) -> &[ParameterId] {
        std::slice::from_ref(&self.0)
    }
    fn value_at(&self, id: ParameterId, _: usize) -> Option<ParameterValue> {
        assert_eq!(id, self.0);
        self.1.map(ParameterValue::Float)
    }
    fn is_live_transient_override(&self, id: ParameterId) -> bool {
        id == self.0 && self.1.is_some()
    }
}
fn edit(r: &mut Runtime, id: ParameterId, value: Option<f32>, len: usize) -> Vec<StereoFrame> {
    let mut out = vec![[0.0; 2]; len];
    InstrumentParameterRuntime::process(
        r,
        &[],
        &mut out,
        None,
        &[],
        &LiveControl(id, value),
        &hex_lattice::EMPTY_DEVICE_RESOURCES,
    );
    out
}

#[test]
fn live_edit_reverses_from_sounding_level_and_returns_to_base_without_retrigger() {
    let mut s = settings();
    s.global.antialias = false;
    let mut r = runtime(s);
    process(&mut r, &[on(1, 60)], 512);
    let mut baseline = runtime(s);
    baseline.copy_history_from(&r);
    let id = parameter::oscillator_level(1);
    let mut audio = edit(&mut r, id, Some(0.0), 12);
    audio.extend(edit(&mut r, id, Some(1.0), 37));
    audio.extend(edit(&mut r, id, Some(1.0), 11));
    audio.extend(edit(&mut r, id, Some(0.0), 256));
    audio.extend(edit(&mut r, id, None, 256));
    let expected = process(&mut baseline, &[], audio.len());
    for (i, (frame, reference)) in audio.iter().zip(expected).enumerate() {
        let gain = match i {
            0..12 => 1.0 - (i + 1) as f32 / 48.0,
            12..60 => 0.75 + 0.25 * (i - 11) as f32 / 48.0,
            60..316 => (1.0 - (i - 59) as f32 / 48.0).max(0.0),
            _ => ((i - 315) as f32 / 48.0).min(1.0),
        };
        assert!(
            (frame[0] - reference[0] * gain).abs() < 1e-5,
            "sample {i}, {frame:?} vs {reference:?} at {gain}"
        );
    }
}

#[test]
fn live_edit_filter_depth_can_rise_from_zero_on_an_existing_note() {
    let mut s = settings();
    for (id, value) in [
        (20001, ParameterValue::Bool(true)),
        (20005, ParameterValue::Float(120.0)),
    ] {
        s.filter.patch(ParameterId::from_static(id), value).unwrap();
    }
    let mut r = runtime(s);
    process(&mut r, &[on(1, 60)], 512);
    let mut baseline = runtime(s);
    baseline.copy_history_from(&r);
    let actual = edit(&mut r, parameter::FILTER_ENV_AMOUNT, Some(48.0), 512);
    let dry = process(&mut baseline, &[], 512);
    let peak = |audio: &[StereoFrame]| {
        audio[256..]
            .iter()
            .map(|f| f[0].abs())
            .fold(0.0_f32, f32::max)
    };
    assert!(
        peak(&actual) > 2.0 * peak(&dry),
        "{} vs {}",
        peak(&actual),
        peak(&dry)
    );
}

#[test]
fn live_edit_commit_keeps_the_preview_instead_of_replaying_the_old_level() {
    for elapsed in [37, 256] {
        let s = settings();
        let mut r = runtime(s);
        process(&mut r, &[on(1, 60)], 512);
        let id = parameter::oscillator_level(1);
        edit(&mut r, id, Some(0.25), elapsed);
        let mut after = s;
        after.fields[1] = 0.25;
        let mut target = runtime(after);
        let InstrumentHistoryRetargetPreparation::Prepared(proof) =
            target.factory.prepare_history_retarget_target().unwrap()
        else {
            panic!("proof")
        };
        assert!(target.can_retarget_history_from(&r, proof.as_ref()));
        target.retarget_history_from(&r, proof.as_ref());
        let continued = edit(&mut r, id, Some(0.25), 256);
        let committed = process(&mut target, &[], 256);
        for (i, (a, b)) in committed.iter().zip(continued).enumerate() {
            assert!(
                (a[0] - b[0]).abs() < 1e-5,
                "commit at {elapsed} sample {i}: {a:?} vs {b:?}"
            );
        }
    }
}

#[test]
fn live_edit_all_continuous_controls_follow_their_own_ramps() {
    let base = automation::base_target_values(&settings());
    for desc in &automation::WITH_ENVELOPES {
        let id = desc.id;
        let index = automation::target_index(id).unwrap();
        let ParameterKind::Float { min, max, .. } = desc.kind else {
            panic!("continuous parameter")
        };
        let target = if base[index] == max { min } else { max };
        let live = LiveControl(id, Some(target));
        let mut edits = LiveEdits::EMPTY;
        edits.begin(Some(&live), &base, &base, 48000);
        let controls = Controls {
            source: Some(&live),
            supplied: 1 << index,
            edits: &edits,
            base: &base,
        };
        let mid = controls.sample(index, 23, None).unwrap();
        assert!(
            (mid - (base[index] + target) * 0.5).abs() <= 1.0e-6 * (max - min),
            "{id:?}"
        );
        assert_eq!(controls.sample(index, 47, None), Some(target));
    }
}
