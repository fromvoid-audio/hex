//! Run with the signed candidate and private staging directory from
//! scripts/build_utility_candidate.py --verify. Never scan user installations.
#![cfg(feature = "allocation-probe")]

use hex_device_packages::InstalledPackageEffect;
use hex_devices::utility::{UTILITY_DEFINITION as STOCK, UtilityDefinition, parameter::*};
use hex_lattice::{
    DevicePreparationContext, EMPTY_DEVICE_RESOURCES, NativeDeviceDefinition,
    NativeParameterAutomation, PreparedNativeProcessor, PreparedProcessorFactory, TuningTable,
};
use hex_lattice_contract::{NativeDeviceMetadata, NativeDeviceState, ParameterId, ParameterValue};
use hex_project::{Command, Created, DeviceCommand, Editor, Project};

struct Lanes;
impl NativeParameterAutomation for Lanes {
    fn parameter_ids(&self) -> &[ParameterId] {
        &[GAIN, WIDTH, MUTE, DC_REMOVE, BASS_MONO, BASS_MONO_CUTOFF]
    }
    fn value_at(&self, id: ParameterId, i: usize) -> Option<ParameterValue> {
        Some(match id {
            GAIN => ParameterValue::Float(0.5 + (i % 127) as f32 / 64.),
            WIDTH => ParameterValue::Float(if i < 127 { 3. } else { 0.25 }),
            MUTE => ParameterValue::Bool((345..610).contains(&i)),
            DC_REMOVE => ParameterValue::Bool(i >= 25),
            BASS_MONO => ParameterValue::Bool(i >= 37),
            BASS_MONO_CUTOFF => ParameterValue::Float(if i < 512 { 100. } else { 320. }),
            _ => return None,
        })
    }
}

fn compare_static(
    def: &InstalledPackageEffect,
    stock: &NativeDeviceState,
    package: &NativeDeviceState,
    ctx: &DevicePreparationContext<'_>,
) {
    let mut expected = [[0.125, -0.0625]; 1031];
    let mut actual = expected;
    STOCK
        .prepare_effect_matrix(stock)
        .unwrap()
        .apply_block(&mut expected);
    if let Some(factory) = UtilityDefinition::prepare_owned_filter(stock, ctx.sample_rate).unwrap()
    {
        factory
            .create_runtime()
            .process_block(&mut expected, ctx.resources);
    }
    let Some(PreparedProcessorFactory::Owned(factory)) =
        def.prepare_runtime_factory(package, ctx).unwrap()
    else {
        panic!()
    };
    assert!(factory.supports_power_off());
    let mut rt = factory.create_runtime().unwrap();
    rt.begin_block();
    rt.process_block(&mut actual, ctx.resources);
    rt.commit_block();
    for (i, (a, b)) in actual.iter().zip(expected).enumerate() {
        assert_eq!(*a, b, "frame {i}");
    }
}

#[test]
#[ignore = "requires a freshly built external module, run scripts/build_utility_candidate.py --verify"]
fn utility_package_comparison() {
    let path = std::env::var_os("HEX_UTILITY_MODULE").unwrap();
    let def = InstalledPackageEffect::load_on_control(
        std::path::Path::new(&path),
        "hex.factory",
        [17; 32],
    )
    .unwrap();
    let base = def.default_state().unwrap();
    let stock = STOCK.default_state().unwrap();
    // The historical v1 control prefix predates filters. Its migration must
    // retain the same defaults and render while both providers are present.
    let legacy =
        NativeDeviceState::new(stock.type_id(), 1, stock.payload()[..19].to_vec()).unwrap();
    let migrated = STOCK.migrate_state(&legacy).unwrap();
    assert_eq!(migrated, stock);
    let descriptors = def.descriptors_for_state(&base).unwrap();
    assert_eq!(descriptors, STOCK.descriptors());
    let ctx = DevicePreparationContext {
        sample_rate: 48000,
        tuning: &TuningTable::default(),
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    compare_static(&def, &migrated, &base, &ctx);
    let mut all = base.clone();
    let mut original = stock.clone();
    for desc in descriptors {
        let v = match desc.default {
            ParameterValue::Choice(_) => ParameterValue::Choice(3),
            ParameterValue::Bool(_) => ParameterValue::Bool(true),
            ParameterValue::Float(_) => ParameterValue::Float(match desc.id {
                GAIN => 8.,
                WIDTH => 3.,
                BASS_MONO_CUTOFF => 117.,
                _ => 0.25,
            }),
        };
        let single = def.patch_parameter(&base, desc.id, v).unwrap();
        let reference = STOCK.patch_parameter(&stock, desc.id, v).unwrap();
        assert_eq!(def.read_parameter(&single, desc.id).unwrap(), v);
        compare_static(&def, &reference, &single, &ctx);
        if desc.id != MUTE {
            all = def.patch_parameter(&all, desc.id, v).unwrap();
            original = STOCK.patch_parameter(&original, desc.id, v).unwrap();
        }
    }
    compare_static(&def, &original, &all, &ctx);
    for mode in 0..4 {
        let state = def
            .patch_parameter(&base, CHANNEL, ParameterValue::Choice(mode))
            .unwrap();
        let reference = STOCK
            .patch_parameter(&stock, CHANNEL, ParameterValue::Choice(mode))
            .unwrap();
        for desc in STOCK.descriptors() {
            assert_eq!(
                def.parameter_enabled(&state, desc.id),
                STOCK.parameter_enabled(&reference, desc.id)
            );
        }
    }
    let Some(PreparedProcessorFactory::Owned(factory)) =
        def.prepare_runtime_factory(&base, &ctx).unwrap()
    else {
        panic!()
    };
    let mut rt = factory.create_runtime().unwrap();
    let mut reference = UtilityDefinition::prepare_owned_automated_filter(&stock, 48000)
        .unwrap()
        .create_runtime();
    for len in [1031, 7, 256, 513] {
        let signal: Vec<_> = (0..len).map(|i| [(i as f32 * 0.1).sin(), -0.125]).collect();
        let mut expected = signal.clone();
        let mut actual = signal.clone();
        reference
            .process_block_with_automation(&mut expected, None, &Lanes, ctx.resources)
            .unwrap();
        let stats = allocation_counter::measure(|| {
            for commit in [false, true] {
                actual.copy_from_slice(&signal);
                rt.begin_block();
                rt.process_block_with_automation(&mut actual, None, &Lanes, ctx.resources)
                    .unwrap();
                if commit {
                    rt.commit_block();
                } else {
                    rt.rollback_block();
                }
            }
        });
        assert_eq!(
            (
                stats.count_total,
                stats.bytes_total,
                stats.count_current,
                stats.bytes_current
            ),
            (0, 0, 0, 0)
        );
        for (i, (a, b)) in actual.iter().zip(expected).enumerate() {
            assert_eq!(*a, b, "automated frame {i} of {len}");
        }
        if len == 256 {
            rt.reset();
            reference.reset();
        }
    }
    hex_devices::publish_effect_on_control(
        def,
        hex_devices::InstalledPresentation {
            name: "utility candidate".into(),
            panel: None,
            presets: vec![],
        },
    )
    .unwrap();
    let filtered = def_state_with_filters(&base);
    let reference = def_state_with_filters(&stock);
    let trace = power_trace(&filtered, &ctx);
    for (i, (a, b)) in trace
        .into_iter()
        .zip(power_trace(&reference, &ctx))
        .enumerate()
    {
        assert_eq!(a, b, "power frame {i}");
    }
    let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
    for state in [original, all] {
        let Created::Device(device) = editor
            .execute(Command::from(DeviceCommand::InsertMainDevice {
                before: None,
                state: state.clone(),
            }))
            .unwrap()
        else {
            panic!()
        };
        assert!(editor.undo());
        assert!(editor.project().device(device).is_none());
        assert!(editor.redo());
        assert_eq!(editor.project().device(device).unwrap().state(), &state);
    }
    let save = std::path::PathBuf::from(std::env::var_os("HEX_UTILITY_TEST_DIR").unwrap())
        .join("comparison.hex");
    hex_storage::save_new(&save, editor.project()).unwrap();
    let reopened = hex_storage::load(&save).unwrap();
    assert_eq!(&reopened, editor.project());
}

fn def_state_with_filters(state: &NativeDeviceState) -> NativeDeviceState {
    let registry = hex_devices::native_registry().unwrap();
    let state = registry
        .patch_parameter(state, DC_REMOVE, ParameterValue::Bool(true))
        .unwrap();
    registry
        .patch_parameter(&state, BASS_MONO, ParameterValue::Bool(true))
        .unwrap()
}
fn power_trace(state: &NativeDeviceState, ctx: &DevicePreparationContext<'_>) -> Vec<[f32; 2]> {
    use hex_lattice::{NativeRuntimeChain, PreparedRuntimeInstance, ProcessorChainOwner};
    let registry = hex_devices::native_registry().unwrap();
    let chain = |bypassed| {
        let prepared = registry.prepare_runtime_device(state, ctx).unwrap();
        NativeRuntimeChain::new_prepared(vec![PreparedRuntimeInstance {
            modulation: None,
            automation: Default::default(),
            meter: Default::default(),
            owner: ProcessorChainOwner::Track(1),
            device_id: 1,
            device_type: state.type_id(),
            matrix: prepared.matrix,
            bypassed,
            sample_rate: ctx.sample_rate,
            configuration: Some(std::sync::Arc::new(state.clone())),
            definition: prepared.processor,
        }])
        .unwrap()
    };
    let mut previous = chain(false);
    let mut trace = Vec::new();
    for (off, len) in [
        (false, 512),
        (true, 71),
        (false, 320),
        (true, 512),
        (false, 257),
    ] {
        let mut next = chain(off);
        assert!(next.can_inherit_from(&previous));
        next.transfer_history_from(&mut previous);
        let mut frames = vec![[0.125, -0.0625]; len];
        for block in frames.chunks_mut(31) {
            next.begin_block();
            next.process_block(block).unwrap();
            next.commit_block();
        }
        if off && len == 512 {
            assert_eq!(frames[511], [0.125, -0.0625]);
        }
        trace.extend(frames);
        previous = next;
    }
    trace
}
