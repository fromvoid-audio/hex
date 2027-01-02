use super::*;
use hex_lattice::{EMPTY_DEVICE_RESOURCES as R, NativeDeviceDefinition};
use hex_lattice_contract::{NativeDeviceMetadata, ParameterValue};
struct Values {
    ids: Vec<ParameterId>,
    values: Vec<Option<ParameterValue>>,
}
impl NativeParameterAutomation for Values {
    fn parameter_ids(&self) -> &[ParameterId] {
        &self.ids
    }
    fn value_at(&self, id: ParameterId, _: usize) -> Option<ParameterValue> {
        self.ids
            .iter()
            .position(|&p| p == id)
            .and_then(|i| self.values[i])
    }
}
fn run_block(runtime: &mut ReverbRuntime, frames: &mut [StereoFrame]) {
    runtime.begin_block();
    runtime.process_block(frames, &R);
    runtime.commit_block();
}
fn run_auto(
    runtime: &mut ReverbRuntime,
    frames: &mut [StereoFrame],
    values: &dyn NativeParameterAutomation,
) -> Result<(), DeviceContractError> {
    runtime.begin_block();
    let result = runtime.process_automation(frames, values, false);
    if result.is_ok() {
        runtime.commit_block();
    } else {
        runtime.rollback_block();
    }
    result
}
fn automated_prepared(
    rate: u32,
    settings: Settings,
) -> Result<PreparedReverb, DeviceContractError> {
    PreparedReverb::new(rate, settings)
        .map(|p| p.with_automation(&[p::DECAY, p::SMOOTH, p::FREEZE]))
}
fn enabled_settings() -> Settings {
    let mut settings = Settings::default_values();
    for id in [p::LO_CUT, p::HI_CUT, p::HIGH, p::LOW] {
        settings.0[crate::reverb::index(id).unwrap()] = 1.0;
    }
    settings
}
fn held_values() -> Values {
    let mut values: Vec<_> = [
        2.0, 100.0, 250.0, 3000.0, 50.0, 80.0, 2.0, 0.1, 2000.0, 1.4, 500.0, 1.5, 10.0, 90.0,
        150.0, 3.0, 5.0, 0.0, 0.0, -12.0, -12.0, 2.0, 1.0,
    ]
    .into_iter()
    .map(|v| Some(ParameterValue::Float(v)))
    .collect();
    values[17] = Some(ParameterValue::Choice(1));
    for (index, value) in [
        (2, false),
        (4, false),
        (7, false),
        (11, false),
        (14, false),
        (20, false),
    ] {
        values.insert(index, Some(ParameterValue::Bool(value)));
    }
    for (index, value) in [(24, false), (25, true), (26, true)] {
        values.insert(index, Some(ParameterValue::Bool(value)));
    }
    values.insert(SMOOTH_INDEX, Some(ParameterValue::Choice(1)));
    Values {
        ids: BINDINGS.iter().map(|b| b.descriptor.id).collect(),
        values,
    }
}
#[test]
fn boolean_modes_match_canonical_settings_and_reject_wrong_types() {
    for rate in [8000, 96000] {
        for id in [
            p::LO_CUT,
            p::HI_CUT,
            p::SPIN,
            p::HIGH,
            p::LOW,
            p::CHORUS,
            p::FREEZE,
            p::FLAT,
            p::CUT,
        ] {
            let mut variants = Vec::new();
            for enabled in [false, true] {
                let mut settings = enabled_settings();
                settings.0[crate::reverb::index(p::CUT).unwrap()] = 0.0;
                if matches!(id, p::FLAT | p::CUT) {
                    settings.0[crate::reverb::index(p::FREEZE).unwrap()] = 1.0;
                }
                settings.0[crate::reverb::index(p::PREDELAY).unwrap()] = 0.0;
                settings.0[crate::reverb::index(p::SPIN_AMOUNT).unwrap()] = 100.0;
                settings.0[crate::reverb::index(p::CHORUS_AMOUNT).unwrap()] = 4.0;
                settings.0[crate::reverb::index(p::HIGH_RATIO).unwrap()] = 0.2;
                settings.0[crate::reverb::index(p::LOW_RATIO).unwrap()] = 2.0;
                settings.0[crate::reverb::index(id).unwrap()] = f32::from(!enabled);
                let mut actual = automated_prepared(rate, settings)
                    .unwrap()
                    .runtime()
                    .unwrap();
                settings.0[crate::reverb::index(id).unwrap()] = f32::from(enabled);
                let mut reference = automated_prepared(rate, settings)
                    .unwrap()
                    .runtime()
                    .unwrap();
                let values = Values {
                    ids: vec![id],
                    values: vec![Some(ParameterValue::Bool(enabled))],
                };
                let mut output = signal(8192);
                let mut expected = output.clone();
                run_auto(&mut actual, &mut output, &values).unwrap();
                run_block(&mut reference, &mut expected);
                assert_eq!(output, expected, "{rate} {id:?} {enabled}");
                variants.push(output);
                let wrong = Values {
                    ids: vec![id],
                    values: vec![Some(ParameterValue::Float(1.0))],
                };
                assert!(run_auto(&mut actual, &mut [[0.0; 2]], &wrong).is_err());
            }
            assert!(
                variants[0]
                    .iter()
                    .zip(&variants[1])
                    .any(|(a, b)| (a[0] - b[0]).abs() > 1e-7),
                "inaudible fixture {rate} {id:?}"
            );
        }
    }
}
fn signal(len: usize) -> Vec<StereoFrame> {
    (0..len)
        .map(|i| {
            if i % 97 < 31 {
                [0.125, -0.25]
            } else {
                [0.0; 2]
            }
        })
        .collect()
}
#[test]
fn each_output_matches_static_pcm_at_host_and_downsampled_tank_rates() {
    let settings = enabled_settings();
    for rate in [8000, 96000] {
        let mut baseline = signal(8192);
        let mut base_runtime = automated_prepared(rate, settings)
            .unwrap()
            .runtime()
            .unwrap();
        run_block(&mut base_runtime, &mut baseline);
        for (id, value) in [
            (p::DRY_WET, 100.0),
            (p::DECAY, 2.0),
            (p::SIZE, 150.0),
            (p::HIGH_RATIO, 1.4),
            (p::LOW_RATIO, 1.5),
            (p::DIFFUSION, 10.0),
            (p::LO_FREQ, 250.0),
            (p::HI_FREQ, 3000.0),
            (p::HIGH_FREQ, 2000.0),
            (p::LOW_FREQ, 500.0),
            (p::LO_Q, 2.0),
            (p::HI_Q, 1.0),
            (p::PREDELAY, 50.0),
            (p::SPIN_AMOUNT, 80.0),
            (p::SPIN_RATE, 2.0),
            (p::SHAPE, 0.1),
            (p::SCALE, 90.0),
            (p::CHORUS_AMOUNT, 3.0),
            (p::CHORUS_RATE, 5.0),
            (p::STEREO, 0.0),
            (p::REFLECT, -12.0),
            (p::DIFFUSE, -12.0),
        ] {
            let input = Values {
                ids: vec![id],
                values: vec![Some(ParameterValue::Float(value))],
            };
            let mut changed = settings;
            changed.0[crate::reverb::index(id).unwrap()] = value;
            let mut actual = automated_prepared(rate, settings)
                .unwrap()
                .runtime()
                .unwrap();
            let mut reference = automated_prepared(rate, changed)
                .unwrap()
                .runtime()
                .unwrap();
            let mut output = signal(8192);
            let mut expected = output.clone();
            run_block(&mut reference, &mut expected);
            for block in output.chunks_mut(13) {
                run_auto(&mut actual, block, &input).unwrap();
            }
            assert_eq!(output, expected, "parameter {} at {rate}", id.value());
            if matches!(
                id,
                p::LO_FREQ
                    | p::HI_FREQ
                    | p::HIGH_FREQ
                    | p::LOW_FREQ
                    | p::LO_Q
                    | p::HI_Q
                    | p::DIFFUSION
            ) {
                assert!(
                    output
                        .iter()
                        .zip(&baseline)
                        .any(|(a, b)| (a[0] - b[0]).abs() > 1e-8 || (a[1] - b[1]).abs() > 1e-8),
                    "filter {} must change enabled PCM at {rate}",
                    id.value()
                );
            }
            assert!(output.iter().flatten().any(|v| v.abs() > 1e-6));
        }
    }
}
#[test]
fn dense_controls_match_one_sample_canonical_edits_with_retained_phase() {
    struct Dense {
        ids: Vec<ParameterId>,
    }
    impl NativeParameterAutomation for Dense {
        fn parameter_ids(&self) -> &[ParameterId] {
            &self.ids
        }
        fn value_at(&self, id: ParameterId, offset: usize) -> Option<ParameterValue> {
            let binding = BINDINGS.iter().find(|b| b.descriptor.id == id)?;
            match binding.descriptor.kind {
                hex_lattice_contract::ParameterKind::Float { min, max, .. } => {
                    let fraction = ((offset * 17 + id.value() as usize * 7) % 65) as f32 / 64.0;
                    Some(ParameterValue::Float(min + (max - min) * fraction))
                }
                hex_lattice_contract::ParameterKind::Choice { labels } => Some(
                    ParameterValue::Choice(((offset / 17) % labels.len()) as u32),
                ),
                hex_lattice_contract::ParameterKind::Bool => {
                    Some(ParameterValue::Bool((offset / 17).is_multiple_of(2)))
                }
            }
        }
    }
    let values = Dense {
        ids: BINDINGS.iter().map(|b| b.descriptor.id).collect(),
    };
    for rate in [8000, 96000] {
        let mut settings = enabled_settings();
        settings.0[crate::reverb::index(p::SMOOTH).unwrap()] = 0.0;
        let prepared = automated_prepared(rate, settings).unwrap();
        let mut actual = prepared.runtime().unwrap();
        run_block(&mut actual, &mut signal(8193));
        let mut reference = prepared.runtime().unwrap();
        reference.inherit_from(&actual);
        let mut output = signal(128);
        let mut expected = output.clone();
        run_auto(&mut actual, &mut output, &values).unwrap();
        for (offset, frame) in expected.iter_mut().enumerate() {
            let mut changed = settings;
            for id in values.parameter_ids() {
                if *id == p::SMOOTH {
                    continue;
                }
                let value = values.value_at(*id, offset).unwrap();
                changed.0[crate::reverb::index(*id).unwrap()] = crate::reverb::state::scalar(value);
            }
            // Public canonical handoff law with one-sample smoothing is
            // an independent delivery oracle; no authored cache is used.
            let mut next = automated_prepared(rate, changed)
                .unwrap()
                .runtime()
                .unwrap();
            next.inherit_from(&reference);
            run_block(&mut next, std::slice::from_mut(frame));
            reference = next;
        }
        for (offset, (a, b)) in output.iter().zip(&expected).enumerate() {
            assert!(
                (a[0] - b[0]).abs() < 1e-6 && (a[1] - b[1]).abs() < 1e-6,
                "rate {rate} frame {offset}: {a:?} != {b:?}"
            );
        }
        assert!(output.iter().flatten().any(|v| v.abs() > 1e-6));
    }
}
#[test]
fn decay_admission_reserves_deadline_and_canonical_render_drops_override() {
    use hex_lattice::PreparedOwnedProcessorRuntime;
    use hex_lattice_contract::ParameterNormalization;
    let state = crate::reverb::REVERB_DEFINITION.default_state().unwrap();
    for rate in [8000, 96000] {
        let canonical = crate::reverb::ReverbDefinition::prepare_owned_room(&state, rate).unwrap();
        assert!(!canonical.supports_parameter_automation(p::DECAY));
        let mut unprepared = canonical.runtime().unwrap();
        assert!(!unprepared.supports_parameter_automation(p::DECAY));
        let values = Values {
            ids: vec![p::DECAY],
            values: vec![Some(ParameterValue::Float(60.0))],
        };
        let mut frame = [[0.125; 2]];
        assert!(run_auto(&mut unprepared, &mut frame, &values).is_err());
        assert_eq!(frame, [[0.125; 2]]);
        assert_eq!(
            canonical.output_tail(),
            hex_lattice::OutputTail::Finite {
                max_tail_frames: u64::from(rate) * 8 + u64::from(rate).div_ceil(10)
            }
        );
        let admitted = crate::reverb::ReverbDefinition::prepare_owned_room_for_parameters(
            &state,
            rate,
            &[p::DECAY],
        )
        .unwrap();
        assert_eq!(
            admitted.output_tail(),
            hex_lattice::OutputTail::Finite {
                max_tail_frames: u64::from(rate) * 181 + u64::from(rate).div_ceil(10)
            }
        );
        let mut runtime = admitted.runtime().unwrap();
        run_auto(&mut runtime, &mut signal(8193), &values).unwrap();
        assert_eq!(runtime.primary.silence_limit, u64::from(rate) * 181);
        let mut inherited = admitted.runtime().unwrap();
        inherited.inherit_from(&runtime);
        assert_eq!(
            inherited.primary.silence_limit,
            runtime.primary.silence_limit
        );
        // Existing real-render deadline regressions cover clock advance;
        // place this long admitted deadline at its last frame to verify
        // terminal clearing without rendering181seconds in a unit test.
        inherited.primary.silent_frames = inherited.primary.silence_limit - 1;
        run_auto(&mut inherited, &mut [[0.0; 2]], &values).unwrap();
        assert!(inherited.committed_is_quiescent());
        run_block(&mut runtime, &mut [[0.0; 2]]);
        assert_eq!(runtime.primary.silence_limit, u64::from(rate) * 8);
    }
    for id in [p::DECAY, p::SIZE, p::HIGH_RATIO, p::LOW_RATIO] {
        assert_eq!(
            semantics(id).unwrap().normalization,
            ParameterNormalization::PositiveLogarithmic
        );
    }
}
#[test]
fn smoothing_handoff_matches_canonical_modes_and_requires_admission() {
    use hex_lattice::PreparedOwnedProcessorRuntime;
    let state = crate::reverb::REVERB_DEFINITION.default_state().unwrap();
    for rate in [8000, 96000] {
        let plain = crate::reverb::ReverbDefinition::prepare_owned_room(&state, rate).unwrap();
        assert!(!plain.supports_parameter_automation(p::SMOOTH));
        let mut unprepared = plain.runtime().unwrap();
        let mut values = Values {
            ids: vec![p::SMOOTH],
            values: vec![Some(ParameterValue::Choice(0))],
        };
        let mut input = [[0.125; 2]];
        assert!(run_auto(&mut unprepared, &mut input, &values).is_err());
        assert_eq!(input, [[0.125; 2]]);
        let admitted = crate::reverb::ReverbDefinition::prepare_owned_room_for_parameters(
            &state,
            rate,
            &[p::SMOOTH],
        )
        .unwrap();
        assert_eq!(admitted.output_tail(), plain.output_tail());
        for mode in 0..3 {
            let mut settings = enabled_settings();
            settings.0[crate::reverb::index(p::SMOOTH).unwrap()] = 2.0;
            let mut source = automated_prepared(rate, settings)
                .unwrap()
                .runtime()
                .unwrap();
            run_block(&mut source, &mut signal(8193));
            values.values[0] = Some(ParameterValue::Choice(mode));
            run_auto(&mut source, &mut signal(17), &values).unwrap();
            let mut changed = settings;
            for (id, value) in [(p::DRY_WET, 100.0), (p::LO_FREQ, 250.0), (p::DECAY, 0.4)] {
                changed.0[crate::reverb::index(id).unwrap()] = value;
            }
            let mut actual = automated_prepared(rate, changed)
                .unwrap()
                .runtime()
                .unwrap();
            actual.inherit_from(&source);
            changed.0[crate::reverb::index(p::SMOOTH).unwrap()] = mode as f32;
            // Plain canonical preparation is an independent edit-ramp oracle.
            let mut reference = PreparedReverb::new(rate, changed)
                .unwrap()
                .runtime()
                .unwrap();
            reference.inherit_from(&source);
            let mut output = signal(2048);
            let mut expected = output.clone();
            run_auto(&mut actual, &mut output, &values).unwrap();
            run_block(&mut reference, &mut expected);
            assert!(
                output.iter().zip(&expected).all(|(a, b)| a == b),
                "mode {mode} at {rate}"
            );
            for invalid in [ParameterValue::Choice(3), ParameterValue::Float(1.0)] {
                values.values[0] = Some(invalid);
                let mut frame = [[0.125; 2]];
                assert!(run_auto(&mut actual, &mut frame, &values).is_err());
                assert_eq!(frame, [[0.125; 2]]);
            }
        }
    }
}
#[test]
fn smoothing_mode_changes_retime_active_pcm_and_removal_restores_canonical_mode() {
    for rate in [8000, 96000] {
        for mode in 0..3 {
            let prior = if mode == 2 { 1 } else { 2 };
            let mut settings = enabled_settings();
            settings.0[crate::reverb::index(p::DRY_WET).unwrap()] = 0.0;
            settings.0[crate::reverb::index(p::SMOOTH).unwrap()] = prior as f32;
            let mut source = automated_prepared(rate, settings)
                .unwrap()
                .runtime()
                .unwrap();
            run_block(&mut source, &mut signal(8193));
            settings.0[crate::reverb::index(p::DRY_WET).unwrap()] = 100.0;
            let mut actual = automated_prepared(rate, settings)
                .unwrap()
                .runtime()
                .unwrap();
            actual.inherit_from(&source);
            let mut values = Values {
                ids: vec![p::SMOOTH],
                values: vec![Some(ParameterValue::Choice(prior))],
            };
            run_auto(&mut actual, &mut signal(17), &values).unwrap();
            let mut wet_reference = PreparedReverb::new(rate, settings)
                .unwrap()
                .runtime()
                .unwrap();
            wet_reference.inherit_from(&actual);
            // Independent full-wet DSP oracle: only the output mix changes.
            wet_reference.primary.parameters[crate::reverb::index(p::DRY_WET).unwrap()] =
                Ramp::settled(100.0);
            let frames = smoothing_frames(rate, mode) as usize;
            let input = signal(frames + 17);
            let mut wet = input.clone();
            run_block(&mut wet_reference, &mut wet);
            let start = 17.0 / smoothing_frames(rate, prior) as f32;
            let mut oracle_settings = settings;
            oracle_settings.0[crate::reverb::index(p::SMOOTH).unwrap()] = mode as f32;
            oracle_settings.0[crate::reverb::index(p::DRY_WET).unwrap()] = start * 100.0;
            let mut canonical_source = PreparedReverb::new(rate, oracle_settings)
                .unwrap()
                .runtime()
                .unwrap();
            canonical_source.inherit_from(&actual);
            canonical_source.primary.parameters[crate::reverb::index(p::DRY_WET).unwrap()] =
                Ramp::settled(start * 100.0);
            oracle_settings.0[crate::reverb::index(p::DRY_WET).unwrap()] = 100.0;
            let mut canonical = PreparedReverb::new(rate, oracle_settings)
                .unwrap()
                .runtime()
                .unwrap();
            canonical.inherit_from(&canonical_source);
            let mut expected_canonical = input.clone();
            run_block(&mut canonical, &mut expected_canonical);
            let mut output = input.clone();
            values.values[0] = Some(ParameterValue::Choice(mode));
            run_auto(&mut actual, &mut output, &values).unwrap();
            assert!(
                output
                    .iter()
                    .zip(&expected_canonical)
                    .all(|(a, b)| (a[0] - b[0]).abs() < 1e-6 && (a[1] - b[1]).abs() < 1e-6),
                "canonical retiming {mode} at {rate}"
            );
            let mut maximum_ideal_error = 0.0_f32;
            for (i, ((frame, dry), wet)) in output.iter().zip(&input).zip(&wet).enumerate() {
                let fraction = ((i + 1) as f32 / frames as f32).min(1.0);
                let mix = start + (1.0 - start) * fraction;
                for c in 0..2 {
                    let expected = (1.0 - mix) * dry[c] + mix * wet[c];
                    maximum_ideal_error = maximum_ideal_error.max((frame[c] - expected).abs());
                }
            }
            // Existing canonical f32 ramps accumulate rounding at 96kHz.
            // Preserve their 1e-4 ideal-line tolerance; the independently
            // prepared canonical PCM comparison above remains tight.
            assert!(
                maximum_ideal_error < 1e-4,
                "mode {mode} rate {rate}: {maximum_ideal_error}"
            );
            eprintln!(
                "smoothing mode={mode} rate={rate} maximum_ideal_pcm_error={maximum_ideal_error}"
            );
            // The admitted mode starts another canonical edit.
            settings.0[crate::reverb::index(p::DRY_WET).unwrap()] = 0.0;
            let mut next = automated_prepared(rate, settings)
                .unwrap()
                .runtime()
                .unwrap();
            next.inherit_from(&actual);
            let mut plain = automated_prepared(rate, settings)
                .unwrap()
                .runtime()
                .unwrap();
            plain.inherit_from(&actual);
            // Empty views must not retime a pending ramp or alter its cache.
            let absent = Values {
                ids: vec![],
                values: vec![],
            };
            run_auto(&mut next, &mut [], &absent).unwrap();
            output = signal(128);
            let mut expected = output.clone();
            run_auto(&mut next, &mut output, &absent).unwrap();
            run_block(&mut plain, &mut expected);
            assert_eq!(output, expected);
            // Identical authored values must resume after the missing view.
            let mut resumed = automated_prepared(rate, settings)
                .unwrap()
                .runtime()
                .unwrap();
            resumed.inherit_from(&plain);
            run_auto(&mut next, &mut [], &values).unwrap();
            output = signal(128);
            expected = output.clone();
            run_auto(&mut next, &mut output, &values).unwrap();
            run_auto(&mut resumed, &mut expected, &values).unwrap();
            assert_eq!(output, expected);
        }
    }
}
#[test]
fn freeze_admission_and_effective_clock_preserve_the_tail_promise() {
    use hex_lattice::PreparedOwnedProcessorRuntime;
    let state = crate::reverb::REVERB_DEFINITION.default_state().unwrap();
    for rate in [8000, 96000] {
        let plain = crate::reverb::ReverbDefinition::prepare_owned_room(&state, rate).unwrap();
        let mut unprepared = plain.runtime().unwrap();
        let mut values = Values {
            ids: vec![p::FREEZE],
            values: vec![Some(ParameterValue::Bool(true))],
        };
        assert!(!plain.supports_parameter_automation(p::FREEZE));
        assert!(!unprepared.supports_parameter_automation(p::FREEZE));
        let mut input = [[0.125; 2]];
        assert!(run_auto(&mut unprepared, &mut input, &values).is_err());
        assert_eq!(input, [[0.125; 2]]);
        let admitted = crate::reverb::ReverbDefinition::prepare_owned_room_for_parameters(
            &state,
            rate,
            &[p::FREEZE],
        )
        .unwrap();
        assert_eq!(admitted.output_tail(), hex_lattice::OutputTail::Unbounded);
        let mut room = admitted.runtime().unwrap();
        run_block(&mut room, &mut signal(8193));
        room.primary.silent_frames = room.primary.silence_limit - 1;
        run_auto(&mut room, &mut [[0.0; 2]], &values).unwrap();
        assert!(!room.committed_is_quiescent());
        assert_eq!(room.primary.silent_frames, room.primary.silence_limit - 1);
        room.begin_output_tail();
        run_block(&mut room, &mut [[0.0; 2]; 17]);
        assert!(!room.committed_is_quiescent());
        values.values[0] = Some(ParameterValue::Bool(false));
        run_auto(&mut room, &mut [[0.0; 2]], &values).unwrap();
        assert!(room.committed_is_quiescent());
        room.reset();
        assert_eq!(room.primary.automated_values.freeze, None);
    }
}
#[test]
fn authored_feedback_cache_tracks_canonical_ramps_and_reaches_static_law() {
    for rate in [8000, 96000] {
        let settings = enabled_settings();
        let mut old = automated_prepared(rate, settings)
            .unwrap()
            .runtime()
            .unwrap();
        run_block(&mut old, &mut signal(8193));
        let mut changed = settings;
        changed.0[crate::reverb::index(p::DECAY).unwrap()] = 0.4;
        changed.0[crate::reverb::index(p::HIGH).unwrap()] = 0.0;
        changed.0[crate::reverb::index(p::LOW).unwrap()] = 0.0;
        let prepared = automated_prepared(rate, changed).unwrap();
        let mut whole = prepared.runtime().unwrap();
        whole.inherit_from(&old);
        let mut split = prepared.runtime().unwrap();
        split.inherit_from(&old);
        let values = Values {
            ids: vec![p::HIGH_RATIO],
            values: vec![Some(ParameterValue::Float(0.2))],
        };
        let mut output = signal(4096);
        let mut expected = output.clone();
        run_auto(&mut whole, &mut output, &values).unwrap();
        for block in expected.chunks_mut(13) {
            run_auto(&mut split, block, &values).unwrap();
        }
        assert_eq!(output, expected);
        changed.0[crate::reverb::index(p::HIGH_RATIO).unwrap()] = 0.2;
        changed.0[crate::reverb::index(p::SMOOTH).unwrap()] = 0.0;
        let mut reference = automated_prepared(rate, changed)
            .unwrap()
            .runtime()
            .unwrap();
        reference.inherit_from(&whole);
        output = signal(4096);
        expected = output.clone();
        run_auto(&mut whole, &mut output, &values).unwrap();
        run_block(&mut reference, &mut expected);
        for (a, b) in output.iter().zip(&expected) {
            assert!((a[0] - b[0]).abs() < 1e-6 && (a[1] - b[1]).abs() < 1e-6);
        }
    }
}
#[test]
fn partial_filter_automation_preserves_canonical_coefficient_ramps() {
    for rate in [8000, 96000] {
        for (authored, canonical, value) in [
            (p::LO_FREQ, p::LO_Q, 2.0),
            (p::LO_Q, p::LO_FREQ, 250.0),
            (p::HI_FREQ, p::HI_Q, 1.0),
            (p::HI_Q, p::HI_FREQ, 3000.0),
        ] {
            let settings = enabled_settings();
            let mut source = automated_prepared(rate, settings)
                .unwrap()
                .runtime()
                .unwrap();
            run_block(&mut source, &mut signal(8193));
            let mut expected_settings = settings;
            expected_settings.0[crate::reverb::index(canonical).unwrap()] = value;
            let mut actual_settings = expected_settings;
            actual_settings.0[crate::reverb::index(authored).unwrap()] =
                if authored == p::LO_Q || authored == p::HI_Q {
                    3.0
                } else {
                    1500.0
                };
            let mut actual = automated_prepared(rate, actual_settings)
                .unwrap()
                .runtime()
                .unwrap();
            actual.inherit_from(&source);
            let mut reference = automated_prepared(rate, expected_settings)
                .unwrap()
                .runtime()
                .unwrap();
            reference.inherit_from(&source);
            let values = Values {
                ids: vec![authored],
                values: vec![Some(ParameterValue::Float(settings.get(authored)))],
            };
            let mut output = signal(2048);
            let mut expected = output.clone();
            for block in output.chunks_mut(13) {
                run_auto(&mut actual, block, &values).unwrap();
            }
            run_block(&mut reference, &mut expected);
            assert_eq!(
                output,
                expected,
                "partial filter {} rate {rate}",
                authored.value()
            );
        }
    }
}
#[test]
fn density_choices_match_static_rooms_and_refuse_malformed_values() {
    for rate in [8000, 96000] {
        let settings = enabled_settings();
        for choice in 0..3 {
            let mut changed = settings;
            changed.0[crate::reverb::index(p::DENSITY).unwrap()] = choice as f32;
            let mut actual = automated_prepared(rate, settings)
                .unwrap()
                .runtime()
                .unwrap();
            let mut reference = automated_prepared(rate, changed)
                .unwrap()
                .runtime()
                .unwrap();
            let values = Values {
                ids: vec![p::DENSITY],
                values: vec![Some(ParameterValue::Choice(choice))],
            };
            let mut output = signal(8192);
            let mut expected = output.clone();
            run_auto(&mut actual, &mut output, &values).unwrap();
            run_block(&mut reference, &mut expected);
            assert_eq!(output, expected, "density {choice} rate {rate}");
            for invalid in [ParameterValue::Choice(3), ParameterValue::Float(1.0)] {
                let values = Values {
                    ids: vec![p::DENSITY],
                    values: vec![Some(invalid)],
                };
                let mut frame = [[0.125; 2]];
                assert!(run_auto(&mut actual, &mut frame, &values).is_err());
                assert_eq!(frame, [[0.125; 2]]);
            }
        }
    }
}
#[test]
fn partial_scatter_automation_tracks_canonical_ramps() {
    for rate in [8000, 96000] {
        for (authored, canonical, target, override_target) in [
            (p::DIFFUSION, p::DENSITY, 2.0, 10.0),
            (p::DENSITY, p::DIFFUSION, 10.0, 2.0),
        ] {
            let settings = enabled_settings();
            let mut source = automated_prepared(rate, settings)
                .unwrap()
                .runtime()
                .unwrap();
            run_block(&mut source, &mut signal(8193));
            let mut expected_settings = settings;
            expected_settings.0[crate::reverb::index(canonical).unwrap()] = target;
            let mut actual_settings = expected_settings;
            actual_settings.0[crate::reverb::index(authored).unwrap()] = override_target;
            let mut actual = automated_prepared(rate, actual_settings)
                .unwrap()
                .runtime()
                .unwrap();
            let mut reference = automated_prepared(rate, expected_settings)
                .unwrap()
                .runtime()
                .unwrap();
            actual.inherit_from(&source);
            reference.inherit_from(&source);
            let value = if authored == p::DENSITY {
                ParameterValue::Choice(settings.get(authored) as u32)
            } else {
                ParameterValue::Float(settings.get(authored))
            };
            let values = Values {
                ids: vec![authored],
                values: vec![Some(value)],
            };
            let mut output = signal(2048);
            let mut expected = output.clone();
            for block in output.chunks_mut(13) {
                run_auto(&mut actual, block, &values).unwrap();
            }
            run_block(&mut reference, &mut expected);
            assert_eq!(
                output,
                expected,
                "partial scatter {} rate {rate}",
                authored.value()
            );
        }
    }
}
#[test]
fn supported_float_endpoints_match_static_rooms() {
    for binding in &BINDINGS {
        let hex_lattice_contract::ParameterKind::Float { min, max, .. } = binding.descriptor.kind
        else {
            continue; // density choices have their own typed PCM regression.
        };
        for value in [min, max] {
            let settings = enabled_settings();
            let mut changed = settings;
            changed.0[crate::reverb::index(binding.descriptor.id).unwrap()] = value;
            let mut actual = automated_prepared(8000, settings)
                .unwrap()
                .runtime()
                .unwrap();
            let mut reference = automated_prepared(8000, changed)
                .unwrap()
                .runtime()
                .unwrap();
            let values = Values {
                ids: vec![binding.descriptor.id],
                values: vec![Some(ParameterValue::Float(value))],
            };
            let mut output = signal(8192);
            let mut expected = output.clone();
            run_auto(&mut actual, &mut output, &values).unwrap();
            run_block(&mut reference, &mut expected);
            assert_eq!(
                output,
                expected,
                "{} endpoint {value}",
                binding.descriptor.id.value()
            );
            assert!(
                output
                    .iter()
                    .flatten()
                    .all(|v| v.is_finite() && v.abs() <= 16.0)
            );
        }
    }
}
#[test]
fn malformed_atomic_delivery_history_bypass_reset_and_storage_are_preserved() {
    let settings = enabled_settings();
    let prepared = automated_prepared(8000, settings).unwrap();
    let mut source = prepared.runtime().unwrap();
    let mut reference = prepared.runtime().unwrap();
    let mut values = held_values();
    let filter = values.ids.iter().position(|&id| id == p::LO_FREQ).unwrap();
    values.values[filter] = Some(ParameterValue::Float(f32::NAN));
    let mut output = [[0.125; 2]; 17];
    assert!(run_auto(&mut source, &mut output, &values).is_err());
    assert_eq!(output, [[0.125; 2]; 17]);
    values.values[filter] = Some(ParameterValue::Float(25.0));
    let mut expected = output;
    run_auto(&mut source, &mut output, &values).unwrap();
    run_auto(&mut reference, &mut expected, &values).unwrap();
    assert_eq!(output, expected);
    let mut copied = prepared.runtime().unwrap();
    copied.inherit_from(&source);
    let mut bypassed = prepared.runtime().unwrap();
    bypassed.inherit_from(&source);
    output.fill([0.125; 2]);
    expected = output;
    run_auto(&mut source, &mut output, &values).unwrap();
    run_auto(&mut copied, &mut expected, &values).unwrap();
    assert_eq!(output, expected);
    expected.fill([0.125; 2]);
    bypassed.begin_block();
    bypassed
        .process_bypassed_block_with_automation(&mut expected, None, &values, &R)
        .unwrap();
    bypassed.commit_block();
    assert_eq!(expected, [[0.125; 2]; 17]);
    output.fill([0.125; 2]);
    run_auto(&mut source, &mut output, &values).unwrap();
    run_auto(&mut bypassed, &mut expected, &values).unwrap();
    assert_eq!(output, expected);
    copied.reset();
    reference.reset();
    let absent = Values {
        ids: vec![],
        values: vec![],
    };
    output.fill([0.125; 2]);
    expected = output;
    run_auto(&mut copied, &mut output, &absent).unwrap();
    run_block(&mut reference, &mut expected);
    assert_eq!(output, expected);
    let storage = copied.control_storage().unwrap();
    assert_eq!(storage.inline_bytes, std::mem::size_of::<ReverbRuntime>());
    assert_eq!(storage.committed_heap_bytes.len(), 14);
    assert_eq!(storage.scratch_heap_bytes.len(), 14);
    assert!(validate_ids(&[ParameterId::from_static(34)]).is_err());
    assert!(validate_ids(&[p::STEREO, p::DRY_WET]).is_err());
    assert!(
        crate::reverb::REVERB_DEFINITION
            .supports_parameter_automation(
                &crate::reverb::REVERB_DEFINITION.default_state().unwrap(),
                p::REFLECT
            )
            .unwrap()
    );
}
#[test]
fn clock_free_tail_does_not_resurrect_removed_automation() {
    for rate in [8000, 96000] {
        for frozen in [false, true] {
            let mut prepared = automated_prepared(rate, enabled_settings()).unwrap();
            let mut source = prepared.runtime().unwrap();
            let mut values = held_values();
            // Fill beyond the authored 50ms predelay even at 96kHz.
            run_auto(&mut source, &mut signal(8193), &values).unwrap();
            if frozen {
                values.values[values.ids.iter().position(|&id| id == p::FREEZE).unwrap()] =
                    Some(ParameterValue::Bool(true));
                let mut settings = enabled_settings();
                for id in [p::FREEZE, p::FLAT, p::CUT] {
                    settings.0[crate::reverb::index(id).unwrap()] = 1.0;
                }
                settings.0[crate::reverb::index(p::SMOOTH).unwrap()] = 0.0;
                prepared = automated_prepared(rate, settings).unwrap();
                let mut next = prepared.runtime().unwrap();
                next.inherit_from(&source);
                source = next;
                run_auto(&mut source, &mut [[0.0; 2]], &values).unwrap();
            }
            let mut reference = prepared.runtime().unwrap();
            reference.inherit_from(&source);
            source.begin_output_tail();
            let mut output = vec![[0.0; 2]; 513];
            let mut expected = output.clone();
            for block in output.chunks_mut(13) {
                run_block(&mut source, block);
            }
            run_auto(&mut reference, &mut expected, &values).unwrap();
            for (index, (a, b)) in output.iter().zip(&expected).enumerate() {
                for ch in 0..2 {
                    assert!(
                        (a[ch] - b[ch]).abs() < 1e-7,
                        "clock-free tail rate {rate} frame {index}: {a:?} != {b:?}"
                    );
                }
            }
            assert!(output.iter().flatten().any(|v| v.abs() > 1e-6));
            // Empty canonical calls do not install a new audible control
            // state; a subsequent tail still freezes the last delivery.
            let mut empty = prepared.runtime().unwrap();
            empty.inherit_from(&source);
            let mut empty_reference = prepared.runtime().unwrap();
            empty_reference.inherit_from(&source);
            run_block(&mut empty, &mut []);
            empty.begin_output_tail();
            empty_reference.begin_output_tail();
            let mut empty_output = [[0.0; 2]; 17];
            let mut empty_expected = empty_output;
            run_block(&mut empty, &mut empty_output);
            run_block(&mut empty_reference, &mut empty_expected);
            assert_eq!(empty_output, empty_expected);
            // A new active graph inherits DSP history, not tail admission or
            // the detached graph's override mode after lane removal.
            let mut canonical = prepared.runtime().unwrap();
            canonical.inherit_from(&source);
            let mut canonical_reference = prepared.runtime().unwrap();
            canonical_reference.inherit_from(&reference);
            output.fill([0.0; 2]);
            expected.fill([0.0; 2]);
            run_block(&mut canonical, &mut output);
            let absent = Values {
                ids: vec![],
                values: vec![],
            };
            run_auto(&mut canonical_reference, &mut expected, &absent).unwrap();
            assert_eq!(output, expected);
            // Identical authored values must be sampled again after an
            // ordinary canonical render, even if their old cache matches.
            let mut resumed = prepared.runtime().unwrap();
            resumed.inherit_from(&canonical);
            let mut resumed_reference = prepared.runtime().unwrap();
            resumed_reference.inherit_from(&canonical_reference);
            let mut resumed_output = signal(128);
            let mut resumed_expected = resumed_output.clone();
            run_auto(&mut resumed, &mut resumed_output, &values).unwrap();
            run_auto(&mut resumed_reference, &mut resumed_expected, &values).unwrap();
            assert_eq!(
                resumed_output, resumed_expected,
                "resumed rate {rate} frozen {frozen}"
            );
            // Removing this now-canonical device must retain its current
            // controls, not resurrect the previously removed lanes.
            canonical.begin_output_tail();
            canonical_reference.begin_output_tail();
            output.fill([0.0; 2]);
            expected.fill([0.0; 2]);
            run_block(&mut canonical, &mut output);
            run_block(&mut canonical_reference, &mut expected);
            assert_eq!(
                output, expected,
                "canonical tail rate {rate} frozen {frozen}"
            );
            source.reset();
            output.fill([0.0; 2]);
            run_block(&mut source, &mut output);
            assert!(output.iter().all(|frame| *frame == [0.0; 2]));
        }
    }
}

#[test]
fn empty_delivery_after_an_override_resumes_static_controls_and_preserves_history() {
    struct Absent;
    impl NativeParameterAutomation for Absent {
        fn parameter_ids(&self) -> &[ParameterId] {
            &[p::DECAY]
        }
        fn value_at(&self, _: ParameterId, _: usize) -> Option<ParameterValue> {
            None
        }
        fn constant_block_values(
            &self,
            _: usize,
            out: &mut [Option<ParameterValue>],
        ) -> Result<bool, DeviceContractError> {
            out.fill(None);
            Ok(true)
        }
    }
    for rate in [44_100, 96_000] {
        let prepared = automated_prepared(rate, enabled_settings()).unwrap();
        let mut active = prepared.runtime().unwrap();
        let mut reference = prepared.runtime().unwrap();
        let control = Values {
            ids: vec![p::DECAY],
            values: vec![Some(ParameterValue::Float(2.0))],
        };
        for index in 0..96 {
            let mut actual = signal(128);
            let mut expected = actual.clone();
            if index % 47 == 0 {
                run_auto(&mut active, &mut actual, &control).unwrap();
                run_auto(&mut reference, &mut expected, &control).unwrap();
            } else {
                run_auto(&mut active, &mut actual, &Absent).unwrap();
                run_block(&mut reference, &mut expected);
                assert!(!active.primary.automation_dirty);
            }
            assert_eq!(actual, expected);
        }
    }
}
