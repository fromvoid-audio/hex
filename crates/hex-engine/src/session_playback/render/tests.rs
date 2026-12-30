//! Render clock observation and native parameter input transaction tests.

#[cfg(test)]
mod observed_page_tests {
    use super::super::*;
    #[test]
    fn instrument_clock_exposes_nonzero_performance_across_content_loop_positions() {
        use hex_lattice::NativeInstrumentClock;
        let project = hex_project::Project::new(48_000).unwrap();
        let timing = crate::PreparedTempoMap::prepare(project.tempo_map().clone(), 48_000).unwrap();
        let clock = InstrumentClock {
            arrangement: None,
            timing: &timing,
            start: 96_000,
        };
        assert_eq!(clock.performance_frame_at_offset(256), Some(96_256));
        assert_eq!(clock.transport_is_running(), Some(true));
        assert_eq!(clock.arrangement_frame_at_offset(0), None);
        assert_eq!(
            clock.beat_at_offset(256),
            timing.frame_to_beat(96_256).ok().map(|b| b.raw())
        );
        let exhausted = InstrumentClock {
            arrangement: None,
            timing: &timing,
            start: u64::MAX,
        };
        assert_eq!(exhausted.performance_frame_at_offset(1), None);
    }
    struct NoPages {
        accesses: usize,
    }
    impl MediaPages for NoPages {
        fn page(
            &mut self,
            _: crate::StreamSourceKey,
            _: u64,
        ) -> Option<crate::BorrowedMediaPage<'_>> {
            self.accesses += 1;
            None
        }
        fn request_page(&mut self, _: crate::StreamSourceKey, _: u64) {
            self.accesses += 1;
        }
    }
    #[test]
    fn observed_pages_clock_exhaustion_rolls_back_before_provider_or_observer() {
        let project = hex_project::Project::new(48_000).unwrap();
        let revision = Arc::new(
            PreparedRevision::prepare(
                &project,
                &std::collections::BTreeMap::new(),
                Arc::new(crate::SineTable::new()),
                None,
            )
            .unwrap(),
        );
        let mut runtime = SessionPlayback::new(Arc::clone(&revision)).unwrap();
        runtime.apply(SessionPlaybackCommand::Play).unwrap();
        // Fault-inject the otherwise impractical end of a lifetime clock. No
        // production seam or new state/ownership behavior is introduced.
        runtime.clocks.performance_frame = u64::MAX - 1;
        let before = (
            runtime.clocks.performance_frame,
            runtime.clocks.arrangement_frame,
            runtime.route_state.generation,
            runtime.clocks.playing,
        );
        let owners = Arc::strong_count(&revision);
        let mut pages = NoPages { accesses: 0 };
        let mut output = [[9.0; 2]; 2];
        let mut observed = 0;
        assert_eq!(
            runtime.render_with_pages_and_post_node_observer(
                &mut output,
                &mut pages,
                Some(&mut |_, _, _: &[Frame]| observed += 1)
            ),
            Err(SessionPlaybackError::ArithmeticOverflow)
        );
        assert_eq!(output, [[0.0; 2]; 2]);
        assert_eq!(
            (
                runtime.clocks.performance_frame,
                runtime.clocks.arrangement_frame,
                runtime.route_state.generation,
                runtime.clocks.playing
            ),
            before
        );
        assert_eq!(pages.accesses, 0);
        assert_eq!(observed, 0);
        assert_eq!(Arc::strong_count(&revision), owners);
        assert!(
            !runtime.handoff_policy.candidate_admission_open,
            "existing render-attempt admission closure remains"
        );
    }
}

#[cfg(test)]
mod native_input_transaction_tests {
    use super::super::*;
    use hex_lattice::{NativeTransientOperation, NativeTransientValue};
    use hex_lattice_contract::{DeviceAutomationTarget, NativeDeviceMetadata, ParameterValue};

    struct RefuseCapture(usize);
    impl CaptureSink for RefuseCapture {
        fn selects(&self, _: OutputCaptureId) -> bool {
            true
        }
        fn add(
            &mut self,
            _: OutputCaptureId,
            _: usize,
            _: &[Frame],
        ) -> Result<(), SessionPlaybackError> {
            self.0 += 1;
            Err(SessionPlaybackError::DeviceRuntime)
        }
    }

    #[test]
    fn native_input_late_capture_refusal_discards_application_and_retries_pristine_dsp() {
        let definition = &hex_devices::utility::UTILITY_DEFINITION;
        let state = definition
            .patch_parameter(
                &definition.default_state().unwrap(),
                hex_devices::utility::parameter::DC_REMOVE,
                ParameterValue::Bool(true),
            )
            .unwrap();
        let id = hex_devices::utility::parameter::GAIN;
        let target = DeviceAutomationTarget::Parameter(id);
        let (mut runtime, _) =
            crate::session_playback::native_parameter_input::tests::fixture_with_state(
                0,
                target,
                None,
                state.clone(),
            );
        let (mut pristine, _) =
            crate::session_playback::native_parameter_input::tests::fixture_with_state(
                0, target, None, state,
            );
        let operation = NativeTransientOperation::Set(NativeTransientValue::Parameter {
            id,
            value: ParameterValue::Float(2.0),
        });
        runtime.set_native_parameter_input(operation).unwrap();
        pristine.set_native_parameter_input(operation).unwrap();
        let mut output = [[9.0; 2]; 16];
        let mut capture = RefuseCapture(0);
        assert!(
            runtime
                .render_internal::<dyn MediaPages>(
                    &mut output,
                    None,
                    None,
                    Some(&mut capture),
                    None
                )
                .is_err()
        );
        assert_eq!(capture.0, 1, "refuse after the actual target was processed");
        assert_eq!(output, [[0.0; 2]; 16]);
        assert_eq!(
            (
                runtime.clocks.performance_frame,
                runtime.clocks.arrangement_frame
            ),
            (0, 0)
        );
        assert!(runtime.take_native_parameter_application().is_none());
        runtime.render(&mut output).unwrap();
        let mut expected = [[0.0; 2]; 16];
        pristine.render(&mut expected).unwrap();
        assert_eq!(output, expected);
        assert_ne!(
            output[0], output[15],
            "fixture must exercise retained filter history"
        );
        let applied = runtime.take_native_parameter_application().unwrap();
        assert_eq!(
            (applied.performance_frame, applied.arrangement_frame),
            (0, 0)
        );
    }
}
