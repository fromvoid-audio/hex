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
