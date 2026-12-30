//! PCM oracle for sample-driven instruments with independent voice routes.
use hex_lattice::NativeInstrumentDefinition;
use hex_lattice::{
    DevicePreparationContext, EMPTY_DEVICE_RESOURCES, LfoTrigger, ModulationRoute,
    ModulationSourceId, ModulationTarget, NativeInstrumentClock, NativeInstrumentEvent,
    NativeInstrumentRuntimeLimits, NativeInstrumentRuntimePair, PreparedModulation,
    PreparedModulationSource, PreparedModulationState, TuningTable,
};
use hex_lattice_contract::{NativeDeviceState, ParameterId};

struct Tempo(usize);
impl NativeInstrumentClock for Tempo {
    fn beat_at_offset(&self, _: usize) -> Option<u64> {
        None
    }
    fn tempo_micro_bpm_at_offset(&self, offset: usize) -> Option<u32> {
        Some(if self.0 + offset < 56 {
            120_000_000
        } else {
            60_000_000
        })
    }
}

fn render(
    definition: &dyn NativeInstrumentDefinition,
    patch: &NativeDeviceState,
    notes: [bool; 2],
    parts: &[usize],
    ids: &[ParameterId],
    amount: f32,
    per_voice: bool,
) -> Vec<[f32; 2]> {
    let factory = definition
        .prepare_instrument(
            patch,
            &DevicePreparationContext {
                sample_rate: 48_000,
                tuning: &TuningTable::default(),
                resources: &EMPTY_DEVICE_RESOURCES,
            },
        )
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();
    let targets: Vec<_> = ids
        .iter()
        .map(|&id| ModulationTarget {
            descriptor: *factory
                .parameter_automation_descriptors()
                .iter()
                .find(|p| p.id == id)
                .unwrap(),
            semantics: factory.parameter_modulation_semantics(id).unwrap(),
            base: definition.read_parameter(patch, id).unwrap(),
        })
        .collect();
    let routes: Vec<_> = ids
        .iter()
        .map(|&target| ModulationRoute {
            source: 0,
            target,
            amount,
            range: [-1., 1.],
        })
        .collect();
    let lfo = PreparedModulationSource::tempo(
        ModulationSourceId::new(1).unwrap(),
        48_000.,
        90.,
        0.004,
        0.,
    )
    .unwrap()
    .with_lfo_trigger(LfoTrigger::Note)
    .unwrap();
    let lfo = if per_voice {
        lfo.with_per_voice().unwrap()
    } else {
        lfo
    };
    let mut modulation = PreparedModulationState::new(
        vec![lfo],
        PreparedModulation::new(&targets, &routes, 1).unwrap(),
        256,
    )
    .unwrap()
    .prepare()
    .unwrap();
    let mut pair = NativeInstrumentRuntimePair::new(
        factory.as_ref(),
        NativeInstrumentRuntimeLimits {
            max_pair_bytes: 2 * 1024 * 1024,
            max_events_per_block: 1024,
            max_active_occurrences: 64,
            max_tail_frames: 48_000 * 600,
        },
    )
    .unwrap();
    let mut output = Vec::new();
    for &frames in parts {
        let start = output.len();
        let clock = Tempo(start);
        let mut events = Vec::new();
        for (frame, key, down) in [(0, 0, true), (29, 1, true), (80, 0, false), (130, 1, false)] {
            if notes[key] && (start..start + frames).contains(&frame) {
                let frame_offset = frame - start;
                let occurrence_id = key as u64 + 1;
                events.push(if down {
                    NativeInstrumentEvent::NoteOn {
                        frame_offset,
                        occurrence_id,
                        pitch: 60 + key as u8 * 7,
                        velocity: 109,
                    }
                } else {
                    NativeInstrumentEvent::NoteOff {
                        frame_offset,
                        occurrence_id,
                    }
                });
            }
        }
        let mut chunk = vec![[0.; 2]; frames];
        pair.begin_block();
        modulation.begin();
        modulation
            .render_instrument_chunk(frames, None, Some(&clock), &events, |values| {
                pair.process_block_with_clock_and_automation(
                    &events,
                    &mut chunk,
                    Some(&clock),
                    &[],
                    values,
                    &EMPTY_DEVICE_RESOURCES,
                )
                .unwrap();
                Ok(())
            })
            .unwrap();
        pair.commit_block();
        modulation.commit().unwrap();
        output.extend(chunk);
    }
    output
}

pub(crate) fn assert_independent_notes(
    definition: &dyn NativeInstrumentDefinition,
    patch: &NativeDeviceState,
    id: ParameterId,
) {
    let both = render(definition, patch, [true, true], &[192], &[id], 0.04, true);
    assert_ne!(
        both,
        render(definition, patch, [true, true], &[192], &[id], -0.04, true),
        "{id:?}"
    );
    // Each isolated note uses the ordinary shared lane as an independent
    // reference, including its original render optimizations and note reset.
    let a = render(definition, patch, [true, false], &[192], &[id], 0.04, false);
    let b = render(definition, patch, [false, true], &[192], &[id], 0.04, false);
    assert!(a[81..].iter().any(|frame| frame[0].abs() > 1e-5));
    assert!(b[30..].iter().any(|frame| frame[0].abs() > 1e-5));
    for (i, sample) in both.iter().enumerate() {
        for side in 0..2 {
            let expected = a[i][side] + b[i][side];
            assert!(
                (sample[side] - expected).abs() < 2e-6,
                "{id:?} frame {i} side {side} got {} expected {expected}",
                sample[side]
            );
        }
    }
    assert_eq!(
        both,
        render(
            definition,
            patch,
            [true, true],
            &[13, 16, 5, 45, 1, 73, 39],
            &[id],
            0.04,
            true
        )
    );
}
