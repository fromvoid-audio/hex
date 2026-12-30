use super::*;
use hex_lattice::{
    BorrowedDeviceResources, DeviceResourceIdentity, DeviceResourcePcm, DeviceResourceView,
    NativeInstrumentRuntimeLimits, NativeInstrumentRuntimePair,
};
use hex_lattice_contract::{DeviceAssetKey, DeviceAssetSlot};

fn view(pcm: &[f32]) -> DeviceResourceView<'_> {
    DeviceResourceView {
        slot: DeviceAssetSlot::new(1).unwrap(),
        identity: DeviceResourceIdentity {
            asset: DeviceAssetKey::new(1).unwrap(),
            content: [2; 32],
            derivation_version: 1,
            derivation: [3; 32],
        },
        sample_rate: 8_000,
        pcm: DeviceResourcePcm::Mono(pcm),
    }
}
fn prepare(view: DeviceResourceView<'_>, mode: Mode<'_>, voices: usize) -> PreparedSamplerRuntime {
    let mut settings = Settings::new(Region {
        start: 0,
        end: view.pcm.frames(),
    });
    settings.mode = mode;
    PreparedSamplerPlan::new(
        SampleShape::new(view.pcm.frames(), 8_000, SampleChannels::Mono).unwrap(),
        8_000,
        settings,
    )
    .unwrap()
    .bind_source_on_control(view)
    .unwrap()
    .prepare_runtime_on_control(voices, 259, &hex_lattice::TuningTable::default())
    .unwrap()
}
fn pair(prepared: &PreparedSamplerRuntime) -> NativeInstrumentRuntimePair {
    NativeInstrumentRuntimePair::new(
        prepared,
        NativeInstrumentRuntimeLimits {
            max_pair_bytes: 2 * 1024 * 1024,
            max_events_per_block: 259,
            max_active_occurrences: MAX_SAMPLER_RUNTIME_VOICES,
            max_tail_frames: 8_000 * 600,
        },
    )
    .unwrap()
}
fn on(frame_offset: usize, occurrence_id: u64, pitch: u8) -> NativeInstrumentEvent {
    NativeInstrumentEvent::NoteOn {
        frame_offset,
        occurrence_id,
        pitch,
        velocity: 127,
    }
}
fn off(frame_offset: usize, occurrence_id: u64) -> NativeInstrumentEvent {
    NativeInstrumentEvent::NoteOff {
        frame_offset,
        occurrence_id,
    }
}
fn process(
    pair: &mut NativeInstrumentRuntimePair,
    events: &[NativeInstrumentEvent],
    output: &mut [StereoFrame],
    resources: &dyn DeviceResources,
) {
    pair.begin_block();
    pair.process_block(events, output, resources).unwrap();
    pair.commit_block();
}

/// Linear release level `steps` frames after note-off. Expectations derive
/// from the prepared release so a host declick floor changes only its length.
fn release_level(steps: u64, release: u64) -> f64 {
    if steps >= release {
        0.0
    } else {
        1.0 - steps as f64 / release as f64
    }
}

/// Reconstructed mono source at a literal playback position in source frames,
/// before gain and envelope: the cursor law under test supplies the position,
/// the plan's interpolation law (linear at or below unity, band-limited above)
/// supplies the value.
fn source(prepared: &PreparedSamplerRuntime, pitch: u8, pcm: &[f32], frames: f64) -> f64 {
    let position = (frames * ONE as f64).round() as u128;
    prepared
        .note_coefficients(pitch)
        .unwrap()
        .source_value::<true>(DeviceResourcePcm::Mono(pcm), position)
        .map_or(0.0, |value| value[0])
}

fn assert_frames_near(actual: &[StereoFrame], expected: &[[f64; 2]]) {
    assert_eq!(actual.len(), expected.len());
    for (index, (actual, expected)) in actual.iter().zip(expected).enumerate() {
        for channel in 0..2 {
            let error = (f64::from(actual[channel]) - expected[channel]).abs();
            assert!(
                error <= 1e-6 * expected[channel].abs().max(1.0),
                "frame {index}: {actual:?} != {expected:?}"
            );
        }
    }
}

#[test]
fn prepared_sampler_gain_tracks_samples_and_committed_tail_at_zero_authored_gain() {
    struct GainValues<'a>(&'a [Option<f32>]);
    impl NativeParameterAutomation for GainValues<'_> {
        fn parameter_ids(&self) -> &[ParameterId] {
            &[GAIN]
        }
        fn value_at(&self, id: ParameterId, offset: usize) -> Option<ParameterValue> {
            (id == GAIN)
                .then(|| self.0.get(offset).copied().flatten())
                .flatten()
                .map(ParameterValue::Float)
        }
        fn has_sample_rate_modulation(&self, id: ParameterId) -> bool {
            id == GAIN
        }
    }

    let pcm = [0.25, 0.5, 0.75, 1.0, 0.125, 0.25, 0.5, 0.75];
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let mut settings = Settings::new(Region {
        start: 0,
        end: pcm.len(),
    });
    settings.gain = 0.0;
    settings.pan = 0.25;
    let prepared = prepare_retarget_settings(views[0], settings, 4, 259, &ratio_tuning(1.0))
        .with_sample_rate_gain();
    let mut runtime = pair(&prepared);
    let mut next = pair(&prepared);
    let read_target = |runtime: &NativeInstrumentRuntimePair| {
        let ids = super::super::catalog::DESCRIPTORS.map(|d| d.id);
        let mut targets = [None; super::super::catalog::PARAMETER_COUNT];
        runtime
            .copy_committed_parameter_targets(&ids, &mut targets)
            .unwrap();
        targets[0].unwrap()
    };
    let events = [on(0, 1, 60), off(2, 1)];
    let mut output = [[0.0; 2]; 4];
    let render = |runtime: &mut NativeInstrumentRuntimePair,
                  events: &[NativeInstrumentEvent],
                  output: &mut [StereoFrame],
                  values: &[Option<f32>]| {
        runtime.process_block_with_clock_and_automation(
            events,
            output,
            None,
            &[],
            &GainValues(values),
            &resources,
        )
    };
    runtime.begin_block();
    let mut refused = [[0.125; 2]; 4];
    assert_eq!(
        render(
            &mut runtime,
            &events,
            &mut refused,
            &[None, Some(f32::NAN), None, None]
        ),
        Err(Error::InvalidParameterAutomation)
    );
    assert_eq!(refused, [[0.125; 2]; 4]);
    let values = [Some(0.0), Some(0.5), Some(2.0), Some(0.5)];
    render(&mut runtime, &events, &mut output, &values).unwrap();
    assert_eq!(read_target(&runtime), ParameterValue::Float(0.0));
    runtime.rollback_block();
    runtime.begin_block();
    let mut replay = [[0.0; 2]; 4];
    render(&mut runtime, &events, &mut replay, &values).unwrap();
    assert_eq!(replay, output);
    runtime.commit_block();
    assert_eq!(read_target(&runtime), ParameterValue::Float(0.5));
    let release = prepared.note_coefficients(60).unwrap().release_frames();
    assert_frames_near(
        &output,
        &[
            [0.0; 2],
            [0.1875, 0.25],
            [1.125, 1.5],
            [0.375, 0.5].map(|value| value * release_level(1, release)),
        ],
    );

    next.inherit_from(&runtime).unwrap();
    let ParameterValue::Float(frozen) = read_target(&next) else {
        panic!("gain target must be scalar");
    };
    assert_eq!(frozen, 0.5);
    next.begin_block();
    let mut tail = [[0.0; 2]; 2];
    render(&mut next, &[], &mut tail, &[Some(frozen), None]).unwrap();
    next.commit_block();
    assert_frames_near(
        &tail,
        &[
            [0.046875, 0.0625].map(|value| value * release_level(2, release)),
            [0.0; 2],
        ],
    );
    assert_eq!(read_target(&next), ParameterValue::Float(0.0));
    next.reset();
    assert_eq!(read_target(&next), ParameterValue::Float(0.0));
    assert!(next.committed_is_quiescent());
}

#[test]
fn playhead_follows_the_newest_committed_voice() {
    let views = [view(&[1.; 32])];
    let resources = BorrowedDeviceResources(&views);
    let mut runtime = pair(&prepare(
        views[0],
        Mode::OneShot {
            gate: GateMode::Trigger,
        },
        4,
    ));
    process(&mut runtime, &[on(0, 1, 60)], &mut [[0.; 2]; 8], &resources);
    runtime.begin_block();
    runtime
        .process_block(&[on(0, 2, 60)], &mut [[0.; 2]; 2], &resources)
        .unwrap();
    assert_eq!(runtime.committed_sample_playhead(), None);
    runtime.rollback_block();
    assert_eq!(runtime.committed_sample_playhead().unwrap().frame, 8);
    process(&mut runtime, &[on(0, 2, 60)], &mut [[0.; 2]; 2], &resources);
    assert_eq!(runtime.committed_sample_playhead().unwrap().frame, 2);
}

#[test]
fn actual_mutable_pair_keeps_trigger_audio_after_note_off_and_retires_at_source_end() {
    let pcm = [1.0, 3.0, 5.0, 7.0, 9.0, 11.0, 13.0, 15.0];
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let prepared = prepare(
        views[0],
        Mode::OneShot {
            gate: GateMode::Trigger,
        },
        4,
    );
    assert!(prepared.declared_twin_bytes() * 2 < 2 * 1024 * 1024);
    assert_eq!(prepared.max_events_per_block(), 259);
    let mut whole = pair(&prepared);
    let mut output = [[0.0; 2]; 12];
    process(
        &mut whole,
        &[on(0, 1, 60), off(1, 1)],
        &mut output,
        &resources,
    );
    for (actual, expected) in output[..8].iter().zip(pcm) {
        assert_eq!(*actual, [expected; 2]);
    }
    assert_eq!(output[8..], [[0.0; 2]; 4]);
    assert!(whole.committed_is_quiescent());
    // The actual twin is quiescent after source exhaustion, not MIDI note-off.
    let mut split = pair(&prepared);
    let mut partitioned = [[0.0; 2]; 12];
    process(
        &mut split,
        &[on(0, 1, 60), off(1, 1)],
        &mut partitioned[..2],
        &resources,
    );
    assert!(!split.committed_is_quiescent());
    assert_eq!(split.committed_sample_playhead().unwrap().frame, 2);
    process(&mut split, &[], &mut partitioned[2..7], &resources);
    assert!(!split.committed_is_quiescent());
    process(&mut split, &[], &mut partitioned[7..], &resources);
    assert!(split.committed_is_quiescent());
    assert_eq!(split.committed_sample_playhead(), None);
    assert_eq!(output, partitioned);
}

#[test]
fn capacity_refusal_and_speculative_rollback_leave_actual_pair_unchanged() {
    let pcm = [1.0, 3.0, 5.0, 7.0];
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let prepared = prepare(views[0], Mode::Classic { loop_region: None }, 1);
    let mut runtime = pair(&prepared);
    let mut untouched = [[9.0; 2]; 2];
    runtime.begin_block();
    assert_eq!(
        runtime.process_block(&[on(0, 1, 60), on(0, 2, 60)], &mut untouched, &resources),
        Err(Error::EventCapacityExceeded)
    );
    assert_eq!(untouched, [[9.0; 2]; 2]);
    runtime.rollback_block();
    let mut speculative = [[0.0; 2]; 2];
    runtime.begin_block();
    runtime
        .process_block(&[on(0, 1, 60)], &mut speculative, &resources)
        .unwrap();
    runtime.rollback_block();
    let mut committed = [[0.0; 2]; 2];
    process(&mut runtime, &[on(0, 1, 60)], &mut committed, &resources);
    assert_eq!(speculative, committed);
    assert_eq!(committed, [[1.0; 2], [3.0; 2]]);
    // No release is zero: an equal-offset gate-off makes the held voice
    // stealable, so the next onset takes its slot while the old voice
    // continues its floored release under the steal declick.
    committed.fill([0.0; 2]);
    process(
        &mut runtime,
        &[off(0, 1), on(0, 2, 60)],
        &mut committed,
        &resources,
    );
    let release = crate::sampler::envelope::release_floor_frames(8_000);
    let fade = prepared.steal_fade_frames() as f64;
    let stolen = 7.0 * release_level(1, release) * (1.0 - 1.0 / fade);
    assert_frames_near(&committed, &[[1.0 + 5.0; 2], [3.0 + stolen; 2]]);
    assert!(!runtime.committed_is_quiescent());
    runtime.reset();
    assert!(runtime.committed_is_quiescent());
    committed.fill([0.0; 2]);
    process(&mut runtime, &[], &mut committed, &resources);
    assert_eq!(committed, [[0.0; 2]; 2]);
}

#[test]
fn slice_selection_and_source_refusal_use_original_pcm_through_native_runtime() {
    let pcm = [1.0, 3.0, 5.0, 7.0, 9.0, 11.0];
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let prepared = prepare(
        views[0],
        Mode::Slice {
            starts: &[0, 3, 5],
            base_note: 60,
            gate: GateMode::Trigger,
        },
        4,
    );
    let mut runtime = pair(&prepared);
    let mut wrong = views;
    wrong[0].identity.content[31] ^= 1;
    let mut output = [[9.0; 2]; 4];
    runtime.begin_block();
    assert_eq!(
        runtime.process_block(
            &[on(0, 1, 61)],
            &mut output,
            &BorrowedDeviceResources(&wrong)
        ),
        Err(Error::ResourceUnavailable)
    );
    runtime.rollback_block();
    assert_eq!(output, [[9.0; 2]; 4]);
    output.fill([0.0; 2]);
    process(
        &mut runtime,
        &[on(0, 1, 61), off(0, 1)],
        &mut output,
        &resources,
    );
    assert_eq!(output, [[7.0; 2], [9.0; 2], [0.0; 2], [0.0; 2]]);
}

#[test]
fn project_tuning_velocity_amount_and_gated_release_reach_actual_mutable_samples() {
    let pcm = [1.0, 3.0, 5.0, 7.0, 9.0, 11.0];
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let mut frequencies = *hex_lattice::TuningTable::default().frequencies();
    frequencies[61] = frequencies[60] * 1.5;
    let tuning = hex_lattice::TuningTable::new(frequencies).unwrap();
    let mut settings = Settings::new(Region { start: 0, end: 6 });
    // A looping source cannot retire naturally: note-off plus release must do it.
    settings.mode = Mode::Classic {
        loop_region: Some(Region { start: 0, end: 6 }),
    };
    settings.velocity_amount = 0.0;
    settings.envelope.release_seconds = 2.0 / 8_000.0;
    let bound = PreparedSamplerPlan::new(
        SampleShape::new(6, 8_000, SampleChannels::Mono).unwrap(),
        8_000,
        settings,
    )
    .unwrap()
    .bind_source_on_control(views[0])
    .unwrap();
    let prepared = bound.prepare_runtime_on_control(4, 259, &tuning).unwrap();
    let release = prepared.max_release_tail_frames();
    assert!(release >= 2);
    let mut runtime = pair(&prepared);
    let note = NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: 1,
        pitch: 61,
        velocity: 1,
    };
    let frames = 2 + release as usize + 2;
    let mut output = vec![[0.0; 2]; frames];
    process(&mut runtime, &[note, off(2, 1)], &mut output, &resources);
    // Pitch 61 steps 1.5 source frames per output frame around the 6-frame
    // loop. Positions stay unwrapped so wrapped passes read loop history.
    let expected: Vec<_> = (0..frames as u64)
        .map(|age| {
            let level = age
                .checked_sub(2)
                .map_or(1.0, |steps| release_level(steps, release));
            [source(&prepared, 61, &pcm, age as f64 * 1.5) * level; 2]
        })
        .collect();
    assert_frames_near(&output, &expected);
    assert!(runtime.committed_is_quiescent());
    let original = prepared.create_runtime();
    let same = prepared.create_runtime();
    assert!(same.can_copy_history_from(original.as_ref()));
    let neutral = bound
        .prepare_runtime_on_control(4, 259, &hex_lattice::TuningTable::default())
        .unwrap()
        .create_runtime();
    assert!(!neutral.can_copy_history_from(original.as_ref()));
}

#[test]
fn stereo_channels_and_velocity_depth_reach_the_actual_pair() {
    let pcm = [[1.0, -2.0], [3.0, -4.0], [5.0, -6.0], [7.0, -8.0]];
    let mut source = view(&[]);
    source.pcm = DeviceResourcePcm::Stereo(&pcm);
    let views = [source];
    let resources = BorrowedDeviceResources(&views);
    let mut settings = Settings::new(Region {
        start: 0,
        end: pcm.len(),
    });
    settings.velocity_amount = 1.0;
    let prepared = PreparedSamplerPlan::new(
        SampleShape::new(pcm.len(), 8_000, SampleChannels::Stereo).unwrap(),
        8_000,
        settings,
    )
    .unwrap()
    .bind_source_on_control(source)
    .unwrap()
    .prepare_runtime_on_control(1, 259, &hex_lattice::TuningTable::default())
    .unwrap();
    let mut runtime = pair(&prepared);
    let mut note = on(0, 1, 60);
    if let NativeInstrumentEvent::NoteOn { velocity, .. } = &mut note {
        *velocity = 64;
    }
    let mut output = [[0.25; 2]; 4];
    process(&mut runtime, &[note], &mut output, &resources);
    for (actual, sample) in output.iter().zip(pcm) {
        for channel in 0..2 {
            let expected = (0.25 + f64::from(sample[channel]) * 64.0 / 127.0) as f32;
            assert!((actual[channel] - expected).abs() < 0.000_001);
        }
    }
    assert!(runtime.committed_is_quiescent());
}

#[test]
fn preparation_and_pair_caller_limits_refuse_without_rendering() {
    let pcm = [1.0; 4];
    let source = view(&pcm);
    let bound = PreparedSamplerPlan::new(
        SampleShape::new(4, 8_000, SampleChannels::Mono).unwrap(),
        8_000,
        Settings::new(Region { start: 0, end: 4 }),
    )
    .unwrap()
    .bind_source_on_control(source)
    .unwrap();
    let tuning = hex_lattice::TuningTable::default();
    for (voices, events) in [(0, 1), (33, 1), (1, 0), (1, 1025)] {
        assert!(
            bound
                .prepare_runtime_on_control(voices, events, &tuning)
                .is_err()
        );
    }
    let prepared = bound.prepare_runtime_on_control(32, 1024, &tuning).unwrap();
    // The declared tail always includes the release floor, even when the
    // authored release is zero; a zero-tail host refuses below.
    assert_eq!(
        prepared.max_release_tail_frames(),
        crate::sampler::envelope::release_floor_frames(8_000)
    );
    let limits = NativeInstrumentRuntimeLimits {
        max_pair_bytes: prepared.declared_twin_bytes() * 2,
        max_events_per_block: 1024,
        max_active_occurrences: 32,
        max_tail_frames: prepared.max_release_tail_frames(),
    };
    assert!(NativeInstrumentRuntimePair::new(&prepared, limits).is_ok());
    for refused in [
        NativeInstrumentRuntimeLimits {
            max_pair_bytes: limits.max_pair_bytes - 1,
            ..limits
        },
        NativeInstrumentRuntimeLimits {
            max_events_per_block: 1023,
            ..limits
        },
        NativeInstrumentRuntimeLimits {
            max_active_occurrences: 31,
            ..limits
        },
        NativeInstrumentRuntimeLimits {
            max_tail_frames: limits.max_tail_frames - 1,
            ..limits
        },
        NativeInstrumentRuntimeLimits {
            max_tail_frames: 0,
            ..limits
        },
    ] {
        assert!(matches!(
            NativeInstrumentRuntimePair::new(&prepared, refused),
            Err(Error::RuntimeBudgetExceeded)
        ));
    }
}

#[test]
fn absolute_project_retune_moves_authored_root_but_not_slice_selection() {
    let pcm = [1.0, 3.0, 5.0, 7.0, 9.0, 11.0];
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let mut frequencies = *hex_lattice::TuningTable::default().frequencies();
    // Uniform octave retuning must move the authored root itself. Expected
    // values are the reconstructed source at literal positions.
    for hz in &mut frequencies {
        *hz *= 2.0;
    }
    let tuning = hex_lattice::TuningTable::new(frequencies).unwrap();
    for (mode, step) in [
        (Mode::Classic { loop_region: None }, 2.0),
        (
            Mode::OneShot {
                gate: GateMode::Trigger,
            },
            2.0,
        ),
        (
            Mode::Slice {
                starts: &[0, 3],
                base_note: 60,
                gate: GateMode::Trigger,
            },
            1.0,
        ),
    ] {
        let mut settings = Settings::new(Region {
            start: 0,
            end: pcm.len(),
        });
        settings.mode = mode;
        let prepared = PreparedSamplerPlan::new(
            SampleShape::new(pcm.len(), 8_000, SampleChannels::Mono).unwrap(),
            8_000,
            settings,
        )
        .unwrap()
        .bind_source_on_control(views[0])
        .unwrap()
        .prepare_runtime_on_control(1, 259, &tuning)
        .unwrap();
        let mut runtime = pair(&prepared);
        let mut output = [[0.0; 2]; 4];
        process(&mut runtime, &[on(0, 1, 60)], &mut output, &resources);
        if step == 1.0 {
            // Slices select regions, not pitch: unity linear is literal PCM.
            assert_eq!(output, [[1.0; 2], [3.0; 2], [5.0; 2], [0.0; 2]]);
        } else {
            // Octave: source positions 0, 2, 4, then the region end.
            let expected =
                [0.0, 2.0, 4.0].map(|position| [source(&prepared, 60, &pcm, position); 2]);
            assert_frames_near(&output[..3], &expected);
            assert_eq!(output[3], [0.0; 2]);
        }
        assert!(runtime.committed_is_quiescent());
    }
}

#[test]
fn occurrence_ramp_preserves_midway_onset_release_other_voice_and_arbitrary_partitions() {
    let pcm = [1.0; 32];
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let prepared = prepare(
        views[0],
        Mode::OneShot {
            gate: GateMode::Trigger,
        },
        4,
    );
    let ramp =
        NativeInstrumentOccurrenceGain::new(1, 1.0 / 3.0, hex_lattice::INSTRUMENT_GAIN_UNITY, 7, 0)
            .unwrap();
    let mut whole = pair(&prepared);
    assert!(whole.supports_occurrence_gain());
    let mut output = [[0.125; 2]; 7];
    whole.begin_block();
    whole
        .process_block_with_clock_and_occurrence_gains(
            &[on(0, 2, 60), on(2, 1, 60), off(3, 1)],
            &mut output,
            None,
            &[ramp],
            &resources,
        )
        .unwrap();
    whole.commit_block();
    // Independent constant-source oracle. The unlisted voice and caller's
    // existing PCM remain untouched; a NoteOn at frame2 uses ramp phase2/7.
    let expected = [
        1.125,
        1.125,
        1.125 + 11.0 / 21.0,
        1.125 + 13.0 / 21.0,
        1.125 + 15.0 / 21.0,
        1.125 + 17.0 / 21.0,
        1.125 + 19.0 / 21.0,
    ];
    for (actual, expected) in output.iter().zip(expected) {
        for channel in actual {
            assert!((f64::from(*channel) - expected).abs() < 0.000001);
        }
    }
    // The prepared boundary gain 1/3 and split position 3/7 are not Q16.16
    // values. Retain original f64 endpoints and require identical split PCM.
    let mut split = pair(&prepared);
    let mut partitioned = [[0.125; 2]; 7];
    split.begin_block();
    split
        .process_block_with_clock_and_occurrence_gains(
            &[on(0, 2, 60), on(2, 1, 60)],
            &mut partitioned[..3],
            None,
            &[ramp],
            &resources,
        )
        .unwrap();
    split.commit_block();
    split.begin_block();
    split
        .process_block_with_clock_and_occurrence_gains(
            &[off(0, 1)],
            &mut partitioned[3..],
            None,
            &[ramp.with_offset_frames(3).unwrap()],
            &resources,
        )
        .unwrap();
    split.commit_block();
    assert_eq!(partitioned, output);
    // Gain is borrowed for this call only. Neither voice's velocity/history was
    // rewritten; ordinary continuation is unity even for the released trigger.
    let mut continuing = [[0.0; 2]; 2];
    process(&mut whole, &[], &mut continuing, &resources);
    assert_eq!(continuing, [[2.0; 2]; 2]);
    let mut inherited = pair(&prepared);
    inherited.inherit_from(&whole).unwrap();
    let mut next = [[0.0; 2]; 2];
    let mut copied = next;
    process(&mut whole, &[], &mut next, &resources);
    process(&mut inherited, &[], &mut copied, &resources);
    assert_eq!(next, copied);
}

#[test]
fn occurrence_gain_refusal_after_a_successful_segment_preserves_scratch_and_pcm() {
    let pcm = [1.0; 32];
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let prepared = prepare(
        views[0],
        Mode::OneShot {
            gate: GateMode::Trigger,
        },
        4,
    );
    let gain = |id| {
        NativeInstrumentOccurrenceGain::new(id, 0.0, hex_lattice::INSTRUMENT_GAIN_UNITY, 7, 0)
            .unwrap()
    };
    let mut runtime = pair(&prepared);
    runtime.begin_block();
    let mut first = [[0.0; 2]; 3];
    runtime
        .process_block_with_clock_and_occurrence_gains(
            &[on(0, 1, 60)],
            &mut first,
            None,
            &[gain(1)],
            &resources,
        )
        .unwrap();
    let mut refused = [[9.0; 2]; 4];
    for gains in [
        vec![gain(9)],
        vec![gain(1), gain(1)],
        vec![gain(2), gain(1)],
        vec![gain(1).with_offset_frames(6).unwrap()],
    ] {
        assert_eq!(
            runtime.process_block_with_clock_and_occurrence_gains(
                &[],
                &mut refused,
                None,
                &gains,
                &resources
            ),
            Err(Error::InvalidOccurrenceGain)
        );
        assert_eq!(refused, [[9.0; 2]; 4]);
    }
    let too_many: Vec<_> = (1..=264).map(gain).collect();
    assert_eq!(
        runtime.process_block_with_clock_and_occurrence_gains(
            &[],
            &mut refused,
            None,
            &too_many,
            &resources
        ),
        Err(Error::EventCapacityExceeded)
    );
    assert_eq!(refused, [[9.0; 2]; 4]);
    let mut second = [[0.0; 2]; 4];
    runtime
        .process_block_with_clock_and_occurrence_gains(
            &[],
            &mut second,
            None,
            &[gain(1).with_offset_frames(3).unwrap()],
            &resources,
        )
        .unwrap();
    for (index, sample) in second.iter().enumerate() {
        assert_eq!(*sample, [((index + 3) as f64 / 7.0) as f32; 2]);
    }
    runtime.rollback_block();
    assert!(runtime.committed_is_quiescent());
    let mut after = [[0.0; 2]; 2];
    process(&mut runtime, &[], &mut after, &resources);
    assert_eq!(after, [[0.0; 2]; 2]);
}

#[test]
fn occurrence_gain_scales_actual_gated_release_without_touching_the_other_voice() {
    let pcm = [1.0; 32];
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let mut settings = Settings::new(Region { start: 0, end: 32 });
    settings.mode = Mode::Classic {
        loop_region: Some(Region { start: 0, end: 32 }),
    };
    settings.envelope.release_seconds = 4.0 / 8_000.0;
    let prepared = PreparedSamplerPlan::new(
        SampleShape::new(32, 8_000, SampleChannels::Mono).unwrap(),
        8_000,
        settings,
    )
    .unwrap()
    .bind_source_on_control(views[0])
    .unwrap()
    .prepare_runtime_on_control(4, 259, &hex_lattice::TuningTable::default())
    .unwrap();
    let release = prepared.max_release_tail_frames();
    assert!(release >= 4);
    let frames = 2 + release as usize + 1;
    let mut runtime = pair(&prepared);
    let gain = NativeInstrumentOccurrenceGain::new(
        1,
        hex_lattice::INSTRUMENT_GAIN_UNITY / 2.0,
        hex_lattice::INSTRUMENT_GAIN_UNITY / 2.0,
        frames as u64,
        0,
    )
    .unwrap();
    let mut output = vec![[0.0; 2]; frames];
    runtime.begin_block();
    runtime
        .process_block_with_clock_and_occurrence_gains(
            &[on(0, 1, 60), on(0, 2, 60), off(2, 1)],
            &mut output,
            None,
            &[gain],
            &resources,
        )
        .unwrap();
    runtime.commit_block();
    let expected: Vec<_> = (0..frames as u64)
        .map(|age| {
            let level = age
                .checked_sub(2)
                .map_or(1.0, |steps| release_level(steps, release));
            [1.0 + 0.5 * level; 2]
        })
        .collect();
    assert_frames_near(&output, &expected);
    let mut other_release = vec![[0.0; 2]; release as usize + 1];
    runtime.begin_block();
    runtime
        .process_block(&[off(0, 2)], &mut other_release[..1], &resources)
        .unwrap();
    let mut active = [0; 4];
    assert_eq!(runtime.active_occurrence_ids(&mut active), Ok(1));
    assert_eq!(
        active[0], 2,
        "released voice remains live until its tail retires"
    );
    runtime
        .process_block(&[], &mut other_release[1..], &resources)
        .unwrap();
    assert_eq!(runtime.active_occurrence_ids(&mut []), Ok(0));
    runtime.commit_block();
    let expected: Vec<_> = (0..=release)
        .map(|steps| [release_level(steps, release); 2])
        .collect();
    assert_frames_near(&other_release, &expected);
    assert!(runtime.committed_is_quiescent());
}

#[test]
fn occurrence_attenuation_multiplies_clip_gain_without_affecting_peer() {
    let pcm = [1.0; 32];
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let prepared = prepare(views[0], Mode::Classic { loop_region: None }, 2);
    let mut runtime = pair(&prepared);
    let gain = NativeInstrumentOccurrenceGain::new(1, 0.5, 1.0, 8, 1)
        .unwrap()
        .with_attenuation(1.0, 0.0, 8, 2)
        .unwrap();
    let mut output = [[0.0; 2]; 6];
    runtime.begin_block();
    runtime
        .process_block_with_clock_and_occurrence_gains(
            &[on(0, 1, 60), on(0, 2, 60)],
            &mut output,
            None,
            &[gain],
            &resources,
        )
        .unwrap();
    runtime.commit_block();
    for (index, frame) in output.iter().enumerate() {
        let clip = 0.5 + 0.5 * (1 + index) as f64 / 8.0;
        let attenuation = 1.0 - (2 + index) as f64 / 8.0;
        let expected = (1.0 + clip * attenuation) as f32;
        assert!(
            (frame[0] - expected).abs() < 1e-6,
            "frame {index}: {frame:?}"
        );
        assert_eq!(frame[0], frame[1]);
    }
}

#[test]
fn occurrence_gain_follows_retired_slot_reuse_and_unlisted_voices() {
    let pcm = [1.0; 2];
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let prepared = prepare(
        views[0],
        Mode::OneShot {
            gate: GateMode::Trigger,
        },
        1,
    );
    let mut runtime = pair(&prepared);
    let gains = [
        NativeInstrumentOccurrenceGain::new(1, 0.25, 0.25, 6, 0).unwrap(),
        NativeInstrumentOccurrenceGain::new(2, 0.75, 0.75, 6, 0).unwrap(),
    ];
    let events = [on(0, 1, 60), on(2, 2, 60), on(4, 3, 60)];
    let mut output = [[0.0; 2]; 6];
    runtime.begin_block();
    runtime
        .process_block_with_clock_and_occurrence_gains(
            &events,
            &mut output,
            None,
            &gains,
            &resources,
        )
        .unwrap();
    runtime.commit_block();
    assert_eq!(
        output,
        [
            [0.25; 2], [0.25; 2], [0.75; 2], [0.75; 2], [1.0; 2], [1.0; 2]
        ]
    );
    assert!(runtime.committed_is_quiescent());
}

#[test]
fn gain_batch_can_cover_more_incoming_identities_than_simultaneously_active_voices() {
    let pcm = [1.0; 32];
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let prepared = prepare(views[0], Mode::Classic { loop_region: None }, 4);
    let mut runtime = pair(&prepared);
    let mut events = Vec::new();
    let mut gains = Vec::new();
    for id in 1..=64 {
        events.push(on(0, id, 60));
        if id < 64 {
            events.push(off(0, id));
        }
        gains.push(
            NativeInstrumentOccurrenceGain::new(
                id,
                hex_lattice::INSTRUMENT_GAIN_UNITY / 2.0,
                hex_lattice::INSTRUMENT_GAIN_UNITY / 2.0,
                7,
                0,
            )
            .unwrap(),
        );
    }
    let mut output = [[0.0; 2]; 7];
    runtime.begin_block();
    runtime
        .process_block_with_clock_and_occurrence_gains(
            &events,
            &mut output,
            None,
            &gains,
            &resources,
        )
        .unwrap();
    runtime.commit_block();
    // Every released voice is stolen into the declick pool with its gain
    // frozen at the steal, so the whole mix is the unity-gain mix halved.
    let mut unity = [[0.0; 2]; 7];
    process(&mut pair(&prepared), &events, &mut unity, &resources);
    assert!(
        unity[0][0] > 1.0,
        "released voices still sound while stolen"
    );
    for (actual, unity) in output.iter().zip(unity) {
        assert_eq!(*actual, [unity[0] * 0.5, unity[1] * 0.5]);
    }
}

#[test]
fn exact_active_occurrences_drop_one_short_voice_while_another_survives_conservative_tail() {
    let pcm = [1.0, 3.0, 5.0, 7.0, 9.0, 11.0, 13.0, 15.0];
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let prepared = prepare(
        views[0],
        Mode::Slice {
            starts: &[0, 2],
            base_note: 60,
            gate: GateMode::Trigger,
        },
        4,
    );
    assert!(prepared.supports_active_occurrence_ids());
    assert!(
        prepared.max_release_tail_frames() > 2,
        "a host factory tail is not an exact per-voice lifetime"
    );
    let mut runtime = pair(&prepared);
    let mut ids = [u64::MAX; 6];
    assert_eq!(runtime.active_occurrence_ids(&mut []), Ok(0));
    let notes = [on(0, 90, 60), on(0, 7, 61)];
    runtime.begin_block();
    let mut first = [[0.0; 2]; 1];
    runtime
        .process_block(&notes, &mut first, &resources)
        .unwrap();
    assert_eq!(first, [[6.0; 2]]);
    assert_eq!(runtime.active_occurrence_ids(&mut ids), Ok(2));
    assert_eq!(ids, [7, 90, u64::MAX, u64::MAX, u64::MAX, u64::MAX]);
    let before = ids;
    assert_eq!(
        runtime.active_occurrence_ids(&mut ids[..1]),
        Err(Error::ActiveOccurrenceCapacityExceeded)
    );
    assert_eq!(
        ids, before,
        "sampler refuses short output before any partial write"
    );
    let mut second = [[0.0; 2]; 1];
    runtime.process_block(&[], &mut second, &resources).unwrap();
    assert_eq!(second, [[10.0; 2]]);
    assert_eq!(runtime.active_occurrence_ids(&mut ids[..1]), Ok(1));
    assert_eq!(
        ids[0], 7,
        "short slice retired at2 while long slice remains; no whole-runtime quiescence shortcut"
    );
    assert!(!runtime.speculative_is_quiescent());
    runtime.rollback_block();
    assert_eq!(runtime.active_occurrence_ids(&mut []), Ok(0));
    let mut replay = [[0.0; 2]; 2];
    process(&mut runtime, &notes, &mut replay, &resources);
    assert_eq!(
        replay,
        [[6.0; 2], [10.0; 2]],
        "query and rollback preserve literal PCM"
    );
    assert_eq!(runtime.active_occurrence_ids(&mut ids), Ok(1));
    assert_eq!(ids[0], 7);
    assert!(!runtime.committed_is_quiescent());
    let mut inherited = pair(&prepared);
    inherited.inherit_from(&runtime).unwrap();
    assert_eq!(inherited.active_occurrence_ids(&mut ids), Ok(1));
    assert_eq!(ids[0], 7);
    let gain = |id| NativeInstrumentOccurrenceGain::new(id, 0.5, 0.5, 4, 0).unwrap();
    runtime.begin_block();
    let mut refused = [[9.0; 2]; 4];
    assert_eq!(
        runtime.process_block_with_clock_and_occurrence_gains(
            &[],
            &mut refused,
            None,
            &[gain(7), gain(90)],
            &resources
        ),
        Err(Error::InvalidOccurrenceGain)
    );
    assert_eq!(
        refused, [[9.0; 2]; 4],
        "conservative retained ID90 must still be refused"
    );
    assert_eq!(runtime.active_occurrence_ids(&mut ids), Ok(1));
    let mut actual = [[0.0; 2]; 4];
    runtime
        .process_block_with_clock_and_occurrence_gains(
            &[],
            &mut actual,
            None,
            &[gain(7)],
            &resources,
        )
        .unwrap();
    runtime.commit_block();
    inherited.begin_block();
    let mut copied = [[0.0; 2]; 4];
    inherited
        .process_block_with_clock_and_occurrence_gains(
            &[],
            &mut copied,
            None,
            &[gain(7)],
            &resources,
        )
        .unwrap();
    inherited.commit_block();
    assert_eq!(
        actual,
        [[4.5; 2], [5.5; 2], [6.5; 2], [7.5; 2]],
        "only exact surviving ID requires a gain; velocity/source law remains literal"
    );
    assert_eq!(copied, actual);
    assert_eq!(runtime.active_occurrence_ids(&mut []), Ok(0));
    assert!(runtime.committed_is_quiescent());
    runtime.reset();
    assert_eq!(runtime.active_occurrence_ids(&mut []), Ok(0));
}

fn prepare_retarget_settings(
    source: DeviceResourceView<'_>,
    settings: Settings<'_>,
    voices: usize,
    events: usize,
    tuning: &hex_lattice::TuningTable,
) -> PreparedSamplerRuntime {
    let channels = match source.pcm {
        DeviceResourcePcm::Mono(_) => SampleChannels::Mono,
        DeviceResourcePcm::Stereo(_) => SampleChannels::Stereo,
    };
    PreparedSamplerPlan::new(
        SampleShape::new(source.pcm.frames(), source.sample_rate, channels).unwrap(),
        8_000,
        settings,
    )
    .unwrap()
    .bind_source_on_control(source)
    .unwrap()
    .prepare_runtime_on_control(voices, events, tuning)
    .unwrap()
}

fn target_proof(prepared: &PreparedSamplerRuntime) -> Box<dyn PreparedInstrumentHistoryRetarget> {
    let InstrumentHistoryRetargetPreparation::Prepared(proof) =
        prepared.prepare_history_retarget_target().unwrap()
    else {
        panic!("sampler target proof")
    };
    proof
}

#[test]
fn gain_and_ads_retarget_preserves_occurrence_velocity_source_age_and_gate() {
    let pcm = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let mut settings = Settings::new(Region { start: 0, end: 8 });
    settings.mode = Mode::Classic {
        loop_region: Some(settings.region),
    };
    settings.envelope.release_seconds = 4.0 / 8_000.0;
    let tuning = hex_lattice::TuningTable::default();
    let original = prepare_retarget_settings(views[0], settings, 4, 259, &tuning);
    let mut source = pair(&original);
    process(
        &mut source,
        &[NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 7,
            pitch: 60,
            velocity: 64,
        }],
        &mut [[0.0; 2]; 4],
        &resources,
    );
    settings.gain = 2.0;
    settings.pan = 0.5;
    settings.envelope.attack_seconds = 2.0 / 8_000.0;
    settings.envelope.decay_seconds = 4.0 / 8_000.0;
    settings.envelope.sustain = 0.25;
    let target = prepare_retarget_settings(views[0], settings, 4, 259, &tuning);
    let proof = target_proof(&target);
    // Both actual twins come from a clone of this exact prepared target.
    let mut candidate = pair(&target.clone());
    assert!(!candidate.can_inherit_from(&source));
    assert!(candidate.can_retarget_from(&source, proof.as_ref()));
    candidate.retarget_from(&source, proof.as_ref()).unwrap();
    let mut ids = [0; MAX_SAMPLER_RUNTIME_VOICES];
    assert_eq!(candidate.active_occurrence_ids(&mut ids), Ok(1));
    assert_eq!(ids[0], 7);
    let mut held = [[0.0; 2]; 2];
    process(&mut candidate, &[], &mut held, &resources);
    let velocity = |value: f64| (value * (64.0 / 127.0)) as f32;
    assert_eq!(
        held,
        [
            [velocity(3.125), velocity(6.25)],
            [velocity(2.625), velocity(5.25)],
        ],
        "new ADS/gain law starts at carried age4, not a fresh attack or source cursor"
    );
    let release = target.max_release_tail_frames();
    assert!(release >= 4);
    // Release ramps from the frozen sustain (0.25) at gate age6 over the
    // looping source, with left/right channel gains 1 and 2.
    let released_frame = |age: u64| {
        let level = 0.25
            * release_level(age - 6, release)
            * f64::from(pcm[(age % 8) as usize])
            * (64.0 / 127.0);
        [level, 2.0 * level]
    };
    let mut released = [[0.0; 2]; 2];
    process(&mut candidate, &[off(0, 7)], &mut released, &resources);
    assert_frames_near(&released, &[released_frame(6), released_frame(7)]);
    // Carry a releasing voice again: its original gate age6 remains fixed.
    let mut carried_release = pair(&target);
    carried_release
        .retarget_from(&candidate, proof.as_ref())
        .unwrap();
    let mut tail = vec![[0.0; 2]; release as usize];
    process(&mut carried_release, &[], &mut tail, &resources);
    let expected: Vec<_> = (8..8 + release).map(released_frame).collect();
    assert_frames_near(&tail, &expected);
    assert!(carried_release.committed_is_quiescent());
    let mut untouched = [[0.0; 2]; 2];
    process(&mut source, &[], &mut untouched, &resources);
    assert_eq!(untouched, [[velocity(5.0); 2], [velocity(6.0); 2]]);
}

#[test]
fn exact_copy_ignores_preparation_nonce_but_retarget_proof_is_exact_and_unforgeable() {
    let pcm = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
    let source_view = view(&pcm);
    let original = prepare(source_view, Mode::Classic { loop_region: None }, 4);
    let independent = prepare(source_view, Mode::Classic { loop_region: None }, 4);
    assert!(original == independent);
    assert!(original.configuration != independent.configuration);
    let source = original.create_runtime();
    let candidate = independent.create_runtime();
    assert!(candidate.can_copy_history_from(source.as_ref()));
    let wrong = target_proof(&original);
    assert!(!candidate.can_retarget_history_from(source.as_ref(), wrong.as_ref()));
    let own = target_proof(&independent);
    assert_eq!(
        PreparedSamplerRuntime::history_retarget_inline_bytes(own.as_ref()),
        Some(8)
    );
    assert!(candidate.can_retarget_history_from(source.as_ref(), own.as_ref()));
    let clone = independent.clone().create_runtime();
    assert!(clone.can_retarget_history_from(source.as_ref(), own.as_ref()));

    // An equally small outer type cannot borrow the genuine proof's as_any
    // projection to masquerade as the provider's audited scalar allocation.
    struct Projection(SamplerHistoryRetarget);
    impl PreparedInstrumentHistoryRetarget for Projection {
        fn declared_fixed_storage_bytes(&self) -> usize {
            8
        }
        fn as_any(&self) -> &dyn Any {
            &self.0
        }
    }
    let target = own
        .as_any()
        .downcast_ref::<SamplerHistoryRetarget>()
        .unwrap();
    let projected = Projection(SamplerHistoryRetarget(target.0));
    assert_eq!(std::mem::size_of_val(&projected), 8);
    assert_eq!(
        PreparedSamplerRuntime::history_retarget_inline_bytes(&projected),
        None
    );
    assert!(!candidate.can_retarget_history_from(source.as_ref(), &projected));
}

#[test]
fn retarget_refuses_effective_coordinate_source_velocity_release_and_budget_changes_atomically() {
    let pcm = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
    let source_view = view(&pcm);
    let views = [source_view];
    let resources = BorrowedDeviceResources(&views);
    let tuning = hex_lattice::TuningTable::default();
    let mut settings = Settings::new(Region { start: 0, end: 8 });
    settings.mode = Mode::Classic {
        loop_region: Some(settings.region),
    };
    settings.envelope.release_seconds = 4.0 / 8_000.0;
    let original = prepare_retarget_settings(source_view, settings, 4, 259, &tuning);
    let mut source = pair(&original);
    process(&mut source, &[on(0, 7, 60)], &mut [[0.0; 2]; 4], &resources);
    let mut cases = Vec::new();
    let mut push =
        |name, changed, source_view, voices, events, tuning: &hex_lattice::TuningTable| {
            cases.push((
                name,
                prepare_retarget_settings(source_view, changed, voices, events, tuning),
                source_view,
            ));
        };
    let mut changed_source = source_view;
    changed_source.identity.content[0] ^= 1;
    push("source identity", settings, changed_source, 4, 259, &tuning);
    let mut changed = settings;
    changed.region = Region { start: 1, end: 8 };
    changed.mode = Mode::Classic {
        loop_region: Some(changed.region),
    };
    push("region", changed, source_view, 4, 259, &tuning);
    let mut changed = settings;
    changed.reverse = true;
    push("reverse", changed, source_view, 4, 259, &tuning);
    let mut changed = settings;
    changed.mode = Mode::Classic {
        loop_region: Some(Region { start: 1, end: 7 }),
    };
    push("loop", changed, source_view, 4, 259, &tuning);
    let mut changed = settings;
    changed.mode = Mode::OneShot {
        gate: GateMode::Trigger,
    };
    push("gate", changed, source_view, 4, 259, &tuning);
    let mut changed = settings;
    changed.mode = Mode::Slice {
        starts: &[0, 4],
        base_note: 60,
        gate: GateMode::Gate,
    };
    push("note mask", changed, source_view, 4, 259, &tuning);
    let mut changed = settings;
    // Far beyond any prepared declick floor, so the release frames differ.
    changed.envelope.release_seconds = settings.envelope.release_seconds + 0.25;
    push("release", changed, source_view, 4, 259, &tuning);
    let mut changed = settings;
    changed.velocity_amount = 0.5;
    push("velocity", changed, source_view, 4, 259, &tuning);
    let mut changed = settings;
    changed.root_note = 61;
    push("authored root", changed, source_view, 4, 259, &tuning);
    let mut changed = settings;
    changed.transpose_semitones = 1.0;
    push(
        "transpose with new source",
        changed,
        changed_source,
        4,
        259,
        &tuning,
    );
    let mut changed = settings;
    changed.detune_cents = 15.0;
    changed.reverse = true;
    push("detune with reverse", changed, source_view, 4, 259, &tuning);
    push("voice capacity", settings, source_view, 3, 259, &tuning);
    push("event capacity", settings, source_view, 4, 258, &tuning);
    for (name, target, target_view) in cases {
        let proof = target_proof(&target);
        let mut candidate = pair(&target);
        assert!(
            !candidate.can_retarget_from(&source, proof.as_ref()),
            "{name}"
        );
        assert_eq!(
            candidate.retarget_from(&source, proof.as_ref()),
            Err(Error::IncompatibleHistory),
            "{name}"
        );
        assert_eq!(candidate.active_occurrence_ids(&mut []), Ok(0), "{name}");
        let target_views = [target_view];
        let mut quiet = [[0.0; 2]; 4];
        process(
            &mut candidate,
            &[],
            &mut quiet,
            &BorrowedDeviceResources(&target_views),
        );
        assert_eq!(quiet, [[0.0; 2]; 4], "{name}");
    }
    let mut unchanged = [[0.0; 2]; 4];
    process(&mut source, &[], &mut unchanged, &resources);
    assert_eq!(unchanged, [[5.0; 2], [6.0; 2], [7.0; 2], [8.0; 2]]);
}

#[test]
fn sampler_pitch_edit_preserves_cursor_through_transpose_detune_and_undo() {
    let pcm = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let tuning = hex_lattice::TuningTable::default();
    for gate in [GateMode::Trigger, GateMode::Gate] {
        let mut settings = Settings::new(Region { start: 0, end: 8 });
        settings.mode = Mode::OneShot { gate };
        let original = prepare_retarget_settings(views[0], settings, 4, 259, &tuning);
        let mut old = pair(&original);
        process(&mut old, &[on(0, 7, 60)], &mut [[0.0; 2]; 2], &resources);
        let release = [off(0, 7)];
        let events = if gate == GateMode::Trigger {
            &release[..]
        } else {
            &[]
        };
        process(&mut old, events, &mut [[0.0; 2]; 1], &resources);

        settings.transpose_semitones = -12.0;
        let slower = prepare_retarget_settings(views[0], settings, 4, 259, &tuning);
        let mut slow = pair(&slower);
        assert!(!slow.can_inherit_from(&old));
        slow.retarget_from(&old, target_proof(&slower).as_ref())
            .unwrap();
        let mut output = [[0.0; 2]; 3];
        process(&mut slow, &[], &mut output, &resources);
        assert_eq!(output, [[4.0; 2], [4.5; 2], [5.0; 2]]);

        settings.detune_cents = 50.0;
        let fine = prepare_retarget_settings(views[0], settings, 4, 259, &tuning);
        let mut tuned = pair(&fine);
        tuned
            .retarget_from(&slow, target_proof(&fine).as_ref())
            .unwrap();
        let mut frame = [[0.0; 2]; 1];
        process(&mut tuned, &[], &mut frame, &resources);
        assert_eq!(frame, [[5.5; 2]]);

        let mut reverted = pair(&original);
        reverted
            .retarget_from(&tuned, target_proof(&original).as_ref())
            .unwrap();
        let mut output = [[0.0; 2]; 3];
        process(&mut reverted, &[], &mut output, &resources);
        let cursor = 4.5 + 0.5 * 2.0_f64.powf(0.5 / 12.0);
        let expected = [cursor, cursor + 1.0, cursor + 2.0]
            .map(|position| [source(&original, 60, &pcm, position); 2]);
        assert_frames_near(&output, &expected);
        assert!(reverted.committed_is_quiescent());
    }
}

#[test]
fn retarget_finished_one_shot_never_retriggers_without_a_new_note_on() {
    let pcm = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let mut settings = Settings::new(Region { start: 0, end: 8 });
    settings.mode = Mode::OneShot {
        gate: GateMode::Trigger,
    };
    let tuning = hex_lattice::TuningTable::default();
    let original = prepare_retarget_settings(views[0], settings, 4, 259, &tuning);
    let mut old = pair(&original);
    process(&mut old, &[on(0, 1, 60)], &mut [[0.0; 2]; 12], &resources);
    assert!(old.committed_is_quiescent());
    settings.gain = 2.0;
    let target = prepare_retarget_settings(views[0], settings, 4, 259, &tuning);
    let mut next = pair(&target);
    next.retarget_from(&old, target_proof(&target).as_ref())
        .unwrap();
    let mut quiet = [[0.0; 2]; 8];
    process(&mut next, &[], &mut quiet, &resources);
    assert_eq!(quiet, [[0.0; 2]; 8]);
    assert!(next.committed_is_quiescent());
    let mut audible = [[0.0; 2]; 4];
    process(&mut next, &[on(0, 2, 60)], &mut audible, &resources);
    assert_eq!(audible, [[2.0; 2], [4.0; 2], [6.0; 2], [8.0; 2]]);
}

fn ratio_tuning(ratio: f64) -> hex_lattice::TuningTable {
    let frequencies = hex_lattice::TuningTable::default()
        .frequencies()
        .map(|frequency| frequency * ratio);
    hex_lattice::TuningTable::new(frequencies).unwrap()
}

#[test]
fn gated_tuning_retargets_actual_cursor_fast_slow_and_cancel_without_replaying_prefix() {
    let pcm = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let mut settings = Settings::new(Region { start: 0, end: 8 });
    settings.mode = Mode::Classic {
        loop_region: Some(settings.region),
    };
    let original = prepare_retarget_settings(views[0], settings, 4, 259, &ratio_tuning(1.0));
    let mut old = pair(&original);
    let mut prefix = [[0.0; 2]; 3];
    process(&mut old, &[on(0, 7, 60)], &mut prefix, &resources);
    assert_eq!(prefix, [[1.0; 2], [2.0; 2], [3.0; 2]]);

    let fast_factory = prepare_retarget_settings(views[0], settings, 4, 259, &ratio_tuning(2.0));
    let mut fast = pair(&fast_factory);
    assert!(!fast.can_inherit_from(&old));
    fast.retarget_from(&old, target_proof(&fast_factory).as_ref())
        .unwrap();
    let mut fast_pcm = [[0.0; 2]; 4];
    process(&mut fast, &[], &mut fast_pcm, &resources);
    // Source cursor 3 survives; only future steps double (9 wraps to 1).
    let expected =
        [3.0, 5.0, 7.0, 9.0].map(|position| [source(&fast_factory, 60, &pcm, position); 2]);
    assert_frames_near(&fast_pcm, &expected);

    let slow_factory = prepare_retarget_settings(views[0], settings, 4, 259, &ratio_tuning(0.5));
    let mut slow = pair(&slow_factory);
    slow.retarget_from(&fast, target_proof(&slow_factory).as_ref())
        .unwrap();
    let mut slow_pcm = [[0.0; 2]; 4];
    for output in slow_pcm.chunks_mut(1) {
        process(&mut slow, &[], output, &resources);
    }
    assert_eq!(
        slow_pcm,
        [[4.0; 2], [4.5; 2], [5.0; 2], [5.5; 2]],
        "fractional cursor11 survives the second retune"
    );

    let mut cancelled = pair(&original);
    cancelled
        .retarget_from(&slow, target_proof(&original).as_ref())
        .unwrap();
    let mut cancel_pcm = [[0.0; 2]; 2];
    process(&mut cancelled, &[], &mut cancel_pcm, &resources);
    assert_eq!(
        cancel_pcm,
        [[6.0; 2], [7.0; 2]],
        "cancel restores rate1 at actual cursor13, not envelope age11"
    );
    let mut ids = [0; 32];
    assert_eq!(cancelled.active_occurrence_ids(&mut ids), Ok(1));
    assert_eq!(ids[0], 7);
    let mut donor = [[0.0; 2]; 3];
    process(&mut old, &[], &mut donor, &resources);
    assert_eq!(
        donor,
        [[4.0; 2], [5.0; 2], [6.0; 2]],
        "retargeting never mutates the donor"
    );
}

#[test]
fn gated_retuning_retires_at_actual_source_end_instead_of_age_times_new_step() {
    let pcm = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let settings = Settings::new(Region { start: 0, end: 8 });
    let original = prepare_retarget_settings(views[0], settings, 4, 259, &ratio_tuning(1.0));
    for (ratio, frames) in [(2.0, 3), (0.5, 10)] {
        let mut old = pair(&original);
        process(&mut old, &[on(0, 7, 60)], &mut [[0.0; 2]; 3], &resources);
        let target = prepare_retarget_settings(views[0], settings, 4, 259, &ratio_tuning(ratio));
        // Cursor 3 carries over; the changed step applies only from there.
        let expected: Vec<f64> = (0..frames)
            .map(|offset| source(&target, 60, &pcm, 3.0 + f64::from(offset) * ratio))
            .collect();
        if ratio < 1.0 {
            // Below unity the original linear law is unchanged.
            assert_eq!(
                expected,
                vec![4.0, 4.5, 5.0, 5.5, 6.0, 6.5, 7.0, 7.5, 8.0, 8.0]
            );
        }
        let mut next = pair(&target);
        next.retarget_from(&old, target_proof(&target).as_ref())
            .unwrap();
        let mut actual = vec![[0.0; 2]; expected.len()];
        process(&mut next, &[], &mut actual, &resources);
        let expected: Vec<_> = expected.into_iter().map(|sample| [sample; 2]).collect();
        assert_frames_near(&actual, &expected);
        assert!(
            next.committed_is_quiescent(),
            "cursor reaches region end exactly after the rendered prefix and changed-rate suffix"
        );
        assert_eq!(next.active_occurrence_ids(&mut []), Ok(0));
    }
}

#[test]
fn releasing_gated_tuning_keeps_gate_age_velocity_and_new_onsets_start_at_zero() {
    let pcm = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let mut settings = Settings::new(Region { start: 0, end: 8 });
    settings.mode = Mode::Classic {
        loop_region: Some(settings.region),
    };
    settings.envelope.release_seconds = 4.0 / 8_000.0;
    let original = prepare_retarget_settings(views[0], settings, 4, 259, &ratio_tuning(1.0));
    let mut old = pair(&original);
    let event = NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: 7,
        pitch: 60,
        velocity: 64,
    };
    process(&mut old, &[event], &mut [[0.0; 2]; 3], &resources);
    process(&mut old, &[off(0, 7)], &mut [[0.0; 2]; 2], &resources);
    let target = prepare_retarget_settings(views[0], settings, 4, 259, &ratio_tuning(2.0));
    let mut next = pair(&target);
    next.retarget_from(&old, target_proof(&target).as_ref())
        .unwrap();
    let release = target.max_release_tail_frames();
    assert!(release >= 4);
    // Cursor5 and gate3 survive retuning at age5; only future steps double.
    let mut tail = vec![[0.0; 2]; release as usize];
    process(&mut next, &[], &mut tail, &resources);
    let expected: Vec<_> = (5..5 + release)
        .map(|age| {
            let cursor = 5 + 2 * (age - 5);
            let level = release_level(age - 3, release) * (64.0 / 127.0);
            [source(&target, 60, &pcm, cursor as f64) * level; 2]
        })
        .collect();
    assert_frames_near(&tail, &expected);
    assert!(next.committed_is_quiescent());
    let mut onset = [[0.0; 2]; 4];
    process(&mut next, &[on(0, 8, 60)], &mut onset, &resources);
    let expected = [0.0, 2.0, 4.0, 6.0].map(|position| [source(&target, 60, &pcm, position); 2]);
    assert_frames_near(&onset, &expected);
}

#[test]
fn trigger_tuning_and_output_rate_changes_refuse_without_mutating_donor_pcm() {
    let pcm = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let mut settings = Settings::new(Region { start: 0, end: 8 });
    settings.mode = Mode::OneShot {
        gate: GateMode::Trigger,
    };
    let tuning = ratio_tuning(1.0);
    let original = prepare_retarget_settings(views[0], settings, 4, 259, &tuning);
    let mut old = pair(&original);
    process(&mut old, &[on(0, 7, 60)], &mut [[0.0; 2]; 3], &resources);
    let mut frequencies = *tuning.frequencies();
    frequencies[60] *= 2.0;
    let tuned = hex_lattice::TuningTable::new(frequencies).unwrap();
    let trigger = prepare_retarget_settings(views[0], settings, 4, 259, &tuned);
    assert_eq!(
        trigger.max_release_tail_frames(),
        original.max_release_tail_frames()
    );
    let mut next = pair(&trigger);
    assert_eq!(
        next.retarget_from(&old, target_proof(&trigger).as_ref()),
        Err(Error::IncompatibleHistory)
    );
    assert!(next.committed_is_quiescent());
    let mut donor = [[0.0; 2]; 3];
    process(&mut old, &[], &mut donor, &resources);
    assert_eq!(donor, [[4.0; 2], [5.0; 2], [6.0; 2]]);

    settings.mode = Mode::Classic {
        loop_region: Some(settings.region),
    };
    let gated = prepare_retarget_settings(views[0], settings, 4, 259, &tuning);
    let mut old = pair(&gated);
    process(&mut old, &[on(0, 7, 60)], &mut [[0.0; 2]; 3], &resources);
    let changed_rate = PreparedSamplerPlan::new(
        SampleShape::new(8, 8_000, SampleChannels::Mono).unwrap(),
        16_000,
        settings,
    )
    .unwrap()
    .bind_source_on_control(views[0])
    .unwrap()
    .prepare_runtime_on_control(4, 259, &ratio_tuning(2.0))
    .unwrap();
    let mut next = pair(&changed_rate);
    assert_eq!(
        next.retarget_from(&old, target_proof(&changed_rate).as_ref()),
        Err(Error::IncompatibleHistory),
        "equal effective step still cannot change output clock"
    );
    let mut donor = [[0.0; 2]; 2];
    process(&mut old, &[], &mut donor, &resources);
    assert_eq!(donor, [[4.0; 2], [5.0; 2]]);
}

#[test]
fn looping_release_deadline_overflow_refuses_before_changing_cursor_or_gate() {
    let pcm = [1.0, 2.0, 3.0, 4.0];
    let views = [view(&pcm)];
    let mut settings = Settings::new(Region { start: 0, end: 4 });
    settings.mode = Mode::Classic {
        loop_region: Some(settings.region),
    };
    settings.envelope.release_seconds = 4.0 / 8_000.0;
    let prepared = prepare_retarget_settings(views[0], settings, 4, 259, &ratio_tuning(1.0));
    // Seed the valid finite cursor/age state directly: rendering this many
    // output frames is impractical, while the public preflight must stay bounded.
    let age = u64::MAX - 2;
    let position = u128::from(age) * u128::from(prepared.note_coefficients(60).unwrap().step);
    let mut runtime = SamplerRuntime {
        last_region: None,
        last_targets: prepared.base_targets(),
        prepared,
        active: [None; MAX_SAMPLER_RUNTIME_VOICES],
        fading: [None; MAX_SAMPLER_RUNTIME_VOICES],
        midi: MidiState::default(),
        last_pitch: None,
        global_lfo_phase: 0.0,
    };
    runtime.active[0] = Some(ActiveVoice {
        carried_end: None,
        modulation_clock: Default::default(),
        occurrence: 7,
        pitch: 60,
        gain: 1.0,
        age,
        position,
        gate: None,
        released_level: None,
        pitch_offset_cents: 0,
        timbre: 0,
        pressure: 0,
        pedal_held: false,
        loop_released: false,
        dsp: v4::VoiceDspState::default(),
    });
    assert_eq!(
        runtime.preflight_events(&[off(0, 7)], 1, &BorrowedDeviceResources(&views)),
        Err(Error::InvalidEventBatch)
    );
    let voice = runtime.active[0].unwrap();
    assert_eq!(
        (voice.age, voice.position, voice.gate),
        (age, position, None)
    );
}

mod release_floor;
mod steal;

// The frame-major schedule is an independent behavioral oracle for the
// optimized span schedule. It retains the same primitive voice/event laws.
fn frame_major_oracle(
    runtime: &mut SamplerRuntime,
    events: &[NativeInstrumentEvent],
    frames: &mut [StereoFrame],
    gains: &[NativeInstrumentOccurrenceGain],
    resources: &dyn DeviceResources,
) {
    let view = (0..resources.len())
        .filter_map(|index| resources.get(index))
        .find(|view| runtime.prepared.source.matches(*view))
        .unwrap();
    let mut active = runtime.active;
    let mut fading = runtime.fading;
    let mut midi = runtime.midi;
    let mut last_pitch = runtime.last_pitch;
    let fade = runtime.prepared.steal_fade_frames() as f64;
    let mut next = 0;
    for (offset, frame) in frames.iter_mut().enumerate() {
        let gain_at = |id| {
            gains
                .binary_search_by_key(&id, |gain| gain.occurrence_id())
                .ok()
                .map_or(1.0, |index| gains[index].value_at_offset(offset as u64))
        };
        while events
            .get(next)
            .is_some_and(|event| event.frame_offset() == offset)
        {
            runtime
                .event(
                    &mut active,
                    &mut fading,
                    &mut midi,
                    &mut last_pitch,
                    runtime.global_lfo_phase,
                    events[next],
                    &gain_at,
                )
                .unwrap();
            next += 1;
        }
        for voice in active.iter().flatten() {
            runtime.mix(
                frame,
                view.pcm,
                voice,
                gain_at(voice.occurrence)
                    * midi.gain_multiplier(voice.timbre, voice.pressure, false),
            );
        }
        for item in fading.iter().flatten() {
            let declick = 1.0 - item.voice.age.saturating_sub(item.start) as f64 / fade;
            runtime.mix(
                frame,
                view.pcm,
                &item.voice,
                item.gain
                    * declick
                    * midi.gain_multiplier(item.voice.timbre, item.voice.pressure, false),
            );
        }
        runtime.advance(&mut active, &mut fading, &midi, 1).unwrap();
    }
    runtime.active = active;
    runtime.fading = fading;
    runtime.midi = midi;
    runtime.last_pitch = last_pitch;
}

fn voice_signature(voice: ActiveVoice) -> (u64, u8, u64, u64, u128, Option<u64>) {
    (
        voice.occurrence,
        voice.pitch,
        voice.gain.to_bits(),
        voice.age,
        voice.position,
        voice.gate,
    )
}

#[test]
fn event_spans_match_frame_major_pcm_and_voice_state() {
    let pcm: Vec<_> = (0..24).map(|i| (i as f32 - 11.0) / 13.0).collect();
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    for (looping, pitch) in [(false, 60), (false, 72), (true, 48), (true, 60), (true, 72)] {
        let mode = if looping {
            Mode::Classic {
                loop_region: Some(Region { start: 2, end: 20 }),
            }
        } else {
            Mode::OneShot {
                gate: GateMode::Trigger,
            }
        };
        let prepared = prepare(views[0], mode, 2);
        let mut actual = SamplerRuntime {
            last_region: None,
            last_targets: prepared.base_targets(),
            prepared: prepared.clone(),
            active: [None; MAX_SAMPLER_RUNTIME_VOICES],
            fading: [None; MAX_SAMPLER_RUNTIME_VOICES],
            midi: MidiState::default(),
            last_pitch: None,
            global_lfo_phase: 0.0,
        };
        let mut expected = SamplerRuntime {
            last_region: None,
            last_targets: prepared.base_targets(),
            prepared,
            active: [None; MAX_SAMPLER_RUNTIME_VOICES],
            fading: [None; MAX_SAMPLER_RUNTIME_VOICES],
            midi: MidiState::default(),
            last_pitch: None,
            global_lfo_phase: 0.0,
        };
        let batches: Vec<Vec<NativeInstrumentEvent>> = if looping {
            vec![
                vec![on(0, 1, pitch), on(1, 2, pitch), off(4, 1), on(5, 3, pitch)],
                vec![off(0, 2), on(0, 4, pitch), off(7, 3)],
                vec![],
            ]
        } else {
            vec![
                vec![on(0, 1, pitch), on(2, 2, pitch)],
                vec![on(20, 3, pitch)],
                vec![],
            ]
        };
        for (batch_index, events) in batches.iter().enumerate() {
            let length = [16, 24, 17][batch_index];
            let mut ids: Vec<_> = actual
                .active
                .iter()
                .flatten()
                .map(|v| v.occurrence)
                .collect();
            ids.extend(events.iter().filter_map(|event| match event {
                NativeInstrumentEvent::NoteOn { occurrence_id, .. } => Some(*occurrence_id),
                _ => None,
            }));
            ids.sort_unstable();
            ids.dedup();
            let gains: Vec<_> = ids
                .into_iter()
                .filter(|id| id % 2 != 0)
                .map(|id| {
                    NativeInstrumentOccurrenceGain::new(id, 0.17, 0.83, length as u64, 0).unwrap()
                })
                .collect();
            actual.preflight_events(events, length, &resources).unwrap();
            actual.preflight_occurrence_gains(events, &gains).unwrap();
            let mut out = vec![[-0.0, 0.125]; length];
            let mut oracle = out.clone();
            actual.process_with_gains::<false>(events, &mut out, &gains, &resources, None, 0, None);
            frame_major_oracle(&mut expected, events, &mut oracle, &gains, &resources);
            assert_eq!(
                out.iter().map(|f| f.map(f32::to_bits)).collect::<Vec<_>>(),
                oracle
                    .iter()
                    .map(|f| f.map(f32::to_bits))
                    .collect::<Vec<_>>(),
                "looping={looping} pitch={pitch} batch={batch_index}"
            );
            assert_eq!(
                actual.active.map(|v| v.map(voice_signature)),
                expected.active.map(|v| v.map(voice_signature))
            );
            assert_eq!(
                actual.fading.map(|v| v.map(|v| (
                    voice_signature(v.voice),
                    v.start,
                    v.gain.to_bits()
                ))),
                expected.fading.map(|v| v.map(|v| (
                    voice_signature(v.voice),
                    v.start,
                    v.gain.to_bits()
                )))
            );
        }
    }
}

#[test]
fn sampler_wires_pitch_bend_cc_expression_sustain_and_mpe() {
    let pcm: Vec<f32> = (0..128)
        .map(|i| (i as f32 * 0.25).sin() * 0.5 + 0.25)
        .collect();
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let prepared = prepare(views[0], Mode::Classic { loop_region: None }, 4);

    // 1. Baseline vs Channel PitchBend (+8191 => +200 cents) and MPE NotePitchBend (+1200 cents).
    let mut base = pair(&prepared);
    let mut base_out = [[0.0; 2]; 32];
    process(&mut base, &[on(0, 1, 60)], &mut base_out, &resources);

    let mut bent = pair(&prepared);
    let mut bent_out = [[0.0; 2]; 32];
    process(
        &mut bent,
        &[
            NativeInstrumentEvent::PitchBend {
                frame_offset: 0,
                value: 8191,
            },
            on(0, 1, 60),
        ],
        &mut bent_out,
        &resources,
    );
    assert_ne!(
        base_out, bent_out,
        "channel pitch bend must alter playback pitch"
    );

    let mut mpe = pair(&prepared);
    let mut mpe_out = [[0.0; 2]; 32];
    process(
        &mut mpe,
        &[
            on(0, 1, 60),
            NativeInstrumentEvent::NotePitchBend {
                frame_offset: 0,
                occurrence_id: std::num::NonZeroU64::new(1).unwrap(),
                cents: 1200,
            },
        ],
        &mut mpe_out,
        &resources,
    );
    assert_ne!(
        base_out, mpe_out,
        "MPE note pitch bend must alter voice step"
    );

    // 2. CC11 Expression and CC7 Volume scale output amplitude; NoteTimbre & ChannelPressure lift it.
    let mut quiet = pair(&prepared);
    let mut quiet_out = [[0.0; 2]; 16];
    process(
        &mut quiet,
        &[
            NativeInstrumentEvent::ControlChange {
                frame_offset: 0,
                cc: 11,
                value: 64,
            },
            on(0, 1, 60),
        ],
        &mut quiet_out,
        &resources,
    );
    for (b, q) in base_out[..16].iter().zip(quiet_out.iter()) {
        let expected = b[0] * (64.0 / 127.0);
        assert!((q[0] - expected).abs() < 1e-5);
    }

    let mut timbre = pair(&prepared);
    let mut timbre_out = [[0.0; 2]; 16];
    process(
        &mut timbre,
        &[
            on(0, 1, 60),
            NativeInstrumentEvent::NoteTimbre {
                frame_offset: 0,
                occurrence_id: std::num::NonZeroU64::new(1).unwrap(),
                value: 127,
            },
            NativeInstrumentEvent::Expression {
                frame_offset: 0,
                expression: hex_lattice::NativeInstrumentExpression::ChannelPressure(127),
            },
        ],
        &mut timbre_out,
        &resources,
    );
    assert!(
        timbre_out[4][0].abs() > base_out[4][0].abs() * 1.4,
        "NoteTimbre and ChannelPressure expression must visibly affect output"
    );

    // 3. CC64 sustain pedal defers NoteOff until pedal release.
    let mut sustained = pair(&prepared);
    let mut sus_out = [[0.0; 2]; 16];
    process(
        &mut sustained,
        &[
            NativeInstrumentEvent::ControlChange {
                frame_offset: 0,
                cc: 64,
                value: 127,
            },
            on(0, 1, 60),
            off(2, 1),
        ],
        &mut sus_out,
        &resources,
    );
    // Voice remains at full sustained level after NoteOff while pedal is down.
    assert!((sus_out[12][0] - base_out[12][0]).abs() < 1e-6);
    // Releasing pedal releases the held voice so it fades below the still-held baseline.
    let mut rel_out = [[0.0; 2]; 16];
    process(
        &mut sustained,
        &[NativeInstrumentEvent::ControlChange {
            frame_offset: 0,
            cc: 64,
            value: 0,
        }],
        &mut rel_out,
        &resources,
    );
    let rel_energy: f32 = rel_out.iter().map(|f| f[0].abs()).sum();
    let base_energy: f32 = base_out[16..32].iter().map(|f| f[0].abs()).sum();
    assert!(rel_energy < base_energy);
}

#[test]
fn modulated_transpose_down_release_bound_fading_cursor_and_partial_region_targets() {
    struct ConstParam {
        ids: [ParameterId; 1],
        value: f32,
    }
    impl NativeParameterAutomation for ConstParam {
        fn parameter_ids(&self) -> &[ParameterId] {
            &self.ids
        }
        fn value_at(&self, id: ParameterId, _: usize) -> Option<ParameterValue> {
            (id == self.ids[0]).then_some(ParameterValue::Float(self.value))
        }
        fn has_sample_rate_modulation(&self, id: ParameterId) -> bool {
            id == self.ids[0]
        }
    }

    // 1. copy_targets / base_targets normalizes partial region against expected_frames,
    //    not base_region.end (e.g., 2..6 of 8 => 0.25 and 0.75).
    let pcm = [0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8];
    let views = [view(&pcm)];
    let mut partial = Settings::new(Region { start: 2, end: 6 });
    partial.mode = Mode::Classic { loop_region: None };
    let prepared_partial = prepare_retarget_settings(views[0], partial, 2, 259, &ratio_tuning(1.0))
        .with_sample_rate_gain();
    let rt_partial = pair(&prepared_partial);
    let ids = super::super::catalog::DESCRIPTORS.map(|d| d.id);
    let mut targets = [None; PARAMETER_COUNT];
    rt_partial
        .copy_committed_parameter_targets(&ids, &mut targets)
        .unwrap();
    assert_eq!(targets[4], Some(ParameterValue::Float(0.25)));
    assert_eq!(targets[5], Some(ParameterValue::Float(0.75)));

    // 2. Modulated transpose-down at full polyphony (voices = 1):
    //    Note 1 would end at frame 8 unmodulated, but -12 st halves speed so
    //    it is still held at frame 10 when Note 2 arrives. Dynamic preflight
    //    refuses atomically with EventCapacityExceeded instead of dropping mid-block,
    //    and direct modulated processing never abandons NoteOffs or `self.active`.
    let one_shot_views = [view(&pcm)];
    let one_shot_res = BorrowedDeviceResources(&one_shot_views);
    let mut mono_settings = Settings::new(Region { start: 0, end: 8 });
    mono_settings.mode = Mode::OneShot {
        gate: GateMode::Gate,
    };
    let mono_prepared =
        prepare_retarget_settings(one_shot_views[0], mono_settings, 1, 259, &ratio_tuning(1.0))
            .with_sample_rate_gain();
    let mut mono_pair = pair(&mono_prepared);
    let transpose_down = ConstParam {
        ids: [TRANSPOSE],
        value: -12.0,
    };
    let events = [on(0, 1, 60), on(10, 2, 60), off(12, 1)];
    let mut out = [[0.0; 2]; 16];
    mono_pair.begin_block();
    assert_eq!(
        mono_pair.process_block_with_clock_and_automation(
            &events,
            &mut out,
            None,
            &[],
            &transpose_down,
            &one_shot_res,
        ),
        Err(Error::EventCapacityExceeded)
    );
    mono_pair.rollback_block();
    assert!(mono_pair.committed_is_quiescent());

    // Direct modulated call (defensive non-preflighted path): drops only the
    // overflowing NoteOn(2), still applies NoteOff(1) at frame 12, renders
    // frames 10..14 (before source exhaustion at frame 16), and commits `self.active`.
    let mut direct = SamplerRuntime {
        prepared: mono_prepared.clone(),
        active: [None; MAX_SAMPLER_RUNTIME_VOICES],
        fading: [None; MAX_SAMPLER_RUNTIME_VOICES],
        midi: MidiState::default(),
        last_region: None,
        last_targets: mono_prepared.base_targets(),
        last_pitch: None,
        global_lfo_phase: 0.0,
    };
    let mut direct_out = [[0.0; 2]; 14];
    direct.process_with_gains::<true>(
        &events,
        &mut direct_out,
        &[],
        &one_shot_res,
        Some(&transpose_down),
        1 << 2,
        None,
    );
    assert!(direct_out[10..14].iter().any(|f| f[0] > 0.0));
    assert_eq!(
        direct.active[0].and_then(|v| v.gate),
        Some(12),
        "NoteOff after overflowing NoteOn must still be applied and committed"
    );

    // 3. Modulated RELEASE is included in dynamic_cursor and bounded by
    //    `max_release_tail_frames()`.
    let long_pcm = vec![0.5_f32; 400];
    let long_views = [view(&long_pcm)];
    let long_res = BorrowedDeviceResources(&long_views);
    let mut rel_settings = Settings::new(Region {
        start: 0,
        end: long_pcm.len(),
    });
    rel_settings.mode = Mode::Classic {
        loop_region: Some(Region {
            start: 0,
            end: long_pcm.len(),
        }),
    };
    rel_settings.envelope = Envelope {
        attack_seconds: 0.0,
        decay_seconds: 0.0,
        sustain: 1.0,
        release_seconds: 0.01, // 80 frames at 8 kHz
    };
    let rel_prepared =
        prepare_retarget_settings(long_views[0], rel_settings, 2, 259, &ratio_tuning(1.0))
            .with_sample_rate_gain();
    let max_tail = rel_prepared.max_release_tail_frames() as usize;
    assert_eq!(max_tail, 80);
    // Modulate RELEASE to 10.0s (far above 0.01s authored tail): voice must
    // still retire within `max_release_tail_frames()`.
    let long_rel = ConstParam {
        ids: [RELEASE],
        value: 10.0,
    };
    let mut rel_pair = pair(&rel_prepared);
    let mut buf = vec![[0.0; 2]; max_tail + 16];
    rel_pair.begin_block();
    rel_pair
        .process_block_with_clock_and_automation(
            &[on(0, 1, 60), off(4, 1)],
            &mut buf,
            None,
            &[],
            &long_rel,
            &long_res,
        )
        .unwrap();
    rel_pair.commit_block();
    assert!(
        rel_pair.committed_is_quiescent(),
        "modulated RELEASE must be bounded by max_release_tail_frames()"
    );
    // Modulate RELEASE shorter (0.002s = 16 frames at 8 kHz): retires early!
    let short_rel = ConstParam {
        ids: [RELEASE],
        value: 0.002,
    };
    let mut short_pair = pair(&rel_prepared);
    let mut short_buf = [[0.0; 2]; 24];
    short_pair.begin_block();
    short_pair
        .process_block_with_clock_and_automation(
            &[on(0, 1, 60), off(4, 1)],
            &mut short_buf,
            None,
            &[],
            &short_rel,
            &long_res,
        )
        .unwrap();
    short_pair.commit_block();
    assert!(
        short_pair.committed_is_quiescent(),
        "shortened modulated RELEASE must retire voice in dynamic_cursor"
    );

    // 4. Steal-fading cursor continuity under modulated TRANSPOSE across
    //    block boundaries (whole-block vs partitioned blocks must be bit-exact).
    let mut fade_settings = Settings::new(Region {
        start: 0,
        end: long_pcm.len(),
    });
    fade_settings.mode = Mode::Classic {
        loop_region: Some(Region {
            start: 0,
            end: long_pcm.len(),
        }),
    };
    fade_settings.envelope.release_seconds = 0.05;
    let fade_prepared =
        prepare_retarget_settings(long_views[0], fade_settings, 1, 259, &ratio_tuning(1.0))
            .with_sample_rate_gain();
    // Use 48 kHz so steal_fade_frames() == 48 (spans multiple blocks!).
    let pcm_48k: Vec<f32> = (0..512).map(|i| (i as f32 / 512.0).sin()).collect();
    let view_48k = DeviceResourceView {
        slot: DeviceAssetSlot::new(1).unwrap(),
        identity: DeviceResourceIdentity {
            asset: DeviceAssetKey::new(2).unwrap(),
            content: [4; 32],
            derivation_version: 1,
            derivation: [5; 32],
        },
        sample_rate: 48_000,
        pcm: DeviceResourcePcm::Mono(&pcm_48k),
    };
    let views_48k = [view_48k];
    let res_48k = BorrowedDeviceResources(&views_48k);
    let mut s48 = Settings::new(Region {
        start: 0,
        end: pcm_48k.len(),
    });
    s48.mode = Mode::Classic {
        loop_region: Some(Region {
            start: 0,
            end: pcm_48k.len(),
        }),
    };
    s48.envelope.release_seconds = 0.05;
    let p48 = PreparedSamplerPlan::new(
        SampleShape::new(pcm_48k.len(), 48_000, SampleChannels::Mono).unwrap(),
        48_000,
        s48,
    )
    .unwrap()
    .bind_source_on_control(view_48k)
    .unwrap()
    .prepare_runtime_on_control(1, 259, &ratio_tuning(1.0))
    .unwrap()
    .with_sample_rate_gain();
    let _ = fade_prepared;
    let bend = ConstParam {
        ids: [TRANSPOSE],
        value: -7.0,
    };
    let fade_events = [on(0, 1, 60), off(4, 1), on(8, 2, 64)];
    let render_fading = |splits: &[usize]| -> Vec<StereoFrame> {
        let mut rt = pair(&p48);
        let total = 80;
        let mut out = vec![[0.0; 2]; total];
        let mut pos = 0;
        let mut idx = 0;
        while pos < total {
            let len = splits[idx % splits.len()].min(total - pos);
            let evs: Vec<_> = fade_events
                .iter()
                .filter(|e| e.frame_offset() >= pos && e.frame_offset() < pos + len)
                .map(|e| match *e {
                    NativeInstrumentEvent::NoteOn {
                        frame_offset,
                        occurrence_id,
                        pitch,
                        velocity,
                    } => NativeInstrumentEvent::NoteOn {
                        frame_offset: frame_offset - pos,
                        occurrence_id,
                        pitch,
                        velocity,
                    },
                    NativeInstrumentEvent::NoteOff {
                        frame_offset,
                        occurrence_id,
                    } => NativeInstrumentEvent::NoteOff {
                        frame_offset: frame_offset - pos,
                        occurrence_id,
                    },
                    other => other,
                })
                .collect();
            rt.begin_block();
            rt.process_block_with_clock_and_automation(
                &evs,
                &mut out[pos..pos + len],
                None,
                &[],
                &bend,
                &res_48k,
            )
            .unwrap();
            rt.commit_block();
            pos += len;
            idx += 1;
        }
        out
    };
    let whole_fade = render_fading(&[80]);
    let split_fade = render_fading(&[13, 19, 11, 23]);
    assert_eq!(
        whole_fade, split_fade,
        "steal-fading voices must preserve modulated cursor continuity across block boundaries"
    );
}

#[test]
fn compact_prepared_sampler_runtime_stays_small_inline_and_matches_per_note_plan_bit_for_bit() {
    assert!(
        std::mem::size_of::<PreparedSamplerRuntime>() <= 6144,
        "PreparedSamplerRuntime inline size regressed to {} bytes",
        std::mem::size_of::<PreparedSamplerRuntime>()
    );
    let pcm = [0.25_f32; 64];
    let mut resource_view = view(&pcm);
    resource_view.sample_rate = 44_100;
    let shape =
        SampleShape::new(pcm.len(), resource_view.sample_rate, SampleChannels::Mono).unwrap();
    let mut freqs = *hex_lattice::TuningTable::neutral().frequencies();
    for (i, f) in freqs.iter_mut().enumerate() {
        *f *= 1.0 + (i as f64) * 0.0005;
    }
    let tuning = hex_lattice::TuningTable::new(freqs).unwrap();
    let slices = [0usize, 12, 27, 45];
    let cases = [
        (
            Mode::Classic {
                loop_region: Some(Region { start: 16, end: 48 }),
            },
            true,
            1.5,
        ),
        (
            Mode::OneShot {
                gate: GateMode::Trigger,
            },
            false,
            0.0,
        ),
        (
            Mode::OneShot {
                gate: GateMode::Gate,
            },
            true,
            0.0,
        ),
        (
            Mode::Slice {
                starts: &slices,
                base_note: 36,
                gate: GateMode::Trigger,
            },
            false,
            0.0,
        ),
    ];
    for (mode, reverse, loop_crossfade_ms) in cases {
        let settings = Settings {
            region: Region { start: 0, end: 64 },
            mode,
            reverse,
            root_note: 60,
            transpose_semitones: 3.0,
            detune_cents: -17.5,
            gain: 0.75,
            pan: -0.25,
            velocity_amount: 0.6,
            envelope: Envelope {
                attack_seconds: 0.005,
                decay_seconds: 0.02,
                sustain: 0.7,
                release_seconds: 0.05,
            },
            loop_crossfade_ms,
            v4: v4::SamplerV4Config::default(),
        };
        let plan = PreparedSamplerPlan::new(shape, 48_000, settings).unwrap();
        let prepared = plan
            .bind_source_on_control(resource_view)
            .unwrap()
            .prepare_runtime_on_control(8, 259, &tuning)
            .unwrap();
        for pitch in 0..=127_u8 {
            let expected = plan
                .prepare_tuned_voice_coefficients(pitch, 127, &tuning)
                .unwrap();
            let actual = prepared.note_coefficients(pitch);
            assert_eq!(actual.is_some(), expected.is_some(), "pitch {pitch}");
            if let (Some(a), Some(e)) = (actual, expected) {
                assert_eq!(a.expected_frames, e.expected_frames);
                assert_eq!(a.channels, e.channels);
                assert_eq!(a.region, e.region);
                assert_eq!(a.loop_offsets, e.loop_offsets);
                assert_eq!(a.loop_crossfade, e.loop_crossfade);
                assert_eq!(a.reverse, e.reverse);
                assert_eq!(a.step, e.step);
                assert_eq!(a.kernel, e.kernel);
                assert_eq!(a.channel_gain[0].to_bits(), e.channel_gain[0].to_bits());
                assert_eq!(a.channel_gain[1].to_bits(), e.channel_gain[1].to_bits());
                assert_eq!(a.gate, e.gate);
                assert_eq!(a.envelope, e.envelope);
            }
        }
    }
}

#[test]
fn reverse_classic_loop_modulation_mirrors_loop_offsets_in_reversed_coordinates() {
    use super::super::catalog::{LOOP_LENGTH, LOOP_START};

    struct LoopParams {
        ids: [ParameterId; 2],
        start: f32,
        length: f32,
    }
    impl NativeParameterAutomation for LoopParams {
        fn parameter_ids(&self) -> &[ParameterId] {
            &self.ids
        }
        fn value_at(&self, id: ParameterId, _offset: usize) -> Option<ParameterValue> {
            if id == LOOP_START {
                Some(ParameterValue::Float(self.start))
            } else if id == LOOP_LENGTH {
                Some(ParameterValue::Float(self.length))
            } else {
                None
            }
        }
    }

    // Distinct ramp values so any mirrored-vs-unmirrored loop frame mismatch is unmistakable.
    let pcm: Vec<f32> = (0..100).map(|i| (i as f32 + 1.0) / 100.0).collect();
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let mut settings = Settings::new(Region { start: 0, end: 100 });
    settings.reverse = true;
    settings.mode = Mode::Classic {
        loop_region: Some(Region { start: 10, end: 50 }),
    };
    settings.envelope = Envelope {
        attack_seconds: 0.0,
        decay_seconds: 0.0,
        sustain: 1.0,
        release_seconds: 0.0,
    };

    // Modulate loop_start=0.20, loop_length=0.20 -> forward loop [20, 40) within [0, 100).
    // Compare against a statically prepared reverse sampler with the exact same forward loop [20, 40).
    let mut expected_settings = settings;
    expected_settings.mode = Mode::Classic {
        loop_region: Some(Region { start: 20, end: 40 }),
    };

    let prepared_mod = prepare_retarget_settings(views[0], settings, 4, 259, &ratio_tuning(1.0))
        .with_sample_rate_gain();
    let prepared_static =
        prepare_retarget_settings(views[0], expected_settings, 4, 259, &ratio_tuning(1.0))
            .with_sample_rate_gain();

    let mut mod_pair = pair(&prepared_mod);
    let mut static_pair = pair(&prepared_static);
    let loop_auto = LoopParams {
        ids: [LOOP_START, LOOP_LENGTH],
        start: 0.20,
        length: 0.20,
    };
    let events = [on(0, 1, 60)];
    let mut mod_out = [[0.0_f32; 2]; 128];
    let mut static_out = [[0.0_f32; 2]; 128];

    mod_pair.begin_block();
    mod_pair
        .process_block_with_clock_and_automation(
            &events,
            &mut mod_out,
            None,
            &[],
            &loop_auto,
            &resources,
        )
        .unwrap();
    mod_pair.commit_block();

    process(&mut static_pair, &events, &mut static_out, &resources);
    assert_eq!(
        mod_pair.committed_sample_playhead(),
        static_pair.committed_sample_playhead()
    );
    assert_eq!(mod_pair.committed_sample_playhead().unwrap().frame, 31);
    assert_eq!(
        mod_out, static_out,
        "modulated reverse loop must mirror into the same reversed offsets as static reverse loop"
    );

    // Also verify partial modulation (LOOP_START only, inheriting existing forward loop length 40):
    // base forward [10, 50) has len 40; setting LOOP_START=0.20 yields forward [20, 60).
    struct LoopStartOnly(f32);
    impl NativeParameterAutomation for LoopStartOnly {
        fn parameter_ids(&self) -> &[ParameterId] {
            &[LOOP_START]
        }
        fn value_at(&self, id: ParameterId, _offset: usize) -> Option<ParameterValue> {
            (id == LOOP_START).then_some(ParameterValue::Float(self.0))
        }
    }
    let mut expected_partial = settings;
    expected_partial.mode = Mode::Classic {
        loop_region: Some(Region { start: 20, end: 60 }),
    };
    let prepared_partial_static =
        prepare_retarget_settings(views[0], expected_partial, 4, 259, &ratio_tuning(1.0))
            .with_sample_rate_gain();
    let mut partial_mod_pair = pair(&prepared_mod);
    let mut partial_static_pair = pair(&prepared_partial_static);
    let mut partial_mod_out = [[0.0_f32; 2]; 128];
    let mut partial_static_out = [[0.0_f32; 2]; 128];

    partial_mod_pair.begin_block();
    partial_mod_pair
        .process_block_with_clock_and_automation(
            &events,
            &mut partial_mod_out,
            None,
            &[],
            &LoopStartOnly(0.20),
            &resources,
        )
        .unwrap();
    partial_mod_pair.commit_block();

    process(
        &mut partial_static_pair,
        &events,
        &mut partial_static_out,
        &resources,
    );
    assert_eq!(
        partial_mod_out, partial_static_out,
        "partial LOOP_START modulation in reverse mode must preserve forward loop length before mirroring"
    );
}

#[test]
fn trigger_mode_voice_retires_within_max_release_tail_under_downward_pitch_bend_and_transpose() {
    use super::super::catalog::TRANSPOSE;

    struct ConstTranspose(AtomicU64);
    impl NativeParameterAutomation for ConstTranspose {
        fn parameter_ids(&self) -> &[ParameterId] {
            &[TRANSPOSE]
        }
        fn value_at(&self, id: ParameterId, _offset: usize) -> Option<ParameterValue> {
            self.0.fetch_add(1, Ordering::Relaxed);
            (id == TRANSPOSE).then_some(ParameterValue::Float(-12.0))
        }
        // The host still validates every frame through the bulk interface.
        fn values_at(
            &self,
            _: usize,
            output: &mut [Option<ParameterValue>],
        ) -> Result<(), DeviceContractError> {
            output[0] = Some(ParameterValue::Float(-12.0));
            Ok(())
        }
        fn constant_block_values(
            &self,
            _: usize,
            output: &mut [Option<ParameterValue>],
        ) -> Result<bool, DeviceContractError> {
            self.values_at(0, output)?;
            Ok(true)
        }
    }

    let pcm = [0.5_f32; 16];
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let mut settings = Settings::new(Region { start: 0, end: 16 });
    settings.mode = Mode::OneShot {
        gate: GateMode::Trigger,
    };
    let prepared = prepare_retarget_settings(views[0], settings, 4, 259, &ratio_tuning(1.0))
        .with_sample_rate_gain();
    let tail = prepared.max_release_tail_frames() as usize;
    assert_eq!(tail, 512);

    // 1. Unmodulated path with extreme downward MPE NotePitchBend (-9600 cents -> 1/256x speed,
    //    which would need 4096 frames > tail=512). After NoteOff at frame 0, voice must retire
    //    within `max_release_tail_frames()`.
    let mut bend_pair = pair(&prepared);
    let bend_events = [
        on(0, 1, 60),
        NativeInstrumentEvent::NotePitchBend {
            frame_offset: 0,
            occurrence_id: std::num::NonZeroU64::new(1).unwrap(),
            cents: -9600,
        },
        off(0, 1),
    ];
    let mut out = vec![[0.0_f32; 2]; tail];
    process(&mut bend_pair, &bend_events, &mut out, &resources);
    assert!(
        bend_pair.committed_is_quiescent(),
        "Trigger voice under downward NotePitchBend must retire within max_release_tail_frames ({tail})"
    );

    // 2. Modulated path with downward TRANSPOSE (-12 semitones on pitch 0 -> 1/64x speed,
    //    which would need 1024 frames > tail=512).
    let mut mod_pair = pair(&prepared);
    let transpose = ConstTranspose(AtomicU64::new(0));
    let mod_events = [on(0, 1, 0), off(0, 1)];
    let mut mod_out = vec![[0.0_f32; 2]; tail];
    mod_pair.begin_block();
    mod_pair
        .process_block_with_clock_and_automation(
            &mod_events,
            &mut mod_out,
            None,
            &[],
            &transpose,
            &resources,
        )
        .unwrap();
    mod_pair.commit_block();
    assert!(
        transpose.0.load(Ordering::Relaxed) <= 3,
        "steady transpose should be read per block"
    );
    assert!(
        mod_pair.committed_is_quiescent(),
        "Trigger voice under downward TRANSPOSE modulation must retire within max_release_tail_frames ({tail})"
    );
}

#[test]
fn pitch_modulation_and_pitch_bend_select_band_limited_sinc_kernel() {
    let pcm: Vec<f32> = (0..128).map(|i| ((i as f32) * 1.1).sin() * 0.7).collect();
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let tuning = hex_lattice::TuningTable::default();

    let mut base_settings = Settings::new(Region { start: 0, end: 128 });
    base_settings.mode = Mode::Classic {
        loop_region: Some(Region { start: 0, end: 128 }),
    };
    let unity =
        prepare_retarget_settings(views[0], base_settings, 4, 259, &tuning).with_sample_rate_gain();

    let mut up_settings = base_settings;
    up_settings.transpose_semitones = 24.0;
    let static_up =
        prepare_retarget_settings(views[0], up_settings, 4, 259, &tuning).with_sample_rate_gain();

    let mut expected_up = [[0.0_f32; 2]; 32];
    process(
        &mut pair(&static_up),
        &[on(0, 1, 60)],
        &mut expected_up,
        &resources,
    );

    // 1. TRANSPOSE automation (+24 st) on unity runtime must match static +24 st Kaiser-sinc output.
    struct ConstParam(ParameterId, f32);
    impl NativeParameterAutomation for ConstParam {
        fn parameter_ids(&self) -> &[ParameterId] {
            std::slice::from_ref(&self.0)
        }
        fn value_at(&self, id: ParameterId, _: usize) -> Option<ParameterValue> {
            (id == self.0).then_some(ParameterValue::Float(self.1))
        }
    }
    let mut mod_pair = pair(&unity);
    let mut mod_up = [[0.0_f32; 2]; 32];
    mod_pair.begin_block();
    mod_pair
        .process_block_with_clock_and_automation(
            &[on(0, 1, 60)],
            &mut mod_up,
            None,
            &[],
            &ConstParam(TRANSPOSE, 24.0),
            &resources,
        )
        .unwrap();
    mod_pair.commit_block();
    assert_eq!(
        mod_up, expected_up,
        "TRANSPOSE +24 st must engage Kaiser-sinc"
    );

    // 2. MPE NotePitchBend (+2400 cents) on unity runtime must also match static +24 st Kaiser-sinc.
    let mut bend_pair = pair(&unity);
    let mut bend_up = [[0.0_f32; 2]; 32];
    process(
        &mut bend_pair,
        &[
            on(0, 1, 60),
            NativeInstrumentEvent::NotePitchBend {
                frame_offset: 0,
                occurrence_id: std::num::NonZeroU64::new(1).unwrap(),
                cents: 2400,
            },
        ],
        &mut bend_up,
        &resources,
    );
    assert_eq!(
        bend_up, expected_up,
        "NotePitchBend +2400 ct must engage Kaiser-sinc"
    );

    // 3. Downward TRANSPOSE (-24 st) from static +24 st must release the anti-aliasing kernel
    //    and match unity linear output bit-for-bit.
    let mut expected_unity = [[0.0_f32; 2]; 32];
    process(
        &mut pair(&unity),
        &[on(0, 1, 60)],
        &mut expected_unity,
        &resources,
    );
    let mut down_pair = pair(&static_up);
    let mut mod_down = [[0.0_f32; 2]; 32];
    down_pair.begin_block();
    down_pair
        .process_block_with_clock_and_automation(
            &[on(0, 1, 60)],
            &mut mod_down,
            None,
            &[],
            &ConstParam(TRANSPOSE, 0.0),
            &resources,
        )
        .unwrap();
    down_pair.commit_block();
    assert_eq!(
        mod_down, expected_unity,
        "modulating TRANSPOSE back to 0 st must drop the +24 st low-pass kernel"
    );
}

#[test]
fn preflight_rejects_oversized_block_for_gain_only_automation() {
    struct ConstGain;
    impl NativeParameterAutomation for ConstGain {
        fn parameter_ids(&self) -> &[ParameterId] {
            std::slice::from_ref(&GAIN)
        }
        fn value_at(&self, id: ParameterId, _: usize) -> Option<ParameterValue> {
            (id == GAIN).then_some(ParameterValue::Float(0.5))
        }
    }
    let pcm = [1.0_f32; 16];
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let prepared = prepare_retarget_settings(
        views[0],
        Settings::new(Region { start: 0, end: 16 }),
        4,
        259,
        &hex_lattice::TuningTable::default(),
    )
    .with_sample_rate_gain();
    let runtime = prepared.create_runtime();
    let automation = runtime.parameter_automation_readonly().unwrap();
    assert_eq!(
        automation.preflight(
            &[],
            MAX_INSTRUMENT_AUTOMATION_FRAMES + 1,
            None,
            &[],
            &ConstGain,
            &resources,
        ),
        Err(Error::InvalidParameterAutomation)
    );
}

#[test]
fn slice_mode_preserves_per_note_regions_under_region_modulation() {
    struct RegionMod;
    impl NativeParameterAutomation for RegionMod {
        fn parameter_ids(&self) -> &[ParameterId] {
            const IDS: [ParameterId; 2] = [SAMPLE_START, SAMPLE_END];
            &IDS
        }
        fn value_at(&self, id: ParameterId, _: usize) -> Option<ParameterValue> {
            match id {
                SAMPLE_START => Some(ParameterValue::Float(0.0)),
                SAMPLE_END => Some(ParameterValue::Float(0.25)),
                _ => None,
            }
        }
    }
    let mut pcm = [0.0_f32; 32];
    pcm[0..16].fill(0.25);
    pcm[16..32].fill(0.75);
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let starts = [0, 16];
    let mut settings = Settings::new(Region { start: 0, end: 32 });
    settings.mode = Mode::Slice {
        starts: &starts,
        base_note: 36,
        gate: GateMode::Gate,
    };
    let prepared = prepare_retarget_settings(
        views[0],
        settings,
        4,
        259,
        &hex_lattice::TuningTable::default(),
    )
    .with_sample_rate_gain();
    let mut rt = pair(&prepared);
    let mut out = [[0.0_f32; 2]; 4];
    rt.begin_block();
    rt.process_block_with_clock_and_automation(
        &[on(0, 1, 37)],
        &mut out,
        None,
        &[],
        &RegionMod,
        &resources,
    )
    .unwrap();
    rt.commit_block();
    assert_eq!(out, [[0.75; 2]; 4], "slice 1 must keep frames 16..32");
}

#[test]
fn release_latches_ads_level_against_mid_release_sustain_automation() {
    struct SustainDrop;
    impl NativeParameterAutomation for SustainDrop {
        fn parameter_ids(&self) -> &[ParameterId] {
            std::slice::from_ref(&SUSTAIN)
        }
        fn value_at(&self, id: ParameterId, offset: usize) -> Option<ParameterValue> {
            (id == SUSTAIN).then_some(ParameterValue::Float(if offset < 4 { 1.0 } else { 0.0 }))
        }
    }
    let pcm = [1.0_f32; 32];
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let mut settings = Settings::new(Region { start: 0, end: 32 });
    settings.mode = Mode::Classic {
        loop_region: Some(Region { start: 0, end: 32 }),
    };
    settings.envelope.release_seconds = 16.0 / 8_000.0;
    let prepared = prepare_retarget_settings(
        views[0],
        settings,
        4,
        259,
        &hex_lattice::TuningTable::default(),
    )
    .with_sample_rate_gain();
    let mut rt = pair(&prepared);
    let mut out = [[0.0_f32; 2]; 12];
    rt.begin_block();
    rt.process_block_with_clock_and_automation(
        &[on(0, 1, 60), off(2, 1)],
        &mut out,
        None,
        &[],
        &SustainDrop,
        &resources,
    )
    .unwrap();
    rt.commit_block();
    // At frame 4 (release_age = 2 of 16), SUSTAIN drops to 0.0, but the voice already released
    // from held level 1.0 at frame 2 so frame 4 must remain 14/16 = 0.875 rather than jumping to 0.
    assert!((out[4][0] - 14.0 / 16.0).abs() < 1e-6, "got {:?}", out[4]);
    assert!((out[8][0] - 10.0 / 16.0).abs() < 1e-6, "got {:?}", out[8]);
}

#[test]
fn loop_crossfade_unlocks_when_loop_start_is_modulated_positive() {
    struct LoopShift;
    impl NativeParameterAutomation for LoopShift {
        fn parameter_ids(&self) -> &[ParameterId] {
            const IDS: [ParameterId; 2] = [LOOP_START, LOOP_LENGTH];
            &IDS
        }
        fn value_at(&self, id: ParameterId, _: usize) -> Option<ParameterValue> {
            match id {
                LOOP_START => Some(ParameterValue::Float(0.25)),
                LOOP_LENGTH => Some(ParameterValue::Float(0.5)),
                _ => None,
            }
        }
    }
    // Pre-roll frames 0..8 are -1.0; loop frames 8..24 are +1.0.
    let mut pcm = [1.0_f32; 32];
    pcm[0..8].fill(-1.0);
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let mut settings = Settings::new(Region { start: 0, end: 32 });
    settings.mode = Mode::Classic {
        loop_region: Some(Region { start: 0, end: 32 }),
    };
    // 4 source frames at 8 kHz = 0.5 ms; authored loop starts at 0 so static crossfade is 0,
    // but modulating LOOP_START to 0.25 (frame 8) exposes 8 frames of pre-roll.
    settings.loop_crossfade_ms = 0.5;
    let prepared = prepare_retarget_settings(
        views[0],
        settings,
        4,
        259,
        &hex_lattice::TuningTable::default(),
    )
    .with_sample_rate_gain();
    let mut rt = pair(&prepared);
    let mut out = [[0.0_f32; 2]; 25];
    rt.begin_block();
    rt.process_block_with_clock_and_automation(
        &[on(0, 1, 60)],
        &mut out,
        None,
        &[],
        &LoopShift,
        &resources,
    )
    .unwrap();
    rt.commit_block();
    // Loop spans frames 8..24; crossfade of 4 frames starts at frame 20 (weight 0 -> 0.75 at 23).
    // At frame 22 (weight 0.5), +1.0 blended with -1.0 pre-roll at frame 6 equals 0.0.
    assert!(
        out[22][0].abs() < 1e-6,
        "expected crossfaded 0.0 at seam midpoint, got {:?}",
        out[22]
    );
}

#[test]
fn sampler_per_note_mpe_pressure_modulates_targeted_voice_only() {
    use std::num::NonZeroU64;

    let pcm = [0.4_f32; 32];
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let prepared = prepare_retarget_settings(
        views[0],
        Settings::new(Region { start: 0, end: 32 }),
        4,
        259,
        &hex_lattice::TuningTable::default(),
    );
    assert!(prepared.supports_note_pressure());
    assert!(prepared.create_runtime().supports_note_pressure());

    let render = |events: &[NativeInstrumentEvent]| {
        let mut rt = pair(&prepared);
        let mut out = [[0.0_f32; 2]; 16];
        rt.begin_block();
        rt.process_block(events, &mut out, &resources).unwrap();
        rt.commit_block();
        out
    };
    let base = render(&[on(0, 1, 60)]);
    let with_pressure = render(&[
        on(0, 1, 60),
        NativeInstrumentEvent::NotePressure {
            frame_offset: 0,
            occurrence_id: NonZeroU64::new(1).unwrap(),
            value: 127,
        },
    ]);
    let other = render(&[
        on(0, 1, 60),
        NativeInstrumentEvent::NotePressure {
            frame_offset: 0,
            occurrence_id: NonZeroU64::new(7).unwrap(),
            value: 127,
        },
    ]);
    assert_eq!(base, other);
    assert!((base[4][0] - 0.4).abs() < 1e-6);
    assert!((with_pressure[4][0] - 0.5).abs() < 1e-6);
}

struct BeatClock(usize);
impl NativeInstrumentClock for BeatClock {
    fn beat_at_offset(&self, offset: usize) -> Option<u64> {
        Some(((offset as u64) << 32) / self.0 as u64)
    }
    fn tempo_micro_bpm_at_offset(&self, _: usize) -> Option<u32> {
        Some((480_000_000_000_u64 / self.0 as u64) as u32)
    }
}

#[test]
fn sync_follows_host_beats_without_changing_note_pitch() {
    let pcm: Vec<_> = (0..4000)
        .map(|i| (std::f32::consts::TAU * i as f32 / 40.).sin())
        .collect();
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let mut settings = Settings::new(Region {
        start: 0,
        end: pcm.len(),
    });
    settings.v4.sync_beats = 1.;
    let prepared = prepare_retarget_settings(
        views[0],
        settings,
        4,
        259,
        &hex_lattice::TuningTable::default(),
    );
    for duration in [4000, 8000] {
        for pitch in [60, 72] {
            let render = |block| {
                let mut rt = pair(&prepared);
                let mut out = vec![[0.; 2]; duration + 80];
                let notes = [on(0, 1, pitch)];
                for (i, chunk) in out.chunks_mut(block).enumerate() {
                    rt.begin_block();
                    rt.process_block_with_clock_and_occurrence_gains(
                        if i == 0 { &notes } else { &[] },
                        chunk,
                        Some(&BeatClock(duration)),
                        &[],
                        &resources,
                    )
                    .unwrap();
                    rt.commit_block();
                }
                out
            };
            let out = render(127);
            assert_eq!(out, render(256));
            assert!(
                out[duration - 160..duration]
                    .iter()
                    .any(|f| f[0].abs() > 0.2)
            );
            assert!(out[duration..].iter().all(|f| *f == [0.; 2]));
            let crossings = out[400..duration - 400]
                .windows(2)
                .filter(|p| p[0][0] <= 0. && p[1][0] > 0.)
                .count();
            let expected = (duration - 800) / if pitch == 60 { 40 } else { 20 };
            assert!(
                crossings.abs_diff(expected) <= 2,
                "{crossings} vs {expected}"
            );
        }
    }
}

#[test]
fn grain_position_density_and_spread_drive_audio_and_active_readout() {
    let pcm: Vec<_> = (0..800).map(|i| (i as f32 + 1.) / 800.).collect();
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let render = |position, density, spread, block| {
        let mut settings = Settings::new(Region { start: 0, end: 800 });
        settings.v4.grains = v4::Grains {
            enabled: true,
            size_ms: 10.,
            position,
            density,
            spread,
        };
        let prepared = prepare_retarget_settings(
            views[0],
            settings,
            2,
            259,
            &hex_lattice::TuningTable::default(),
        );
        let mut rt = pair(&prepared);
        let mut out = vec![[0.; 2]; 1600];
        let notes = [on(0, 1, 60)];
        for (i, chunk) in out.chunks_mut(block).enumerate() {
            process(
                &mut rt,
                if i == 0 { &notes } else { &[] },
                chunk,
                &resources,
            );
        }
        let head = rt
            .committed_sample_playhead()
            .expect("held grain sustains past the source");
        process(&mut rt, &[off(0, 1)], &mut [[0.; 2]; 512], &resources);
        assert!(rt.committed_sample_playhead().is_none());
        (out, head.frame)
    };
    let (a, frame) = render(0.5, 2, 0., 127);
    assert!((360..=440).contains(&frame), "{frame}");
    assert!(a[800..].iter().all(|pair| (0.44..0.56).contains(&pair[0])));
    assert!(render(0.25, 2, 0., 128).0[900][0] < 0.32);
    assert_ne!(a, render(0.5, 4, 0., 128).0);
    let scattered = render(0.5, 4, 0.6, 64);
    assert_ne!(a, scattered.0);
    assert_eq!(scattered, render(0.5, 4, 0.6, 129));
}

#[test]
fn grain_scrub_keeps_the_held_note_and_crossfades_into_new_reads() {
    let pcm: Vec<_> = (0..800)
        .map(|i| if i < 400 { 0.25 } else { 0.75 })
        .collect();
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let at = |position| {
        let mut settings = Settings::new(Region { start: 0, end: 800 });
        settings.v4.grains = v4::Grains {
            enabled: true,
            size_ms: 10.,
            position,
            density: 2,
            spread: 0.,
        };
        prepare_retarget_settings(
            views[0],
            settings,
            2,
            259,
            &hex_lattice::TuningTable::default(),
        )
    };
    let mut source = pair(&at(0.25));
    process(
        &mut source,
        &[on(0, 7, 60)],
        &mut [[0.; 2]; 100],
        &resources,
    );
    let target = at(0.75);
    let mut candidate = pair(&target);
    candidate
        .retarget_from(&source, target_proof(&target).as_ref())
        .unwrap();
    let mut out = [[0.; 2]; 100];
    process(&mut candidate, &[], &mut out, &resources);
    assert_eq!(out[0], [0.25; 2]);
    assert_eq!(out[99], [0.75; 2]);
    assert!(out.windows(2).all(|p| (p[0][0] - p[1][0]).abs() < 0.03));
    let head = candidate.committed_sample_playhead().unwrap();
    assert_eq!(head.age, 200);
    let mut heads = [head; 4];
    assert_eq!(candidate.committed_sample_playheads(&mut heads), (2, 1));
    assert_ne!(heads[0].frame, heads[1].frame);
}

mod voice_modulation;

#[test]
fn end_edits_continue_forward_hits_use_the_new_boundary_and_never_resurrect() {
    let pcm = std::array::from_fn::<_, 64, _>(|i| i as f32 + 1.);
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let tuning = ratio_tuning(1.);
    for mode in [
        Mode::Classic { loop_region: None },
        Mode::OneShot {
            gate: GateMode::Trigger,
        },
    ] {
        let prepare_end = |end| {
            let mut s = Settings::new(Region { start: 0, end });
            s.mode = mode;
            prepare_retarget_settings(views[0], s, 4, 259, &tuning)
        };
        let mut current = pair(&prepare_end(12));
        process(&mut current, &[on(0, 7, 60)], &mut [[0.; 2]; 4], &resources);
        for (end, offset, count) in [(52, 4, 14), (33, 18, 18), (64, 36, 3)] {
            let target = prepare_end(end);
            let mut next = pair(&target);
            next.retarget_from(&current, target_proof(&target).as_ref())
                .unwrap();
            let mut actual = vec![[0.; 2]; count];
            process(&mut next, &[], &mut actual, &resources);
            for (i, frame) in actual.iter().enumerate() {
                let pos = offset + i;
                assert_eq!(*frame, [if pos < 33 { pcm[pos] } else { 0. }; 2]);
            }
            current = next;
        }
    }
}

#[test]
fn trimming_behind_a_playing_cursor_fades_the_hit_once_and_limits_new_notes() {
    let pcm = [1.; 64];
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let tuning = ratio_tuning(1.);
    let prepare_end = |end| {
        prepare_retarget_settings(
            views[0],
            Settings::new(Region { start: 0, end }),
            4,
            259,
            &tuning,
        )
    };
    let mut previous = pair(&prepare_end(64));
    process(
        &mut previous,
        &[on(0, 7, 60)],
        &mut [[0.; 2]; 24],
        &resources,
    );
    let mut output = [[0.; 2]; 16];
    for (end, frames) in [(12, 0..3), (10, 3..16)] {
        let target = prepare_end(end);
        let mut next = pair(&target);
        next.retarget_from(&previous, target_proof(&target).as_ref())
            .unwrap();
        process(&mut next, &[], &mut output[frames], &resources);
        previous = next;
    }
    for (i, frame) in output.iter().enumerate() {
        assert_eq!(*frame, [(1. - i as f32 / 8.).max(0.); 2]);
    }
    output.fill([0.; 2]);
    process(&mut previous, &[on(0, 8, 60)], &mut output, &resources);
    assert_eq!(output[..10], [[1.; 2]; 10]);
    assert_eq!(output[10..], [[0.; 2]; 6]);
}

#[test]
fn reverse_end_edits_keep_the_old_read_origin_only_for_sounding_notes() {
    let pcm = std::array::from_fn::<_, 64, _>(|i| i as f32 + 1.);
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let tuning = ratio_tuning(1.);
    for loop_region in [None, Some(Region { start: 10, end: 22 })] {
        let prepare_end = |end| {
            let mut settings = Settings::new(Region { start: 0, end });
            settings.reverse = true;
            settings.mode = Mode::Classic { loop_region };
            prepare_retarget_settings(views[0], settings, 4, 259, &tuning)
        };
        let mut previous = pair(&prepare_end(64));
        let mut expected = pair(&prepare_end(64));
        for runtime in [&mut previous, &mut expected] {
            process(runtime, &[on(0, 7, 60)], &mut [[0.; 2]; 8], &resources);
        }
        let target = prepare_end(32);
        let mut next = pair(&target);
        next.retarget_from(&previous, target_proof(&target).as_ref())
            .unwrap();
        let mut heard = [[0.; 2]; 64];
        let mut reference = heard;
        process(&mut next, &[], &mut heard, &resources);
        process(&mut expected, &[], &mut reference, &resources);
        assert_eq!(heard, reference);
        let mut first = [[0.; 2]; 1];
        process(
            &mut next,
            &[off(0, 7), on(0, 8, 60)],
            &mut first,
            &resources,
        );
        // A looped predecessor can still be in its note-off release.
        let mut tail = [[0.; 2]; 1];
        process(&mut expected, &[off(0, 7)], &mut tail, &resources);
        assert_eq!(first[0], tail[0].map(|level| level + 32.));
    }
}

#[test]
fn trim_declick_starts_at_the_existing_fade_level() {
    let pcm = [1.; 64];
    let views = [view(&pcm)];
    let resources = BorrowedDeviceResources(&views);
    let tuning = ratio_tuning(1.);
    let prepare_end = |end| {
        let mut settings = Settings::new(Region { start: 0, end });
        settings.v4.fade_out_ms = 4.;
        prepare_retarget_settings(views[0], settings, 4, 259, &tuning)
    };
    for (age, level) in [(24, 1.), (48, 0.5)] {
        let mut old = pair(&prepare_end(64));
        process(
            &mut old,
            &[on(0, 7, 60)],
            &mut vec![[0.; 2]; age],
            &resources,
        );
        let target = prepare_end(12);
        let mut next = pair(&target);
        next.retarget_from(&old, target_proof(&target).as_ref())
            .unwrap();
        let mut output = [[0.; 2]; 10];
        process(&mut next, &[], &mut output, &resources);
        for (i, frame) in output.iter().enumerate() {
            assert_eq!(*frame, [level * (1. - i as f32 / 8.).max(0.); 2]);
        }
    }
}
