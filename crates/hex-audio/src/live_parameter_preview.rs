//! Bounded, lock-free, source-fenced multi-parameter live-preview channel.
//!
//! Unlike `native_parameter_input` (which records single-parameter automation
//! during playing transport with sample-accurate receipt credits), this channel
//! updates an active `Playback` graph in place across both playing and
//! paused/monitoring states without publishing replacement graphs or bumping
//! `status.applied_revision`.
//!
//! Coalescing semantics:
//! - Control pushes `Copy` `Set` / `Clear` commands into a bounded `rtrb` ring
//!   (`COMMAND_CAPACITY = 32`). If the ring is temporarily full, control retains
//!   the newest command in a single `pending` slot for retry without blocking
//!   or dropping terminal `Clear`.
//! - Each callback quantum drains at most `MAX_COMMANDS_PER_BLOCK = 32` queued
//!   commands, coalescing consecutive `Set` updates for the same target so only
//!   the latest preview value is validated and applied once per block.
//! - Source fencing checks `AppliedAudioSource` (output identity, project
//!   generation, audio revision) on both control and callback; any replacement
//!   graph publication, closing output, or output fault clears active preview
//!   cleanly without fabricating receipts.
use crate::prepared::{AppliedAudioSource, Status};
use hex_lattice::NativeTransientBatch;
use rtrb::{Consumer, Producer, RingBuffer};
use std::collections::VecDeque;
use std::sync::{Arc, atomic::Ordering::Acquire};

/// Device, automation curve and fader changes share one gesture owner, queue and terminal clear.
#[derive(Clone, Copy, Debug, PartialEq)]
#[allow(clippy::large_enum_variant)] // Inline Copy payloads keep the callback allocation-free.
pub enum Value {
    Device(NativeTransientBatch),
    TrackGain(hex_engine::TrackGainPreview),
    Curve(hex_engine::CurvePreview),
}

impl From<NativeTransientBatch> for Value {
    fn from(batch: NativeTransientBatch) -> Self {
        Self::Device(batch)
    }
}

pub const COMMAND_CAPACITY: usize = 32;
pub const RECEIPT_CAPACITY: usize = 64;
pub const MAX_COMMANDS_PER_BLOCK: usize = COMMAND_CAPACITY;
const PENDING_TERMINAL_CAPACITY: usize = COMMAND_CAPACITY;

/// Source-fenced identity for one interactive live-preview gesture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub source: AppliedAudioSource,
    /// Strictly non-zero monotonically increasing gesture serial per client.
    pub gesture_serial: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RejectReason {
    InvalidTarget,
    SourceChanged,
    TargetUnavailable,
    OutputClosed,
    OutputFault,
    UnsupportedOutput,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Receipt {
    Applied {
        target: Target,
        sequence: u64,
    },
    Cleared {
        target: Target,
    },
    Rejected {
        target: Target,
        reason: RejectReason,
    },
}

#[derive(Clone, Copy)]
#[allow(clippy::large_enum_variant)]
enum Command {
    Set {
        target: Target,
        sequence: u64,
        batch: Value,
    },
    Clear {
        target: Target,
    },
}

/// Callback decision produced by draining and coalescing one quantum's commands.
#[derive(Clone, Copy)]
#[allow(clippy::large_enum_variant)]
pub(crate) enum Action {
    Set {
        target: Target,
        sequence: u64,
        batch: Value,
    },
    // Only an explicit clear on a valid output may ramp back to authored gain.
    Release,
    Invalidate,
    None,
}

/// Control-side endpoint for zero-swap live parameter previews.
pub struct Control {
    commands: Producer<Command>,
    receipts: Consumer<Receipt>,
    status: Option<Arc<Status>>,
    active: Option<Target>,
    sequence: u64,
    /// FIFO queue of terminal clears that could not yet fit in `commands`.
    /// Never overwritten by later `Set` or `Clear` calls for other targets.
    pending_clears: VecDeque<Target>,
    /// Single coalesced latest `Set` command when the ring is temporarily full.
    pending_set: Option<Command>,
}

/// Callback-side bounded receiver owned inside `NativePluginBank`.
pub(crate) struct Callback {
    commands: Consumer<Command>,
    receipts: Producer<Receipt>,
    active: Option<Target>,
    pending_terminals: [Option<Receipt>; PENDING_TERMINAL_CAPACITY],
    pending_terminal_head: usize,
    pending_terminal_len: usize,
}

pub(crate) fn channel() -> (Control, Box<Callback>) {
    let (commands, incoming) = RingBuffer::new(COMMAND_CAPACITY);
    let (returning, receipts) = RingBuffer::new(RECEIPT_CAPACITY);
    (
        Control {
            commands,
            receipts,
            status: None,
            active: None,
            sequence: 0,
            pending_clears: VecDeque::new(),
            pending_set: None,
        },
        Box::new(Callback {
            commands: incoming,
            receipts: returning,
            active: None,
            pending_terminals: [None; PENDING_TERMINAL_CAPACITY],
            pending_terminal_head: 0,
            pending_terminal_len: 0,
        }),
    )
}

pub(crate) fn constructor_storage_quote() -> Option<usize> {
    use crate::native_callback_owner::ChannelStorage;
    ChannelStorage::ring_bytes::<Command>(COMMAND_CAPACITY)?
        .checked_add(ChannelStorage::ring_bytes::<Receipt>(RECEIPT_CAPACITY)?)?
        .checked_add(std::mem::size_of::<Callback>())
}

impl Control {
    pub(crate) fn bind_status(&mut self, status: Arc<Status>) {
        self.status = Some(status);
    }

    pub fn active_target(&self) -> Option<Target> {
        self.active
    }

    fn check_status(&self, target: Target) -> Result<(), RejectReason> {
        if target.source.output_identity == 0
            || target.source.audio_revision == 0
            || target.gesture_serial == 0
        {
            return Err(RejectReason::InvalidTarget);
        }
        let status = self.status.as_ref().ok_or(RejectReason::OutputClosed)?;
        if status.closing.load(Acquire) {
            return Err(RejectReason::OutputClosed);
        }
        if status.device_fault.load(Acquire) || status.render_fault.load(Acquire) {
            return Err(RejectReason::OutputFault);
        }
        if status.recording_source() != Some(target.source) {
            return Err(RejectReason::SourceChanged);
        }
        Ok(())
    }

    fn flush_pending(&mut self) -> bool {
        while let Some(&target) = self.pending_clears.front() {
            if self.commands.push(Command::Clear { target }).is_ok() {
                self.pending_clears.pop_front();
            } else {
                return false;
            }
        }
        if let Some(command) = self.pending_set {
            if self.commands.push(command).is_ok() {
                self.pending_set = None;
                true
            } else {
                false
            }
        } else {
            true
        }
    }

    /// Stage a live preview for `target`.
    ///
    /// Returns the assigned monotonic sequence number on acceptance. Never
    /// blocks: if the bounded ring is momentarily full, retains the latest
    /// `Set` in `pending_set` without disturbing queued terminal `Clear`s.
    pub fn set(&mut self, target: Target, batch: impl Into<Value>) -> Result<u64, RejectReason> {
        self.check_status(target)?;
        let batch = batch.into();
        if let Value::Device(device) = batch
            && (device.validate_structure().is_err() || device.is_empty())
        {
            return Err(RejectReason::InvalidTarget);
        }
        let sequence = self
            .sequence
            .checked_add(1)
            .ok_or(RejectReason::InvalidTarget)?;
        self.sequence = sequence;
        self.active = Some(target);
        let command = Command::Set {
            target,
            sequence,
            batch,
        };
        if !self.flush_pending() || self.commands.push(command).is_err() {
            // Coalesce onto the single pending_set slot so rapid pointer moves
            // never block control, while preserving any earlier pending_clears.
            self.pending_set = Some(command);
        }
        Ok(sequence)
    }

    /// Explicitly clear the live-preview override for `target`.
    ///
    /// Supersedes any unsent `pending_set` for the same target and retains
    /// earlier pending clears for other targets in FIFO order.
    pub fn clear(&mut self, target: Target) -> Result<(), RejectReason> {
        if target.gesture_serial == 0 {
            return Err(RejectReason::InvalidTarget);
        }
        let status = self.status.as_ref().ok_or(RejectReason::OutputClosed)?;
        if status.closing.load(Acquire) {
            self.active = None;
            self.pending_clears.clear();
            self.pending_set = None;
            return Err(RejectReason::OutputClosed);
        }
        if self.active == Some(target) {
            self.active = None;
        }
        // Clear supersedes any unsent Set for the same target.
        if matches!(self.pending_set, Some(Command::Set { target: p, .. }) if p == target) {
            self.pending_set = None;
        }
        let command = Command::Clear { target };
        if (!self.flush_pending() || self.commands.push(command).is_err())
            && !self.pending_clears.contains(&target)
        {
            self.pending_clears.push_back(target);
        }
        Ok(())
    }

    /// Attempt to push a retained pending command into the ring.
    pub fn retry_pending(&mut self) -> bool {
        self.flush_pending()
    }

    /// Drain callback-side application/rejection receipts.
    pub fn drain_receipts(&mut self, mut visit: impl FnMut(Receipt)) {
        while let Ok(receipt) = self.receipts.pop() {
            if let Receipt::Rejected { target, .. } | Receipt::Cleared { target } = receipt
                && self.active == Some(target)
            {
                self.active = None;
            }
            visit(receipt);
        }
    }
}

impl Callback {
    fn flush_pending_terminals(&mut self) {
        while self.pending_terminal_len > 0 {
            let Some(receipt) = self.pending_terminals[self.pending_terminal_head] else {
                self.pending_terminal_head =
                    (self.pending_terminal_head + 1) % PENDING_TERMINAL_CAPACITY;
                self.pending_terminal_len -= 1;
                continue;
            };
            if self.receipts.push(receipt).is_err() {
                break;
            }
            self.pending_terminals[self.pending_terminal_head] = None;
            self.pending_terminal_head =
                (self.pending_terminal_head + 1) % PENDING_TERMINAL_CAPACITY;
            self.pending_terminal_len -= 1;
        }
    }

    fn enqueue_pending_terminal(&mut self, receipt: Receipt) {
        if self.pending_terminal_len > 0 {
            let last_idx = (self.pending_terminal_head + self.pending_terminal_len - 1)
                % PENDING_TERMINAL_CAPACITY;
            if self.pending_terminals[last_idx] == Some(receipt) {
                return;
            }
        }
        if self.pending_terminal_len < PENDING_TERMINAL_CAPACITY {
            let tail = (self.pending_terminal_head + self.pending_terminal_len)
                % PENDING_TERMINAL_CAPACITY;
            self.pending_terminals[tail] = Some(receipt);
            self.pending_terminal_len += 1;
        } else {
            // Bounded ring is saturated with older terminals; advance head to retain
            // the newest terminal without blocking or allocating on callback.
            self.pending_terminals[self.pending_terminal_head] = Some(receipt);
            self.pending_terminal_head =
                (self.pending_terminal_head + 1) % PENDING_TERMINAL_CAPACITY;
        }
    }

    fn emit(&mut self, receipt: Receipt) {
        self.flush_pending_terminals();
        let is_terminal = matches!(receipt, Receipt::Cleared { .. } | Receipt::Rejected { .. });
        if is_terminal {
            if self.pending_terminal_len > 0 || self.receipts.push(receipt).is_err() {
                self.enqueue_pending_terminal(receipt);
            }
        } else if self.pending_terminal_len == 0 && self.receipts.slots() > 1 {
            // Reserve at least one slot for terminal `Cleared`/`Rejected` receipts and
            // never reorder non-terminal `Applied` progress ahead of queued terminals.
            let _ = self.receipts.push(receipt);
        }
    }

    /// Drain up to `MAX_COMMANDS_PER_BLOCK` commands, coalescing redundant `Set`
    /// updates and validating every target against `validate`.
    pub(crate) fn prepare(
        &mut self,
        mut validate: impl FnMut(Target) -> Result<(), RejectReason>,
    ) -> Action {
        self.flush_pending_terminals();
        let mut action = Action::None;
        let mut drained = 0usize;
        let mut last_terminal: Option<Receipt> = None;
        while drained < MAX_COMMANDS_PER_BLOCK {
            let Ok(command) = self.commands.pop() else {
                break;
            };
            drained += 1;
            match command {
                Command::Set {
                    target,
                    sequence,
                    batch,
                } => {
                    if let Err(reason) = validate(target) {
                        let receipt = Receipt::Rejected { target, reason };
                        if last_terminal != Some(receipt) {
                            self.emit(receipt);
                            last_terminal = Some(receipt);
                        }
                        if self.active == Some(target) {
                            self.active = None;
                            action = Action::Invalidate;
                        }
                    } else {
                        self.active = Some(target);
                        action = Action::Set {
                            target,
                            sequence,
                            batch,
                        };
                    }
                }
                Command::Clear { target } => {
                    if self.active.is_none() || self.active == Some(target) {
                        self.active = None;
                        action = if validate(target).is_ok() {
                            Action::Release
                        } else {
                            Action::Invalidate
                        };
                    }
                    let receipt = Receipt::Cleared { target };
                    if last_terminal != Some(receipt) {
                        self.emit(receipt);
                        last_terminal = Some(receipt);
                    }
                }
            }
        }
        // Re-verify an already-active target even when no new command arrived
        // this block (e.g. a replacement graph was installed or output faulted).
        if matches!(action, Action::None)
            && let Some(active) = self.active
            && let Err(reason) = validate(active)
        {
            self.active = None;
            let receipt = Receipt::Rejected {
                target: active,
                reason,
            };
            if last_terminal != Some(receipt) {
                self.emit(receipt);
            }
            action = Action::Invalidate;
        }
        action
    }

    pub(crate) fn record_applied(&mut self, target: Target, sequence: u64) {
        self.emit(Receipt::Applied { target, sequence });
    }

    pub(crate) fn reject_active(&mut self, target: Target, reason: RejectReason) {
        if self.active == Some(target) {
            self.active = None;
        }
        self.emit(Receipt::Rejected { target, reason });
    }

    pub(crate) fn invalidate(&mut self, reason: RejectReason) {
        self.flush_pending_terminals();
        let mut last_terminal: Option<Receipt> = None;
        if let Some(active) = self.active.take() {
            let receipt = Receipt::Rejected {
                target: active,
                reason,
            };
            self.emit(receipt);
            last_terminal = Some(receipt);
        }
        // Drain any racing queued commands so control receives terminal receipts
        // instead of hanging when render_fault or device_fault is latched.
        let mut drained = 0usize;
        while drained < MAX_COMMANDS_PER_BLOCK {
            let Ok(command) = self.commands.pop() else {
                break;
            };
            drained += 1;
            let receipt = match command {
                Command::Set { target, .. } => Receipt::Rejected { target, reason },
                Command::Clear { target } => Receipt::Cleared { target },
            };
            if last_terminal != Some(receipt) {
                self.emit(receipt);
                last_terminal = Some(receipt);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prepared::{self, PublicationPolicy};
    use hex_devices::eq::{EqState, Node, NodeId, NodeParameter};
    use hex_engine::{
        Audio, AudioSourceContext, PreparedRevision, ProcessorChainOwner,
        playback::{Playback, PlaybackCommand},
    };
    use hex_lattice::{NativeTransientOperation, NativeTransientValue, ProcessorInstanceIdentity};
    use hex_lattice_contract::ParameterValue;
    use hex_project::{Command, Created, Editor, Project};
    use std::{collections::BTreeMap, sync::Arc};

    fn eq_fixture() -> (
        Editor,
        BTreeMap<hex_project::AssetId, Audio>,
        Arc<PreparedRevision>,
        ProcessorInstanceIdentity,
        NodeId,
    ) {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let node_id = NodeId::new(1).unwrap();
        let mut eq_state = EqState::default();
        eq_state
            .add(Node::new(node_id, 1_000.0, 0.0, 0).unwrap())
            .unwrap();
        let Created::Imported { track, asset, .. } = editor
            .execute(Command::from(
                hex_project::ClipCommand::ImportPreparedAudioTrack {
                    name: "preview".into(),
                    path: "memory/preview.wav".into(),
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
        let frames: Vec<[f32; 2]> = (0..8192)
            .map(|i| {
                let p = i as f32 * 0.31;
                [p.sin() * 0.2, p.cos() * -0.2]
            })
            .collect();
        let media = BTreeMap::from([(asset, Audio::new(48_000, frames).unwrap())]);
        let revision = Arc::new(
            PreparedRevision::prepare(
                editor.project(),
                &media,
                Arc::new(hex_devices::SineTable::new()),
                None,
            )
            .unwrap(),
        );
        let identity = ProcessorInstanceIdentity::new(
            ProcessorChainOwner::Track(track.value()),
            device.value(),
        )
        .unwrap();
        (editor, media, revision, identity, node_id)
    }

    #[test]
    fn live_preview_updates_in_place_without_bumping_applied_revision_and_with_zero_allocations() {
        assert!(!std::mem::needs_drop::<super::Command>());
        assert!(!std::mem::needs_drop::<super::Receipt>());

        let (editor, _media, revision, identity, node_id) = eq_fixture();
        let (mut control, mut callback) = prepared::channel(48_000).unwrap();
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
        let context = AudioSourceContext {
            project_generation: 1,
            editor_revision: 1,
        };
        let pub_rev = control
            .publish_with_admission_and_source_on_control(
                Playback::try_from_prepared_with_session(Arc::clone(&revision)).unwrap(),
                PublicationPolicy::InheritRuntime,
                context,
                |_| Ok::<(), ()>(()),
            )
            .unwrap();
        control.command(PlaybackCommand::Play).unwrap();

        let mut block = [[0.0_f32; 2]; 256];
        callback.begin_block();
        callback.render(&mut block).unwrap();
        assert_eq!(control.status.applied_revision.load(Acquire), pub_rev);
        let source = control.status.recording_source().unwrap();
        assert_eq!(source.audio_revision, pub_rev);

        let target = Target {
            source,
            gesture_serial: 1,
        };
        let make_batch = |freq: f32, gain: f32| {
            NativeTransientBatch::try_from_slice(
                identity,
                &[
                    NativeTransientOperation::Set(NativeTransientValue::Parameter {
                        id: node_id.parameter(NodeParameter::Frequency).unwrap(),
                        value: ParameterValue::Float(freq),
                    }),
                    NativeTransientOperation::Set(NativeTransientValue::Parameter {
                        id: node_id.parameter(NodeParameter::Gain).unwrap(),
                        value: ParameterValue::Float(gain),
                    }),
                ],
            )
            .unwrap()
        };

        // Queue a burst of 40 updates (> COMMAND_CAPACITY) to test non-blocking coalescing.
        let mut last_seq = 0;
        for step in 0..40 {
            last_seq = control
                .live_parameter_preview
                .set(target, make_batch(1_200.0 + step as f32 * 30.0, 9.0))
                .unwrap();
        }

        // Measure callback blocks under allocation-probe: zero total & signed-net allocations.
        let mut live_block = [[0.0_f32; 2]; 256];
        let mut probe_render = || {
            callback.begin_block();
            callback.render(&mut live_block).unwrap();
        };
        #[cfg(feature = "allocation-probe")]
        {
            let measured = allocation_counter::measure(&mut probe_render);
            assert_eq!(
                (
                    measured.count_total,
                    measured.bytes_total,
                    measured.count_current,
                    measured.bytes_current,
                ),
                (0, 0, 0, 0),
                "live preview set callback must not allocate"
            );
        }
        #[cfg(not(feature = "allocation-probe"))]
        probe_render();

        // Flush pending coalesced command and render one more block.
        assert!(control.live_parameter_preview.retry_pending());
        callback.begin_block();
        callback.render(&mut live_block).unwrap();

        // applied_revision MUST NOT have advanced!
        assert_eq!(control.status.applied_revision.load(Acquire), pub_rev);
        let mut receipts = Vec::new();
        control
            .live_parameter_preview
            .drain_receipts(|r| receipts.push(r));
        assert!(receipts.contains(&Receipt::Applied {
            target,
            sequence: last_seq,
        }));

        // Clear preview: zero allocations, still zero applied_revision bump.
        control.live_parameter_preview.clear(target).unwrap();
        let mut clear_render = || {
            callback.begin_block();
            callback.render(&mut live_block).unwrap();
        };
        #[cfg(feature = "allocation-probe")]
        {
            let measured = allocation_counter::measure(&mut clear_render);
            assert_eq!(
                (
                    measured.count_total,
                    measured.bytes_total,
                    measured.count_current,
                    measured.bytes_current,
                ),
                (0, 0, 0, 0),
                "live preview clear callback must not allocate"
            );
        }
        #[cfg(not(feature = "allocation-probe"))]
        clear_render();
        assert_eq!(control.status.applied_revision.load(Acquire), pub_rev);
        receipts.clear();
        control
            .live_parameter_preview
            .drain_receipts(|r| receipts.push(r));
        assert!(receipts.contains(&Receipt::Cleared { target }));

        let track = editor.project().tracks()[0].id();
        assert!(hex_engine::TrackGainPreview::prepare(&revision, track, f32::NAN).is_none());
        for pan in [f32::NAN, -1.01, 1.01] {
            assert!(hex_engine::TrackGainPreview::prepare_balance(&revision, track, pan).is_none());
        }
        for pan in [-1., 0., 1.] {
            assert!(hex_engine::TrackGainPreview::prepare_balance(&revision, track, pan).is_some());
        }
        #[cfg(feature = "allocation-probe")]
        {
            let gain = hex_engine::TrackGainPreview::prepare(&revision, track, 0.0).unwrap();
            control
                .live_parameter_preview
                .set(target, Value::TrackGain(gain))
                .unwrap();
            let measured = allocation_counter::measure(|| {
                callback.begin_block();
                callback.render(&mut live_block).unwrap();
            });
            assert_eq!(
                (
                    measured.count_total,
                    measured.bytes_total,
                    measured.count_current,
                    measured.bytes_current
                ),
                (0, 0, 0, 0)
            );
            assert_eq!(live_block[255], [0.0; 2]);
            assert_eq!(control.status.applied_revision.load(Acquire), pub_rev);
        }

        // Replacement graph publication invalidates an active preview cleanly.
        let target2 = Target {
            source,
            gesture_serial: 2,
        };
        control
            .live_parameter_preview
            .set(target2, make_batch(3_000.0, 6.0))
            .unwrap();
        callback.begin_block();
        callback.render(&mut live_block).unwrap();

        let next_rev = control
            .publish_with_admission_and_source_on_control(
                Playback::try_from_prepared_with_session(revision).unwrap(),
                PublicationPolicy::InheritRuntime,
                AudioSourceContext {
                    project_generation: 1,
                    editor_revision: 2,
                },
                |_| Ok::<(), ()>(()),
            )
            .unwrap();
        assert_eq!(next_rev, pub_rev + 1);
        callback.begin_block();
        callback.render(&mut live_block).unwrap();
        assert_eq!(control.status.applied_revision.load(Acquire), next_rev);
        receipts.clear();
        control
            .live_parameter_preview
            .drain_receipts(|r| receipts.push(r));
        assert!(receipts.contains(&Receipt::Rejected {
            target: target2,
            reason: RejectReason::SourceChanged,
        }));

        // Stale AppliedAudioSource is refused on control immediately.
        assert_eq!(
            control
                .live_parameter_preview
                .set(target2, make_batch(2_000.0, 3.0)),
            Err(RejectReason::SourceChanged)
        );
        // Closing output is refused cleanly.
        control.request_shutdown();
        let fresh_source = control.status.recording_source().unwrap();
        assert_eq!(
            control.live_parameter_preview.set(
                Target {
                    source: fresh_source,
                    gesture_serial: 3,
                },
                make_batch(2_000.0, 3.0),
            ),
            Err(RejectReason::OutputClosed)
        );
    }

    #[test]
    fn full_ring_preserves_pending_clear_across_subsequent_clear_and_set() {
        let (_editor, _audio, revision, identity, node_id) = eq_fixture();
        let freq_id = node_id.parameter(NodeParameter::Frequency).unwrap();
        let make_batch = |hz: f32| {
            NativeTransientBatch::single(
                identity,
                NativeTransientOperation::Set(NativeTransientValue::Parameter {
                    id: freq_id,
                    value: ParameterValue::Float(hz),
                }),
            )
        };
        let (mut control, mut callback) = prepared::channel(48_000).unwrap();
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
        let playback = Playback::try_from_prepared_with_session(Arc::clone(&revision)).unwrap();
        control
            .publish_with_admission_and_source_on_control(
                playback,
                PublicationPolicy::InheritRuntime,
                AudioSourceContext {
                    project_generation: 1,
                    editor_revision: 1,
                },
                |_| Ok::<(), ()>(()),
            )
            .unwrap();
        let mut block = [[0.0f32; 2]; 128];
        callback.begin_block();
        callback.render(&mut block).unwrap();

        let source = control.status.recording_source().unwrap();
        let t1 = Target {
            source,
            gesture_serial: 1,
        };
        let t2 = Target {
            source,
            gesture_serial: 2,
        };
        let t3 = Target {
            source,
            gesture_serial: 3,
        };

        // Saturate the 32-slot command ring with t1 Set commands.
        for i in 0..COMMAND_CAPACITY {
            control
                .live_parameter_preview
                .set(t1, make_batch(1_000.0 + i as f32))
                .unwrap();
        }
        // Queue Clear(t1) onto overflow, followed by Clear(t2) and Set(t3) before callback drains.
        control.live_parameter_preview.clear(t1).unwrap();
        control.live_parameter_preview.clear(t2).unwrap();
        let seq3 = control
            .live_parameter_preview
            .set(t3, make_batch(3_000.0))
            .unwrap();

        // Drain first 32 commands (all Set(t1)), then flush pending_clears + pending_set.
        let mut receipts = Vec::new();
        for _ in 0..4 {
            callback.begin_block();
            callback.render(&mut block).unwrap();
            control.live_parameter_preview.retry_pending();
            control
                .live_parameter_preview
                .drain_receipts(|r| receipts.push(r));
        }

        assert!(
            receipts.contains(&Receipt::Cleared { target: t1 }),
            "Clear(t1) must never be dropped when ring overflows: {receipts:?}"
        );
        assert!(
            receipts.contains(&Receipt::Cleared { target: t2 }),
            "Clear(t2) must be emitted: {receipts:?}"
        );
        assert!(
            receipts.contains(&Receipt::Applied {
                target: t3,
                sequence: seq3,
            }),
            "Set(t3) must apply after pending clears: {receipts:?}"
        );
        assert_eq!(control.live_parameter_preview.active_target(), Some(t3));
    }

    #[test]
    fn racing_preview_commands_receive_output_fault_during_render_and_device_fault() {
        use std::sync::atomic::Ordering::Release;
        let (_editor, _audio, revision, identity, node_id) = eq_fixture();
        let batch = NativeTransientBatch::single(
            identity,
            NativeTransientOperation::Set(NativeTransientValue::Parameter {
                id: node_id.parameter(NodeParameter::Frequency).unwrap(),
                value: ParameterValue::Float(2_500.0),
            }),
        );

        for is_device_fault in [false, true] {
            let (mut control, mut callback) = prepared::channel(48_000).unwrap();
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
            let playback = Playback::try_from_prepared_with_session(Arc::clone(&revision)).unwrap();
            control
                .publish_with_admission_and_source_on_control(
                    playback,
                    PublicationPolicy::InheritRuntime,
                    AudioSourceContext {
                        project_generation: 1,
                        editor_revision: 1,
                    },
                    |_| Ok::<(), ()>(()),
                )
                .unwrap();
            let mut block = [[0.0f32; 2]; 128];
            callback.begin_block();
            callback.render(&mut block).unwrap();

            let source = control.status.recording_source().unwrap();
            let target = Target {
                source,
                gesture_serial: 1,
            };
            // Enqueue preview before fault is latched on callback.
            control.live_parameter_preview.set(target, batch).unwrap();
            assert_eq!(control.live_parameter_preview.active_target(), Some(target));

            if is_device_fault {
                control.status.device_fault.store(true, Release);
            } else {
                control.status.render_fault.store(true, Release);
            }

            callback.begin_block();
            callback.render(&mut block).unwrap();

            let mut receipts = Vec::new();
            control
                .live_parameter_preview
                .drain_receipts(|r| receipts.push(r));
            assert!(
                receipts.contains(&Receipt::Rejected {
                    target,
                    reason: RejectReason::OutputFault,
                }),
                "is_device_fault={is_device_fault}: expected OutputFault rejection, got {receipts:?}"
            );
            assert_eq!(control.live_parameter_preview.active_target(), None);
        }
    }

    #[test]
    fn full_command_burst_invalidation_delivers_tail_terminal_receipt_without_overflow() {
        use std::sync::atomic::Ordering::Release;
        let (_editor, _audio, revision, identity, node_id) = eq_fixture();
        let batch = NativeTransientBatch::single(
            identity,
            NativeTransientOperation::Set(NativeTransientValue::Parameter {
                id: node_id.parameter(NodeParameter::Frequency).unwrap(),
                value: ParameterValue::Float(2_500.0),
            }),
        );
        let (mut control, mut callback) = prepared::channel(48_000).unwrap();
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
        let playback = Playback::try_from_prepared_with_session(Arc::clone(&revision)).unwrap();
        control
            .publish_with_admission_and_source_on_control(
                playback,
                PublicationPolicy::InheritRuntime,
                AudioSourceContext {
                    project_generation: 1,
                    editor_revision: 1,
                },
                |_| Ok::<(), ()>(()),
            )
            .unwrap();
        let mut block = [[0.0f32; 2]; 128];
        callback.begin_block();
        callback.render(&mut block).unwrap();

        let source = control.status.recording_source().unwrap();
        let mut last_target = Target {
            source,
            gesture_serial: 1,
        };
        // Fill all 32 command slots with distinct gesture serials (worst-case non-coalesceable burst).
        for serial in 1..=(COMMAND_CAPACITY as u64) {
            last_target = Target {
                source,
                gesture_serial: serial,
            };
            control
                .live_parameter_preview
                .set(last_target, batch)
                .unwrap();
        }
        assert_eq!(
            control.live_parameter_preview.active_target(),
            Some(last_target)
        );

        control.status.device_fault.store(true, Release);
        callback.begin_block();
        callback.render(&mut block).unwrap();

        let mut receipts = Vec::new();
        control
            .live_parameter_preview
            .drain_receipts(|r| receipts.push(r));
        assert_eq!(receipts.len(), COMMAND_CAPACITY);
        assert!(receipts.contains(&Receipt::Rejected {
            target: last_target,
            reason: RejectReason::OutputFault,
        }));
        assert_eq!(
            control.live_parameter_preview.active_target(),
            None,
            "newest target at tail of full 32-command burst must not be stranded by receipt overflow"
        );
    }

    #[test]
    fn terminal_cleared_and_rejected_receipts_survive_saturated_applied_receipt_ring() {
        let (mut control, mut cb) = channel();
        let source = AppliedAudioSource {
            context: AudioSourceContext {
                project_generation: 1,
                editor_revision: 1,
            },
            audio_revision: 1,
            output_identity: 1,
        };
        let t1 = Target {
            source,
            gesture_serial: 1,
        };
        let t2 = Target {
            source,
            gesture_serial: 2,
        };
        // Flood more than RECEIPT_CAPACITY non-terminal Applied receipts without draining control.
        for seq in 1..=(RECEIPT_CAPACITY as u64 + 16) {
            cb.record_applied(t1, seq);
        }
        // Emit terminal Cleared and Rejected receipts while the ring is full.
        cb.emit(Receipt::Cleared { target: t1 });
        cb.reject_active(t2, RejectReason::SourceChanged);

        let mut drained = Vec::new();
        control.drain_receipts(|r| drained.push(r));
        // Flush any deferred terminals on the next callback quantum after control drains.
        let _ = cb.prepare(|_| Ok(()));
        control.drain_receipts(|r| drained.push(r));

        assert!(
            drained.contains(&Receipt::Cleared { target: t1 }),
            "terminal Cleared receipt must never be lost when receipt ring is saturated"
        );
        assert!(
            drained.contains(&Receipt::Rejected {
                target: t2,
                reason: RejectReason::SourceChanged,
            }),
            "terminal Rejected receipt must never be lost when receipt ring is saturated"
        );
    }
}
