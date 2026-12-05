//! Actual private offline sources held stopped while their one graph is compiled.
use super::*;
use hex_plugin_host::{
    native::Quiescent,
    protocol::{PresentationLatency, PresentationPlan},
};

/// One original offline SDK lease and its reserved next epoch. This preparation
/// owns no live Root slot and cannot publish a graph or callback endpoint. The
/// compiler borrows only its validated source-derived configuration; completion
/// resumes this same lease before creating the final paired worker/callback.
/// Zero-PCM quiescence adopts settled SDK latency and tail facts before graph
/// planning, while resume still refuses any post-planning timing change.
pub struct OfflineEffectPreparation {
    source: Quiescent,
    renewal: NativeEffectRenewal,
    configuration: Configuration,
    max_data_bytes: usize,
    bytes: usize,
    authored: Option<AuthoredSelection>,
    bypassed: bool,
}

fn adopt_quiescent_prepared(
    previous: PreparedForeignProcessor,
    facts: hex_plugin_host::protocol::Facts,
    next_binding: Binding,
) -> Result<PreparedForeignProcessor, &'static str> {
    let bridge = previous.bridge_latency_frames();
    let output_tail = if facts.tail_frames == u32::MAX {
        hex_lattice::OutputTail::Unbounded
    } else {
        hex_lattice::OutputTail::Finite {
            max_tail_frames: u64::from(facts.tail_frames) + u64::from(bridge),
        }
    };
    let mut prepared = PreparedForeignProcessor::new(
        previous.quantum_frames(),
        facts.algorithmic_latency_frames,
        bridge,
    )
    .map_err(|_| "offline vst3 latency overflow")?;
    if previous.is_instrument_profile() {
        prepared = prepared.with_instrument_profile();
    }
    let prepared = prepared
        .with_output_tail(output_tail)
        .with_binding(next_binding)
        .map_err(|_| "offline vst3 binding invalid")?;
    if prepared.total_latency_frames() > hex_engine::compensation::MAX_COMPENSATION_FRAMES {
        return Err("offline vst3 latency exceeds graph limit");
    }
    Ok(prepared)
}

fn adjusted_original_bytes(
    original_bytes: usize,
    previous: PreparedForeignProcessor,
    adopted: PreparedForeignProcessor,
) -> Option<usize> {
    let previous_dry =
        (previous.total_latency_frames() as usize).checked_mul(std::mem::size_of::<[f32; 2]>())?;
    let adopted_dry =
        (adopted.total_latency_frames() as usize).checked_mul(std::mem::size_of::<[f32; 2]>())?;
    original_bytes.checked_add(adopted_dry.saturating_sub(previous_dry))
}

fn cancel_quiescent(source: Quiescent, reason: &str) -> String {
    match source.cancel_and_reap_on_control() {
        Ok(_) => reason.into(),
        Err(cleanup) => format!("{reason} · {cleanup}"),
    }
}

impl OfflineEffectPreparation {
    pub(super) fn from_effect_on_control(
        effect: NativeEffect,
        max_data_bytes: usize,
        authored: Option<AuthoredSelection>,
        bypassed: bool,
    ) -> Result<Self, String> {
        let mut configuration = effect.callback.inner.configuration.clone();
        let original_bytes = effect
            .constructor_storage_on_control()
            .and_then(|s| s.data_bytes())
            .ok_or("offline vst3 storage unavailable")?;
        let (source, renewal) = effect
            .into_quiescent_on_control()
            .map_err(|e| e.finish_on_control().to_string())?;
        if source.completed_blocks() != 0 || source.configuration().binding.root != u64::MAX {
            return Err(cancel_quiescent(
                source,
                "offline vst3 preparation changed before graph planning",
            ));
        }
        let Some(next_epoch) = configuration.binding.epoch.checked_add(1) else {
            return Err(cancel_quiescent(source, "offline vst3 epoch exhausted"));
        };
        configuration.binding.epoch = next_epoch;
        let previous_prepared = configuration.prepared;
        let adopted = match adopt_quiescent_prepared(
            previous_prepared,
            source.facts(),
            configuration.binding,
        ) {
            Ok(prepared) => prepared,
            Err(reason) => return Err(cancel_quiescent(source, reason)),
        };
        configuration.prepared = adopted;
        let Some(final_original_bytes) =
            adjusted_original_bytes(original_bytes, previous_prepared, adopted)
        else {
            return Err(cancel_quiescent(source, "offline vst3 storage unavailable"));
        };
        let Some(bytes) = source
            .retained_storage_on_control()
            .and_then(|s| s.data_bytes.checked_add(std::mem::size_of::<Self>()))
            .and_then(|bytes| {
                final_original_bytes
                    .checked_add(std::mem::size_of::<NativeEffect>())
                    .and_then(|original| original.checked_add(std::mem::size_of::<Self>()))
                    .map(|original| bytes.max(original))
            })
        else {
            return Err(cancel_quiescent(source, "offline vst3 storage unavailable"));
        };
        Ok(Self {
            source,
            renewal,
            configuration,
            max_data_bytes,
            bytes,
            authored,
            bypassed,
        })
    }
    pub(super) fn configuration(&self) -> Result<&Configuration, DeviceContractError> {
        let original = self.source.configuration().binding;
        let current = self.configuration.binding;
        if original != self.renewal.binding
            || original.root != u64::MAX
            || current.root != original.root
            || current.instance != original.instance
            || current.graph != original.graph
            || original.epoch.checked_add(1) != Some(current.epoch)
            || self.source.completed_blocks() != 0
        {
            return Err(DeviceContractError::ForeignProcessingUnavailable);
        }
        Ok(&self.configuration)
    }
    pub fn prepared(&self) -> PreparedForeignProcessor {
        self.configuration.prepared
    }
    pub fn finite_tail_frames(&self) -> Option<u64> {
        match self.configuration.prepared.output_tail() {
            hex_lattice::OutputTail::Finite { max_tail_frames } => Some(max_tail_frames),
            hex_lattice::OutputTail::Unbounded => None,
        }
    }
    /// Conservative listed control storage across stopped and final owners;
    /// external plugin memory remains outside this DATA accounting.
    pub fn retained_data_bytes(&self) -> usize {
        self.bytes
    }
    pub fn prepare_revision_on_control(
        sources: &[Self],
        compile: &mut dyn FnMut(
            &hex_engine::AudioCandidateEffects<'_, '_>,
        )
            -> Result<hex_engine::PreparedRevision, hex_engine::Invalid>,
    ) -> Result<hex_engine::PreparedRevision, String> {
        let definition = NativeEffectDefinition::from_offline_preparations(sources)
            .map_err(|e| e.to_string())?;
        hex_engine::AudioCandidateEffects::with_host_definitions(&[&definition], compile)
            .map_err(|e| e.to_string())
    }
    fn presentation(
        &self,
        observation: &hex_engine::PreparedPlaybackObservation,
    ) -> Result<PresentationPlan, String> {
        if observation.sample_rate() != self.configuration.sample_rate {
            return Err("offline vst3 graph rate differs".into());
        }
        if self.bypassed {
            return Ok(PresentationPlan::AllowUnknown);
        }
        let Some(stage) = observation.processor_latency(
            self.configuration.identity.device_id(),
            hex_plugin_state::TYPE_ID,
        ) else {
            // Source-resource stages without a graph projection retain the old
            // explicit unknown mode; no physical/device value is guessed.
            return Ok(PresentationPlan::AllowUnknown);
        };
        if stage.stage_frames == 0 && self.prepared().total_latency_frames() != 0 {
            return Ok(PresentationPlan::AllowUnknown); // host-bypassed stage
        }
        if stage.stage_frames != self.prepared().total_latency_frames() {
            return Err("offline vst3 graph latency differs".into());
        }
        let output_frames = stage
            .downstream_frames
            .checked_add(self.prepared().bridge_latency_frames())
            .ok_or("offline vst3 presentation overflow")?;
        Ok(PresentationPlan::Known(PresentationLatency {
            input_frames: stage.upstream_frames,
            output_frames,
        }))
    }
    fn resume_on_control(
        self,
        presentation: PresentationPlan,
        is_cancelled: impl FnMut() -> bool,
    ) -> Result<
        (
            hex_plugin_host::native::Prepared,
            NativeEffectRenewal,
            usize,
        ),
        String,
    > {
        let instance = self
            .source
            .resume_with_plan_while_on_control(
                self.configuration.binding,
                presentation,
                is_cancelled,
            )
            .map_err(|e| e.to_string())?;
        Ok((instance, self.renewal, self.max_data_bytes))
    }
    /// Complete on control after the sole graph compilation and before any
    /// rendering. File boundaries contribute zero hardware frames; the copied
    /// host bridge belongs downstream of the SDK output, never its own DSP.
    pub fn complete_on_control(
        self,
        observation: &hex_engine::PreparedPlaybackObservation,
        is_cancelled: impl FnMut() -> bool,
    ) -> Result<NativeEffect, String> {
        let presentation = self.presentation(observation)?;
        let identity = self.configuration.identity;
        let authored = self.authored.clone();
        let (instance, renewal, limit) = self.resume_on_control(presentation, is_cancelled)?;
        NativeEffect::prepare_with_renewal_on_control(
            identity,
            instance,
            limit,
            authored.as_ref().map(AuthoredSelection::parameters),
            Some(renewal),
            authored
                .as_ref()
                .and_then(AuthoredSelection::dense_parameter),
        )
        .map_err(|e| e.finish_on_control().to_string())
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use hex_plugin_host::protocol::Facts;

    fn facts(latency: u32, tail: u32) -> Facts {
        Facts {
            algorithmic_latency_frames: latency,
            tail_frames: tail,
            note_expression: Default::default(),
            presentation_available: false,
            restored: true,
        }
    }

    #[test]
    fn adopt_quiescent_prepared_updates_latency_and_tail_before_graph_planning() {
        let initial_binding = Binding {
            root: u64::MAX,
            instance: 7,
            graph: 1,
            epoch: 1,
        };
        let next_binding = Binding {
            epoch: 2,
            ..initial_binding
        };
        let base = PreparedForeignProcessor::new(256, 0, 512)
            .unwrap()
            .with_instrument_profile()
            .with_output_tail(hex_lattice::OutputTail::Finite {
                max_tail_frames: 515,
            })
            .with_binding(initial_binding)
            .unwrap();

        let finite_growth = adopt_quiescent_prepared(base, facts(64, 19), next_binding).unwrap();
        assert_eq!(finite_growth.quantum_frames(), 256);
        assert_eq!(finite_growth.bridge_latency_frames(), 512);
        assert_eq!(finite_growth.processor_latency_frames(), 64);
        assert_eq!(finite_growth.total_latency_frames(), 576);
        assert!(finite_growth.is_instrument_profile());
        assert_eq!(finite_growth.binding(), Some(next_binding));
        assert_eq!(
            finite_growth.output_tail(),
            hex_lattice::OutputTail::Finite {
                max_tail_frames: 531
            }
        );

        let unbounded =
            adopt_quiescent_prepared(finite_growth, facts(16, u32::MAX), next_binding).unwrap();
        assert_eq!(unbounded.processor_latency_frames(), 16);
        assert_eq!(unbounded.output_tail(), hex_lattice::OutputTail::Unbounded);

        let back_to_finite =
            adopt_quiescent_prepared(unbounded, facts(0, 3), next_binding).unwrap();
        assert_eq!(
            back_to_finite.output_tail(),
            hex_lattice::OutputTail::Finite {
                max_tail_frames: 515
            }
        );

        let over_limit = hex_engine::compensation::MAX_COMPENSATION_FRAMES;
        assert_eq!(
            adopt_quiescent_prepared(base, facts(over_limit, 0), next_binding),
            Err("offline vst3 latency exceeds graph limit")
        );
        assert_eq!(
            adopt_quiescent_prepared(base, facts(u32::MAX, 0), next_binding),
            Err("offline vst3 latency overflow")
        );
    }

    #[test]
    fn adjusted_original_bytes_covers_dry_buffer_growth_without_shrinking() {
        let initial = PreparedForeignProcessor::new(256, 10, 512).unwrap();
        let larger = PreparedForeignProcessor::new(256, 74, 512).unwrap();
        let smaller = PreparedForeignProcessor::new(256, 0, 512).unwrap();
        let frame_bytes = std::mem::size_of::<[f32; 2]>();

        assert_eq!(
            adjusted_original_bytes(4096, initial, larger),
            Some(4096 + 64 * frame_bytes)
        );
        assert_eq!(adjusted_original_bytes(4096, initial, smaller), Some(4096));
        assert_eq!(adjusted_original_bytes(usize::MAX, initial, larger), None);
    }
}

crate::include_vst3_sdk_tests! {
#[cfg(test)]
mod tests {
    use super::*;
    use hex_lattice::ProcessorChainOwner;
    use hex_project::{Command, Created, Editor, Project};
    use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

    #[test]
    #[ignore = "explicit source-bound original SDK helpers required"]
    fn actual_offline_source_adopts_changed_tail_before_graph_planning() {
        const CHILD: &str = "HEX_AUDIO_OFFLINE_TAIL_CHILD";
        if std::env::var_os(CHILD).is_none() {
            for (before, after) in [(3_u32, 3_u32), (3, 19), (3, u32::MAX), (u32::MAX, 3)] {
                let output = std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        std::thread::current().name().unwrap(),
                        "--ignored",
                    ])
                    .env(CHILD, "1")
                    .env("HEX_ORIGINAL_TAIL_FRAMES", before.to_string())
                    .env("HEX_ORIGINAL_TAIL_WHEN_QUIESCENT", after.to_string())
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "tail {before} -> {after}: {}\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            return;
        }
        let binding = Binding {
            root: u64::MAX,
            instance: 2,
            graph: 1,
            epoch: 1,
        };
        let instance = crate::plugin_worker::native_tests::original_instance_for_binding(binding);
        let effect = NativeEffect::prepare_on_control(
            ProcessorInstanceIdentity::new(ProcessorChainOwner::Main, 2).unwrap(),
            instance,
        )
        .unwrap();
        let bridge = u64::from(effect.prepared().bridge_latency_frames());
        let expected_tail_frames = std::env::var("HEX_ORIGINAL_TAIL_WHEN_QUIESCENT")
            .unwrap()
            .parse::<u32>()
            .unwrap();
        let expected_finite_tail =
            (expected_tail_frames != u32::MAX).then_some(u64::from(expected_tail_frames) + bridge);
        let stage =
            OfflineEffectPreparation::from_effect_on_control(effect, usize::MAX, None, false)
                .unwrap();
        assert_eq!(stage.finite_tail_frames(), expected_finite_tail);
        assert_eq!(stage.source.facts().tail_frames, expected_tail_frames);
        assert_eq!(stage.source.completed_blocks(), 0);
        let terminal = stage.source.retire_on_control().unwrap();
        assert!(terminal.status.success());
        assert_eq!(terminal.terminal.unwrap().blocks, 0);
    }

    #[test]
    #[ignore = "explicit source-bound original SDK helpers required"]
    fn actual_offline_graph_ports_exclude_own_dsp_and_keep_original_zero_pcm_sources() {
        if std::env::var_os("HEX_AUDIO_OFFLINE_PORTS_CHILD").is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    std::thread::current().name().unwrap(),
                    "--ignored",
                    "--nocapture",
                ])
                .env("HEX_AUDIO_OFFLINE_PORTS_CHILD", "1")
                .env("HEX_ORIGINAL_INSTANCE_VARIANT", "37")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
            return;
        }
        let receipt = PathBuf::from(std::env::var_os("HEX_VST3_MACOS_RECEIPT").unwrap());
        let module = receipt
            .parent()
            .unwrap()
            .join("hex-vst3-host.app/Contents/Resources/fixtures/processing.vst3");
        let cid = [
            0x48, 0x45, 0x58, 0x50, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12,
        ];
        let source = hex_plugin_host::native::Source::inspect_on_control(
            &module,
            "Contents/MacOS/fixture",
            hex_plugin_state::ClassId::new(cid).unwrap(),
        )
        .unwrap();
        let identity = source.identity();
        let hex = |v: [u8; 32]| v.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let code = hex(identity.binary.executable_sha256);
        let info = hex(identity.binary.info_sha256);
        let mut component = b"HXPS".to_vec();
        component.extend(3_u32.to_le_bytes());
        component.extend(1_f32.to_le_bytes());
        component.extend(48000_f64.to_le_bytes());
        component.extend([2, 2, 0, 0]);
        component.extend([0; 8]);
        let state = hex_plugin_state::encode(hex_plugin_state::State {
            identity,
            component: Some(&component),
            controller: None,
        })
        .unwrap();
        let build = hex_plugin_worker::macos::build_identity::InstanceBuild::inspect(&PathBuf::from(
            std::env::var_os("HEX_VST3_INSTANCE_RECEIPT").unwrap(),
        ))
        .unwrap();
        let host = Hosting::from_test_build(
            build,
            hex_plugin_host::native::Limits {
                startup: std::time::Duration::from_secs(3),
                exchange: std::time::Duration::from_secs(1),
                retirement: std::time::Duration::from_secs(3),
            },
        );
        let mut editor = Editor::new(Project::new(48000).unwrap(), 32).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "source".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::ReturnTrack(bus) = editor
            .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                name: "return".into(),
            }))
            .unwrap()
        else {
            panic!("return")
        };
        editor
            .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
                track,
                return_track: bus,
                gain: 1.0,
            }))
            .unwrap();
        let owners = [
            ProcessorChainOwner::Track(track.value()),
            ProcessorChainOwner::Track(track.value()),
            ProcessorChainOwner::Return(bus.value()),
            ProcessorChainOwner::Main,
        ];
        let mut stages = Vec::new();
        for owner in owners {
            let command = match owner {
                ProcessorChainOwner::Track(_) => Command::from(hex_project::DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state: state.clone(),
                }),
                ProcessorChainOwner::Return(_) => Command::from(hex_project::DeviceCommand::InsertReturnDevice {
                    return_track: bus,
                    before: None,
                    state: state.clone(),
                }),
                _ => Command::from(hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state: state.clone(),
                }),
            };
            let Created::Device(id) = editor.execute(command).unwrap() else {
                panic!("device")
            };
            stages.push(
                host.prepare_offline_effect_on_control(OfflineEffectRequest {
                    selection: EffectSelection {
                        module: &module,
                        executable: "Contents/MacOS/fixture",
                        cid,
                        executable_sha256: &code,
                        info_sha256: &info,
                    },
                    owner,
                    device_id: id.value(),
                    sample_rate: 48000,
                    profile: PluginProfile::Effect,
                    state: &state,
                    authored: None,
                    bypassed: false,
                })
                .unwrap(),
            );
        }
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let resources =
            hex_engine::native_device_resources::PreparedDeviceResources::prepare_on_control(
                &Default::default(),
                editor.project(),
                1_000_000,
                &cancel,
            )
            .unwrap();
        let mut compiles = 0;
        let revision =
            OfflineEffectPreparation::prepare_revision_on_control(&stages, &mut |effects| {
                compiles += 1;
                effects.prepare_registered_revision(
                    editor.project(),
                    &BTreeMap::new(),
                    Arc::new(hex_devices::SineTable::new()),
                    None,
                    &Default::default(),
                    &resources,
                    0,
                    &cancel,
                    None,
                )
            })
            .unwrap();
        assert_eq!(compiles, 1);
        let observation =
            hex_engine::PreparedPlaybackObservation::prepare_on_control(&revision).unwrap();
        assert_eq!(observation.main_latency().unwrap().arrival_frames, 2060);
        for (mut stage, (input_frames, output_frames)) in
            stages
                .into_iter()
                .zip([(0, 2057), (515, 1542), (1030, 1027), (1545, 512)])
        {
            stage.bypassed = true;
            assert_eq!(
                stage.presentation(&observation).unwrap(),
                PresentationPlan::AllowUnknown
            );
            stage.bypassed = false;
            let plan = stage.presentation(&observation).unwrap();
            assert_eq!(
                plan,
                PresentationPlan::Known(PresentationLatency {
                    input_frames,
                    output_frames
                })
            );
            let child = stage.source.child_id_on_control();
            let binding = stage.configuration.binding;
            let listed_bytes = stage.retained_data_bytes();
            assert!(
                listed_bytes
                    >= stage
                        .source
                        .retained_storage_on_control()
                        .unwrap()
                        .data_bytes
                        + std::mem::size_of::<OfflineEffectPreparation>()
            );
            let prepared = stage.prepared();
            let effect = stage.complete_on_control(&observation, || false).unwrap();
            assert!(
                effect
                    .constructor_storage_on_control()
                    .unwrap()
                    .data_bytes()
                    .unwrap()
                    + std::mem::size_of::<NativeEffect>()
                    <= listed_bytes
            );
            assert_eq!(effect.prepared(), prepared);
            assert_eq!(effect.binding(), binding);
            let (stopped, _) = effect.into_quiescent_on_control().unwrap();
            assert_eq!(stopped.child_id_on_control(), child);
            let (stopped, captured) = stopped.capture_state_retained_on_control().unwrap();
            let decoded = hex_plugin_state::decode(&captured).unwrap();
            let bytes = decoded.component.unwrap();
            assert_eq!(
                u32::from_le_bytes(bytes[24..28].try_into().unwrap()),
                input_frames
            );
            assert_eq!(
                u32::from_le_bytes(bytes[28..32].try_into().unwrap()),
                output_frames
            );
            assert_eq!(stopped.completed_blocks(), 0);
            if output_frames == 512 {
                let binding = stopped.configuration().binding;
                let error = stopped
                    .resume_with_plan_while_on_control(
                        Binding {
                            epoch: binding.epoch + 1,
                            ..binding
                        },
                        plan,
                        || true,
                    )
                    .err()
                    .unwrap();
                assert!(error.to_string().contains("cancel"));
            } else {
                let retired = stopped.retire_on_control().unwrap();
                assert!(retired.status.success());
                assert_eq!(retired.terminal.unwrap().blocks, 0);
            }
        }
    }
}
}
