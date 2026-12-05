//! Unit tests for streaming page demand and decode failure notification.
use super::current_read_failure;
use hex_engine::{ScalarSourceKey, StreamSourceKey};
use hex_stream::{StreamFailure, StreamFailureKind};

#[test]
fn only_current_audio_decode_failures_notify() {
    let mut model =
        hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 1).unwrap();
    let hex_project::Created::Asset(asset) = model
        .execute(hex_project::Command::from(
            hex_project::ClipCommand::AddAsset {
                path: "read-policy.wav".into(),
                sample_rate: 48_000,
                frames: 1,
            },
        ))
        .unwrap()
    else {
        panic!("asset")
    };
    let audio = StreamSourceKey::new(1, asset).into();
    let scalar = ScalarSourceKey::new(1, 2, 3).unwrap().into();
    for (key, kind, demanded, expected) in [
        (audio, StreamFailureKind::DecodeFailed, true, true),
        (audio, StreamFailureKind::DecodeFailed, false, false),
        (scalar, StreamFailureKind::DecodeFailed, true, false),
        (audio, StreamFailureKind::SourceChanged, true, false),
        (audio, StreamFailureKind::CapacityExhausted, true, false),
        (audio, StreamFailureKind::Cancelled, true, false),
        (audio, StreamFailureKind::UnknownSource, true, false),
    ] {
        assert_eq!(
            current_read_failure(
                StreamFailure {
                    key,
                    page_index: 0,
                    kind
                },
                demanded
            ),
            expected
        );
    }
}

#[test]
fn foreign_tail_source_busy_refuses_instead_of_retrying_forever() {
    use super::super::view::Correlation;
    use super::{StateView, StreamInstall, Workspace};
    use hex_devices::SineTable;
    use hex_engine::native_device_resources::{PreparedDeviceResources, ResidentDeviceAssets};
    use hex_engine::playback::Playback;
    use hex_engine::{
        AudioSourceContext, PlaybackAction, PlaybackCommand, PlaybackHandoffError,
        PreparedRevision, SessionPlaybackError, StreamedSourceMetadata,
    };
    use hex_lattice::{
        DevicePreparationContext, NativeDeviceDefinition, NativeDeviceRegistry, OutputTail,
        PreparedProcessorFactory, ProcessorChainOwner, ProcessorInstanceIdentity, StereoMatrix,
        foreign::PreparedForeignProcessor,
    };
    use hex_lattice_contract::{
        DeviceContractError, DeviceTypeId, ForeignProcessorBinding, NativeDeviceMetadata,
        NativeDeviceState, ParameterDescriptor, ParameterId, ParameterValue,
    };
    use hex_project::{Command, Created, Editor, Project};
    use hex_stream::{ProtectionRole, ReadinessArtifact};
    use std::collections::BTreeMap;
    use std::sync::{Arc, atomic::AtomicBool};

    const KIND: DeviceTypeId = DeviceTypeId::from_static("test.foreign.stream.busy");
    struct ForeignDef {
        identity: ProcessorInstanceIdentity,
        binding: ForeignProcessorBinding,
    }
    impl NativeDeviceMetadata for ForeignDef {
        fn type_id(&self) -> DeviceTypeId {
            KIND
        }
        fn state_version(&self) -> u32 {
            1
        }
        fn descriptors(&self) -> &'static [ParameterDescriptor] {
            &[]
        }
        fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
            NativeDeviceState::new(KIND, 1, vec![1])
        }
        fn migrate_state(
            &self,
            value: &NativeDeviceState,
        ) -> Result<NativeDeviceState, DeviceContractError> {
            Ok(value.clone())
        }
        fn read_parameter(
            &self,
            _: &NativeDeviceState,
            _: ParameterId,
        ) -> Result<ParameterValue, DeviceContractError> {
            Err(DeviceContractError::UnknownParameter)
        }
        fn patch_parameter(
            &self,
            _: &NativeDeviceState,
            _: ParameterId,
            _: ParameterValue,
        ) -> Result<NativeDeviceState, DeviceContractError> {
            Err(DeviceContractError::UnknownParameter)
        }
    }
    impl NativeDeviceDefinition for ForeignDef {
        fn prepare_matrix(
            &self,
            _: &NativeDeviceState,
        ) -> Result<StereoMatrix, DeviceContractError> {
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
            _: &NativeDeviceState,
            _: &DevicePreparationContext<'_>,
        ) -> Result<Option<PreparedProcessorFactory>, DeviceContractError> {
            if identity != self.identity {
                return Err(DeviceContractError::InvalidId);
            }
            let prepared = PreparedForeignProcessor::new(8, 0, 16)?
                .with_binding(self.binding)?
                .with_output_tail(OutputTail::Unbounded);
            Ok(Some(PreparedProcessorFactory::Foreign(prepared)))
        }
    }

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 1).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "audio".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    let Created::Asset(asset) = editor
        .execute(Command::from(hex_project::ClipCommand::AddAsset {
            path: "clip.wav".into(),
            sample_rate: 48_000,
            frames: 4096,
        }))
        .unwrap()
    else {
        panic!("asset");
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::PlaceClip {
            track,
            asset,
            start: 0,
            duration: 4096,
            source_offset: 0,
            source_length: 4096,
            looping: false,
        }))
        .unwrap();
    let Created::Device(device) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: NativeDeviceState::new(KIND, 1, vec![1]).unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("device");
    };
    let identity =
        ProcessorInstanceIdentity::new(ProcessorChainOwner::Main, device.value()).unwrap();
    let binding = ForeignProcessorBinding {
        root: 1,
        instance: device.value(),
        graph: 1,
        epoch: 1,
    };
    let def = ForeignDef { identity, binding };
    let defs: [&dyn NativeDeviceDefinition; 1] = [&def];
    let registry = NativeDeviceRegistry::new(&defs).unwrap();
    let key = StreamSourceKey::new(2, asset);
    let metadata = StreamedSourceMetadata::new(
        key,
        48_000,
        48_000,
        4096,
        4096,
        hex_project::IDENTITY_CONVERSION,
        [2; 32],
    )
    .unwrap();
    let sources = BTreeMap::from([(
        asset,
        hex_engine::compile::PreparedAudioSource::Streamed(Arc::new(metadata)),
    )]);
    let cancel = AtomicBool::new(false);
    let sine = Arc::new(SineTable::new());
    let resources = PreparedDeviceResources::prepare_on_control(
        &ResidentDeviceAssets::default(),
        editor.project(),
        1 << 20,
        &cancel,
    )
    .unwrap();
    let compile = |project: &Project| {
        let transforms = hex_engine::audio_transform::AudioTransformPreparation::default();
        let revision = PreparedRevision::prepare_with_prepared_audio_sources_device_resources_and_effect_registry(
            project,
            &sources,
            key.generation(),
            hex_engine::PreparedDeviceResourcesInputs {
                sine_table: Arc::clone(&sine),
                previous_session: None,
                transforms: &transforms,
                resources: &resources,
                max_scan_frames: 100_000,
                cancel: &cancel,
            },
            &registry,
            None,
        )
        .unwrap();
        Playback::try_from_prepared_with_device_resources(Arc::new(revision), &resources).unwrap()
    };

    let mut previous = compile(editor.project());
    previous
        .try_apply_action(PlaybackAction::Transport(PlaybackCommand::Play))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceState {
                device,
                state: NativeDeviceState::new(KIND, 1, vec![2]).unwrap(),
            },
        ))
        .unwrap();
    let mut candidate = compile(editor.project());

    let old_context = AudioSourceContext {
        project_generation: 2,
        editor_revision: 1,
    };
    let new_context = AudioSourceContext {
        project_generation: 2,
        editor_revision: 2,
    };
    let mut old_workspace = None;
    let mut old_view = StateView {
        runtime: Some(previous.stream_playback(old_context)),
        streaming: &mut old_workspace,
        domain_refs: [None; 2],
        context_generation: 2,
        correlation: Correlation {
            root: 1,
            owner: ReadinessArtifact::Ordinary { publication: 1 },
        },
    };
    let mut candidate_workspace = Some(Workspace::prepare(8).unwrap());
    let mut candidate_view = StateView {
        runtime: Some(candidate.stream_playback(new_context)),
        streaming: &mut candidate_workspace,
        domain_refs: [None; 2],
        context_generation: 2,
        correlation: Correlation {
            root: 1,
            owner: ReadinessArtifact::Ordinary { publication: 2 },
        },
    };
    let mut domains = [None, None];
    let mut install = StreamInstall {
        domains: &mut domains,
        pending_play: false,
        command_prefix: 0,
        frames: 256,
        fenced_restart: false,
        foreign_continuation: false,
        confirmed_fade: None,
        tempo_cut: None,
    };

    // A live conflicting foreign endpoint is not transient: streamed demand
    // must refuse it immediately so the callback can reject the publication
    // and release publication_pending instead of retrying forever.
    let result = candidate_view.prepare_stream_window(
        Some(&mut old_view),
        &mut install,
        ProtectionRole::Candidate,
    );
    assert!(
        result.is_err(),
        "conflicting live foreign endpoint must be refused, not deferred: {result:?}"
    );
    assert_eq!(
        candidate_workspace
            .as_mut()
            .unwrap()
            .take_handoff_diagnostic(),
        Some(PlaybackHandoffError::Session(
            SessionPlaybackError::ForeignTailSourceBusy
        ))
    );
}
