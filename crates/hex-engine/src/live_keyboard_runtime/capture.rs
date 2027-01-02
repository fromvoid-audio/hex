//! Runtime-local accepted transitions. Staging has no delivery authority.
use super::*;
use crate::midi_capture::*;

impl ComputerKeyboardRuntime {
    pub(crate) fn has_recording_monitor(&self) -> bool {
        !self.lease_detached
            && !self.faulted
            && self.capture.is_some()
            && !self.midi_capture_active()
            && self.input.lease().is_some_and(|input| {
                input.is_output_bound() && !input.is_cancelled() && !input.is_note_audition()
            })
    }

    pub(crate) fn midi_capture_active(&self) -> bool {
        self.capture
            .as_ref()
            .is_some_and(|capture| capture.is_active())
    }
    /// Held notes and note identities must continue too, or a note pressed
    /// before the handoff could never be closed in the take.
    pub(crate) fn can_carry_capture_from(&self, previous: &Self) -> bool {
        self.capture.is_some()
            && previous.midi_capture_active()
            && self.requests_preservation_from(previous)
            && self.can_preserve_from(previous)
    }
    pub(crate) fn validate_capture_input(
        &self,
        binding: MidiCaptureBinding,
        clock: Option<&KeyboardActivationClock>,
    ) -> bool {
        let Some(input) = self.input.lease() else {
            return false;
        };
        let Some(output) = input.output_activation.as_ref() else {
            return false;
        };
        if input.is_cancelled()
            || self.lease_detached
            || self.faulted
            || input.is_note_audition()
            || input.native_activation.is_some()
            || self.track != binding.track
            || self.instrument_id != Some(binding.device)
            || output.epoch.load(Acquire) != binding.output_epoch
            || !output.clock.permits(binding.output_epoch)
            || clock.is_some_and(|clock| !input.bound_to_clock(clock))
        {
            return false;
        }
        match binding.hardware {
            Some(token) => {
                input
                    .live_notes
                    .as_ref()
                    .is_some_and(|live| live.same_current_activation(token))
                    && input.live_output_epoch.load(Acquire) == binding.output_epoch
            }
            None => input
                .live_notes
                .as_ref()
                .is_none_or(|live| live.is_cancelled()),
        }
    }
    pub(crate) fn arm_capture(
        &mut self,
        binding: MidiCaptureBinding,
        clock: &KeyboardActivationClock,
        route: usize,
        latency_frames: u64,
    ) -> Result<(), Invalid> {
        if !self.validate_capture_input(binding, Some(clock))
            || self.midi_capture_active()
            || self.capture.is_none()
        {
            return Err(Invalid("midi capture input is unavailable or stale"));
        }
        let queue = self
            .input
            .lease()
            .and_then(|input| input.ordered_keys.as_ref())
            .ok_or(Invalid("midi recording input was not prepared"))?;
        queue.accept(binding.keys, binding.output_epoch)?;
        let capture = self
            .capture
            .as_mut()
            .ok_or(Invalid("midi capture storage is unavailable"))?;
        capture.invalidate();
        capture.bind(binding);
        capture.active = true;
        capture.faulted = None;
        capture.route = route;
        capture.first_occurrence = self.next_id;
        capture.latency_frames = latency_frames;
        Ok(())
    }
    pub(crate) fn capture_finish_fault(&self, take_id: u64) -> Option<MidiCaptureFault> {
        let capture = self.capture.as_ref().filter(|capture| {
            capture
                .binding
                .is_some_and(|binding| binding.take_id == take_id)
        })?;
        if let Some(fault) = capture.faulted {
            return Some(fault);
        }
        let binding = capture.binding?;
        let input = self.input.lease()?;
        if input
            .ordered_keys
            .as_ref()
            .is_some_and(|queue| queue.faulted(binding.keys))
            || binding.hardware.is_some_and(|token| {
                input
                    .live_notes()
                    .is_some_and(|live| live.activation_rejected(token))
            })
        {
            return Some(MidiCaptureFault::Capacity);
        }
        (!self.validate_capture_input(binding, None)).then_some(MidiCaptureFault::InputChanged)
    }
    pub(crate) fn capture_render(
        &self,
        take_id: u64,
    ) -> Result<Option<MidiCaptureRender<'_>>, Invalid> {
        self.capture
            .as_ref()
            .map_or(Ok(None), |capture| capture.render(take_id))
    }
    pub(crate) fn finish_capture(&mut self, take_id: u64) -> Result<(), Invalid> {
        let capture = self
            .capture
            .as_mut()
            .filter(|capture| {
                capture
                    .binding
                    .is_some_and(|binding| binding.take_id == take_id)
            })
            .ok_or(Invalid("midi capture take is stale"))?;
        if capture.faulted.is_some() {
            return Err(Invalid("midi capture was interrupted"));
        }
        capture.active = false;
        capture.invalidate();
        Ok(())
    }
    pub(crate) fn hide_capture_render(&mut self) {
        if let Some(capture) = &mut self.capture {
            capture.begin_render();
        }
    }
    pub(crate) fn fail_capture(&mut self, fault: MidiCaptureFault) {
        if let Some(capture) = &mut self.capture {
            if capture.active {
                capture.fail(fault);
            } else {
                capture.invalidate();
            }
        }
    }
    pub(super) fn capture_voice_changes(
        &mut self,
        before: &[Option<Voice>; VOICES],
        live_event: Option<LiveNoteEvent>,
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
    ) {
        let Some(capture) = self.capture.as_mut().filter(|capture| capture.is_active()) else {
            return;
        };
        let Some(binding) = capture.binding else {
            capture.fail(MidiCaptureFault::InputChanged);
            return;
        };
        let Some(frame) = clock.and_then(|clock| clock.performance_frame_at_offset(0)) else {
            capture.fail(MidiCaptureFault::Clock);
            return;
        };
        let first_occurrence = capture.first_occurrence;
        // Only occurrences admitted since Arm participate. Already-held monitor
        // notes retain phase and their later release does not invent a take onset.
        for voice in before
            .iter()
            .flatten()
            .filter(|voice| voice.id > first_occurrence && voice.gate.is_none())
        {
            // A new note may already have taken a voice released in this span.
            if !self
                .scratch
                .iter()
                .flatten()
                .any(|after| after.id == voice.id && after.gate.is_none())
                && let Some(source) = capture_source(binding, voice)
                && capture
                    .push(AcceptedMidiNote {
                        source,
                        occurrence_id: voice.id,
                        performance_frame: frame,
                        event: MidiCaptureEvent::Off,
                    })
                    .is_err()
            {
                return;
            }
        }
        for voice in self
            .scratch
            .iter()
            .flatten()
            .filter(|voice| voice.id > first_occurrence && voice.gate.is_none())
        {
            if !before.iter().flatten().any(|before| before.id == voice.id) {
                let Some(source) = capture_source(binding, voice) else {
                    continue;
                };
                let (pitch, velocity) = match voice.source {
                    VoiceSource::Physical => (
                        ((voice.token & 255) - 1) as u8,
                        ((voice.token >> 8) & 255) as u8,
                    ),
                    VoiceSource::Audition | VoiceSource::Recording => continue,
                    VoiceSource::Hardware { pitch, .. } => (pitch, (voice.sampler / 128 + 1) as u8),
                };
                if capture
                    .push(AcceptedMidiNote {
                        source,
                        occurrence_id: voice.id,
                        performance_frame: frame,
                        event: MidiCaptureEvent::On { pitch, velocity },
                    })
                    .is_err()
                {
                    return;
                }
            }
        }
        // Capture occurrence-owned per-note expression on active post-Arm hardware
        // voices without copying transient channel snapshots across notes.
        if let Some(activation) = binding.hardware {
            let expr_match = match live_event {
                Some(LiveNoteEvent::NotePitchBend {
                    channel,
                    pitch,
                    cents,
                }) if (hex_project::MIN_NOTE_PITCH_OFFSET_CENTS
                    ..=hex_project::MAX_NOTE_PITCH_OFFSET_CENTS)
                    .contains(&cents) =>
                {
                    Some((channel, pitch, MidiCaptureEvent::PitchBend { cents }))
                }
                Some(LiveNoteEvent::NoteTimbre {
                    channel,
                    pitch,
                    value,
                }) if value <= 127 => Some((channel, pitch, MidiCaptureEvent::Timbre { value })),
                Some(LiveNoteEvent::PolyPressure {
                    channel,
                    pitch,
                    value,
                }) if value <= 127 => Some((channel, pitch, MidiCaptureEvent::Pressure { value })),
                _ => None,
            };
            if let Some((channel, pitch, event)) = expr_match {
                let target = VoiceSource::Hardware { channel, pitch };
                if let Some(voice) = self.scratch.iter().flatten().find(|voice| {
                    voice.source == target && voice.gate.is_none() && voice.id > first_occurrence
                }) {
                    let _ = capture.push(AcceptedMidiNote {
                        source: MidiCaptureSource::Hardware {
                            activation,
                            channel,
                        },
                        occurrence_id: voice.id,
                        performance_frame: frame,
                        event,
                    });
                }
            }
        }
    }
}
fn capture_source(binding: MidiCaptureBinding, voice: &Voice) -> Option<MidiCaptureSource> {
    match voice.source {
        VoiceSource::Physical => Some(MidiCaptureSource::Computer {
            activation: binding.keys,
            key: voice.key as u8,
            press_token: voice.token >> 16,
        }),
        VoiceSource::Audition | VoiceSource::Recording => None,
        VoiceSource::Hardware { channel, .. } => Some(MidiCaptureSource::Hardware {
            activation: binding.hardware?,
            channel,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live_keyboard_runtime::tests::{fixture, playback};
    use crate::playback::PlaybackCommand;

    fn setup(
        hardware: bool,
    ) -> (
        hex_project::Project,
        TrackId,
        Arc<KeyboardActivationClock>,
        Arc<ComputerKeyboardInput>,
        crate::playback::Playback,
    ) {
        let (project, track) = fixture();
        let clock = Arc::new(KeyboardActivationClock::default());
        let mut input = ComputerKeyboardInput::with_output_activation(Arc::clone(&clock)).unwrap();
        if hardware {
            input = input.with_live_notes().unwrap();
        }
        let input = Arc::new(input.with_recording_support().unwrap());
        let mut runtime = playback(&project, track, &input);
        runtime.apply(PlaybackCommand::Play);
        (project, track, clock, input, runtime)
    }
    fn binding(
        project: &hex_project::Project,
        track: TrackId,
        input: &ComputerKeyboardInput,
        keys: MidiKeyActivation,
    ) -> MidiCaptureBinding {
        MidiCaptureBinding {
            take_id: 1,
            track,
            device: project.track(track).unwrap().instrument().unwrap().id(),
            sample_rate: project.sample_rate(),
            output_epoch: input.output_epoch_on_control().unwrap(),
            keys,
            hardware: input
                .live_notes()
                .map(|live| live.current_activation_on_control().unwrap()),
            first_frame: 0,
            end_frame: 48_000,
            loop_region: None,
            route: MidiCaptureRoute::Arrangement,
        }
    }
    #[test]
    fn stopped_start_keeps_an_armed_monitor_but_seeks_and_stop_revoke_it() {
        for hardware in [false, true] {
            for terminal in [PlaybackCommand::Stop, PlaybackCommand::Seek(0)] {
                let (_, _, _, input, mut runtime) = setup(hardware);
                runtime.apply(PlaybackCommand::Pause);
                assert!(!input.is_cancelled());
                runtime
                    .try_apply_declicked_action(crate::PlaybackAction::Transport(
                        PlaybackCommand::PlayFromWithNoteChase {
                            frame: 0,
                            note_chase: crate::NoteChase::On,
                            fade: crate::PlaybackStartFade::PreserveOnset,
                        },
                    ))
                    .unwrap();
                assert!(
                    !input.is_cancelled(),
                    "starting transport discarded the prepared monitor"
                );
                runtime.apply(terminal);
                assert!(input.is_cancelled());
            }
        }
    }

    #[test]
    fn arming_preserves_preheld_phase_and_short_new_press_survives_ack_delay() {
        let (project, track, clock, input, mut runtime) = setup(false);
        input.set_key(0, Some((60, 100, 1))).unwrap();
        runtime.render(&mut [[0.0; 2]; 64]).unwrap();
        let keys = input.begin_ordered_keys_on_control().unwrap();
        input.set_key(1, Some((64, 80, 2))).unwrap();
        input.set_key(1, None).unwrap();
        let mut before_arm = [[0.0; 2]; 32];
        runtime.render(&mut before_arm).unwrap();
        let instrument = hex_devices::prepare_test_instrument(48_000).unwrap();
        let held = instrument.prepare_note(60, 100).unwrap();
        for (offset, actual) in before_arm.into_iter().enumerate() {
            assert_eq!(
                actual,
                held.sample(
                    64 + offset as u64,
                    u64::MAX,
                    &hex_lattice::EMPTY_DEVICE_RESOURCES
                )
            );
        }
        let binding = binding(&project, track, &input, keys);
        let armed = runtime.arm_midi_capture(binding, &clock).unwrap();
        assert_eq!(armed.performance_frame, 96);
        let mut actual = [[0.0; 2]; 512];
        runtime.render(&mut actual).unwrap();
        let captured = runtime.midi_capture_render(1).unwrap().unwrap();
        assert_eq!(captured.frames, 512);
        assert_eq!(captured.clock, armed);
        assert_eq!(captured.events.len(), 2);
        assert_eq!(captured.events[0].performance_frame, 96);
        assert_eq!(captured.events[1].performance_frame, 97);
        assert_eq!(
            captured.events[0].event,
            MidiCaptureEvent::On {
                pitch: 64,
                velocity: 80
            }
        );
        assert_eq!(
            captured.events[0].occurrence_id,
            captured.events[1].occurrence_id
        );
        assert_eq!(
            captured.events[0].source,
            MidiCaptureSource::Computer {
                activation: keys,
                key: 1,
                press_token: 2
            }
        );
        let short = instrument.prepare_note(64, 80).unwrap();
        for (offset, actual) in actual.into_iter().enumerate() {
            let a = held.sample(
                96 + offset as u64,
                u64::MAX,
                &hex_lattice::EMPTY_DEVICE_RESOURCES,
            );
            let b = short.sample(offset as u64, 1, &hex_lattice::EMPTY_DEVICE_RESOURCES);
            assert_eq!(actual, [a[0] + b[0], a[1] + b[1]]);
        }
    }
    #[test]
    fn a_joined_quantum_keeps_notes_from_every_render_and_may_render_nothing() {
        let (project, track, clock, input, mut runtime) = setup(false);
        let keys = input.begin_ordered_keys_on_control().unwrap();
        let binding = binding(&project, track, &input, keys);
        let start = runtime.arm_midi_capture(binding, &clock).unwrap();

        runtime.begin_midi_capture_quantum();
        input.set_key(0, Some((60, 100, 1))).unwrap();
        runtime.render(&mut [[0.0; 2]; 5]).unwrap();
        input.set_key(1, Some((64, 100, 2))).unwrap();
        runtime.render(&mut [[0.0; 2]; 3]).unwrap();
        let captured = runtime.midi_capture_render(1).unwrap().unwrap();
        assert_eq!((captured.clock, captured.frames), (start, 8));
        let onsets: Vec<_> = captured
            .events
            .iter()
            .map(|note| (note.performance_frame - start.performance_frame, note.event))
            .collect();
        assert_eq!(
            onsets,
            [
                (
                    0,
                    MidiCaptureEvent::On {
                        pitch: 60,
                        velocity: 100
                    }
                ),
                (
                    5,
                    MidiCaptureEvent::On {
                        pitch: 64,
                        velocity: 100
                    }
                ),
            ]
        );

        runtime.begin_midi_capture_quantum();
        assert!(runtime.midi_capture_render(1).unwrap().is_none());
        assert_eq!(runtime.midi_capture_fault(1), None);

        runtime.begin_midi_capture_quantum();
        runtime.render(&mut [[0.0; 2]; 4]).unwrap();
        let captured = runtime.midi_capture_render(1).unwrap().unwrap();
        assert_eq!(
            captured.clock.performance_frame,
            start.performance_frame + 8
        );
        assert!(captured.events.is_empty());
    }

    #[test]
    fn finish_returns_to_desired_monitor_without_retrigger_and_stop_wins() {
        let (project, track, clock, input, mut runtime) = setup(false);
        let keys = input.begin_ordered_keys_on_control().unwrap();
        runtime
            .arm_midi_capture(binding(&project, track, &input, keys), &clock)
            .unwrap();
        input.set_key(0, Some((60, 100, 1))).unwrap();
        runtime.render(&mut [[0.0; 2]; 16]).unwrap();
        runtime.finish_midi_capture(1).unwrap();
        input.seal_ordered_keys_on_control(keys).unwrap();
        runtime.render(&mut [[0.0; 2]; 1]).unwrap();
        let mut output = [[0.0; 2]; 32];
        runtime.render(&mut output).unwrap();
        let held = hex_devices::prepare_test_instrument(48_000)
            .unwrap()
            .prepare_note(60, 100)
            .unwrap();
        for (offset, actual) in output.into_iter().enumerate() {
            assert_eq!(
                actual,
                held.sample(
                    17 + offset as u64,
                    u64::MAX,
                    &hex_lattice::EMPTY_DEVICE_RESOURCES
                )
            );
        }
        let next = input.begin_ordered_keys_on_control().unwrap();
        runtime
            .arm_midi_capture(
                MidiCaptureBinding {
                    take_id: 2,
                    ..binding(&project, track, &input, next)
                },
                &clock,
            )
            .unwrap();
        input.set_key(1, Some((64, 80, 2))).unwrap();
        clock.revoke_reserved_prefix();
        runtime.apply_priority_stop(&clock);
        assert!(runtime.finish_midi_capture(2).is_err());
        assert_eq!(
            runtime.midi_capture_fault(2),
            Some(MidiCaptureFault::InputChanged)
        );
        input.reactivate_on_control().unwrap();
        runtime.apply(PlaybackCommand::Play);
        let mut output = [[0.0; 2]; 32];
        runtime.render(&mut output).unwrap();
        assert_eq!(
            output, [[0.0; 2]; 32],
            "stale ordered attacks cannot leak after Stop"
        );
    }
    #[test]
    fn one_frame_transactions_alternate_sources_and_preserve_channel_velocity() {
        let (project, track, clock, input, mut runtime) = setup(true);
        let keys = input.begin_ordered_keys_on_control().unwrap();
        let binding = binding(&project, track, &input, keys);
        runtime.arm_midi_capture(binding, &clock).unwrap();
        let live = input.live_notes().unwrap();
        let hardware = binding.hardware.unwrap();
        for pitch in [60, 62] {
            live.publish(
                hardware,
                LiveNoteEvent::NoteOn {
                    channel: 9,
                    pitch,
                    velocity: 37,
                },
            )
            .unwrap();
        }
        input.set_key(0, Some((64, 80, 1))).unwrap();
        input.set_key(1, Some((67, 100, 2))).unwrap();
        let mut sources = Vec::new();
        for frame in 0..4 {
            runtime.render(&mut [[0.0; 2]; 1]).unwrap();
            let captured = runtime.midi_capture_render(1).unwrap().unwrap();
            assert_eq!(captured.events.len(), 1);
            assert_eq!(captured.events[0].performance_frame, frame);
            sources.push(captured.events[0].source);
            if frame % 2 == 0 {
                assert!(matches!(
                    captured.events[0].event,
                    MidiCaptureEvent::On { velocity: 37, .. }
                ));
            }
        }
        assert!(matches!(
            sources.as_slice(),
            [
                MidiCaptureSource::Hardware { channel: 9, .. },
                MidiCaptureSource::Computer { key: 0, .. },
                MidiCaptureSource::Hardware { channel: 9, .. },
                MidiCaptureSource::Computer { key: 1, .. }
            ]
        ));
    }
    #[test]
    fn rollback_hides_staging_and_preserves_both_prefixes() {
        let (project, track, clock, input, mut playback) = setup(true);
        let keys = input.begin_ordered_keys_on_control().unwrap();
        let binding = binding(&project, track, &input, keys);
        playback.arm_midi_capture(binding, &clock).unwrap();
        input.set_key(0, Some((64, 100, 1))).unwrap();
        input.set_key(0, None).unwrap();
        let live = input.live_notes().unwrap();
        live.publish(
            binding.hardware.unwrap(),
            LiveNoteEvent::NoteOn {
                channel: 3,
                pitch: 60,
                velocity: 37,
            },
        )
        .unwrap();
        let mut keyboard =
            ComputerKeyboardRuntime::prepare(&project, track, Arc::clone(&input)).unwrap();
        // Use a second isolated runtime so its Arm and transaction ownership are
        // exercised without reaching through Playback's private graph field.
        keyboard.capture.as_mut().unwrap().binding = Some(binding);
        keyboard.capture.as_mut().unwrap().active = true;
        keyboard
            .capture
            .as_mut()
            .unwrap()
            .begin(0, 0, 0, 16)
            .unwrap();
        keyboard.begin_block();
        struct Clock;
        impl hex_lattice::NativeInstrumentClock for Clock {
            fn beat_at_offset(&self, _: usize) -> Option<u64> {
                Some(0)
            }
            fn performance_frame_at_offset(&self, offset: usize) -> Option<u64> {
                Some(offset as u64)
            }
            fn transport_is_running(&self) -> Option<bool> {
                Some(true)
            }
        }
        let mut abandoned = [[0.0; 2]; 16];
        keyboard.render(&mut abandoned, Some(&Clock)).unwrap();
        keyboard.rollback();
        assert!(keyboard.capture_render(1).unwrap().is_none());
        assert_eq!(live.snapshot().unwrap().len, 1);
        assert_eq!(
            input.ordered_keys.as_ref().unwrap().snapshot().unwrap().len,
            2
        );
        keyboard
            .capture
            .as_mut()
            .unwrap()
            .begin(0, 0, 0, 16)
            .unwrap();
        keyboard.begin_block();
        let mut retry = [[0.0; 2]; 16];
        keyboard.render(&mut retry, Some(&Clock)).unwrap();
        assert_eq!(retry, abandoned);
        keyboard.commit();
        keyboard.capture.as_mut().unwrap().seal();
        assert_eq!(keyboard.capture_render(1).unwrap().unwrap().events.len(), 3);
    }
    #[test]
    fn section_runtime_loop_refuses_capture_without_changing_saved_loop() {
        let (project, track, clock, input, _) = setup(false);
        assert!(project.loop_region().is_none());
        let runtime = crate::SessionPlayback::prepare_section_arrangement_preroll(
            crate::live_keyboard_runtime::tests::prepared(&project),
            None,
            hex_project::LoopRegion::new(0, 24_000, true).unwrap(),
            0,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap();
        let mut playback =
            crate::playback::Playback::from_interactive_arrangement_preroll(runtime).unwrap();
        playback
            .prepare_computer_keyboard(&project, track, Arc::clone(&input))
            .unwrap();
        let keys = input.begin_ordered_keys_on_control().unwrap();
        assert!(
            playback
                .arm_midi_capture(binding(&project, track, &input, keys), &clock)
                .is_err()
        );
        assert!(!input.is_cancelled());
    }
    #[test]
    fn invalid_admission_and_capture_faults_preserve_monitoring() {
        let (project, track, clock, input, mut runtime) = setup(false);
        let keys = input.begin_ordered_keys_on_control().unwrap();
        let binding = binding(&project, track, &input, keys);
        let other_clock = KeyboardActivationClock::default();
        assert!(runtime.arm_midi_capture(binding, &other_clock).is_err());
        assert!(
            runtime
                .arm_midi_capture(
                    MidiCaptureBinding {
                        sample_rate: 44_100,
                        ..binding
                    },
                    &clock
                )
                .is_err()
        );
        runtime
            .arm_midi_capture(
                MidiCaptureBinding {
                    end_frame: 4,
                    ..binding
                },
                &clock,
            )
            .unwrap();
        input.set_key(0, Some((60, 100, 1))).unwrap();
        runtime.render(&mut [[0.0; 2]; 8]).unwrap();
        assert_eq!(runtime.midi_capture_render(1).unwrap().unwrap().frames, 4);
        let mut audible = [[0.0; 2]; 32];
        runtime.render(&mut audible).unwrap();
        assert_eq!(runtime.midi_capture_fault(1), Some(MidiCaptureFault::Clock));
        assert!(audible.iter().flatten().any(|sample| *sample != 0.0));
        assert!(!input.is_cancelled());
    }
    #[test]
    fn stale_off_does_not_release_repressed_key_and_bulk_clear_records_release() {
        let (project, track, clock, input, mut runtime) = setup(false);
        let keys = input.begin_ordered_keys_on_control().unwrap();
        runtime
            .arm_midi_capture(binding(&project, track, &input, keys), &clock)
            .unwrap();
        input.set_key(0, Some((60, 100, 1))).unwrap();
        let old = input.key_word(0).unwrap();
        input.set_key(0, Some((64, 80, 2))).unwrap();
        input
            .ordered_keys
            .as_ref()
            .unwrap()
            .publish_change(0, old, 0);
        runtime.render(&mut [[0.0; 2]; 8]).unwrap();
        let captured = runtime.midi_capture_render(1).unwrap().unwrap();
        assert_eq!(captured.events.len(), 3);
        assert_eq!(captured.events[1].event, MidiCaptureEvent::Off);
        assert_eq!(
            captured.events[2].event,
            MidiCaptureEvent::On {
                pitch: 64,
                velocity: 80
            }
        );
        input.clear_keys_on_control();
        runtime.render(&mut [[0.0; 2]; 8]).unwrap();
        let captured = runtime.midi_capture_render(1).unwrap().unwrap();
        assert_eq!(captured.events.len(), 1);
        assert_eq!(captured.events[0].event, MidiCaptureEvent::Off);
        assert!(matches!(
            captured.events[0].source,
            MidiCaptureSource::Computer { press_token: 2, .. }
        ));
    }
    #[test]
    fn stale_ordered_activation_cannot_be_armed_with_a_fresh_output_epoch() {
        let (project, track, clock, input, mut runtime) = setup(false);
        let keys = input.begin_ordered_keys_on_control().unwrap();
        clock.revoke_reserved_prefix();
        input.ensure_output_activation_on_control().unwrap();
        assert!(
            runtime
                .arm_midi_capture(binding(&project, track, &input, keys), &clock)
                .is_err()
        );
        assert!(runtime.midi_capture_render(1).unwrap().is_none());
    }
    #[test]
    fn sealed_batch_survives_control_stop_revocation_but_next_attempt_hides_it() {
        let (project, track, clock, input, mut runtime) = setup(false);
        let keys = input.begin_ordered_keys_on_control().unwrap();
        runtime
            .arm_midi_capture(binding(&project, track, &input, keys), &clock)
            .unwrap();
        input.set_key(0, Some((60, 100, 1))).unwrap();
        runtime.render(&mut [[0.0; 2]; 8]).unwrap();
        clock.revoke_reserved_prefix();
        assert_eq!(
            runtime
                .midi_capture_render(1)
                .unwrap()
                .unwrap()
                .events
                .len(),
            1,
            "engine evidence is sealed; host delivery owns subsequent Stop checks"
        );
        runtime.render(&mut []).unwrap();
        assert!(runtime.midi_capture_render(1).is_err());
        assert_eq!(
            runtime.midi_capture_fault(1),
            Some(MidiCaptureFault::InputChanged)
        );
    }
    #[test]
    fn a_key_without_a_free_voice_is_skipped_and_the_take_continues() {
        let (project, track, clock, input, mut runtime) = setup(true);
        let live = input.live_notes().unwrap();
        let hardware = live.current_activation_on_control().unwrap();
        for pitch in 32..96 {
            live.publish(
                hardware,
                LiveNoteEvent::NoteOn {
                    channel: 2,
                    pitch,
                    velocity: 37,
                },
            )
            .unwrap();
        }
        runtime.render(&mut [[0.0; 2]; 64]).unwrap();
        let keys = input.begin_ordered_keys_on_control().unwrap();
        runtime
            .arm_midi_capture(binding(&project, track, &input, keys), &clock)
            .unwrap();
        input.set_key(0, Some((60, 100, 1))).unwrap();
        runtime.render(&mut [[0.0; 2]; 8]).unwrap();
        assert_eq!(runtime.midi_capture_fault(1), None);
        let captured = runtime.midi_capture_render(1).unwrap().unwrap();
        assert!(captured.events.is_empty());
        assert!(!input.is_cancelled() && !input.rejected());
        assert!(live.same_current_activation(hardware));
        assert!(input.ordered_keys.as_ref().unwrap().active(keys));
    }
    #[test]
    fn pending_session_route_is_refused_before_arm_consumes_keys() {
        let (project, track, clock, input, mut runtime) = setup(false);
        let keys = input.begin_ordered_keys_on_control().unwrap();
        runtime
            .try_apply_action(crate::PlaybackAction::Session(
                crate::SessionPlaybackCommand::StopTrack {
                    track,
                    quantization: crate::LaunchQuantization::Immediate,
                },
            ))
            .unwrap();
        assert!(
            runtime
                .arm_midi_capture(binding(&project, track, &input, keys), &clock)
                .is_err()
        );
        assert!(input.ordered_keys.as_ref().unwrap().baseline().is_some());
        assert!(!input.is_cancelled());
    }
    #[test]
    fn switching_the_saved_loop_carries_a_held_key_across_a_wrap_and_linear_tail() {
        let (project, track, clock, input, _) = setup(false);
        let mut editor = hex_project::Editor::new(project, 8).unwrap();
        editor
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::SetLoopRegion {
                    start: 8,
                    end: 40,
                    enabled: false,
                },
            ))
            .unwrap();
        let mut runtime = playback(editor.project(), track, &input);
        runtime.apply(PlaybackCommand::Play);
        runtime.render(&mut [[0.0; 2]; 24]).unwrap();
        let keys = input.begin_ordered_keys_on_control().unwrap();
        let mut target = binding(editor.project(), track, &input, keys);
        target.first_frame = 24;
        target.end_frame = OPEN_ENDED_CAPTURE_END_FRAME;
        runtime.arm_midi_capture(target, &clock).unwrap();
        runtime.begin_midi_capture_quantum();
        input.set_key(0, Some((60, 100, 1))).unwrap();
        runtime.render(&mut [[0.0; 2]; 8]).unwrap();
        let onset = runtime.midi_capture_render(1).unwrap().unwrap().events[0];
        assert_eq!(onset.performance_frame, 24);

        for (region, frame, performance, pass, frames) in [
            (Some((8, 40)), 32, 32, 0, 12),
            (None, 12, 44, 1, 40),
            // Enabling after the playback cursor passed the boundary does not seek.
            (None, 52, 84, 1, 8),
        ] {
            editor
                .execute(hex_project::Command::from(
                    hex_project::TrackCommand::ToggleLoopRegion,
                ))
                .unwrap();
            let mut next = playback(editor.project(), track, &input);
            next.try_inherit_runtime_in_control_context(&mut runtime, Some(1), Some(1))
                .unwrap();
            assert!(next.midi_capture_carries(1));
            assert!(!input.is_cancelled());
            if performance == 84 {
                input.set_key(0, None).unwrap();
            }
            next.begin_midi_capture_quantum();
            next.render(&mut [[0.0; 2]; 40][..frames]).unwrap();
            let block = next.midi_capture_render(1).unwrap().unwrap();
            assert_eq!(
                block.binding,
                MidiCaptureBinding {
                    loop_region: region,
                    ..target
                }
            );
            assert_eq!(
                block.clock,
                MidiCaptureClock {
                    content_frame: frame,
                    performance_frame: performance,
                    loop_pass: pass
                }
            );
            assert_eq!(block.frames, frames);
            if performance == 84 {
                assert_eq!(
                    block.events,
                    &[AcceptedMidiNote {
                        performance_frame: performance,
                        event: MidiCaptureEvent::Off,
                        ..onset
                    }]
                );
            } else {
                assert!(block.events.is_empty());
            }
            runtime = next;
        }
        assert_eq!(runtime.position(), 60);
        runtime.finish_midi_capture(1).unwrap();
    }

    #[test]
    fn changing_the_saved_loop_bounds_leaves_the_take_on_the_running_graph() {
        let (project, track, clock, input, _) = setup(false);
        let mut editor = hex_project::Editor::new(project, 8).unwrap();
        let set_loop = |start, enabled| {
            hex_project::Command::from(hex_project::TrackCommand::SetLoopRegion {
                start,
                end: 128,
                enabled,
            })
        };
        editor.execute(set_loop(8, false)).unwrap();
        let mut running = playback(editor.project(), track, &input);
        running.apply(PlaybackCommand::Play);
        let keys = input.begin_ordered_keys_on_control().unwrap();
        running
            .arm_midi_capture(binding(editor.project(), track, &input, keys), &clock)
            .unwrap();
        for enabled in [false, true] {
            editor.execute(set_loop(9, enabled)).unwrap();
            let mut next = playback(editor.project(), track, &input);
            assert!(
                next.try_inherit_runtime_in_control_context(&mut running, Some(1), Some(1))
                    .is_err()
            );
            assert!(running.midi_capture_carries(1));
            assert!(!next.midi_capture_carries(1));
        }
        input.set_key(0, Some((60, 100, 1))).unwrap();
        running.begin_midi_capture_quantum();
        running.render(&mut [[0.0; 2]; 8]).unwrap();
        assert_eq!(
            running
                .midi_capture_render(1)
                .unwrap()
                .unwrap()
                .events
                .len(),
            1
        );
        running.finish_midi_capture(1).unwrap();
    }

    #[test]
    fn a_take_continues_on_a_replacement_graph_with_its_held_note() {
        let (project, track, clock, input, mut runtime) = setup(false);
        let keys = input.begin_ordered_keys_on_control().unwrap();
        let start = runtime
            .arm_midi_capture(binding(&project, track, &input, keys), &clock)
            .unwrap();
        runtime.begin_midi_capture_quantum();
        input.set_key(0, Some((60, 100, 1))).unwrap();
        runtime.render(&mut [[0.0; 2]; 8]).unwrap();

        // The handoff lands inside one host quantum, before its notes are read.
        let mut candidate = playback(&project, track, &input);
        candidate
            .try_inherit_runtime_in_control_context(&mut runtime, Some(1), Some(1))
            .unwrap();
        assert!(!input.is_cancelled());
        assert!(!runtime.midi_capture_carries(1) && candidate.midi_capture_carries(1));
        input.set_key(0, None).unwrap();
        candidate.render(&mut [[0.0; 2]; 8]).unwrap();
        let captured = candidate.midi_capture_render(1).unwrap().unwrap();
        assert_eq!((captured.clock, captured.frames), (start, 16));
        let events: Vec<_> = captured
            .events
            .iter()
            .map(|note| {
                (
                    note.occurrence_id,
                    note.performance_frame - start.performance_frame,
                    note.event,
                )
            })
            .collect();
        assert_eq!(
            events,
            [
                (
                    events[0].0,
                    0,
                    MidiCaptureEvent::On {
                        pitch: 60,
                        velocity: 100
                    }
                ),
                (events[0].0, 8, MidiCaptureEvent::Off),
            ]
        );
        assert!(candidate.finish_midi_capture(1).is_ok());
    }
    #[test]
    fn a_take_stays_with_its_graph_when_the_replacement_cannot_continue_it() {
        let (project, track, clock, input, mut runtime) = setup(false);
        let keys = input.begin_ordered_keys_on_control().unwrap();
        runtime
            .arm_midi_capture(binding(&project, track, &input, keys), &clock)
            .unwrap();
        input.set_key(0, Some((60, 100, 1))).unwrap();
        // Another physical input, and no input at all.
        let other = Arc::new(
            ComputerKeyboardInput::with_output_activation(Arc::clone(&clock))
                .unwrap()
                .with_recording_support()
                .unwrap(),
        );
        for mut candidate in [
            playback(&project, track, &other),
            crate::playback::Playback::from_prepared(
                crate::live_keyboard_runtime::tests::prepared(&project),
            ),
        ] {
            assert!(
                candidate
                    .try_inherit_runtime_in_control_context(&mut runtime, Some(1), Some(1))
                    .is_err()
            );
        }
        runtime.render(&mut [[0.0; 2]; 8]).unwrap();
        assert_eq!(
            runtime
                .midi_capture_render(1)
                .unwrap()
                .unwrap()
                .events
                .len(),
            1
        );
        assert!(!input.is_cancelled());
    }
    #[test]
    fn recording_storage_is_opt_in_and_actual_charge_includes_ring_and_capture() {
        let (project, track) = fixture();
        let plain = Arc::new(ComputerKeyboardInput::default());
        let recording = Arc::new(
            ComputerKeyboardInput::default()
                .with_recording_support()
                .unwrap(),
        );
        let a = ComputerKeyboardRuntime::prepare(&project, track, plain).unwrap();
        let b = ComputerKeyboardRuntime::prepare(&project, track, recording).unwrap();
        assert!(a.capture.is_none());
        assert!(b.capture.is_some());
        assert_eq!(
            b.storage_bytes().unwrap() - a.storage_bytes().unwrap(),
            std::mem::size_of::<CaptureStorage>()
                + std::mem::size_of::<ordered_keys::OrderedKeys>()
        );
        assert!(b.storage_bytes().unwrap() <= MAX_COMPUTER_KEYBOARD_STORAGE_BYTES);
    }

    #[test]
    fn session_midi_clip_capture_binds_performance_clock_and_faults_on_route_or_origin_change() {
        exercise_session_pass(false);
    }

    #[test]
    fn held_session_note_keeps_its_performance_clock_through_wraps_and_a_saved_toggle() {
        exercise_session_pass(true);
    }

    fn exercise_session_pass(wrap: bool) {
        let mut editor =
            hex_project::Editor::new(hex_project::Project::new(8_000).unwrap(), 16).unwrap();
        let hex_project::Created::Track(track) = editor
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::InsertTrackWithDevice {
                    name: "console".into(),
                    before_track: None,
                    slot: hex_project::TrackDeviceSlot::Instrument,
                    state: hex_project::test_instrument_state().unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("track")
        };
        let hex_project::Created::Scene(scene) = editor
            .execute(hex_project::Command::from(
                hex_project::ClipCommand::AddScene { name: "s1".into() },
            ))
            .unwrap()
        else {
            panic!("scene")
        };
        let hex_project::Created::SessionClip(clip) = editor
            .execute(hex_project::Command::from(
                hex_project::ClipCommand::CreateSessionMidiClip {
                    track,
                    scene,
                    name: "lead".into(),
                    source_length: hex_project::BeatTime::from_quarters(4).unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("session clip")
        };
        if wrap {
            editor
                .execute(hex_project::Command::from(
                    hex_project::TrackCommand::SetLoopRegion {
                        start: 8,
                        end: 96,
                        enabled: true,
                    },
                ))
                .unwrap();
        }
        let project = editor.project().clone();
        let clock = Arc::new(KeyboardActivationClock::default());
        let input = Arc::new(
            ComputerKeyboardInput::with_output_activation(Arc::clone(&clock))
                .unwrap()
                .with_recording_support()
                .unwrap(),
        );
        let mut runtime = playback(&project, track, &input);
        runtime.apply(PlaybackCommand::Play);
        // Advance 64 frames, then launch the Console clip so origin.performance_anchor > 0.
        runtime.render(&mut [[0.0; 2]; 64]).unwrap();
        runtime
            .try_apply_action(crate::playback::PlaybackAction::Session(
                crate::SessionPlaybackCommand::LaunchClip {
                    clip,
                    quantization: crate::LaunchQuantization::Immediate,
                },
            ))
            .unwrap();
        let route_snap = runtime.session_route_status(0).expect("route");
        let origin = route_snap.active_origin.expect("active session origin");
        let anchor = runtime.session_clock_anchor();
        let perf_start = runtime.performance_frame();
        assert_eq!(perf_start, 64);
        assert!(origin.performance_anchor > hex_project::BeatTime::ZERO);

        let keys = input.begin_ordered_keys_on_control().unwrap();
        let base_binding = MidiCaptureBinding {
            take_id: 1,
            track,
            device: project.track(track).unwrap().instrument().unwrap().id(),
            sample_rate: project.sample_rate(),
            output_epoch: input.output_epoch_on_control().unwrap(),
            keys,
            hardware: None,
            first_frame: perf_start,
            end_frame: perf_start + 16_000,
            loop_region: None,
            route: MidiCaptureRoute::SessionMidi {
                clip,
                origin,
                clock_anchor: anchor,
            },
        };
        // Arrangement capture must refuse while Console clip owns the track.
        assert!(
            runtime
                .arm_midi_capture(
                    MidiCaptureBinding {
                        route: MidiCaptureRoute::Arrangement,
                        ..base_binding
                    },
                    &clock
                )
                .is_err()
        );
        // Wrong origin must refuse.
        assert!(
            runtime
                .arm_midi_capture(
                    MidiCaptureBinding {
                        route: MidiCaptureRoute::SessionMidi {
                            clip,
                            origin: crate::SessionMidiOrigin::launch(hex_project::BeatTime::ONE),
                            clock_anchor: anchor,
                        },
                        ..base_binding
                    },
                    &clock
                )
                .is_err()
        );
        // Exact active Console clip + origin + clock_anchor arms on performance clock (64, not 0!).
        let armed_clock = runtime.arm_midi_capture(base_binding, &clock).unwrap();
        assert_eq!(armed_clock.content_frame, 64);
        assert_eq!(armed_clock.performance_frame, 64);
        assert_eq!(armed_clock.loop_pass, 0);

        input.set_key(0, Some((60, 100, 1))).unwrap();
        runtime.render(&mut [[0.0; 2]; 16]).unwrap();
        let render = runtime.midi_capture_render(1).unwrap().unwrap();
        assert_eq!(render.clock.content_frame, 64);
        assert_eq!(render.clock.performance_frame, 64);
        assert_eq!(render.events.len(), 1);
        assert_eq!(render.events[0].performance_frame, 64);

        if wrap {
            let on = render.events[0];
            runtime.begin_midi_capture_quantum();
            runtime.render(&mut [[0.0; 2]; 213]).unwrap();
            let block = runtime.midi_capture_render(1).unwrap().unwrap();
            assert!(block.events.is_empty());
            assert_eq!(block.clock.content_frame, 80);
            assert_eq!(runtime.position(), 29);
            editor
                .execute(hex_project::Command::from(
                    hex_project::TrackCommand::ToggleLoopRegion,
                ))
                .unwrap();
            let mut next = playback(editor.project(), track, &input);
            next.try_inherit_runtime_in_control_context(&mut runtime, Some(1), Some(1))
                .unwrap();
            assert!(next.midi_capture_carries(1));
            input.set_key(0, None).unwrap();
            next.begin_midi_capture_quantum();
            next.render(&mut [[0.0; 2]; 16]).unwrap();
            assert_eq!(next.midi_capture_fault(1), None);
            assert_eq!(
                next.session_route_status(0).unwrap().active_origin,
                Some(origin)
            );
            let block = next.midi_capture_render(1).unwrap().unwrap();
            assert_eq!(block.binding, base_binding);
            assert_eq!(
                block.clock,
                MidiCaptureClock {
                    content_frame: 293,
                    performance_frame: 293,
                    loop_pass: 0
                }
            );
            assert_eq!(
                block.events,
                &[AcceptedMidiNote {
                    performance_frame: 293,
                    event: MidiCaptureEvent::Off,
                    ..on
                }]
            );
            runtime = next;
        }
        // Switching the route away from the Console clip immediately faults with RouteChanged.
        runtime
            .try_apply_action(crate::playback::PlaybackAction::Session(
                crate::SessionPlaybackCommand::StopTrack {
                    track,
                    quantization: crate::LaunchQuantization::Immediate,
                },
            ))
            .unwrap();
        runtime.render(&mut [[0.0; 2]; 16]).unwrap();
        assert_eq!(
            runtime.midi_capture_fault(1),
            Some(MidiCaptureFault::RouteChanged)
        );
    }

    #[test]
    fn a_console_cell_take_survives_arrangement_loops_and_track_stops() {
        let (project, track) = fixture();
        let mut editor = hex_project::Editor::new(project, 4).unwrap();
        editor
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::SetLoopRegion {
                    start: 0,
                    end: 96,
                    enabled: true,
                },
            ))
            .unwrap();
        let clock = Arc::new(KeyboardActivationClock::default());
        let input = ComputerKeyboardInput::with_output_activation(Arc::clone(&clock)).unwrap();
        let input = Arc::new(input.with_recording_support().unwrap());
        let mut runtime = playback(editor.project(), track, &input);
        runtime.apply(PlaybackCommand::Play);
        runtime.render(&mut [[0.0; 2]; 64]).unwrap();
        let keys = input.begin_ordered_keys_on_control().unwrap();
        let cell = |clock_anchor, loop_region| MidiCaptureBinding {
            first_frame: 32,
            end_frame: crate::midi_capture::OPEN_ENDED_CAPTURE_END_FRAME,
            loop_region,
            route: MidiCaptureRoute::SessionCell { clock_anchor },
            ..binding(editor.project(), track, &input, keys)
        };
        // Another clock would place the notes at the wrong beat.
        let beat = hex_project::BeatTime::ONE;
        let stale = crate::SessionClockAnchor {
            cut_frame: 0,
            old_beat: beat,
            new_beat: beat,
        };
        for refused in [cell(Some(stale), None), cell(None, Some((0, 96)))] {
            assert!(runtime.arm_midi_capture(refused, &clock).is_err());
        }
        let armed = runtime.arm_midi_capture(cell(None, None), &clock).unwrap();
        assert_eq!((armed.content_frame, armed.loop_pass), (64, 0));
        runtime
            .try_apply_action(crate::playback::PlaybackAction::Session(
                crate::SessionPlaybackCommand::StopTrack {
                    track,
                    quantization: crate::LaunchQuantization::Immediate,
                },
            ))
            .unwrap();
        // The arrangement wraps every 96 frames; the take's clock does not.
        for block in 1..=8 {
            runtime.render(&mut [[0.0; 2]; 64]).unwrap();
            let render = runtime.midi_capture_render(1).unwrap().unwrap();
            assert_eq!(render.clock.content_frame, block * 64);
            assert_eq!(render.clock.loop_pass, 0);
        }
        assert_eq!(runtime.midi_capture_fault(1), None);
    }

    #[test]
    fn overlapping_hardware_notes_capture_distinct_occurrence_owned_expression() {
        let (project, track, clock, input, mut runtime) = setup(true);
        let live = input.live_notes().unwrap();
        let hw = live.current_activation_on_control().unwrap();
        // Pre-Arm held note on ch 1 pitch 55: expression on it must NOT be captured!
        live.publish(
            hw,
            LiveNoteEvent::NoteOn {
                channel: 1,
                pitch: 55,
                velocity: 80,
            },
        )
        .unwrap();
        runtime.render(&mut [[0.0; 2]; 8]).unwrap();

        let keys = input.begin_ordered_keys_on_control().unwrap();
        let bind = binding(&project, track, &input, keys);
        runtime.arm_midi_capture(bind, &clock).unwrap();

        // Two overlapping MPE member-channel notes with distinct per-note expression.
        for ev in [
            LiveNoteEvent::NoteOn {
                channel: 2,
                pitch: 60,
                velocity: 100,
            },
            LiveNoteEvent::NoteOn {
                channel: 3,
                pitch: 64,
                velocity: 105,
            },
            // Pre-Arm note expression -> must be ignored.
            LiveNoteEvent::NotePitchBend {
                channel: 1,
                pitch: 55,
                cents: 150,
            },
            LiveNoteEvent::NotePitchBend {
                channel: 2,
                pitch: 60,
                cents: 200,
            },
            LiveNoteEvent::NoteTimbre {
                channel: 2,
                pitch: 60,
                value: 90,
            },
            LiveNoteEvent::PolyPressure {
                channel: 2,
                pitch: 60,
                value: 80,
            },
            LiveNoteEvent::NotePitchBend {
                channel: 3,
                pitch: 64,
                cents: -300,
            },
            LiveNoteEvent::NoteTimbre {
                channel: 3,
                pitch: 64,
                value: 30,
            },
            LiveNoteEvent::PolyPressure {
                channel: 3,
                pitch: 64,
                value: 110,
            },
        ] {
            live.publish(hw, ev).unwrap();
        }
        runtime.render(&mut [[0.0; 2]; 32]).unwrap();
        let render = runtime.midi_capture_render(1).unwrap().unwrap();
        let on_60 = render
            .events
            .iter()
            .find(|e| matches!(e.event, MidiCaptureEvent::On { pitch: 60, .. }))
            .expect("on 60");
        let on_64 = render
            .events
            .iter()
            .find(|e| matches!(e.event, MidiCaptureEvent::On { pitch: 64, .. }))
            .expect("on 64");
        assert_ne!(on_60.occurrence_id, on_64.occurrence_id);
        // Pre-Arm note ch 1 must produce ZERO captured expression events.
        assert!(
            !render
                .events
                .iter()
                .any(|e| matches!(e.source, MidiCaptureSource::Hardware { channel: 1, .. }))
        );
        // Exact occurrence ownership for pitch 60 (ch 2) and pitch 64 (ch 3).
        assert!(render.events.iter().any(|e| {
            e.occurrence_id == on_60.occurrence_id
                && e.event == MidiCaptureEvent::PitchBend { cents: 200 }
        }));
        assert!(render.events.iter().any(|e| {
            e.occurrence_id == on_60.occurrence_id
                && e.event == MidiCaptureEvent::Timbre { value: 90 }
        }));
        assert!(render.events.iter().any(|e| {
            e.occurrence_id == on_60.occurrence_id
                && e.event == MidiCaptureEvent::Pressure { value: 80 }
        }));
        assert!(render.events.iter().any(|e| {
            e.occurrence_id == on_64.occurrence_id
                && e.event == MidiCaptureEvent::PitchBend { cents: -300 }
        }));
        assert!(render.events.iter().any(|e| {
            e.occurrence_id == on_64.occurrence_id
                && e.event == MidiCaptureEvent::Timbre { value: 30 }
        }));
        assert!(render.events.iter().any(|e| {
            e.occurrence_id == on_64.occurrence_id
                && e.event == MidiCaptureEvent::Pressure { value: 110 }
        }));
    }
}
