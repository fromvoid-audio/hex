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
