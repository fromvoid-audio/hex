//! Exercise only modules built and staged by scripts/build_effect_candidates.py.
#![cfg(feature = "allocation-probe")]
use hex_device_packages::InstalledPackageEffect;
use hex_lattice::{
    DevicePreparationContext, EMPTY_DEVICE_RESOURCES, NativeDeviceDefinition,
    NativeParameterAutomation, PreparedProcessorFactory, ProcessorChainOwner,
    ProcessorInstanceIdentity, TuningTable,
};
use hex_lattice_contract::{
    DeviceTypeId, NativeDeviceMetadata, ParameterDescriptor, ParameterId, ParameterKind,
    ParameterValue,
};

struct Clock;
impl hex_lattice::NativeInstrumentClock for Clock {
    fn beat_at_offset(&self, i: usize) -> Option<u64> {
        Some((i as u64 + 147) * 150_000)
    }
    fn tempo_micro_bpm_at_offset(&self, i: usize) -> Option<u32> {
        Some(if i < 490 { 97_000_000 } else { 132_000_000 })
    }
}
struct Controls {
    ids: Vec<ParameterId>,
    values: Vec<ParameterValue>,
}
impl NativeParameterAutomation for Controls {
    fn parameter_ids(&self) -> &[ParameterId] {
        &self.ids
    }
    fn value_at(&self, id: ParameterId, _: usize) -> Option<ParameterValue> {
        self.values
            .get(self.ids.iter().position(|x| *x == id)?)
            .copied()
    }
}
fn alternate(d: &ParameterDescriptor) -> ParameterValue {
    match d.kind {
        ParameterKind::Bool => ParameterValue::Bool(d.default == ParameterValue::Bool(false)),
        ParameterKind::Choice { labels } => {
            ParameterValue::Choice(if d.default == ParameterValue::Choice(0) {
                (labels.len() - 1) as u32
            } else {
                0
            })
        }
        ParameterKind::Float { min, max, .. } => ParameterValue::Float(min + (max - min) * 0.43),
    }
}
#[test]
#[ignore = "executes only locally built comparison packages via scripts/build_effect_candidates.py --verify"]
fn signed_effects_match_their_registered_processors() {
    let modules = std::env::var("HEX_EFFECT_MODULES").unwrap();
    assert!(!modules.is_empty());
    for line in modules.lines() {
        let (name, path) = line.split_once('=').unwrap();
        eprintln!("comparing {name}");
        let package = InstalledPackageEffect::load_on_control(
            std::path::Path::new(path),
            "hex.factory",
            [17; 32],
        )
        .unwrap();
        assert_eq!(
            package.type_id().as_str().unwrap(),
            format!("hex.pkg.{name}.full")
        );
        let registry = hex_devices::native_registry().unwrap();
        let stock = registry
            .definition(DeviceTypeId::new(&format!("hex.{name}")).unwrap())
            .unwrap();
        let mut state = stock.default_state().unwrap();
        let mut base = package.default_state().unwrap();
        let package = if name == "eq" {
            use hex_devices::eq::{EqState, Node, NodeId};
            let package = package.with_state_model(stock);
            assert_eq!(package.editor_type(), stock.type_id());
            let mut eq = EqState::default();
            eq.add(Node::new(NodeId::new(4).unwrap(), 750., 6., 0).unwrap())
                .unwrap();
            eq.add(Node::new(NodeId::new(19).unwrap(), 3100., -3., 0).unwrap())
                .unwrap();
            state = eq.encode().unwrap();
            base = package.apply_editor_state(&base, &state).unwrap();
            assert_eq!(package.editor_state(&base).unwrap(), state);
            let malformed = hex_lattice_contract::NativeDeviceState::new(
                stock.type_id(),
                stock.state_version(),
                vec![0; 5],
            )
            .unwrap();
            assert!(package.apply_editor_state(&base, &malformed).is_err());
            package
        } else {
            package
        };
        let descriptors = stock.descriptors_for_state(&state).unwrap();
        assert_eq!(package.descriptors_for_state(&base).unwrap(), descriptors);
        let mut setup = None;
        let mut dynamic = Vec::new();
        for d in &descriptors {
            let supports = stock.supports_parameter_automation(&state, d.id).unwrap();
            assert_eq!(
                package.supports_parameter_automation(&base, d.id).unwrap(),
                supports
            );
            if supports {
                dynamic.push(*d);
            } else {
                assert!(setup.replace(*d).is_none());
            }
            let value = alternate(d);
            let patched = package.patch_parameter(&base, d.id, value).unwrap();
            assert_eq!(package.read_parameter(&patched, d.id).unwrap(), value);
        }
        assert_eq!(
            stock.supports_transient_audition(),
            package.supports_transient_audition()
        );
        assert_eq!(stock.auxiliary_input(), package.auxiliary_input());
        let keyed = stock.auxiliary_input() == hex_lattice_contract::AuxiliaryInput::Stereo;
        let rates: &[u32] = if keyed || matches!(name, "limiter" | "declick") {
            &[44100, 48000, 96000]
        } else {
            &[48000]
        };
        for &sample_rate in rates {
            let mut state = state.clone();
            let mut base = base.clone();
            if let Some(d) = setup
                && sample_rate != 44100
            {
                let value = ParameterValue::Choice(if sample_rate == 48000 { 1 } else { 2 });
                state = stock.patch_parameter(&state, d.id, value).unwrap();
                base = package.patch_parameter(&base, d.id, value).unwrap();
            }
            let mut controls = Controls {
                ids: dynamic.iter().map(|d| d.id).collect(),
                values: dynamic
                    .iter()
                    .map(|d| stock.read_parameter(&state, d.id).unwrap())
                    .collect(),
            };
            let ctx = DevicePreparationContext {
                sample_rate,
                tuning: &TuningTable::default(),
                resources: &EMPTY_DEVICE_RESOURCES,
            };
            let identity =
                ProcessorInstanceIdentity::new(ProcessorChainOwner::Track(1), 1).unwrap();
            let Some(PreparedProcessorFactory::Owned(original)) = stock
                .prepare_automated_runtime_instance(identity, &state, &ctx, &controls.ids)
                .unwrap()
                .processor
            else {
                panic!()
            };
            let Some(PreparedProcessorFactory::Owned(factory)) =
                package.prepare_runtime_factory(&base, &ctx).unwrap()
            else {
                panic!()
            };
            assert_eq!(
                factory.algorithmic_latency_frames(),
                original.algorithmic_latency_frames()
            );
            let mut reference = original.create_runtime().unwrap();
            let mut rt = factory.create_runtime().unwrap();
            if name == "eq" {
                let Some(PreparedProcessorFactory::Owned(empty)) = package
                    .prepare_runtime_factory(&package.default_state().unwrap(), &ctx)
                    .unwrap()
                else {
                    panic!()
                };
                let mut empty = empty.create_runtime().unwrap();
                assert!(rt.can_inherit_from(&*empty));
                assert!(empty.can_inherit_from(&*rt));
                let stats = allocation_counter::measure(|| {
                    empty.inherit_from(&*rt);
                    rt.inherit_from(&*empty);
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
            }
            let blocks: &[usize] = if name == "eq" {
                &[1031, 320, 322, 257, 511]
            } else if name == "eq8" {
                &[1031, 257, 320, 321, 322, 323, 324, 325, 511]
            } else {
                &[1031, 257, 511]
            };
            for &len in blocks {
                if len == 257 {
                    for (value, d) in controls.values.iter_mut().zip(&dynamic) {
                        *value = alternate(d);
                    }
                }
                if len == 511 {
                    reference.reset();
                    rt.reset();
                }
                let audition = |runtime: &mut dyn hex_lattice::OwnedProcessorRuntime| {
                    use hex_lattice::ProcessorAuditionSelection as Selection;
                    let a = runtime.transient_audition().unwrap();
                    assert!(!a.can_select(Selection {
                        index: u32::MAX,
                        lane: 0
                    }));
                    assert!(!a.can_select(Selection { index: 0, lane: 2 }));
                    let first = Selection {
                        index: if name == "eq" { 4 } else { 0 },
                        lane: 0,
                    };
                    match len {
                        320 | 321 | 323 | 325 => {
                            let target = if len == 321 {
                                Selection { index: 1, lane: 1 }
                            } else {
                                first
                            };
                            assert!(a.can_select(target));
                            a.select(Some(target));
                            assert_eq!(a.requested_selection(), Some(target));
                        }
                        322 => a.select(None),
                        324 => a.cancel_immediately(),
                        511 if name == "eq8" => {
                            assert!(!a.can_select(first));
                            assert_eq!(a.requested_selection(), None);
                        }
                        _ => {}
                    }
                };
                if matches!(name, "eq8" | "eq") {
                    audition(&mut *reference);
                }
                let clock =
                    (len != 511).then_some(&Clock as &dyn hex_lattice::NativeInstrumentClock);
                let signal: Vec<_> = (0..len)
                    .map(|i| [(i as f32 * 0.1).sin() * 0.32, -0.125])
                    .collect();
                let key: Vec<_> = (0..len)
                    .map(|i| {
                        if i < 511 {
                            [0.01, -0.01]
                        } else {
                            [0.85, -0.45]
                        }
                    })
                    .collect();
                let process = |rt: &mut dyn hex_lattice::OwnedProcessorRuntime,
                               frames: &mut [[f32; 2]]| {
                    if keyed {
                        let block = hex_lattice::StereoAuxiliaryBlock::new(
                            frames,
                            Some(&key),
                            &mut [],
                            len,
                        )
                        .unwrap();
                        rt.process_block_with_auxiliary(
                            block,
                            clock,
                            Some(&controls),
                            false,
                            ctx.resources,
                        )
                        .unwrap();
                    } else {
                        rt.process_block_with_automation(frames, clock, &controls, ctx.resources)
                            .unwrap();
                    }
                };
                let mut expected = signal.clone();
                let mut actual = signal.clone();
                reference.begin_block();
                process(&mut *reference, &mut expected);
                reference.commit_block();
                let expected_meter = reference.take_dynamics_meter();
                let cleared = reference.take_dynamics_meter();
                let mut readings = [None; 3];
                let stats = allocation_counter::measure(|| {
                    if matches!(name, "eq8" | "eq") {
                        audition(&mut *rt);
                    }
                    for commit in [false, true] {
                        actual.copy_from_slice(&signal);
                        rt.begin_block();
                        process(&mut *rt, &mut actual);
                        if commit {
                            rt.commit_block();
                            readings[1] = rt.take_dynamics_meter();
                            readings[2] = rt.take_dynamics_meter();
                        } else {
                            rt.rollback_block();
                            readings[0] = rt.take_dynamics_meter();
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
                assert_eq!(
                    rt.transient_audition_requested_selection(),
                    reference.transient_audition_requested_selection()
                );
                assert_eq!(readings, [cleared, expected_meter, cleared], "{name} {len}");
                if matches!(name, "compressor" | "limiter" | "gate") && len == 1031 {
                    assert!(
                        expected_meter.is_some_and(|meter| meter.post_input_peak > 0.0),
                        "{name}"
                    );
                }
                for (i, (a, b)) in actual.iter().zip(expected).enumerate() {
                    assert_eq!(*a, b, "{name} frame {i} of {len}");
                }
            }
        }
        if name == "eq8" {
            use hex_project::{Command, Created, DeviceCommand, Editor, Project};
            let last = descriptors.last().unwrap();
            let edited = package
                .patch_parameter(&base, last.id, alternate(last))
                .unwrap();
            hex_devices::publish_effect_on_control(
                package,
                hex_devices::InstalledPresentation {
                    name: "eq8 candidate".into(),
                    panel: None,
                    presets: vec![],
                },
            )
            .unwrap();
            let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
            for state in [base, edited] {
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
            let save = std::path::Path::new(path).with_extension("hex");
            hex_storage::save_new(&save, editor.project()).unwrap();
            assert_eq!(&hex_storage::load(&save).unwrap(), editor.project());
        }
    }
}
