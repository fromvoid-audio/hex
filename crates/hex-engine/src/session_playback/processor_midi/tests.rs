use super::*;
use crate::playback::{Playback, PlaybackCommand};
use crate::{PreparedRevision, SessionPlayback, SessionPlaybackCommand, SineTable};
use hex_lattice::{
    DevicePreparationContext, NativeDeviceDefinition, NativeDeviceRegistry,
    PreparedProcessorFactory, ProcessorInstanceIdentity, StereoMatrix,
    foreign::PreparedForeignProcessor,
};
use hex_lattice_contract::{
    DeviceTypeId, ForeignProcessorBinding, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterValue,
};
use hex_project::{Command, Created, Editor, Project, TrackId, TrackOutputDestination};
use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::sync::Arc;

const TEST_VST3: DeviceTypeId = DeviceTypeId::from_static("hex.vst3");
const TEST_VST3_FX: DeviceTypeId = DeviceTypeId::from_static("hex.test.vst3.midifx");

struct MultiVst3Definition {
    type_id: DeviceTypeId,
    instrument_profile: bool,
    quantum: u16,
    latency: u32,
    bridge: u32,
}

impl MultiVst3Definition {
    fn instrument() -> Self {
        Self {
            type_id: TEST_VST3,
            instrument_profile: true,
            quantum: 8,
            latency: 0,
            bridge: 8,
        }
    }

    fn effect() -> Self {
        Self {
            type_id: TEST_VST3_FX,
            instrument_profile: false,
            quantum: 8,
            latency: 0,
            bridge: 8,
        }
    }
}

impl NativeDeviceMetadata for MultiVst3Definition {
    fn type_id(&self) -> DeviceTypeId {
        self.type_id
    }

    fn state_version(&self) -> u32 {
        1
    }

    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &[]
    }

    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        NativeDeviceState::new(self.type_id, 1, vec![1])
    }

    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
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

impl NativeDeviceDefinition for MultiVst3Definition {
    fn prepare_matrix(&self, _: &NativeDeviceState) -> Result<StereoMatrix, DeviceContractError> {
        Ok(StereoMatrix::identity())
    }

    fn prepare_instance_runtime_factory(
        &self,
        identity: ProcessorInstanceIdentity,
        _: &NativeDeviceState,
        _: &DevicePreparationContext<'_>,
    ) -> Result<Option<PreparedProcessorFactory>, DeviceContractError> {
        let facts = PreparedForeignProcessor::new(self.quantum, self.latency, self.bridge)?
            .with_binding(ForeignProcessorBinding {
                root: 1,
                instance: identity.device_id(),
                graph: 1,
                epoch: 1,
            })?;
        let facts = if self.instrument_profile {
            facts.with_instrument_profile()
        } else {
            facts
        };
        Ok(Some(PreparedProcessorFactory::Foreign(facts)))
    }
}

fn vst3_state() -> NativeDeviceState {
    NativeDeviceState::new(TEST_VST3, 1, vec![1]).unwrap()
}

fn vst3_fx_state() -> NativeDeviceState {
    NativeDeviceState::new(TEST_VST3_FX, 1, vec![1]).unwrap()
}

fn prepare_revision(project: &Project) -> Arc<PreparedRevision> {
    let inst_def = MultiVst3Definition::instrument();
    let fx_def = MultiVst3Definition::effect();
    let effects_defs: [&dyn NativeDeviceDefinition; 2] = [&inst_def, &fx_def];
    let effects = NativeDeviceRegistry::new(&effects_defs).unwrap();
    let instruments = hex_devices::native_instrument_registry().unwrap();
    Arc::new(
        PreparedRevision::prepare_with_registries(
            project,
            &BTreeMap::new(),
            Arc::new(SineTable::new()),
            None,
            &effects,
            &instruments,
        )
        .unwrap(),
    )
}

fn add_vst3_instrument_track(editor: &mut Editor, name: &str) -> (TrackId, u64) {
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: name.into(),
        }))
        .unwrap()
    else {
        panic!("expected midi track");
    };
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track,
                state: vst3_state(),
            },
        ))
        .unwrap();
    let device_id = editor
        .project()
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id()
        .value();
    (track, device_id)
}

#[derive(Default)]
struct RoutingForeignEndpoint {
    /// Queued `(source_device_id, emit_at_segment_offset, note)` to emit when that
    /// device stages a segment containing `emit_at_segment_offset`.
    scheduled_outputs: Vec<(u64, usize, ForeignNote)>,
    /// Recorded `(owner_track_id, device_id, segment_offset, note)` received by
    /// `process_segment_with_notes`.
    received: Vec<(u64, u64, usize, ForeignNote)>,
    /// Pending drained notes staged during the most recent segment call for `device_id`.
    pending_drain: BTreeMap<u64, ForeignOutputEvents>,
    rejected: bool,
}

impl RoutingForeignEndpoint {
    fn schedule_output(&mut self, device_id: u64, at_offset: usize, note: ForeignNote) {
        self.scheduled_outputs.push((device_id, at_offset, note));
    }

    fn received_for_track(&self, track_id: u64) -> Vec<(usize, ForeignNote)> {
        self.received
            .iter()
            .filter(|(t, _, _, _)| *t == track_id)
            .map(|(_, _, offset, note)| (*offset, *note))
            .collect()
    }

    fn stage_outputs_for(&mut self, device_id: u64, frame_offset: usize, len: usize) {
        let end = frame_offset.saturating_add(len);
        let entry = self.pending_drain.entry(device_id).or_default();
        let mut remaining = Vec::with_capacity(self.scheduled_outputs.len());
        for (dev, at, note) in self.scheduled_outputs.drain(..) {
            if dev == device_id && at >= frame_offset && at < end {
                let _ = entry.push(note);
            } else {
                remaining.push((dev, at, note));
            }
        }
        self.scheduled_outputs = remaining;
    }
}

impl ForeignProcessors for RoutingForeignEndpoint {
    fn process_segment(
        &mut self,
        node: ForeignProcessorNode<'_>,
        frame_offset: usize,
        frames: &mut [StereoFrame],
        _clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.stage_outputs_for(node.device_id, frame_offset, frames.len());
        Ok(())
    }

    fn process_segment_with_parameters(
        &mut self,
        node: ForeignProcessorNode<'_>,
        frame_offset: usize,
        frames: &mut [StereoFrame],
        _parameters: &[ForeignParameterPoint],
        _clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.stage_outputs_for(node.device_id, frame_offset, frames.len());
        Ok(())
    }

    fn process_segment_with_notes(
        &mut self,
        node: ForeignProcessorNode<'_>,
        frame_offset: usize,
        frames: &mut [StereoFrame],
        _parameters: &[ForeignParameterPoint],
        notes: &[ForeignNote],
        _clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        if let ProcessorChainOwner::Track(track_id) = node.owner {
            for &note in notes {
                self.received
                    .push((track_id, node.device_id, frame_offset, note));
            }
        }
        self.stage_outputs_for(node.device_id, frame_offset, frames.len());
        Ok(())
    }

    fn drain_output_notes(
        &mut self,
        node: ForeignProcessorNode<'_>,
        out: &mut ForeignOutputEvents,
    ) -> Result<usize, DeviceContractError> {
        let Some(queued) = self.pending_drain.get_mut(&node.device_id) else {
            return Ok(0);
        };
        let mut count = 0;
        for &note in queued.as_slice() {
            if out.push(note) {
                count += 1;
            }
        }
        queued.clear();
        Ok(count)
    }

    fn reject_callback(&mut self) {
        self.rejected = true;
        self.pending_drain.clear();
    }
}

fn note(frame: u16, pitch: u8, kind: ForeignNoteKind, value: u8, id: Option<u32>) -> ForeignNote {
    ForeignNote {
        frame,
        channel: 0,
        pitch,
        kind,
        value,
        note_id: id.and_then(NonZeroU32::new),
        is_live: false,
    }
}

#[test]
fn routes_emitted_notes_to_target_foreign_track_in_reverse_track_order_and_isolates_non_target() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    // Place destination track BEFORE source track in project order to verify
    // merged topological ordering executes the source before the destination
    // across both pre-roll (per-frame) and steady-state (block) rendering.
    let (dest_track, _dest_device) = add_vst3_instrument_track(&mut editor, "dest-synth");
    let (other_track, _other_device) = add_vst3_instrument_track(&mut editor, "unrelated-synth");
    let (src_track, src_device) = add_vst3_instrument_track(&mut editor, "arp-source");

    let revision = prepare_revision(editor.project());
    let mut playback = SessionPlayback::new(revision).unwrap();
    let source = ProcessorMidiSource {
        track_id: src_track.value(),
        device_id: src_device,
    };
    let table = ProcessorMidiRouteTable::default()
        .with_route(source, dest_track.value(), true)
        .unwrap();
    playback
        .install_processor_midi_routes_on_control(&table)
        .unwrap();
    playback.apply(SessionPlaybackCommand::Play).unwrap();

    let mut endpoint = RoutingForeignEndpoint::default();
    // Pre-roll block (16 frames, runs through per-frame compensated path):
    // emit orphaned NoteOff (must be dropped) + NoteOn(pitch=72, offset=3).
    endpoint.schedule_output(
        src_device,
        2,
        note(2, 48, ForeignNoteKind::Off, 0, Some(99)),
    );
    endpoint.schedule_output(
        src_device,
        3,
        note(3, 72, ForeignNoteKind::On, 110, Some(7)),
    );
    let mut block = [[0.0_f32; 2]; 16];
    playback
        .render_with_foreign_processors(&mut block, None, None, None, &mut endpoint)
        .unwrap();

    // Steady-state block (32 frames, runs through block-batched compensated path):
    // emit PolyPressure at offset 5, CC 74 at offset 12, and NoteOff at offset 20.
    endpoint.schedule_output(
        src_device,
        5,
        note(5, 72, ForeignNoteKind::PolyPressure, 80, Some(7)),
    );
    endpoint.schedule_output(
        src_device,
        12,
        ForeignNote::control_change(12, 0, 74, 64, None, false),
    );
    endpoint.schedule_output(
        src_device,
        20,
        note(20, 72, ForeignNoteKind::Off, 0, Some(7)),
    );
    let mut steady = [[0.0_f32; 2]; 32];
    playback
        .render_with_foreign_processors(&mut steady, None, None, None, &mut endpoint)
        .unwrap();

    let delivered = endpoint.received_for_track(dest_track.value());
    assert_eq!(delivered.len(), 4);
    assert_eq!(delivered[0].0, 3);
    assert_eq!(delivered[0].1.kind, ForeignNoteKind::On);
    assert_eq!(delivered[0].1.pitch, 72);
    assert_eq!(delivered[0].1.note_id, NonZeroU32::new(7));

    assert_eq!(delivered[1].0, 5);
    assert_eq!(delivered[1].1.kind, ForeignNoteKind::PolyPressure);
    assert_eq!(delivered[1].1.value, 80);

    assert_eq!(delivered[2].0, 12);
    assert_eq!(delivered[2].1.kind, ForeignNoteKind::ControlChange);
    assert_eq!(delivered[2].1.pitch, 74);
    assert_eq!(delivered[2].1.value, 64);

    assert_eq!(delivered[3].0, 20);
    assert_eq!(delivered[3].1.kind, ForeignNoteKind::Off);
    assert_eq!(delivered[3].1.pitch, 72);
    assert_eq!(delivered[3].1.note_id, NonZeroU32::new(7));

    // Unrelated track must remain completely isolated.
    assert!(endpoint.received_for_track(other_track.value()).is_empty());
    assert_eq!(playback.processor_midi_held_note_count(dest_track), 0);
    assert_eq!(playback.processor_midi_held_note_count(other_track), 0);
}

#[test]
fn stop_and_pause_flush_deterministic_frame_zero_releases_with_no_stuck_notes() {
    for command in [PlaybackCommand::Stop, PlaybackCommand::Pause] {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let (dest_track, _) = add_vst3_instrument_track(&mut editor, "dest");
        let (src_track, src_device) = add_vst3_instrument_track(&mut editor, "src");

        let revision = prepare_revision(editor.project());
        let mut playback = Playback::try_from_prepared_with_session(revision).unwrap();
        let table = ProcessorMidiRouteTable::default()
            .with_route(
                ProcessorMidiSource {
                    track_id: src_track.value(),
                    device_id: src_device,
                },
                dest_track.value(),
                true,
            )
            .unwrap();
        playback
            .install_processor_midi_routes_on_control(&table)
            .unwrap();
        playback.apply(PlaybackCommand::Play);

        let mut endpoint = RoutingForeignEndpoint::default();
        endpoint.schedule_output(
            src_device,
            4,
            note(4, 67, ForeignNoteKind::On, 100, Some(12)),
        );
        let mut playing_block = [[0.0_f32; 2]; 16];
        playback
            .render_with_foreign_processors(&mut playing_block, None, None, None, &mut endpoint)
            .unwrap();
        assert_eq!(playback.processor_midi_held_note_count(dest_track), 1);

        endpoint.received.clear();
        playback.apply(command);
        let mut flush_block = [[0.0_f32; 2]; 4];
        playback
            .render_with_foreign_processors(&mut flush_block, None, None, None, &mut endpoint)
            .unwrap();

        let flushed = endpoint.received_for_track(dest_track.value());
        assert_eq!(
            flushed.len(),
            1,
            "expected exactly one flush NoteOff for {command:?}"
        );
        assert_eq!(flushed[0].0, 0);
        assert_eq!(flushed[0].1.frame, 0);
        assert_eq!(flushed[0].1.kind, ForeignNoteKind::Off);
        assert_eq!(flushed[0].1.pitch, 67);
        assert_eq!(flushed[0].1.note_id, NonZeroU32::new(12));
        assert_eq!(playback.processor_midi_held_note_count(dest_track), 0);

        // Subsequent stopped/paused render must not emit duplicate NoteOffs.
        endpoint.received.clear();
        playback
            .render_with_foreign_processors(&mut flush_block, None, None, None, &mut endpoint)
            .unwrap();
        assert!(endpoint.received_for_track(dest_track.value()).is_empty());
    }
}

#[test]
fn routes_emitted_notes_from_foreign_effect_to_native_mutable_instrument_track() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    // Track 0: Native Subtractive synth (no authored clips).
    let Created::Track(dest_track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "native-synth".into(),
        }))
        .unwrap()
    else {
        panic!("expected midi track");
    };
    let synth_state = hex_devices::subtractive::SUBTRACTIVE_DEFINITION
        .default_state()
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track: dest_track,
                state: synth_state,
            },
        ))
        .unwrap();

    // Track 1: Track hosting a VST3 MIDI-emitting effect in its device chain.
    let Created::Track(src_track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "midi-fx".into(),
        }))
        .unwrap()
    else {
        panic!("expected track");
    };
    let Created::Device(fx_device_id) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: src_track,
            before: None,
            state: vst3_fx_state(),
        }))
        .unwrap()
    else {
        panic!("expected inserted device");
    };
    let fx_device = fx_device_id.value();

    let revision = prepare_revision(editor.project());
    let source = ProcessorMidiSource {
        track_id: src_track.value(),
        device_id: fx_device,
    };

    // Baseline without route enabled: native synth produces silence.
    let mut unrouted = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    unrouted.apply(SessionPlaybackCommand::Play).unwrap();
    let mut unrouted_ep = RoutingForeignEndpoint::default();
    unrouted_ep.schedule_output(fx_device, 0, note(0, 60, ForeignNoteKind::On, 110, Some(1)));
    let mut silent_out = [[0.0_f32; 2]; 64];
    unrouted
        .render_with_foreign_processors(&mut silent_out, None, None, None, &mut unrouted_ep)
        .unwrap();
    assert!(
        silent_out.iter().all(|f| f[0] == 0.0 && f[1] == 0.0),
        "unrouted native synth should stay silent"
    );

    // With route enabled: Track 1 VST3 effect triggers Track 0 native Subtractive synth.
    let mut routed = SessionPlayback::new(revision).unwrap();
    let table = ProcessorMidiRouteTable::default()
        .with_route(source, dest_track.value(), true)
        .unwrap();
    routed
        .install_processor_midi_routes_on_control(&table)
        .unwrap();
    routed.apply(SessionPlaybackCommand::Play).unwrap();
    let mut routed_ep = RoutingForeignEndpoint::default();
    routed_ep.schedule_output(fx_device, 0, note(0, 60, ForeignNoteKind::On, 110, Some(1)));
    let mut audible_out = [[0.0_f32; 2]; 64];
    routed
        .render_with_foreign_processors(&mut audible_out, None, None, None, &mut routed_ep)
        .unwrap();
    assert!(
        audible_out
            .iter()
            .any(|f| f[0].abs() > 1e-4 || f[1].abs() > 1e-4),
        "routed VST3 effect note must trigger audible synthesis on native destination track"
    );
    assert_eq!(routed.processor_midi_held_note_count(dest_track), 1);
}

#[test]
fn bounded_overflow_and_invalid_offset_refuse_atomically_and_rollback_held_state() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let (dest_track, _) = add_vst3_instrument_track(&mut editor, "dest");
    let (src_track, src_device) = add_vst3_instrument_track(&mut editor, "src");

    let revision = prepare_revision(editor.project());
    let mut playback = SessionPlayback::new(revision).unwrap();
    let table = ProcessorMidiRouteTable::default()
        .with_route(
            ProcessorMidiSource {
                track_id: src_track.value(),
                device_id: src_device,
            },
            dest_track.value(),
            true,
        )
        .unwrap();
    playback
        .install_processor_midi_routes_on_control(&table)
        .unwrap();
    playback.apply(SessionPlaybackCommand::Play).unwrap();

    // Prime steady-state compensated block rendering and hold one note.
    let mut endpoint = RoutingForeignEndpoint::default();
    endpoint.schedule_output(
        src_device,
        2,
        note(2, 60, ForeignNoteKind::On, 100, Some(1)),
    );
    let mut block1 = [[0.0_f32; 2]; 16];
    playback
        .render_with_foreign_processors(&mut block1, None, None, None, &mut endpoint)
        .unwrap();
    assert_eq!(playback.processor_midi_held_note_count(dest_track), 1);

    // Block 2: emit an out-of-range frame offset -> must refuse and roll back held state.
    endpoint.rejected = false;
    endpoint.schedule_output(
        src_device,
        0,
        note(99, 64, ForeignNoteKind::On, 100, Some(2)),
    );
    let mut block2 = [[1.0_f32; 2]; 16];
    let err = playback
        .render_with_foreign_processors(&mut block2, None, None, None, &mut endpoint)
        .unwrap_err();
    assert_eq!(
        err,
        SessionPlaybackError::ProcessorMidiRouting(ProcessorMidiRoutingError::InvalidEventOffset)
    );
    assert!(endpoint.rejected);
    assert_eq!(block2, [[0.0; 2]; 16]);
    assert_eq!(
        playback.processor_midi_held_note_count(dest_track),
        1,
        "rollback must preserve committed held note from block 1"
    );

    // Block 3: overflow the 64-event pending buffer in one 32-frame steady-state block.
    endpoint.rejected = false;
    for i in 0..=MAX_FOREIGN_OUTPUT_NOTES {
        let frame = (i / 4) as u16;
        endpoint.schedule_output(
            src_device,
            usize::from(frame),
            ForeignNote::control_change(frame, 0, 1, (i % 128) as u8, None, false),
        );
    }
    let mut block3 = [[1.0_f32; 2]; 32];
    let err = playback
        .render_with_foreign_processors(&mut block3, None, None, None, &mut endpoint)
        .unwrap_err();
    assert_eq!(
        err,
        SessionPlaybackError::ProcessorMidiRouting(ProcessorMidiRoutingError::OutputBufferOverflow)
    );
    assert!(endpoint.rejected);
    assert_eq!(block3, [[0.0; 2]; 32]);
    assert_eq!(playback.processor_midi_held_note_count(dest_track), 1);

    // Stop after rolled-back errors must still flush the original block-1 held note.
    endpoint.received.clear();
    playback.apply(SessionPlaybackCommand::Stop).unwrap();
    let mut stop_block = [[0.0_f32; 2]; 4];
    playback
        .render_with_foreign_processors(&mut stop_block, None, None, None, &mut endpoint)
        .unwrap();
    let flushed = endpoint.received_for_track(dest_track.value());
    assert_eq!(flushed.len(), 1);
    assert_eq!(flushed[0].1.kind, ForeignNoteKind::Off);
    assert_eq!(flushed[0].1.pitch, 60);
    assert_eq!(flushed[0].1.note_id, NonZeroU32::new(1));
    assert_eq!(playback.processor_midi_held_note_count(dest_track), 0);
}

#[test]
fn rejects_combined_audio_and_processor_midi_cycle_and_playing_install() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let (track_a, _dev_a) = add_vst3_instrument_track(&mut editor, "track-a");
    let (track_b, dev_b) = add_vst3_instrument_track(&mut editor, "track-b");

    // Audio edge: track_a -> track_b.
    editor
        .execute(Command::from(hex_project::RoutingCommand::SetTrackOutput {
            track: track_a,
            destination: TrackOutputDestination::Track(track_b),
        }))
        .unwrap();

    let revision = prepare_revision(editor.project());
    let mut playback = SessionPlayback::new(revision).unwrap();

    // Processor MIDI edge: track_b -> track_a creates a combined audio+MIDI cycle!
    let cyclic = ProcessorMidiRouteTable::default()
        .with_route(
            ProcessorMidiSource {
                track_id: track_b.value(),
                device_id: dev_b,
            },
            track_a.value(),
            true,
        )
        .unwrap();
    assert_eq!(
        playback.install_processor_midi_routes_on_control(&cyclic),
        Err(SessionPlaybackError::ProcessorMidiRouting(
            ProcessorMidiRoutingError::CycleDetected
        ))
    );

    // Installing routes while playing must be refused on control.
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    assert_eq!(
        playback.install_processor_midi_routes_on_control(&ProcessorMidiRouteTable::default()),
        Err(SessionPlaybackError::InvalidCommand)
    );
}

struct CountingWave {
    inner: crate::wave_executor::SerialWaveExecutor,
    workers: usize,
    waves_started: usize,
    tasks_pushed: usize,
    tasks_reclaimed: usize,
    waves_finished: usize,
}

impl CountingWave {
    fn new(workers: usize) -> Self {
        Self {
            inner: crate::wave_executor::SerialWaveExecutor::with_max_frames(
                crate::wave_executor::MAX_WAVE_TASKS,
                crate::wave_executor::WAVE_MAX_FRAMES,
            ),
            workers,
            waves_started: 0,
            tasks_pushed: 0,
            tasks_reclaimed: 0,
            waves_finished: 0,
        }
    }
}

impl crate::wave_executor::WaveExecutor for CountingWave {
    fn worker_count(&self) -> usize {
        self.workers
    }

    fn min_parallel_tasks(&self) -> usize {
        2
    }

    fn max_wave_frames(&self) -> usize {
        self.inner.max_wave_frames()
    }

    fn prepare_clock(&mut self) -> Option<&mut crate::wave_executor::WaveClockWindow> {
        let clock = self.inner.prepare_clock()?;
        self.waves_started += 1;
        Some(clock)
    }

    fn push_task(
        &mut self,
        audio: &[crate::Frame],
        spec: crate::wave_executor::WaveSlotSpec<'_>,
    ) -> Result<usize, hex_lattice::NativeRuntimeChain> {
        let slot = self.inner.push_task(audio, spec)?;
        self.tasks_pushed += 1;
        Ok(slot)
    }

    fn execute_staged(&mut self) {
        self.inner.execute_staged();
    }

    fn reclaim_task(
        &mut self,
        slot: usize,
        audio_out: &mut [crate::Frame],
    ) -> (
        usize,
        hex_lattice::NativeRuntimeChain,
        Option<DeviceContractError>,
    ) {
        self.tasks_reclaimed += 1;
        self.inner.reclaim_task(slot, audio_out)
    }

    fn finish_wave(&mut self) {
        self.waves_finished += 1;
        self.inner.finish_wave();
    }
}

const TEST_NATIVE_GAIN: DeviceTypeId = DeviceTypeId::from_static("hex.test.gain");

struct TestNativeGainDefinition;

impl NativeDeviceMetadata for TestNativeGainDefinition {
    fn type_id(&self) -> DeviceTypeId {
        TEST_NATIVE_GAIN
    }

    fn state_version(&self) -> u32 {
        1
    }

    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &[]
    }

    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        NativeDeviceState::new(TEST_NATIVE_GAIN, 1, Vec::new())
    }

    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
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

impl NativeDeviceDefinition for TestNativeGainDefinition {
    fn prepare_matrix(&self, _: &NativeDeviceState) -> Result<StereoMatrix, DeviceContractError> {
        StereoMatrix::new([[0.5, 0.0], [0.0, 0.5]])
            .map_err(|_| DeviceContractError::InvalidParameterValue)
    }
}

fn prepare_revision_with_media(
    project: &Project,
    media: &BTreeMap<hex_project::AssetId, crate::Audio>,
) -> Arc<PreparedRevision> {
    let inst_def = MultiVst3Definition::instrument();
    let fx_def = MultiVst3Definition::effect();
    let gain_def = TestNativeGainDefinition;
    let effects_defs: [&dyn NativeDeviceDefinition; 3] = [&inst_def, &fx_def, &gain_def];
    let effects = NativeDeviceRegistry::new(&effects_defs).unwrap();
    let instruments = hex_devices::native_instrument_registry().unwrap();
    Arc::new(
        PreparedRevision::prepare_with_registries(
            project,
            media,
            Arc::new(SineTable::new()),
            None,
            &effects,
            &instruments,
        )
        .unwrap(),
    )
}

fn add_unrelated_audio_track(editor: &mut Editor, name: &str, with_native_effect: bool) -> TrackId {
    let Created::Imported { track, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: name.into(),
            path: format!("{name}.wav").into(),
            sample_rate: 48_000,
            frames: 512,
        }))
        .unwrap()
    else {
        panic!("expected imported track");
    };
    if with_native_effect {
        let state = NativeDeviceState::new(TEST_NATIVE_GAIN, 1, Vec::new()).unwrap();
        editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state,
            }))
            .unwrap();
    }
    track
}

#[test]
fn routed_midi_preserves_parallel_waves_for_unrelated_tracks_and_bit_identical_output() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
    let (src_track, src_device) = add_vst3_instrument_track(&mut editor, "midi-source");
    let (dest_track, _dest_device) = add_vst3_instrument_track(&mut editor, "midi-dest");
    let _unrelated_a = add_unrelated_audio_track(&mut editor, "audio-a", true);
    let _unrelated_b = add_unrelated_audio_track(&mut editor, "audio-b", true);

    let mut media = BTreeMap::new();
    for asset in editor.project().assets() {
        let value = if asset.path().to_string_lossy().contains("audio-a") {
            0.25_f32
        } else {
            0.125_f32
        };
        media.insert(
            asset.id(),
            crate::Audio::new(48_000, vec![[value, -value * 0.5]; 512]).unwrap(),
        );
    }

    let revision = prepare_revision_with_media(editor.project(), &media);

    let table = ProcessorMidiRouteTable::default()
        .with_route(
            ProcessorMidiSource {
                track_id: src_track.value(),
                device_id: src_device,
            },
            dest_track.value(),
            true,
        )
        .unwrap();

    let build_playback = || {
        let mut playback = SessionPlayback::new(Arc::clone(&revision)).unwrap();
        playback
            .install_processor_midi_routes_on_control(&table)
            .unwrap();
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        playback
    };

    let build_endpoint = || {
        let mut endpoint = RoutingForeignEndpoint::default();
        endpoint.schedule_output(src_device, 4, note(4, 64, ForeignNoteKind::On, 96, Some(7)));
        endpoint.schedule_output(
            src_device,
            24,
            note(24, 64, ForeignNoteKind::Off, 0, Some(7)),
        );
        endpoint
    };

    // Warm up the compensation stamp ring (horizon = 8 frames) so the steady-state
    // compensated block renderer (and its parallel wave executor) is active.
    let mut serial_playback = build_playback();
    let mut serial_endpoint = RoutingForeignEndpoint::default();
    let mut warmup = [[0.0_f32; 2]; 16];
    serial_playback
        .render_with_foreign_processors(&mut warmup, None, None, None, &mut serial_endpoint)
        .unwrap();
    let mut serial_endpoint = build_endpoint();
    let mut serial_out = [[0.0_f32; 2]; 128];
    serial_playback
        .render_with_foreign_processors(&mut serial_out, None, None, None, &mut serial_endpoint)
        .unwrap();

    // Candidate: parallel WaveExecutor enabled alongside routed MIDI processor.
    let mut parallel_playback = build_playback();
    let mut parallel_endpoint = RoutingForeignEndpoint::default();
    let mut wave = CountingWave::new(4);
    let mut warmup_p = [[0.0_f32; 2]; 16];
    parallel_playback
        .render_with_foreign_and_wave_for_test(&mut warmup_p, &mut parallel_endpoint, &mut wave)
        .unwrap();
    let mut parallel_endpoint = build_endpoint();
    let mut parallel_out = [[0.0_f32; 2]; 128];
    parallel_playback
        .render_with_foreign_and_wave_for_test(&mut parallel_out, &mut parallel_endpoint, &mut wave)
        .unwrap();

    assert!(
        wave.waves_started >= 1
            && wave.tasks_pushed >= 2
            && wave.tasks_reclaimed == wave.tasks_pushed,
        "unrelated tracks must still execute in parallel waves when processor MIDI routing is active: started={}, pushed={}, reclaimed={}",
        wave.waves_started,
        wave.tasks_pushed,
        wave.tasks_reclaimed
    );
    assert_eq!(
        parallel_out, serial_out,
        "parallel-wave rendering with routed MIDI processors must be bit-identical to serial rendering"
    );
    assert_eq!(
        parallel_endpoint.received_for_track(dest_track.value()),
        serial_endpoint.received_for_track(dest_track.value()),
        "destination track must receive identical routed MIDI events"
    );
    assert_eq!(
        parallel_endpoint
            .received_for_track(dest_track.value())
            .len(),
        2
    );
}

#[test]
fn routed_midi_keeps_unrelated_tracks_resident_source_eligible_with_bit_identical_output() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
    let (src_track, src_device) = add_vst3_instrument_track(&mut editor, "midi-source");
    let (dest_track, _dest_device) = add_vst3_instrument_track(&mut editor, "midi-dest");
    let unrelated = add_unrelated_audio_track(&mut editor, "audio-resident", false);

    let mut media = BTreeMap::new();
    for asset in editor.project().assets() {
        media.insert(
            asset.id(),
            crate::Audio::new(48_000, vec![[0.3_f32, -0.15_f32]; 512]).unwrap(),
        );
    }

    let revision = prepare_revision_with_media(editor.project(), &media);

    let table = ProcessorMidiRouteTable::default()
        .with_route(
            ProcessorMidiSource {
                track_id: src_track.value(),
                device_id: src_device,
            },
            dest_track.value(),
            true,
        )
        .unwrap();

    let mut playback = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    playback
        .install_processor_midi_routes_on_control(&table)
        .unwrap();
    playback.apply(SessionPlaybackCommand::Play).unwrap();

    let mut eligible = [false; super::MAX_TRACKS];
    let mut instruments = [false; super::MAX_TRACKS];
    playback
        .prepare_resident_sources_for_test(32, &mut eligible, &mut instruments)
        .unwrap();

    let src_idx = playback
        .scratch
        .routes
        .iter()
        .position(|r| r.id == src_track)
        .unwrap();
    let dest_idx = playback
        .scratch
        .routes
        .iter()
        .position(|r| r.id == dest_track)
        .unwrap();
    let unrelated_idx = playback
        .scratch
        .routes
        .iter()
        .position(|r| r.id == unrelated)
        .unwrap();
    assert!(
        !eligible[src_idx] && !eligible[dest_idx],
        "routed MIDI source and destination tracks must stay on the per-frame route"
    );
    assert!(
        eligible[unrelated_idx],
        "unrelated resident audio tracks must remain eligible for resident-source batching"
    );
}

#[test]
fn has_pending_releases_stays_true_after_begin_block_drains_held_into_pending() {
    let source = ProcessorMidiSource {
        track_id: 1,
        device_id: 10,
    };
    let table = ProcessorMidiRouteTable::default()
        .with_route(source, 2, true)
        .unwrap();
    let mut state = ProcessorMidiState {
        router: ProcessorMidiRouter::prepare(&table),
        owner_order: Vec::new(),
        owner_waves: Vec::new(),
        delivered: ForeignOutputEvents::new(),
        delivered_tokens: [0; MAX_FOREIGN_OUTPUT_NOTES],
        flush_releases: false,
        scratch_flush_releases: false,
        enabled_sources: [0; BITSET_WORDS],
        enabled_destinations: [0; BITSET_WORDS],
    };

    let mut foreign = RoutingForeignEndpoint::default();
    foreign.schedule_output(
        source.device_id,
        0,
        ForeignNote {
            frame: 0,
            channel: 0,
            pitch: 60,
            kind: ForeignNoteKind::On,
            value: 100,
            note_id: NonZeroU32::new(1),
            is_live: false,
        },
    );
    let config = vst3_state();
    let prepared = PreparedForeignProcessor::new(8, 0, 8)
        .unwrap()
        .with_instrument_profile();
    let node = ForeignProcessorNode {
        owner: ProcessorChainOwner::Track(source.track_id),
        device_id: source.device_id,
        device_type: TEST_VST3,
        sample_rate: 48_000,
        configuration: &config,
        prepared,
        automation: None,
        bypassed: false,
        input_gain: 1.0,
        output_gain: 1.0,
    };
    let mut frames = [[0.0_f32; 2]; 8];
    foreign.process_segment(node, 0, &mut frames, None).unwrap();

    state.router.begin_block();
    state
        .router
        .collect_from_foreign(source, node, &mut foreign, 8)
        .unwrap();
    assert_eq!(state.router.total_held_notes(), 1);

    state.request_release_flush();
    assert!(state.has_pending_releases());

    // `begin_block` drains `slot.held` into `slot.pending` (`total_held_notes -> 0`).
    // `has_pending_releases` must still return true so `main_tails_only` does not
    // skip track rendering and discard the synthetic Note-Off.
    state.begin_block();
    assert_eq!(state.router.total_held_notes(), 0);
    assert!(state.has_pending_releases());

    let count = state.deliver_for_track(2).unwrap();
    assert_eq!(count, 1);
    assert_eq!(state.delivered.as_slice()[0].pitch, 60);
    assert_eq!(state.delivered.as_slice()[0].kind, ForeignNoteKind::Off);
}

#[test]
fn collect_after_segment_flushes_held_notes_when_source_enters_dynamic_host_bypass() {
    let source = ProcessorMidiSource {
        track_id: 1,
        device_id: 10,
    };
    let table = ProcessorMidiRouteTable::default()
        .with_route(source, 2, true)
        .unwrap();
    let mut state = ProcessorMidiState {
        router: ProcessorMidiRouter::prepare(&table),
        owner_order: Vec::new(),
        owner_waves: Vec::new(),
        delivered: ForeignOutputEvents::new(),
        delivered_tokens: [0; MAX_FOREIGN_OUTPUT_NOTES],
        flush_releases: false,
        scratch_flush_releases: false,
        enabled_sources: [0; BITSET_WORDS],
        enabled_destinations: [0; BITSET_WORDS],
    };

    let mut foreign = RoutingForeignEndpoint::default();
    foreign.schedule_output(
        source.device_id,
        0,
        ForeignNote {
            frame: 0,
            channel: 0,
            pitch: 64,
            kind: ForeignNoteKind::On,
            value: 96,
            note_id: NonZeroU32::new(2),
            is_live: false,
        },
    );
    let config = vst3_state();
    let prepared = PreparedForeignProcessor::new(8, 0, 8)
        .unwrap()
        .with_instrument_profile();
    let active_node = ForeignProcessorNode {
        owner: ProcessorChainOwner::Track(source.track_id),
        device_id: source.device_id,
        device_type: TEST_VST3,
        sample_rate: 48_000,
        configuration: &config,
        prepared,
        automation: None,
        bypassed: false,
        input_gain: 1.0,
        output_gain: 1.0,
    };
    let mut frames = [[0.0_f32; 2]; 8];
    foreign
        .process_segment(active_node, 0, &mut frames, None)
        .unwrap();

    state.router.begin_block();
    state
        .router
        .collect_from_foreign(source, active_node, &mut foreign, 8)
        .unwrap();
    assert_eq!(state.router.total_held_notes(), 1);

    // Next block: source dynamically enters `HostBypass` (`bypassed: true`).
    state.router.begin_block();
    let mut routing_error = None;
    let mut collector = CollectingForeign {
        inner: &mut foreign,
        router: &mut state.router,
        block_frames: 8,
        routing_error: &mut routing_error,
    };
    let bypassed_node = ForeignProcessorNode {
        bypassed: true,
        ..active_node
    };
    collector.collect_after_segment(bypassed_node).unwrap();
    assert!(routing_error.is_none());
    assert_eq!(state.router.total_held_notes(), 0);

    let count = state.deliver_for_track(2).unwrap();
    assert_eq!(count, 1);
    assert_eq!(state.delivered.as_slice()[0].pitch, 64);
    assert_eq!(state.delivered.as_slice()[0].kind, ForeignNoteKind::Off);
}
