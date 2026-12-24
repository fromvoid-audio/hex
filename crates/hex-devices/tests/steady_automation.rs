//! Compare controls reserved for live use against scalar delivery of the same
//! values. Include preflight and history across edits in the comparison.
use hex_devices::{
    clipper, declick, drum_bus, fm4::device, multisample, subtractive, transient_shaper, wavetable,
};
use hex_lattice::{
    BorrowedDeviceResources, DevicePreparationContext, DeviceResourceIdentity, DeviceResourcePcm,
    DeviceResourceView, DeviceResources, EMPTY_DEVICE_RESOURCES, NativeInstrumentDefinition,
    NativeInstrumentEvent, NativeInstrumentRegistry, NativeParameterAutomation,
    PreparedNativeProcessor, StereoFrame, TuningTable, drum_rack,
};
use hex_lattice_contract::{
    DeviceAssetKey, DeviceAssetReference, DeviceAssetSlot, DeviceContractError,
    NativeDeviceMetadata, NativeDeviceState, ParameterId, ParameterValue,
};
use std::cell::Cell;

struct Controls<'a> {
    ids: &'a [ParameterId],
    targets: &'a [ParameterId],
    value: Option<f32>,
    step: bool,
    prove: bool,
    reads: Cell<usize>,
}
impl NativeParameterAutomation for Controls<'_> {
    fn parameter_ids(&self) -> &[ParameterId] {
        self.ids
    }
    fn value_at(&self, id: ParameterId, offset: usize) -> Option<ParameterValue> {
        self.reads.set(self.reads.get() + 1);
        self.value
            .filter(|_| self.targets.contains(&id) && (!self.step || offset >= 37))
            .map(ParameterValue::Float)
    }
    fn constant_block_values(
        &self,
        frames: usize,
        out: &mut [Option<ParameterValue>],
    ) -> Result<bool, DeviceContractError> {
        assert_eq!(frames, 128);
        if !self.prove || self.step {
            return Ok(false);
        }
        out.fill(None);
        for target in self.targets {
            out[self.ids.binary_search(target).unwrap()] = self.value.map(ParameterValue::Float);
        }
        Ok(true)
    }
}

fn compare(
    ids: &[ParameterId],
    targets: &[ParameterId],
    mut render: impl FnMut(usize, usize, &Controls<'_>) -> [StereoFrame; 128],
) {
    for (block, (value, step)) in [
        (None, false),
        (Some(0.25), false),
        (Some(0.5), false),
        (Some(0.75), true),
        (None, false),
    ]
    .into_iter()
    .enumerate()
    {
        let mut controls = Controls {
            ids,
            targets,
            value,
            step,
            prove: false,
            reads: Cell::new(0),
        };
        let expected = render(0, block, &controls);
        controls.prove = true;
        controls.reads.set(0);
        let actual = render(1, block, &controls);
        assert_eq!(actual, expected, "block {block}");
        if !step {
            assert!(
                controls.reads.get() <= 2 * ids.len(),
                "{} reads for {} fixed lanes",
                controls.reads.get(),
                ids.len()
            );
        }
    }
}

fn instrument(
    def: &dyn NativeInstrumentDefinition,
    state: &NativeDeviceState,
    resources: &dyn DeviceResources,
    targets: &[ParameterId],
) {
    let prepared = def
        .prepare_instrument(
            state,
            &DevicePreparationContext {
                sample_rate: 44100,
                tuning: &TuningTable::default(),
                resources,
            },
        )
        .unwrap();
    let factory = prepared.prepare_mutable_runtime().unwrap().unwrap();
    let ids = factory
        .parameter_automation_descriptors()
        .iter()
        .map(|d| d.id)
        .collect::<Vec<_>>();
    let mut runtimes = [factory.create_runtime(), factory.create_runtime()];
    let mut base_targets = vec![None; ids.len()];
    compare(&ids, targets, |i, block, controls| {
        let events: &[_] = match block {
            0 => &[NativeInstrumentEvent::NoteOn {
                frame_offset: 5,
                occurrence_id: 1,
                pitch: 60,
                velocity: 111,
            }],
            4 => &[NativeInstrumentEvent::NoteOff {
                frame_offset: 83,
                occurrence_id: 1,
            }],
            _ => &[],
        };
        let mut out = [[0.; 2]; 128];
        let view = runtimes[i].parameter_automation().unwrap();
        view.preflight(events, 128, None, &[], controls, resources)
            .unwrap();
        view.process(events, &mut out, None, &[], controls, resources);
        let mut copied = vec![None; ids.len()];
        view.copy_targets(&mut copied).unwrap();
        if let Some(value) = controls.value {
            for target in targets {
                assert_eq!(
                    copied[ids.binary_search(target).unwrap()],
                    Some(ParameterValue::Float(value))
                );
            }
        }
        if block == 0 && !controls.prove {
            base_targets.copy_from_slice(&copied);
        } else if controls.value.is_none() {
            assert_eq!(copied, base_targets);
        }
        if block == 0 {
            assert!(out.iter().flatten().any(|&v| v != 0.0));
        }
        out
    });
}

#[test]
fn steady_automation_subtractive() {
    let def = &subtractive::SUBTRACTIVE_DEFINITION;
    instrument(
        def,
        &def.default_state().unwrap(),
        &EMPTY_DEVICE_RESOURCES,
        &[subtractive::parameter::OSC1_LEVEL],
    );
}

#[test]
fn steady_automation_fm4() {
    let def = &device::FM4_DEFINITION;
    instrument(
        def,
        &def.default_state().unwrap(),
        &EMPTY_DEVICE_RESOURCES,
        &[
            device::parameter::carrier(1),
            device::parameter::oscillator_phase(1),
        ],
    );
}

#[test]
fn steady_automation_wavetable() {
    let def = &wavetable::WAVETABLE_DEFINITION;
    instrument(
        def,
        &def.default_state().unwrap(),
        &EMPTY_DEVICE_RESOURCES,
        &[wavetable::GAIN],
    );
}

#[test]
fn steady_automation_drum_rack() {
    let defs: [&dyn NativeInstrumentDefinition; 1] = [&subtractive::SUBTRACTIVE_DEFINITION];
    let children = NativeInstrumentRegistry::new(&defs).unwrap();
    let def = drum_rack::DrumRackDefinition::new(&children).unwrap();
    let mut spec = drum_rack::DrumRackSpec::empty_grid(1.try_into().unwrap(), 60, 4).unwrap();
    spec.pads[0].state = Some(defs[0].default_state().unwrap());
    instrument(
        &def,
        &spec.encode_state().unwrap(),
        &EMPTY_DEVICE_RESOURCES,
        &[drum_rack::PARAM_DRUM_RACK_GAIN],
    );
}

#[test]
fn steady_automation_multisample() {
    let slot = DeviceAssetSlot::new(1).unwrap();
    let asset = DeviceAssetKey::new(1).unwrap();
    let state = multisample::MultisampleState {
        gain: 0.9,
        zones: vec![multisample::KeyZoneSpec {
            slot,
            low_key: 60,
            high_key: 60,
            low_velocity: 1,
            high_velocity: 127,
            root_key: 60,
            detune_cents: 0.,
            gain: 0.7,
            release_seconds: 0.01,
        }],
        ..multisample::MultisampleState::empty()
    }
    .to_native()
    .unwrap()
    .with_asset_references(vec![DeviceAssetReference { slot, asset }])
    .unwrap();
    let views = [DeviceResourceView {
        slot,
        identity: DeviceResourceIdentity {
            asset,
            content: [1; 32],
            derivation_version: 1,
            derivation: [2; 32],
        },
        sample_rate: 44100,
        pcm: DeviceResourcePcm::Mono(&[0.4; 640]),
    }];
    instrument(
        &multisample::MULTISAMPLE_DEFINITION,
        &state,
        &BorrowedDeviceResources(&views),
        &[multisample::GAIN],
    );
}

fn effect(
    def: &dyn NativeDeviceMetadata,
    prepare: impl FnOnce(&NativeDeviceState, u32, &[ParameterId]) -> Box<dyn PreparedNativeProcessor>,
) {
    let ids = def.descriptors().iter().map(|d| d.id).collect::<Vec<_>>();
    let prepared = prepare(&def.default_state().unwrap(), 44100, &ids);
    let mut runtimes = [prepared.create_runtime(), prepared.create_runtime()];
    compare(&ids, &ids[..1], |i, block, controls| {
        let mut out = [[0.4, -0.4]; 128];
        if block == 1 {
            runtimes[i]
                .process_bypassed_block_with_automation(
                    &mut out,
                    None,
                    controls,
                    &EMPTY_DEVICE_RESOURCES,
                )
                .unwrap();
        } else {
            runtimes[i]
                .process_block_with_automation(&mut out, None, controls, &EMPTY_DEVICE_RESOURCES)
                .unwrap();
        }
        out
    });
}

#[test]
fn steady_automation_clipper() {
    effect(&clipper::DEFINITION, |state, rate, ids| {
        Box::new(clipper::PreparedClipper::prepare_owned(state, rate, ids).unwrap())
    });
}

#[test]
fn steady_automation_drum_bus() {
    effect(&drum_bus::DEFINITION, |state, rate, ids| {
        Box::new(drum_bus::PreparedDrumBus::prepare_owned(state, rate, ids).unwrap())
    });
}

#[test]
fn steady_automation_declick() {
    effect(&declick::DEFINITION, |state, rate, ids| {
        Box::new(declick::PreparedDeclick::prepare_owned(state, rate, ids).unwrap())
    });
}

#[test]
fn steady_automation_transient_shaper() {
    effect(&transient_shaper::DEFINITION, |state, rate, ids| {
        Box::new(
            transient_shaper::PreparedTransientShaper::prepare_owned(state, rate, ids).unwrap(),
        )
    });
}
