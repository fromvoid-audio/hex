//! Source-fenced native parameter automation control endpoint supporting up to
//! `MAX_CONCURRENT_TARGETS` simultaneous Touch/Latch/Write overrides across
//! Tracks, Returns, Main, and Sources with zero audio-thread allocations.
//! Commands and receipts carry Copy values only; engine processing and final
//! checked sink delivery are separate.
//! Sixty-four normal commands may be outstanding; each concurrent target plus
//! Release and Cancel keeps reserved terminal capacity.
use crate::{
    live_delivery::{
        CAPACITY, Credits, IN_FLIGHT, MAX_CONCURRENT_TARGETS as LIVE_MAX_TARGETS, Pending,
    },
    prepared::{AppliedAudioSource, Status},
};
use hex_engine::{NativeParameterApplication, NativeParameterInputTarget};
use hex_lattice::{NativeTransientOperation, NativeTransientValue, ProcessorChainOwner};
use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::Arc;

/// Maximum outstanding receipts for ordinary parameter values (including
/// superseded values) before control must consume delivery credits.
pub const MAX_PENDING_VALUE_RECEIPTS: usize = IN_FLIGHT;

/// Maximum outstanding receipts including reserved terminal capacity.
pub const MAX_PENDING_RECEIPTS: usize = CAPACITY;

/// Maximum concurrent active/latched native parameter overrides.
pub const MAX_CONCURRENT_TARGETS: usize = LIVE_MAX_TARGETS;

/// Per-target release behavior matching `hex-engine`'s `LiveOverrideRelease`:
/// `Rejoin` clears and rejoins the underlying curve on pointer release (Touch),
/// while `HoldLatch` keeps holding the written value until explicitly flushed (Latch/Write).
pub use hex_engine::LiveOverrideRelease as ReleaseMode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub source: AppliedAudioSource,
    pub input: NativeParameterInputTarget,
    pub transport_epoch: u64,
    /// Strictly increasing per endpoint, including cancelled gestures.
    pub gesture_serial: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AbortReason {
    SourceChanged,
    /// The source still matches, but its current runtime refuses this target.
    TargetUnavailable,
    TransportChanged,
    OutputFailed,
    UnsupportedOutput,
    Cancelled,
    ClockExhausted,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Receipt {
    Applied {
        target: Target,
        sequence: u64,
        application: NativeParameterApplication,
    },
    Superseded {
        target: Target,
        sequence: u64,
    },
    Finished {
        target: Target,
        application: NativeParameterApplication,
    },
    Aborted {
        target: Target,
        reason: AbortReason,
    },
}

impl Receipt {
    pub fn target(self) -> Target {
        match self {
            Self::Applied { target, .. }
            | Self::Superseded { target, .. }
            | Self::Finished { target, .. }
            | Self::Aborted { target, .. } => target,
        }
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Set {
        value: NativeTransientValue,
        release: ReleaseMode,
    },
    Release,
    Cancel,
    FlushOwner(ProcessorChainOwner),
    FlushAll,
}

#[derive(Clone, Copy)]
struct Command {
    target: Target,
    sequence: u64,
    kind: Kind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Finishing {
    Release,
    Cancel,
    Flush,
}

#[derive(Clone, Copy)]
struct ControlSlot {
    monitor: bool,
    target: Target,
    release: ReleaseMode,
    sequence: u64,
    latched: bool,
    finishing: Option<Finishing>,
}

pub struct Control {
    commands: Producer<Command>,
    receipts: Consumer<Receipt>,
    slots: [Option<ControlSlot>; MAX_CONCURRENT_TARGETS],
    last_gesture: u64,
    credits: Credits,
    status: Option<Arc<Status>>,
}

#[derive(Clone, Copy)]
pub(crate) struct ApplicationClock {
    pub arrangement_frame: u64,
    pub loop_pass: u64,
    pub performance_frame: u64,
}

#[derive(Clone, Copy)]
struct CallbackSlot {
    // The device stage can trail transport by a different amount for each target.
    last_application: Option<ApplicationClock>,
    target: Target,
    release: ReleaseMode,
    value: Option<NativeTransientOperation>,
    latched: bool,
    flushing: bool,
    staged: Option<Command>,
}

/// Zero-allocation action emitted by [`Callback::prepare_slots`] to synchronize
/// `hex_engine`'s single-slot or multi-slot native parameter overrides.
#[derive(Clone, Copy)]
pub(crate) struct PreparedNativeSlot {
    pub(crate) target: Target,
    pub(crate) operation: NativeTransientOperation,
    pub(crate) release: ReleaseMode,
}

#[derive(Clone, Copy)]
pub(crate) struct PreparedNativeOverrides {
    slots: [Option<PreparedNativeSlot>; MAX_CONCURRENT_TARGETS],
    len: usize,
    pub(crate) use_multi: bool,
    pub(crate) restage: bool,
}

impl PreparedNativeOverrides {
    fn empty() -> Self {
        Self {
            slots: [None; MAX_CONCURRENT_TARGETS],
            len: 0,
            use_multi: false,
            restage: false,
        }
    }

    fn push(&mut self, slot: PreparedNativeSlot) {
        if let Some(entry) = self.slots.get_mut(self.len) {
            *entry = Some(slot);
            self.len += 1;
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn first(&self) -> Option<PreparedNativeSlot> {
        self.slots[0]
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = PreparedNativeSlot> + '_ {
        self.slots[..self.len].iter().flatten().copied()
    }
}

pub(crate) struct Callback {
    commands: Consumer<Command>,
    receipts: Producer<Receipt>,
    slots: [Option<CallbackSlot>; MAX_CONCURRENT_TARGETS],
    pending: Pending<Receipt>,
    // The engine retains overrides between blocks. When membership changes,
    // retire the previous input set before staging all surviving values.
    restage: bool,
    // Control issues strictly increasing gesture serials. Keep a monotonic
    // watermark for all serials below active gestures plus a bounded inline
    // set for out-of-order terminations while sibling concurrent slots remain open.
    terminated_watermark: u64,
    terminated_recent: [u64; CAPACITY],
    terminated_recent_len: usize,
    pub(crate) receipt_fault: bool,
}

/// Allocate the entire native endpoint on control. Its fixed pending receipts
/// must not inflate every outer prepared-callback constructor/move stack frame.
/// The existing prepared callback retains and retires this Box on control.
pub(crate) fn channel() -> (Control, Box<Callback>) {
    let (commands, incoming) = RingBuffer::new(CAPACITY);
    let (returning, receipts) = RingBuffer::new(CAPACITY);
    (
        Control {
            commands,
            receipts,
            slots: [None; MAX_CONCURRENT_TARGETS],
            last_gesture: 0,
            credits: Credits::default(),
            status: None,
        },
        Box::new(Callback {
            commands: incoming,
            receipts: returning,
            slots: [None; MAX_CONCURRENT_TARGETS],
            pending: Pending::default(),
            restage: false,
            terminated_watermark: 0,
            terminated_recent: [0; CAPACITY],
            terminated_recent_len: 0,
            receipt_fault: false,
        }),
    )
}

pub(crate) fn constructor_storage_quote() -> Option<usize> {
    use crate::native_callback_owner::ChannelStorage;
    ChannelStorage::ring_bytes::<Command>(CAPACITY)?
        .checked_add(ChannelStorage::ring_bytes::<Receipt>(CAPACITY)?)?
        .checked_add(std::mem::size_of::<Callback>())
}

impl Control {
    pub(crate) fn bind_status(&mut self, status: Arc<Status>) {
        self.status = Some(status);
    }

    pub fn target(&self) -> Option<Target> {
        self.active_targets().next()
    }

    pub fn active_count(&self) -> usize {
        self.slots.iter().filter(|slot| slot.is_some()).count()
    }

    pub fn active_targets(&self) -> impl Iterator<Item = Target> + '_ {
        self.slots
            .iter()
            .flatten()
            .filter(|slot| !slot.monitor)
            .map(|slot| slot.target)
    }

    pub fn is_latched(&self, target: Target) -> bool {
        self.slots
            .iter()
            .flatten()
            .any(|slot| slot.target == target && slot.latched)
    }

    /// Queue a playing-transport gesture with Touch (`ReleaseMode::Rejoin`) semantics.
    pub fn begin(
        &mut self,
        target: Target,
        value: NativeTransientValue,
    ) -> Result<(), &'static str> {
        self.begin_with_release(target, value, ReleaseMode::Rejoin)
    }

    /// Queue a playing-transport gesture with explicit [`ReleaseMode`] semantics
    /// (`Rejoin` for Touch, `HoldLatch` for Latch/Write). Supports up to
    /// `MAX_CONCURRENT_TARGETS` simultaneous targets.
    pub fn begin_with_release(
        &mut self,
        target: Target,
        value: NativeTransientValue,
        release: ReleaseMode,
    ) -> Result<(), &'static str> {
        self.begin_slot(target, value, release, false)
    }

    pub(crate) fn monitor_bypass(
        &mut self,
        target: Target,
        bypassed: bool,
    ) -> Result<(), &'static str> {
        let value = NativeTransientValue::HostBypass(bypassed);
        if let Some(slot) = self
            .slots
            .iter()
            .flatten()
            .find(|s| s.monitor && s.target.input == target.input)
        {
            if slot.target.source != target.source
                || slot.target.transport_epoch != target.transport_epoch
            {
                return Err("bypass monitoring source changed");
            }
            return self.change_for(slot.target, value);
        }
        self.begin_slot(target, value, ReleaseMode::HoldLatch, true)
    }

    fn begin_slot(
        &mut self,
        target: Target,
        value: NativeTransientValue,
        release: ReleaseMode,
        monitor: bool,
    ) -> Result<(), &'static str> {
        // Console switches already have a project event. Unlike a parameter
        // take they can be invalidated by publication without losing a draft.
        let reserve = !monitor && self.target().is_none();
        let was_empty = self.active_count() == 0;
        if was_empty && !self.credits.is_empty() {
            return Err("finish native parameter input and drain its receipts first");
        }
        if self
            .slots
            .iter()
            .flatten()
            .any(|slot| slot.target == target || slot.target.input == target.input)
        {
            return Err("finish native parameter input and drain its receipts first");
        }
        if target.source.output_identity == 0
            || target.source.audio_revision == 0
            || target.source.context.editor_revision == 0
            || target.transport_epoch == 0
            || target.gesture_serial <= self.last_gesture
        {
            return Err("native parameter input target is invalid or reused");
        }
        if value.target() != target.input.target() {
            return Err("native parameter input value targets another control");
        }
        if !self.credits.available() {
            return Err("native parameter input is applying; retry the value");
        }
        let empty_index = self
            .slots
            .iter()
            .position(Option::is_none)
            .ok_or("concurrent native parameter input capacity exceeded")?;
        let status = self
            .status
            .as_ref()
            .ok_or("native parameter input output is unavailable")?;
        if status.recording_source() != Some(target.source)
            || status
                .transport_epoch
                .load(std::sync::atomic::Ordering::Acquire)
                != target.transport_epoch
        {
            return Err("native parameter input source changed");
        }
        if reserve {
            status.reserve_parameter_input(crate::prepared::ParameterInputOwner::Native)?;
        }
        if self
            .commands
            .push(Command {
                target,
                sequence: 1,
                kind: Kind::Set { value, release },
            })
            .is_err()
        {
            if reserve {
                status.parameter_input_end(crate::prepared::ParameterInputOwner::Native);
            }
            return Err("native parameter input command queue is full");
        }
        self.slots[empty_index] = Some(ControlSlot {
            monitor,
            target,
            release,
            sequence: 1,
            latched: false,
            finishing: None,
        });
        self.last_gesture = target.gesture_serial;
        self.credits.issued();
        Ok(())
    }

    pub fn change(&mut self, value: NativeTransientValue) -> Result<(), &'static str> {
        let target = self
            .target()
            .ok_or("native parameter input has not begun")?;
        self.change_for(target, value)
    }

    pub fn change_for(
        &mut self,
        target: Target,
        value: NativeTransientValue,
    ) -> Result<(), &'static str> {
        let slot_index = self
            .slots
            .iter()
            .position(|slot| slot.is_some_and(|s| s.target == target))
            .ok_or("native parameter input has not begun")?;
        let slot = self.slots[slot_index].ok_or("native parameter input has not begun")?;
        if slot.finishing.is_some() {
            return Err("native parameter input is finishing");
        }
        if value.target() != target.input.target() {
            return Err("native parameter input value targets another control");
        }
        if !self.credits.available() {
            return Err("native parameter input is applying; retry the value");
        }
        let sequence = slot
            .sequence
            .checked_add(1)
            .ok_or("native parameter input sequence is exhausted")?;
        self.commands
            .push(Command {
                target,
                sequence,
                kind: Kind::Set {
                    value,
                    release: slot.release,
                },
            })
            .map_err(|_| "native parameter input command queue is full")?;
        if let Some(slot_mut) = &mut self.slots[slot_index] {
            slot_mut.sequence = sequence;
            slot_mut.latched = false;
        }
        self.credits.issued();
        Ok(())
    }

    pub fn release(&mut self) -> Result<(), &'static str> {
        let target = self
            .target()
            .ok_or("native parameter input has not begun")?;
        self.release_for(target)
    }

    pub fn release_for(&mut self, target: Target) -> Result<(), &'static str> {
        let slot_index = self
            .slots
            .iter()
            .position(|slot| slot.is_some_and(|s| s.target == target))
            .ok_or("native parameter input has not begun")?;
        let slot = self.slots[slot_index].ok_or("native parameter input has not begun")?;
        if slot.finishing.is_some() {
            return Ok(());
        }
        if slot.release == ReleaseMode::HoldLatch {
            if slot.latched {
                return Ok(());
            }
            self.commands
                .push(Command {
                    target,
                    sequence: 0,
                    kind: Kind::Release,
                })
                .map_err(|_| "native parameter input terminal reservation is unavailable")?;
            if let Some(slot_mut) = &mut self.slots[slot_index] {
                slot_mut.latched = true;
            }
            return Ok(());
        }
        self.commands
            .push(Command {
                target,
                sequence: 0,
                kind: Kind::Release,
            })
            .map_err(|_| "native parameter input terminal reservation is unavailable")?;
        if let Some(slot_mut) = &mut self.slots[slot_index] {
            slot_mut.finishing = Some(Finishing::Release);
        }
        Ok(())
    }

    pub fn cancel(&mut self) -> Result<(), &'static str> {
        let target = self
            .target()
            .ok_or("native parameter input has not begun")?;
        self.cancel_for(target)
    }

    pub fn cancel_for(&mut self, target: Target) -> Result<(), &'static str> {
        let slot_index = self
            .slots
            .iter()
            .position(|slot| slot.is_some_and(|s| s.target == target))
            .ok_or("native parameter input has not begun")?;
        let slot = self.slots[slot_index].ok_or("native parameter input has not begun")?;
        if slot.finishing == Some(Finishing::Cancel) {
            return Ok(());
        }
        // When a single gesture is active, preserve the immediate atomic revocation
        // watermark so cancel also wins after Release was consumed but before sink check.
        // When multiple concurrent gestures are active, route per-target Cancel via the ring
        // so cancelling a higher-serial gesture never revokes a lower-serial latched gesture.
        if self.active_count() == 1
            && let Some(status) = &self.status
        {
            status.revoke_native_parameter_input(target.gesture_serial);
        }
        self.commands
            .push(Command {
                target,
                sequence: 0,
                kind: Kind::Cancel,
            })
            .map_err(|_| "native parameter input cancel reservation is unavailable")?;
        if let Some(slot_mut) = &mut self.slots[slot_index] {
            slot_mut.finishing = Some(Finishing::Cancel);
        }
        Ok(())
    }

    /// Seal all active or latched native parameter overrides belonging to `owner`
    /// at the exact current callback playback clock and emit valid `Finished` receipts.
    pub fn flush_owner(&mut self, owner: ProcessorChainOwner) -> Result<(), &'static str> {
        let Some(first_target) = self
            .slots
            .iter()
            .flatten()
            .find(|slot| slot.target.input.identity().owner() == owner && slot.finishing.is_none())
            .map(|slot| slot.target)
        else {
            return Ok(());
        };
        self.commands
            .push(Command {
                target: first_target,
                sequence: 0,
                kind: Kind::FlushOwner(owner),
            })
            .map_err(|_| "native parameter input terminal reservation is unavailable")?;
        for slot in self.slots.iter_mut().flatten() {
            if slot.target.input.identity().owner() == owner && slot.finishing.is_none() {
                slot.finishing = Some(Finishing::Flush);
            }
        }
        Ok(())
    }

    /// Seal all active or latched native parameter overrides across every owner
    /// at the exact current callback playback clock and emit valid `Finished` receipts.
    pub fn flush_all(&mut self) -> Result<(), &'static str> {
        let Some(first_target) = self
            .slots
            .iter()
            .flatten()
            .find(|slot| slot.finishing.is_none())
            .map(|slot| slot.target)
        else {
            return Ok(());
        };
        self.commands
            .push(Command {
                target: first_target,
                sequence: 0,
                kind: Kind::FlushAll,
            })
            .map_err(|_| "native parameter input terminal reservation is unavailable")?;
        for slot in self.slots.iter_mut().flatten() {
            if slot.finishing.is_none() {
                slot.finishing = Some(Finishing::Flush);
            }
        }
        Ok(())
    }

    pub fn try_receipt(&mut self) -> Option<Receipt> {
        loop {
            let receipt = self.receipts.pop().ok()?;
            let slot = self
                .slots
                .iter_mut()
                .find(|slot| slot.is_some_and(|s| s.target == receipt.target()));
            let monitor = matches!(slot.as_deref(), Some(Some(s)) if s.monitor);
            match receipt {
                Receipt::Applied { .. } | Receipt::Superseded { .. } => self.credits.retired(),
                Receipt::Finished { .. } | Receipt::Aborted { .. } => {
                    if let Some(slot) = slot {
                        *slot = None;
                        if !monitor
                            && self.target().is_none()
                            && let Some(status) = &self.status
                        {
                            status
                                .parameter_input_end(crate::prepared::ParameterInputOwner::Native);
                        }
                    }
                }
            }
            if !monitor {
                return Some(receipt);
            }
        }
    }

    pub(crate) fn retire_monitors(&mut self) {
        if !self.receipts.is_empty() && self.target().is_none() {
            // With no recording slots only monitor acknowledgements remain.
            while self.try_receipt().is_some() {}
        }
    }
}

impl Callback {
    pub(crate) fn has_input(&self) -> bool {
        self.slots.iter().any(Option::is_some)
            || !self.pending.is_empty()
            || !self.commands.is_empty()
    }

    pub(crate) fn active_targets(&self) -> impl Iterator<Item = Target> + '_ {
        self.slots.iter().flatten().map(|slot| slot.target)
    }

    pub(crate) fn constructor_channel_storage(
        &self,
    ) -> Option<crate::native_callback_owner::ChannelStorage> {
        use crate::native_callback_owner::ChannelStorage;
        ChannelStorage::ring(self.commands.buffer())?
            .plus(ChannelStorage::ring(self.receipts.buffer())?)?
            .plus(ChannelStorage {
                // Exact private channel factory Box backing. The enclosing
                // prepared owner separately counts its one Box pointer.
                data_bytes: std::mem::size_of_val(self),
                shared_groups: 0,
                shared_handles: 0,
            })
    }

    fn terminated(&self, target: Target) -> bool {
        target.gesture_serial <= self.terminated_watermark
            || self.terminated_recent[..self.terminated_recent_len].contains(&target.gesture_serial)
    }

    fn mark_terminated(&mut self, gesture_serial: u64) {
        if self.slots.iter().all(Option::is_none) {
            let mut watermark = self.terminated_watermark.max(gesture_serial);
            for &serial in &self.terminated_recent[..self.terminated_recent_len] {
                watermark = watermark.max(serial);
            }
            self.terminated_watermark = watermark;
            self.terminated_recent_len = 0;
        } else if gesture_serial > self.terminated_watermark
            && !self.terminated_recent[..self.terminated_recent_len].contains(&gesture_serial)
        {
            if self.terminated_recent_len < CAPACITY {
                self.terminated_recent[self.terminated_recent_len] = gesture_serial;
                self.terminated_recent_len += 1;
            } else {
                // Compact below the smallest active gesture serial.
                let min_active = self
                    .slots
                    .iter()
                    .flatten()
                    .map(|s| s.target.gesture_serial)
                    .min()
                    .unwrap_or(u64::MAX);
                let mut write = 0usize;
                for read in 0..self.terminated_recent_len {
                    let s = self.terminated_recent[read];
                    if s < min_active {
                        self.terminated_watermark = self.terminated_watermark.max(s);
                    } else {
                        self.terminated_recent[write] = s;
                        write += 1;
                    }
                }
                self.terminated_recent_len = write;
                if self.terminated_recent_len < CAPACITY {
                    self.terminated_recent[self.terminated_recent_len] = gesture_serial;
                    self.terminated_recent_len += 1;
                }
            }
        }
    }

    fn emit(&mut self, receipt: Receipt) {
        if self.receipts.push(receipt).is_err() {
            self.receipt_fault = true;
        }
    }

    fn discard(&mut self, command: Command) {
        if command.sequence != 0 {
            self.emit(Receipt::Superseded {
                target: command.target,
                sequence: command.sequence,
            });
        }
    }

    fn find_slot(&self, target: Target) -> Option<usize> {
        self.slots
            .iter()
            .position(|slot| slot.is_some_and(|s| s.target == target))
    }

    pub(crate) fn abort_target(&mut self, target: Target, reason: AbortReason) {
        if let Some(idx) = self.find_slot(target) {
            self.abort_slot(idx, reason);
        }
    }

    fn abort_slot(&mut self, slot_index: usize, reason: AbortReason) {
        let Some(slot) = self.slots[slot_index].take() else {
            return;
        };
        self.restage = true;
        if let Some(command) = slot.staged {
            self.discard(command);
        }
        let target = slot.target;
        let mut to_discard = [None; CAPACITY];
        let mut discard_len = 0usize;
        self.pending.drain_matching(
            |receipt| receipt.target() == target,
            |receipt| {
                if let Receipt::Applied {
                    target, sequence, ..
                } = receipt
                    && discard_len < CAPACITY
                {
                    to_discard[discard_len] = Some(Receipt::Superseded { target, sequence });
                    discard_len += 1;
                }
            },
        );
        for receipt in to_discard[..discard_len].iter().flatten().copied() {
            self.emit(receipt);
        }
        if !self.terminated(target) {
            self.mark_terminated(target.gesture_serial);
            self.emit(Receipt::Aborted { target, reason });
        }
    }

    pub(crate) fn prepare_slots(
        &mut self,
        mut admit: impl FnMut(Target) -> Result<(), AbortReason>,
    ) -> PreparedNativeOverrides {
        // Re-validate all active/latched slots first.
        for idx in 0..MAX_CONCURRENT_TARGETS {
            if let Some(slot) = self.slots[idx]
                && let Err(reason) = admit(slot.target)
            {
                self.abort_slot(idx, reason);
            }
        }

        let count = self.commands.slots().min(CAPACITY);
        for _ in 0..count {
            let Ok(command) = self.commands.pop() else {
                break;
            };
            match command.kind {
                Kind::Cancel => {
                    if !self.terminated(command.target)
                        && let Some(idx) = self.find_slot(command.target)
                    {
                        self.abort_slot(idx, AbortReason::Cancelled);
                    }
                }
                Kind::FlushOwner(_) | Kind::FlushAll => {
                    for idx in 0..MAX_CONCURRENT_TARGETS {
                        let Some(slot) = self.slots[idx] else {
                            continue;
                        };
                        if slot.flushing
                            || matches!(command.kind, Kind::FlushOwner(owner) if slot.target.input.identity().owner() != owner)
                        {
                            continue;
                        }
                        if let Err(reason) = admit(slot.target) {
                            self.abort_slot(idx, reason);
                            continue;
                        }
                        if let Some(prev) = self.slots[idx].as_mut().and_then(|s| s.staged.take()) {
                            self.discard(prev);
                        }
                        if let Some(slot_mut) = &mut self.slots[idx] {
                            slot_mut.latched = false;
                            slot_mut.flushing = true;
                            slot_mut.value =
                                Some(NativeTransientOperation::Clear(slot.target.input.target()));
                            slot_mut.staged = Some(Command {
                                target: slot.target,
                                sequence: 0,
                                kind: Kind::Release,
                            });
                        }
                    }
                }
                Kind::Set { value, release } => {
                    if self.terminated(command.target) {
                        self.discard(command);
                        continue;
                    }
                    if let Some(idx) = self.find_slot(command.target) {
                        if let Err(reason) = admit(command.target) {
                            self.discard(command);
                            self.abort_slot(idx, reason);
                            continue;
                        }
                        if let Some(prev) = self.slots[idx].as_mut().and_then(|s| s.staged.take()) {
                            self.discard(prev);
                        }
                        if let Some(slot_mut) = &mut self.slots[idx] {
                            slot_mut.value = Some(NativeTransientOperation::Set(value));
                            slot_mut.latched = false;
                            slot_mut.staged = Some(command);
                        }
                    } else {
                        let conflict = self
                            .slots
                            .iter()
                            .flatten()
                            .any(|s| s.target.input == command.target.input);
                        if conflict {
                            self.discard(command);
                            continue;
                        }
                        if let Err(reason) = admit(command.target) {
                            self.discard(command);
                            self.mark_terminated(command.target.gesture_serial);
                            self.emit(Receipt::Aborted {
                                target: command.target,
                                reason,
                            });
                            continue;
                        }
                        let Some(empty_idx) = self.slots.iter().position(Option::is_none) else {
                            self.discard(command);
                            self.mark_terminated(command.target.gesture_serial);
                            self.emit(Receipt::Aborted {
                                target: command.target,
                                reason: AbortReason::OutputFailed,
                            });
                            continue;
                        };
                        self.restage |= self.slots.iter().any(Option::is_some);
                        self.slots[empty_idx] = Some(CallbackSlot {
                            last_application: None,
                            target: command.target,
                            release,
                            value: Some(NativeTransientOperation::Set(value)),
                            latched: false,
                            flushing: false,
                            staged: Some(command),
                        });
                    }
                }
                Kind::Release => {
                    if self.terminated(command.target) {
                        continue;
                    }
                    let Some(idx) = self.find_slot(command.target) else {
                        continue;
                    };
                    let Some(slot) = self.slots[idx] else {
                        continue;
                    };
                    if slot.flushing {
                        continue;
                    }
                    if let Err(reason) = admit(command.target) {
                        self.abort_slot(idx, reason);
                        continue;
                    }
                    if slot.release == ReleaseMode::HoldLatch {
                        if let Some(slot_mut) = &mut self.slots[idx] {
                            slot_mut.latched = true;
                        }
                    } else {
                        if let Some(prev) = self.slots[idx].as_mut().and_then(|s| s.staged.take()) {
                            self.discard(prev);
                        }
                        if let Some(slot_mut) = &mut self.slots[idx] {
                            slot_mut.value = Some(NativeTransientOperation::Clear(
                                command.target.input.target(),
                            ));
                            slot_mut.staged = Some(command);
                        }
                    }
                }
            }
        }

        let mut prepared = PreparedNativeOverrides::empty();
        let mut any_non_legacy = false;
        for slot in self.slots.iter().flatten() {
            // Clear must reach the same processing path as Set. A lone Touch
            // stays on the single input even when ended by a console flush.
            if slot.release == ReleaseMode::HoldLatch {
                any_non_legacy = true;
            }
            if let Some(operation) = slot.value {
                prepared.push(PreparedNativeSlot {
                    target: slot.target,
                    operation,
                    release: if slot.flushing {
                        ReleaseMode::Rejoin
                    } else {
                        slot.release
                    },
                });
            }
        }
        prepared.use_multi = prepared.len() > 1 || any_non_legacy;
        prepared.restage = std::mem::take(&mut self.restage);
        prepared
    }

    /// Coordinated flush-before-stop: if a `FlushAll` command is queued (or
    /// slots are already flushing), seals every active/latched slot at the
    /// exact pre-stop playback clock and emits valid `Applied` + `Finished`
    /// receipts without discarding recorded data. Returns `false` without
    /// touching the command ring for uncoordinated transport changes.
    pub(crate) fn try_coordinated_flush(
        &mut self,
        mut clock_for_target: impl FnMut(
            Target,
            Option<ApplicationClock>,
        ) -> Result<(u64, u64, u64), AbortReason>,
    ) -> bool {
        let queued = self.commands.slots().min(CAPACITY);
        let flush_pos = if queued > 0 {
            match self.commands.read_chunk(queued) {
                Ok(chunk) => {
                    let (first, second) = chunk.as_slices();
                    first
                        .iter()
                        .chain(second.iter())
                        .position(|cmd| matches!(cmd.kind, Kind::FlushAll))
                }
                Err(_) => None,
            }
        } else {
            None
        };
        let has_flushing = self.slots.iter().flatten().any(|slot| slot.flushing);
        if flush_pos.is_none() && !has_flushing {
            return false;
        }
        if let Some(pos) = flush_pos {
            for _ in 0..=pos {
                let Ok(command) = self.commands.pop() else {
                    break;
                };
                match command.kind {
                    Kind::Set { value, release } => {
                        if self.terminated(command.target) {
                            self.discard(command);
                            continue;
                        }
                        if let Some(idx) = self.find_slot(command.target) {
                            if let Some(prev) =
                                self.slots[idx].as_mut().and_then(|s| s.staged.take())
                            {
                                self.discard(prev);
                            }
                            if let Some(slot_mut) = &mut self.slots[idx] {
                                slot_mut.value = Some(NativeTransientOperation::Set(value));
                                slot_mut.staged = Some(command);
                            }
                        } else if let Some(empty_idx) = self.slots.iter().position(Option::is_none)
                        {
                            self.slots[empty_idx] = Some(CallbackSlot {
                                last_application: None,
                                target: command.target,
                                release,
                                value: Some(NativeTransientOperation::Set(value)),
                                latched: false,
                                flushing: true,
                                staged: Some(command),
                            });
                        } else {
                            self.discard(command);
                        }
                    }
                    Kind::Cancel => {
                        if let Some(idx) = self.find_slot(command.target) {
                            self.abort_slot(idx, AbortReason::Cancelled);
                        }
                    }
                    Kind::FlushAll => {
                        for slot in self.slots.iter_mut().flatten() {
                            slot.flushing = true;
                        }
                    }
                    Kind::FlushOwner(owner) => {
                        for slot in self.slots.iter_mut().flatten() {
                            if slot.target.input.identity().owner() == owner {
                                slot.flushing = true;
                            }
                        }
                    }
                    Kind::Release => {}
                }
            }
        }
        for idx in 0..MAX_CONCURRENT_TARGETS {
            let Some(slot) = self.slots[idx] else {
                continue;
            };
            if !slot.flushing {
                continue;
            }
            let target = slot.target;
            let mut emitted_finished = false;
            let mut buffered = [None; CAPACITY];
            let mut buffered_len = 0usize;
            self.pending.drain_matching(
                |receipt| receipt.target() == target,
                |receipt| {
                    if buffered_len < CAPACITY {
                        buffered[buffered_len] = Some(receipt);
                        buffered_len += 1;
                    }
                },
            );
            for receipt in buffered[..buffered_len].iter().flatten().copied() {
                if matches!(receipt, Receipt::Finished { .. }) {
                    emitted_finished = true;
                }
                self.emit(receipt);
            }
            let clock = clock_for_target(target, slot.last_application);
            if let Some(cmd) = slot.staged
                && cmd.sequence != 0
            {
                if let (
                    Ok((arrangement_frame, loop_pass, performance_frame)),
                    Kind::Set { value, .. },
                ) = (clock, cmd.kind)
                {
                    self.emit(Receipt::Applied {
                        target,
                        sequence: cmd.sequence,
                        application: NativeParameterApplication {
                            identity: target.input.identity(),
                            operation: NativeTransientOperation::Set(value),
                            arrangement_frame,
                            loop_pass,
                            performance_frame,
                            remaining_latency_frames: 0,
                        },
                    });
                } else {
                    self.discard(cmd);
                }
            }
            if !emitted_finished {
                match clock {
                    Ok((arrangement_frame, loop_pass, performance_frame)) => {
                        self.emit(Receipt::Finished {
                            target,
                            application: NativeParameterApplication {
                                identity: target.input.identity(),
                                operation: NativeTransientOperation::Clear(target.input.target()),
                                arrangement_frame,
                                loop_pass,
                                performance_frame,
                                remaining_latency_frames: 0,
                            },
                        });
                    }
                    Err(reason) => {
                        self.emit(Receipt::Aborted { target, reason });
                    }
                }
            }
            self.slots[idx] = None;
            self.mark_terminated(target.gesture_serial);
        }
        true
    }

    /// Engine observations are speculative until this final checked sink write.
    /// Processes up to `MAX_CONCURRENT_TARGETS` applications drained from the
    /// engine in this quantum with zero heap allocation. Returns `true` if every
    /// completed slot finished cleanly via `Clear`.
    pub(crate) fn finish_quantum_multi(
        &mut self,
        applications: &[Option<NativeParameterApplication>],
        end: u64,
        valid: bool,
        mut is_cancelled: impl FnMut(Target) -> bool,
    ) -> bool {
        if !valid {
            self.abort(AbortReason::OutputFailed);
            return false;
        }
        for idx in 0..MAX_CONCURRENT_TARGETS {
            if let Some(slot) = self.slots[idx]
                && is_cancelled(slot.target)
            {
                self.abort_slot(idx, AbortReason::Cancelled);
            }
        }
        for application in applications.iter().flatten().copied() {
            let Some(slot_idx) = self.slots.iter().position(|slot| {
                slot.is_some_and(|s| {
                    s.target.input.identity() == application.identity
                        && s.target.input.target() == application.operation.target()
                })
            }) else {
                continue;
            };
            let Some(slot) = self.slots[slot_idx] else {
                continue;
            };
            let Some(command) = slot.staged else {
                continue;
            };
            if Some(application.operation) != slot.value {
                self.abort_slot(slot_idx, AbortReason::SourceChanged);
                continue;
            }
            let Some(due) = application
                .performance_frame
                .checked_add(u64::from(application.remaining_latency_frames))
            else {
                self.abort_slot(slot_idx, AbortReason::ClockExhausted);
                continue;
            };
            let receipt = if command.sequence == 0 {
                Receipt::Finished {
                    target: command.target,
                    application,
                }
            } else {
                Receipt::Applied {
                    target: command.target,
                    sequence: command.sequence,
                    application,
                }
            };
            if self.pending.push(due, receipt).is_err() {
                self.receipt_fault = true;
                self.abort_slot(slot_idx, AbortReason::OutputFailed);
                continue;
            }
            if let Some(slot_mut) = &mut self.slots[slot_idx] {
                slot_mut.last_application = Some(ApplicationClock {
                    arrangement_frame: application.arrangement_frame,
                    loop_pass: application.loop_pass,
                    performance_frame: application.performance_frame,
                });
                slot_mut.staged = None;
            }
        }
        let mut finished = false;
        while let Some(receipt) = self.pending.pop_due(end) {
            self.emit(receipt);
            if let Receipt::Finished { target, .. } = receipt {
                if let Some(idx) = self.find_slot(target) {
                    self.slots[idx] = None;
                    self.restage = true;
                }
                self.mark_terminated(target.gesture_serial);
                finished = true;
            }
        }
        finished
    }

    pub(crate) fn abort(&mut self, reason: AbortReason) {
        let mut aborted_targets = [None; MAX_CONCURRENT_TARGETS];
        let mut aborted_len = 0usize;
        for idx in 0..MAX_CONCURRENT_TARGETS {
            if let Some(slot) = self.slots[idx].take() {
                if let Some(command) = slot.staged {
                    self.discard(command);
                }
                if !self.terminated(slot.target) && aborted_len < MAX_CONCURRENT_TARGETS {
                    aborted_targets[aborted_len] = Some(slot.target);
                    aborted_len += 1;
                }
            }
        }
        while let Some(receipt) = self.pending.pop() {
            if let Receipt::Applied {
                target, sequence, ..
            } = receipt
            {
                self.emit(Receipt::Superseded { target, sequence });
            }
        }
        let count = self.commands.slots().min(CAPACITY);
        for _ in 0..count {
            if let Ok(command) = self.commands.pop() {
                let already_recorded = aborted_targets[..aborted_len]
                    .iter()
                    .flatten()
                    .any(|&t| t == command.target);
                if !self.terminated(command.target)
                    && !already_recorded
                    && !matches!(command.kind, Kind::FlushAll | Kind::FlushOwner(_))
                    && aborted_len < MAX_CONCURRENT_TARGETS
                {
                    aborted_targets[aborted_len] = Some(command.target);
                    aborted_len += 1;
                }
                self.discard(command);
            }
        }
        for target in aborted_targets[..aborted_len].iter().flatten().copied() {
            if !self.terminated(target) {
                self.mark_terminated(target.gesture_serial);
                self.emit(Receipt::Aborted { target, reason });
            }
        }
    }
}

#[cfg(test)]
mod storage_tests {
    use super::*;
    #[test]
    fn native_channel_quote_accounts_for_actual_boxed_callback_and_ring_backing() {
        let (_control, callback) = channel();
        let actual = callback.constructor_channel_storage().unwrap();
        let rings = crate::native_callback_owner::ChannelStorage::ring_bytes::<Command>(CAPACITY)
            .unwrap()
            .checked_add(
                crate::native_callback_owner::ChannelStorage::ring_bytes::<Receipt>(CAPACITY)
                    .unwrap(),
            )
            .unwrap();
        assert_eq!(actual.data_bytes, constructor_storage_quote().unwrap());
        assert_eq!(
            actual.data_bytes - rings,
            std::mem::size_of_val(callback.as_ref()),
            "exclusive Box pointee is counted once in addition to both real rings"
        );
        assert_eq!((actual.shared_groups, actual.shared_handles), (2, 4));
        println!(
            "native callback={} pending={} command={} receipt={} rings={} total={}",
            std::mem::size_of::<Callback>(),
            std::mem::size_of::<Pending<Receipt>>(),
            std::mem::size_of::<Command>(),
            std::mem::size_of::<Receipt>(),
            rings,
            actual.data_bytes
        );
    }
}
