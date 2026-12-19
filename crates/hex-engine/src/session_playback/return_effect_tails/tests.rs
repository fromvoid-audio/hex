use super::super::*;
use crate::SineTable;
use crate::signal_graph::tests::{Definition, fixture, state};
use hex_lattice::{
    DevicePreparationContext, NativeDeviceDefinition, NativeDeviceRegistry,
    PreparedProcessorFactory, ProcessorChainOwner, ProcessorInstanceIdentity, StereoMatrix,
    foreign::ForeignProcessorNode, foreign::ForeignProcessors, foreign::PreparedForeignProcessor,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, ForeignProcessorBinding, NativeDeviceMetadata,
    NativeDeviceState, ParameterDescriptor, ParameterId, ParameterValue,
};
use hex_project::{Command, Created};
use std::collections::BTreeSet;

struct PerInstanceForeignDefinition {
    instances: Vec<(ProcessorInstanceIdentity, u32, u64)>,
}

impl NativeDeviceMetadata for PerInstanceForeignDefinition {
    fn type_id(&self) -> DeviceTypeId {
        Definition.type_id()
    }
    fn state_version(&self) -> u32 {
        Definition.state_version()
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        Definition.descriptors()
    }
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        state(19)
    }
    fn migrate_state(
        &self,
        value: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        Definition.migrate_state(value)
    }
    fn read_parameter(
        &self,
        value: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        Definition.read_parameter(value, id)
    }
    fn patch_parameter(
        &self,
        value: &NativeDeviceState,
        id: ParameterId,
        parameter: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        Definition.patch_parameter(value, id, parameter)
    }
}

impl NativeDeviceDefinition for PerInstanceForeignDefinition {
    fn prepare_matrix(
        &self,
        value: &NativeDeviceState,
    ) -> Result<StereoMatrix, DeviceContractError> {
        self.migrate_state(value)?;
        Ok(StereoMatrix::identity())
    }
    fn prepare_runtime_factory(
        &self,
        _: &NativeDeviceState,
        _: &DevicePreparationContext<'_>,
    ) -> Result<Option<PreparedProcessorFactory>, DeviceContractError> {
        Err(DeviceContractError::UnsupportedProcessingClass)
    }
    fn prepare_instance_runtime_factory(
        &self,
        identity: ProcessorInstanceIdentity,
        value: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Option<PreparedProcessorFactory>, DeviceContractError> {
        if self.migrate_state(value)?.payload() != 19_u32.to_le_bytes()
            || context.sample_rate != 48_000
        {
            return Err(DeviceContractError::MalformedState);
        }
        let (latency, epoch) = self
            .instances
            .iter()
            .find(|(key, _, _)| *key == identity)
            .map(|(_, latency, epoch)| (*latency, *epoch))
            .ok_or(DeviceContractError::InvalidId)?;
        let prepared = PreparedForeignProcessor::new(8, latency, 16)?
            .with_output_tail(hex_lattice::OutputTail::Unbounded)
            .with_binding(ForeignProcessorBinding {
                root: 1,
                instance: identity.device_id(),
                graph: epoch,
                epoch,
            })?;
        Ok(Some(PreparedProcessorFactory::Foreign(prepared)))
    }
}

struct RecordingForeignRunner {
    seen: BTreeSet<(u64, u64)>,
}

impl RecordingForeignRunner {
    fn new() -> Self {
        Self {
            seen: BTreeSet::new(),
        }
    }
}

impl ForeignProcessors for RecordingForeignRunner {
    fn process_segment(
        &mut self,
        node: ForeignProcessorNode<'_>,
        _offset: usize,
        frames: &mut [Frame],
        _clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        let binding = node
            .prepared
            .binding()
            .ok_or(DeviceContractError::ForeignProcessingUnavailable)?;
        self.seen.insert((node.device_id, binding.epoch));
        for frame in frames {
            frame[0] *= 0.5;
            frame[1] *= 0.5;
        }
        Ok(())
    }
    fn reject_callback(&mut self) {}
}

#[derive(Clone, Copy)]
enum Mode {
    StoppedOrigin,
    PausedMidSong,
    PlayingConfirmedCut,
}

fn prepare_playback(
    project: &hex_project::Project,
    media: &std::collections::BTreeMap<hex_project::AssetId, crate::Audio>,
    instances: Vec<(ProcessorInstanceIdentity, u32, u64)>,
) -> SessionPlayback {
    let definition = PerInstanceForeignDefinition { instances };
    let definitions: [&dyn NativeDeviceDefinition; 4] = [
        &definition,
        &hex_devices::limiter::LimiterDefinition,
        &hex_devices::saturator::SaturatorDefinition,
        &hex_devices::utility::UtilityDefinition,
    ];
    let registry = NativeDeviceRegistry::new(&definitions).unwrap();
    let revision = PreparedRevision::prepare_with_effect_registry(
        project,
        media,
        Arc::new(SineTable::new()),
        None,
        &registry,
    )
    .unwrap();
    SessionPlayback::new(Arc::new(revision)).unwrap()
}

#[test]
fn main_insert_before_existing_vst3_with_refreshed_bindings_succeeds_paused_and_at_confirmed_cut() {
    for insert_before_first in [true, false] {
        for mode in [
            Mode::StoppedOrigin,
            Mode::PausedMidSong,
            Mode::PlayingConfirmedCut,
        ] {
            let mut f = fixture(&[&[]], 4096);
            let Created::Device(existing_a) = f
                .editor
                .execute(Command::from(
                    hex_project::DeviceCommand::InsertMainDevice {
                        before: None,
                        state: state(19).unwrap(),
                    },
                ))
                .unwrap()
            else {
                panic!("first main vst3");
            };
            let Created::Device(existing_b) = f
                .editor
                .execute(Command::from(
                    hex_project::DeviceCommand::InsertMainDevice {
                        before: None,
                        state: state(19).unwrap(),
                    },
                ))
                .unwrap()
            else {
                panic!("second main vst3");
            };
            let id_a =
                ProcessorInstanceIdentity::new(ProcessorChainOwner::Main, existing_a.value())
                    .unwrap();
            let id_b =
                ProcessorInstanceIdentity::new(ProcessorChainOwner::Main, existing_b.value())
                    .unwrap();
            let mut predecessor = prepare_playback(
                f.editor.project(),
                &f.media,
                vec![(id_a, 3, 1), (id_b, 3, 1)],
            );

            let mut runner = RecordingForeignRunner::new();
            if !matches!(mode, Mode::StoppedOrigin) {
                predecessor.apply(SessionPlaybackCommand::Play).unwrap();
                let mut block = [[0.0; 2]; 8];
                predecessor
                    .render_with_foreign_processors(&mut block, None, None, None, &mut runner)
                    .unwrap();
                if matches!(mode, Mode::PausedMidSong) {
                    predecessor.apply(SessionPlaybackCommand::Pause).unwrap();
                }
            }
            assert!(!predecessor.main_chain.committed_range_is_quiescent(0..2));

            let before = Some(if insert_before_first {
                existing_a
            } else {
                existing_b
            });
            let Created::Device(inserted) = f
                .editor
                .execute(Command::from(
                    hex_project::DeviceCommand::InsertMainDevice {
                        before,
                        state: state(19).unwrap(),
                    },
                ))
                .unwrap()
            else {
                panic!("inserted main vst3");
            };
            let id_inserted =
                ProcessorInstanceIdentity::new(ProcessorChainOwner::Main, inserted.value())
                    .unwrap();
            // Upstream topology changes refresh downstream foreign bindings
            // (epoch 2), while any unchanged upstream prefix keeps epoch 1.
            let candidate_instances = if insert_before_first {
                vec![(id_inserted, 3, 2), (id_a, 3, 2), (id_b, 3, 2)]
            } else {
                vec![(id_a, 3, 1), (id_inserted, 3, 2), (id_b, 3, 2)]
            };
            let mut candidate =
                prepare_playback(f.editor.project(), &f.media, candidate_instances.clone());
            candidate.handoff_policy.require_continuous_insert = true;

            match mode {
                Mode::StoppedOrigin | Mode::PausedMidSong => {
                    candidate
                        .preview_stream_handoff_with_policy_and_report(
                            &mut predecessor,
                            128,
                            None,
                            &mut |_| Ok(()),
                            true,
                            false,
                        )
                        .expect("paused Main VST3 insert preview must succeed");
                    let cursor = predecessor.clocks.arrangement_frame;
                    candidate
                        .try_inherit_state_live_from(&mut predecessor)
                        .expect("paused Main VST3 insert commit must succeed");
                    assert!(!candidate.clocks.playing);
                    assert_eq!(candidate.clocks.arrangement_frame, cursor);
                    candidate.apply(SessionPlaybackCommand::Play).unwrap();
                }
                Mode::PlayingConfirmedCut => {
                    let mut unapproved =
                        prepare_playback(f.editor.project(), &f.media, candidate_instances);
                    unapproved.handoff_policy.require_continuous_insert = true;
                    assert_eq!(
                        unapproved.try_inherit_state_live_from(&mut predecessor),
                        Err(SessionPlaybackError::DeviceInsertNeedsConfirmation)
                    );
                    let cursor = predecessor.performance_frame();
                    candidate
                        .preview_stream_device_insert(&mut predecessor, 128, 256, true, &mut |_| {
                            Ok(())
                        })
                        .expect("project the cut without advancing committed delay history");
                    assert_eq!(predecessor.performance_frame(), cursor);
                    predecessor
                        .render_with_foreign_processors(
                            &mut [[0.0; 2]; 128],
                            None,
                            None,
                            None,
                            &mut runner,
                        )
                        .unwrap();
                    predecessor.set_playing_at_device_insert_cut(false);
                    candidate
                        .preview_stream_device_insert(&mut predecessor, 0, 256, true, &mut |_| {
                            Ok(())
                        })
                        .expect("revalidate the actual held cut");
                    candidate
                        .try_inherit_state_at_device_insert_cut(&mut predecessor)
                        .expect("confirmed Main VST3 insert cut must succeed");
                    candidate.set_playing_at_device_insert_cut(true);
                }
            }

            let mut after_runner = RecordingForeignRunner::new();
            let mut after = [[0.0; 2]; 16];
            candidate
                .render_with_foreign_processors(&mut after, None, None, None, &mut after_runner)
                .unwrap();
            let expected: BTreeSet<(u64, u64)> = if insert_before_first {
                [
                    (inserted.value(), 2),
                    (existing_a.value(), 2),
                    (existing_b.value(), 2),
                ]
                .into_iter()
                .collect()
            } else {
                [
                    (existing_a.value(), 1),
                    (inserted.value(), 2),
                    (existing_b.value(), 2),
                ]
                .into_iter()
                .collect()
            };
            assert_eq!(after_runner.seen, expected);
        }
    }
}

#[test]
fn return_insert_before_existing_vst3_with_refreshed_bindings_succeeds_paused_and_at_confirmed_cut()
{
    for insert_before_first in [true, false] {
        for mode in [
            Mode::StoppedOrigin,
            Mode::PausedMidSong,
            Mode::PlayingConfirmedCut,
        ] {
            let mut f = fixture(&[&[]], 4096);
            let track = f.editor.project().tracks()[0].id();
            let Created::ReturnTrack(bus) = f
                .editor
                .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                    name: "r".into(),
                }))
                .unwrap()
            else {
                panic!("return track");
            };
            f.editor
                .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
                    track,
                    return_track: bus,
                    gain: 0.5,
                }))
                .unwrap();
            let Created::Device(existing_a) = f
                .editor
                .execute(Command::from(
                    hex_project::DeviceCommand::InsertReturnDevice {
                        return_track: bus,
                        before: None,
                        state: state(19).unwrap(),
                    },
                ))
                .unwrap()
            else {
                panic!("first return vst3");
            };
            let Created::Device(existing_b) = f
                .editor
                .execute(Command::from(
                    hex_project::DeviceCommand::InsertReturnDevice {
                        return_track: bus,
                        before: None,
                        state: state(19).unwrap(),
                    },
                ))
                .unwrap()
            else {
                panic!("second return vst3");
            };
            let owner = ProcessorChainOwner::Return(bus.value());
            let id_a = ProcessorInstanceIdentity::new(owner, existing_a.value()).unwrap();
            let id_b = ProcessorInstanceIdentity::new(owner, existing_b.value()).unwrap();
            let mut predecessor = prepare_playback(
                f.editor.project(),
                &f.media,
                vec![(id_a, 3, 1), (id_b, 3, 1)],
            );

            let mut runner = RecordingForeignRunner::new();
            if !matches!(mode, Mode::StoppedOrigin) {
                predecessor.apply(SessionPlaybackCommand::Play).unwrap();
                let mut block = [[0.0; 2]; 8];
                predecessor
                    .render_with_foreign_processors(&mut block, None, None, None, &mut runner)
                    .unwrap();
                if matches!(mode, Mode::PausedMidSong) {
                    predecessor.apply(SessionPlaybackCommand::Pause).unwrap();
                }
            }
            assert!(!predecessor.return_chains[0].committed_range_is_quiescent(0..2));

            let before = Some(if insert_before_first {
                existing_a
            } else {
                existing_b
            });
            let Created::Device(inserted) = f
                .editor
                .execute(Command::from(
                    hex_project::DeviceCommand::InsertReturnDevice {
                        return_track: bus,
                        before,
                        state: state(19).unwrap(),
                    },
                ))
                .unwrap()
            else {
                panic!("inserted return vst3");
            };
            let id_inserted = ProcessorInstanceIdentity::new(owner, inserted.value()).unwrap();
            let candidate_instances = if insert_before_first {
                vec![(id_inserted, 3, 2), (id_a, 3, 2), (id_b, 3, 2)]
            } else {
                vec![(id_a, 3, 1), (id_inserted, 3, 2), (id_b, 3, 2)]
            };
            let mut candidate =
                prepare_playback(f.editor.project(), &f.media, candidate_instances.clone());
            candidate.handoff_policy.require_continuous_insert = true;

            match mode {
                Mode::StoppedOrigin | Mode::PausedMidSong => {
                    candidate
                        .preview_stream_handoff_with_policy_and_report(
                            &mut predecessor,
                            128,
                            None,
                            &mut |_| Ok(()),
                            true,
                            false,
                        )
                        .expect("paused Return VST3 insert preview must succeed");
                    let cursor = predecessor.clocks.arrangement_frame;
                    candidate
                        .try_inherit_state_live_from(&mut predecessor)
                        .expect("paused Return VST3 insert commit must succeed");
                    assert!(!candidate.clocks.playing);
                    assert_eq!(candidate.clocks.arrangement_frame, cursor);
                    candidate.apply(SessionPlaybackCommand::Play).unwrap();
                }
                Mode::PlayingConfirmedCut => {
                    let mut unapproved =
                        prepare_playback(f.editor.project(), &f.media, candidate_instances);
                    unapproved.handoff_policy.require_continuous_insert = true;
                    assert_eq!(
                        unapproved.try_inherit_state_live_from(&mut predecessor),
                        Err(SessionPlaybackError::DeviceInsertNeedsConfirmation)
                    );
                    predecessor.set_playing_at_device_insert_cut(false);
                    candidate
                        .try_inherit_state_at_device_insert_cut(&mut predecessor)
                        .expect("confirmed Return VST3 insert cut must succeed");
                    candidate.set_playing_at_device_insert_cut(true);
                }
            }

            let mut after_runner = RecordingForeignRunner::new();
            let mut after = [[0.0; 2]; 16];
            candidate
                .render_with_foreign_processors(&mut after, None, None, None, &mut after_runner)
                .unwrap();
            let expected: BTreeSet<(u64, u64)> = if insert_before_first {
                [
                    (inserted.value(), 2),
                    (existing_a.value(), 2),
                    (existing_b.value(), 2),
                ]
                .into_iter()
                .collect()
            } else {
                [
                    (existing_a.value(), 1),
                    (inserted.value(), 2),
                    (existing_b.value(), 2),
                ]
                .into_iter()
                .collect()
            };
            assert_eq!(after_runner.seen, expected);
        }
    }
}

#[test]
fn main_insert_before_existing_vst3_reusing_stale_downstream_binding_refuses() {
    let mut f = fixture(&[&[]], 4096);
    let Created::Device(existing) = f
        .editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: state(19).unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("main vst3");
    };
    let id_existing =
        ProcessorInstanceIdentity::new(ProcessorChainOwner::Main, existing.value()).unwrap();
    let mut predecessor = prepare_playback(f.editor.project(), &f.media, vec![(id_existing, 3, 1)]);
    predecessor.apply(SessionPlaybackCommand::Play).unwrap();
    let mut runner = RecordingForeignRunner::new();
    let mut block = [[0.0; 2]; 8];
    predecessor
        .render_with_foreign_processors(&mut block, None, None, None, &mut runner)
        .unwrap();
    predecessor.apply(SessionPlaybackCommand::Pause).unwrap();

    let Created::Device(inserted) = f
        .editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: Some(existing),
                state: state(19).unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("inserted main vst3");
    };
    let id_inserted =
        ProcessorInstanceIdentity::new(ProcessorChainOwner::Main, inserted.value()).unwrap();
    // Stale reuse of epoch 1 for `existing` despite a newly inserted upstream
    // latency stage shifts `existing`'s input clock and must be refused.
    let mut candidate = prepare_playback(
        f.editor.project(),
        &f.media,
        vec![(id_inserted, 3, 2), (id_existing, 3, 1)],
    );
    candidate.handoff_policy.require_continuous_insert = true;
    assert_eq!(
        candidate.try_inherit_state_live_from(&mut predecessor),
        Err(SessionPlaybackError::LatencyLayoutChanged)
    );
}

#[test]
fn mix_before_powered_off_main_limiter_keeps_the_downstream_foreign_processor_live() {
    let mut f = fixture(&[&[]], 4096);
    let native =
        |name| crate::default_native_device_state(DeviceTypeId::from_static(name)).unwrap();
    let mut insert = |state| {
        let Created::Device(id) = f
            .editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state,
                },
            ))
            .unwrap()
        else {
            panic!("insert main")
        };
        id
    };
    let limiter = insert(native("hex.limiter"));
    insert(native("hex.saturator"));
    let plugin = insert(state(19).unwrap());
    f.editor
        .execute(Command::from(
            hex_project::DeviceCommand::ToggleDeviceBypass { device: limiter },
        ))
        .unwrap();
    let id = ProcessorInstanceIdentity::new(ProcessorChainOwner::Main, plugin.value()).unwrap();
    let mut old = prepare_playback(f.editor.project(), &f.media, vec![(id, 256, 1)]);
    old.apply(SessionPlaybackCommand::Play).unwrap();
    let mut block = [[0.0; 2]; 128];
    let mut runner = RecordingForeignRunner::new();
    for _ in 0..4 {
        old.render_with_foreign_processors(&mut block, None, None, None, &mut runner)
            .unwrap();
    }
    f.editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: Some(limiter),
                state: native("hex.utility"),
            },
        ))
        .unwrap();
    let mut next = prepare_playback(f.editor.project(), &f.media, vec![(id, 256, 2)]);
    next.handoff_policy.require_continuous_insert = true;
    next.preview_stream_device_insert(&mut old, 128, 128, true, &mut |_| Ok(()))
        .expect("prepare fade");
    old.render_with_foreign_processors(&mut block, None, None, None, &mut runner)
        .unwrap();
    old.set_playing_at_device_insert_cut(false);
    next.preview_stream_device_insert(&mut old, 0, 128, true, &mut |_| Ok(()))
        .expect("validate cut");
    next.try_inherit_state_at_device_insert_cut(&mut old)
        .expect("install Mix");
    assert_eq!(next.performance_frame(), 640);
    next.set_playing_at_device_insert_cut(true);
    let mut after = RecordingForeignRunner::new();
    next.render_with_foreign_processors(&mut block, None, None, None, &mut after)
        .unwrap();
    assert_eq!(after.seen, BTreeSet::from([(plugin.value(), 2)]));
}
