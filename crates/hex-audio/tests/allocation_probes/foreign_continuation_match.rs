//! Callback-side foreign configuration matching uses no allocation or frees.
use hex_audio::prepared;
use hex_devices::SineTable;
use hex_engine::{
    Audio, Frame, PlaybackCommand, PreparedRevision, TimedTransportCommand, playback::Playback,
};
use hex_lattice::{
    DevicePreparationContext, ForeignConfigurationContinuation, NativeDeviceDefinition,
    NativeDeviceRegistry, NativeInstrumentClock, NativeRuntimeChain, PreparedProcessorFactory,
    PreparedRuntimeInstance, ProcessorChainOwner, ProcessorInstanceIdentity, StereoMatrix,
    foreign::ForeignProcessorNode, foreign::ForeignProcessors, foreign::PreparedForeignProcessor,
};
use hex_lattice_contract::{
    CLAP_DEVICE_TYPE_ID, DeviceContractError, DeviceTypeId, ForeignProcessorBinding,
    NativeDeviceMetadata, NativeDeviceState, ParameterDescriptor, ParameterId, ParameterValue,
    VST3_DEVICE_TYPE_ID,
};
use hex_plugin_host::clap::{ClapDrainLedger, ClapSessionError};
use hex_plugin_state::clap::{
    ClapBinaryIdentity, ClapIdentity, ClapState, decode as decode_clap_state,
    encode as encode_clap_state,
};
use hex_project::{Command, Created, Editor, Project};
use std::{collections::BTreeMap, hint::black_box, sync::Arc};

#[test]
fn exact_foreign_continuation_comparison_is_allocation_free() {
    let binding = ForeignProcessorBinding {
        root: 1,
        instance: 17,
        graph: 2,
        epoch: 3,
    };
    let previous =
        Arc::new(NativeDeviceState::new(VST3_DEVICE_TYPE_ID, 1, vec![1; 256 * 1024]).unwrap());
    let candidate =
        Arc::new(NativeDeviceState::new(VST3_DEVICE_TYPE_ID, 1, vec![2; 256 * 1024]).unwrap());
    let identity = ProcessorInstanceIdentity::new(ProcessorChainOwner::Main, 17).unwrap();
    let prepared = PreparedForeignProcessor::new(8, 3, 16)
        .unwrap()
        .with_binding(binding)
        .unwrap();
    let chain = |state| {
        NativeRuntimeChain::new_prepared(vec![PreparedRuntimeInstance {
            modulation: None,
            automation: Default::default(),
            meter: Default::default(),
            owner: ProcessorChainOwner::Main,
            device_id: 17,
            device_type: VST3_DEVICE_TYPE_ID,
            matrix: StereoMatrix::identity(),
            bypassed: false,
            sample_rate: 48_000,
            configuration: Some(state),
            definition: Some(PreparedProcessorFactory::Foreign(prepared)),
        }])
        .unwrap()
    };
    let old = chain(Arc::clone(&previous));
    let next = chain(Arc::clone(&candidate));
    let proof =
        ForeignConfigurationContinuation::new(identity, binding, &previous, &candidate).unwrap();
    let mut matched = false;
    let measured = allocation_counter::measure(|| {
        matched = black_box(&old).configuration_matches_range_with_foreign_continuation(
            black_box(&next),
            0..1,
            black_box(&proof),
        );
    });
    assert!(matched);
    assert_eq!(
        (
            measured.count_total,
            measured.bytes_total,
            measured.count_current,
            measured.bytes_current
        ),
        (0, 0, 0, 0),
    );
}

fn clap_envelope(payload: &[u8]) -> NativeDeviceState {
    encode_clap_state(ClapState {
        identity: ClapIdentity {
            plugin_id: "org.hex.test.clap-gain",
            profile: "stereo-effect",
            binary: ClapBinaryIdentity {
                executable_sha256: [0x22; 32],
                info_sha256: [0x33; 32],
            },
        },
        state: Some(payload),
    })
    .expect("valid HXCL state")
}

struct ClapEffectDef {
    expected: ProcessorInstanceIdentity,
    binding: ForeignProcessorBinding,
}

impl NativeDeviceMetadata for ClapEffectDef {
    fn type_id(&self) -> DeviceTypeId {
        CLAP_DEVICE_TYPE_ID
    }
    fn state_version(&self) -> u32 {
        1
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &[]
    }
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        Ok(clap_envelope(&[1, 2, 3, 4]))
    }
    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        decode_clap_state(state).map_err(|_| DeviceContractError::MalformedState)?;
        Ok(state.clone())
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

impl NativeDeviceDefinition for ClapEffectDef {
    fn prepare_matrix(
        &self,
        state: &NativeDeviceState,
    ) -> Result<StereoMatrix, DeviceContractError> {
        self.migrate_state(state)?;
        Ok(StereoMatrix::identity())
    }
    fn prepare_instance_runtime_factory(
        &self,
        identity: ProcessorInstanceIdentity,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Option<PreparedProcessorFactory>, DeviceContractError> {
        self.migrate_state(state)?;
        if identity != self.expected || context.sample_rate != 48_000 {
            return Err(DeviceContractError::InvalidId);
        }
        let facts = PreparedForeignProcessor::new(16, 0, 16)?.with_binding(self.binding)?;
        Ok(Some(PreparedProcessorFactory::Foreign(facts)))
    }
}

#[derive(Default)]
struct ClapGainEndpoint {
    processed_frames: usize,
    rejected: bool,
}

impl ForeignProcessors for ClapGainEndpoint {
    fn process_segment(
        &mut self,
        node: ForeignProcessorNode<'_>,
        _offset: usize,
        frames: &mut [Frame],
        _clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        if node.device_type != CLAP_DEVICE_TYPE_ID {
            return Err(DeviceContractError::ForeignProcessingUnavailable);
        }
        for frame in frames.iter_mut() {
            frame[0] *= 0.5;
            frame[1] *= 0.5;
        }
        self.processed_frames += frames.len();
        Ok(())
    }
    fn reject_callback(&mut self) {
        self.rejected = true;
    }
}

#[test]
fn clap_foreign_continuation_and_drain_ledger_are_allocation_free() {
    let binding = ForeignProcessorBinding {
        root: 3,
        instance: 41,
        graph: 5,
        epoch: 7,
    };
    let previous = Arc::new(clap_envelope(&vec![0x11; 256 * 1024]));
    let candidate = Arc::new(clap_envelope(&vec![0x22; 256 * 1024]));
    let identity = ProcessorInstanceIdentity::new(ProcessorChainOwner::Main, 41).unwrap();
    let prepared = PreparedForeignProcessor::new(16, 4, 32)
        .unwrap()
        .with_binding(binding)
        .unwrap();
    let chain = |state| {
        NativeRuntimeChain::new_prepared(vec![PreparedRuntimeInstance {
            modulation: None,
            automation: Default::default(),
            meter: Default::default(),
            owner: ProcessorChainOwner::Main,
            device_id: 41,
            device_type: CLAP_DEVICE_TYPE_ID,
            matrix: StereoMatrix::identity(),
            bypassed: false,
            sample_rate: 48_000,
            configuration: Some(state),
            definition: Some(PreparedProcessorFactory::Foreign(prepared)),
        }])
        .unwrap()
    };
    let old = chain(Arc::clone(&previous));
    let next = chain(Arc::clone(&candidate));
    let proof =
        ForeignConfigurationContinuation::new(identity, binding, &previous, &candidate).unwrap();

    let mut matched = false;
    let mut ledger = ClapDrainLedger::new(512);
    let mut overflow = Ok(());
    let measured = allocation_counter::measure(|| {
        matched = black_box(&old).configuration_matches_range_with_foreign_continuation(
            black_box(&next),
            0..1,
            black_box(&proof),
        );
        for _ in 0..4 {
            ledger
                .record_block(true, 128)
                .expect("within bounded CLAP tail");
        }
        overflow = ledger.record_block(true, 1);
    });
    assert!(matched);
    assert_eq!(ledger.remaining_tail_frames(), 0);
    assert_eq!(overflow, Err(ClapSessionError::DrainCeilingExceeded));
    assert_eq!(
        (
            measured.count_total,
            measured.bytes_total,
            measured.count_current,
            measured.bytes_current
        ),
        (0, 0, 0, 0),
    );
}

#[test]
fn clap_prepared_effect_renders_and_retires_off_callback_without_allocating() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Imported { track, asset, .. } = editor
        .execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrack {
                name: "clap-src".into(),
                path: "memory/clap-src.wav".into(),
                source_sample_rate: 48_000,
                source_frames: 256,
                playback_frames: 256,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            },
        ))
        .unwrap()
    else {
        panic!("expected imported audio track");
    };
    let Created::Device(device_id) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: clap_envelope(&[9, 8, 7, 6]),
        }))
        .unwrap()
    else {
        panic!("expected inserted CLAP device");
    };
    let identity = ProcessorInstanceIdentity::new(
        ProcessorChainOwner::Track(track.value()),
        device_id.value(),
    )
    .unwrap();
    let binding = ForeignProcessorBinding {
        root: 1,
        instance: device_id.value(),
        graph: 1,
        epoch: 1,
    };
    let definition = ClapEffectDef {
        expected: identity,
        binding,
    };
    let defs: [&dyn NativeDeviceDefinition; 1] = [&definition];
    let registry = NativeDeviceRegistry::new(&defs).unwrap();
    let media = BTreeMap::from([(asset, Audio::new(48_000, vec![[0.5, -0.5]; 256]).unwrap())]);
    let revision = Arc::new(
        PreparedRevision::prepare_with_effect_registry(
            editor.project(),
            &media,
            Arc::new(SineTable::new()),
            None,
            &registry,
        )
        .unwrap(),
    );

    // 1. Offline/prepared zero-allocation render verifies real CLAP foreign PCM path.
    let mut playback = Playback::from_prepared(Arc::clone(&revision));
    let mut endpoint = ClapGainEndpoint::default();
    let mut output = [[0.0f32; 2]; 32];
    let commands = [TimedTransportCommand {
        offset: 0,
        command: PlaybackCommand::PlayFrom(0),
    }];
    let mut render_result = Ok(());
    let render_alloc = allocation_counter::measure(|| {
        render_result = playback.render_with_timed_transport_and_foreign_processors(
            &mut output,
            &commands,
            &mut endpoint,
        );
    });
    assert!(render_result.is_ok());
    assert!(!endpoint.rejected);
    assert_eq!(endpoint.processed_frames, 32);
    assert_eq!(&output[..16], &[[0.0, 0.0]; 16]);
    assert_eq!(&output[16..], &[[0.25, -0.25]; 16]);
    assert_eq!(
        (
            render_alloc.count_total,
            render_alloc.bytes_total,
            render_alloc.count_current,
            render_alloc.bytes_current
        ),
        (0, 0, 0, 0)
    );

    // 2. Ordinary native callback channel refuses unattached foreign CLAP bindings
    // (fail-closed guard), while removing the device via Undo publishes, installs,
    // and retires off-callback with zero callback allocations or drops.
    let (mut control, mut callback) = prepared::channel(48_000).unwrap();
    let refused = control.publish(Playback::from_prepared(revision));
    assert!(
        refused.is_err(),
        "unattached foreign CLAP binding must not silently admit on ordinary native callback"
    );

    assert!(editor.undo());
    let native_revision = Arc::new(
        PreparedRevision::prepare_with_effect_registry(
            editor.project(),
            &media,
            Arc::new(SineTable::new()),
            None,
            &registry,
        )
        .unwrap(),
    );
    control
        .publish(Playback::from_prepared(native_revision))
        .unwrap();
    let mut cb_out = [[0.0f32; 2]; 32];
    let cb_install = allocation_counter::measure(|| {
        callback.begin_block();
        let _ = callback.render(&mut cb_out);
    });
    assert_eq!(
        (
            cb_install.count_total,
            cb_install.bytes_total,
            cb_install.count_current,
            cb_install.bytes_current
        ),
        (0, 0, 0, 0)
    );

    control.request_shutdown();
    let cb_shutdown = allocation_counter::measure(|| {
        callback.begin_block();
        let _ = callback.render(&mut cb_out);
    });
    assert_eq!(
        (
            cb_shutdown.count_total,
            cb_shutdown.bytes_total,
            cb_shutdown.count_current,
            cb_shutdown.bytes_current
        ),
        (0, 0, 0, 0)
    );

    let mut reclaimed = 0;
    let reclaim_info = allocation_counter::measure(|| reclaimed = control.reclaim());
    assert_eq!(reclaimed, 1);
    assert_eq!(reclaim_info.count_total, 0);
    assert!(reclaim_info.count_current < 0);
    assert!(reclaim_info.bytes_current < 0);
}
