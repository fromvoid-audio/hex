use super::*;

mod publication_readiness_tests {
    use super::*;

    #[test]
    fn reports_only_the_current_output_and_preserves_reservation_state() {
        let submission = ResidentRuntimeLoop {
            output_identity: 7,
            audio_revision: 12,
            source_context: None,
            source_origin: hex_session::service::ResidentSourceOrigin::ClipPlayStartPreview,
            section_loop: None,
        };
        assert_eq!(
            classify_publication(8, 11, None, true, Some(submission)),
            ResidentPublicationReadiness::Idle {
                output_identity: 8,
                applied_revision: 11,
                publication_in_flight: true,
            },
        );
        assert_eq!(
            classify_publication(7, 11, Some(10), true, Some(submission)),
            ResidentPublicationReadiness::Pending {
                submission,
                applied_revision: 11,
                publication_in_flight: true,
            },
        );
        assert_eq!(
            classify_publication(7, 11, Some(12), true, Some(submission)),
            ResidentPublicationReadiness::Refused {
                submission,
                applied_revision: 11,
                publication_in_flight: true,
            },
        );
        for in_flight in [true, false] {
            assert_eq!(
                classify_publication(7, 12, Some(12), in_flight, Some(submission)),
                ResidentPublicationReadiness::Applied {
                    submission,
                    publication_in_flight: in_flight,
                },
            );
        }
    }
}

#[cfg(test)]
mod powered_off_tests {
    use super::*;
    #[test]
    fn queued_or_replaced_sources_cannot_borrow_an_older_off_identity() {
        let source = hex_audio::prepared::AppliedAudioSource {
            context: AudioSourceContext {
                project_generation: 2,
                editor_revision: 3,
            },
            audio_revision: 4,
            output_identity: 5,
        };
        let mut resident = Resident::default();
        let main = hex_audio::prepared::NativeProcessorIdentity::new(
            hex_engine::ProcessorChainOwner::Main,
            7,
        )
        .unwrap();
        resident.powered_off_sources[0] = Some((source, main));
        // A queued/refused On does not alter the still-applied predecessor's fact.
        assert_eq!(resident.powered_off_main(source), Some(7));
        for replaced in [
            hex_audio::prepared::AppliedAudioSource {
                audio_revision: 6,
                ..source
            },
            hex_audio::prepared::AppliedAudioSource {
                output_identity: 8,
                ..source
            },
            hex_audio::prepared::AppliedAudioSource {
                context: AudioSourceContext {
                    editor_revision: 9,
                    ..source.context
                },
                ..source
            },
            hex_audio::prepared::AppliedAudioSource {
                context: AudioSourceContext {
                    project_generation: 10,
                    ..source.context
                },
                ..source
            },
        ] {
            assert_eq!(resident.powered_off_main(replaced), None);
        }
        resident.retain_applied_off(Some(source));
        resident.powered_off_sources[0] = None;
        assert_eq!(resident.powered_off_main(source), Some(7));
        resident.retain_applied_off(Some(hex_audio::prepared::AppliedAudioSource {
            audio_revision: 11,
            ..source
        }));
        assert_eq!(resident.powered_off_main(source), None);
    }
}

#[cfg(test)]
mod live_parameter_preview_tests {
    use super::*;
    use hex_devices::eq::{EqState, Node, NodeId, NodeParameter};
    use hex_engine::Audio;
    use hex_project::{Command, Created, Editor, Project};
    use hex_session::device_gesture::{GestureKey, ParameterValue};
    use std::collections::BTreeMap;
    use std::sync::atomic::Ordering::Acquire;

    #[test]
    fn resident_applies_zero_swap_eq_live_preview_and_clears_without_bumping_revision() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Imported { track, asset, .. } = editor
            .execute(Command::from(
                hex_project::ClipCommand::ImportPreparedAudioTrack {
                    name: "eq-live".into(),
                    path: "memory/eq-live.wav".into(),
                    source_sample_rate: 48_000,
                    source_frames: 8192,
                    playback_frames: 8192,
                    conversion_version: hex_project::IDENTITY_CONVERSION,
                },
            ))
            .unwrap()
        else {
            panic!("track");
        };
        let node_id = NodeId::new(1).unwrap();
        let mut eq_state = EqState::default();
        eq_state
            .nodes
            .push(Node::new(node_id, 1_000.0, 0.0, 0).unwrap());
        eq_state.next_node_id = 2;
        let Created::Device(device) = editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: eq_state.encode().unwrap(),
            }))
            .unwrap()
        else {
            panic!("eq");
        };

        let signal: Vec<[f32; 2]> = (0..8192)
            .map(|i| {
                let p = i as f32 * 0.31;
                [p.sin() * 0.2, p.cos() * -0.2]
            })
            .collect();
        let media = BTreeMap::from([(asset, Audio::new(48_000, signal).unwrap())]);
        let prepared = Arc::new(
            hex_engine::PreparedRevision::prepare(
                editor.project(),
                &media,
                Arc::new(hex_devices::SineTable::new()),
                None,
            )
            .unwrap(),
        );
        let playback = Playback::try_from_prepared_with_session(Arc::clone(&prepared)).unwrap();

        let (mut control, mut callback) = hex_audio::prepared::channel(48_000).unwrap();
        let context = AudioSourceContext {
            project_generation: 1,
            editor_revision: 1,
        };
        control
            .configure_device_resource_publication_on_control(
                hex_engine::AudioStorageLedgerReservation {
                    data_rows: 512,
                    handle_rows: 256,
                    root_rows: 128,
                    max_retained_bytes: 32_000_000,
                    max_construction_peak_bytes: 32_000_000,
                },
            )
            .unwrap();
        let rev = control
            .publish_with_admission_and_source_on_control(
                playback,
                hex_audio::prepared::PublicationPolicy::InheritRuntime,
                context,
                |_| Ok::<(), ()>(()),
            )
            .unwrap();
        assert_eq!(rev, 1);
        control.command(hex_engine::PlaybackCommand::Play).unwrap();

        let mut resident = Resident::default();

        // Warm up baseline rendered signal.
        let mut block = [[0.0_f32; 2]; 256];
        let mut baseline_rms = 0.0_f32;
        for _ in 0..8 {
            callback.begin_block();
            callback.render(&mut block).unwrap();
            let energy: f32 = block.iter().map(|f| f[0] * f[0]).sum();
            baseline_rms = (energy / block.len() as f32).sqrt();
        }
        assert!(baseline_rms > 0.05, "baseline signal must be audible");
        let rev_before = control.status.applied_revision.load(Acquire);
        assert_eq!(rev_before, 1);

        // Apply paired EQ live preview through Resident::set_live_parameter_preview.
        let freq = node_id.parameter(NodeParameter::Frequency).unwrap();
        let gain = node_id.parameter(NodeParameter::Gain).unwrap();
        let key = GestureKey {
            generation: 1,
            token: 1,
        };
        let batch = hex_engine::build_live_parameter_preview_batch(
            editor.project(),
            Some(prepared.as_ref()),
            device,
            &[
                (freq, ParameterValue::Float(2_400.0)),
                (gain, ParameterValue::Float(12.0)),
            ],
        )
        .unwrap()
        .expect("live preview batch");
        assert!(resident.set_live_parameter_preview(&mut control, context, key, batch));
        assert!(resident.has_live_parameter_preview(key));

        let mut boosted_rms = 0.0_f32;
        for _ in 0..8 {
            callback.begin_block();
            callback.render(&mut block).unwrap();
            let energy: f32 = block.iter().map(|f| f[0] * f[0]).sum();
            boosted_rms = (energy / block.len() as f32).sqrt();
        }
        assert!(
            boosted_rms > baseline_rms * 1.4,
            "zero-swap live preview must audibly boost signal (baseline={baseline_rms}, boosted={boosted_rms})"
        );
        assert_eq!(
            control.status.applied_revision.load(Acquire),
            rev_before,
            "live preview updates must not increment applied_revision"
        );

        // Clear restores canonical audio smoothly with zero applied_revision increments.
        assert!(resident.clear_live_parameter_preview(Some(&mut control), context, key));
        assert!(!resident.has_live_parameter_preview(key));
        let mut restored_rms = 0.0_f32;
        for _ in 0..10 {
            callback.begin_block();
            callback.render(&mut block).unwrap();
            let energy: f32 = block.iter().map(|f| f[0] * f[0]).sum();
            restored_rms = (energy / block.len() as f32).sqrt();
        }
        assert!(
            (restored_rms - baseline_rms).abs() < 0.02,
            "clear must restore canonical RMS (baseline={baseline_rms}, restored={restored_rms})"
        );
        assert_eq!(
            control.status.applied_revision.load(Acquire),
            rev_before,
            "clear must not increment applied_revision"
        );
    }
}
