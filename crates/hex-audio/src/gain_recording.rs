//! Bounded live mixer automation commands and receipts for successfully written
//! output quantums. Supports up to `MAX_CONCURRENT_TARGETS` simultaneous
//! Touch/Latch/Write overrides (Gain, Balance, Mute, Sends) across Tracks,
//! Returns, and Main with zero audio-thread allocations.
//! Control owns take construction/history. The callback owns only fixed-size values.
use rtrb::{Consumer, Producer, RingBuffer};

use crate::prepared::AppliedAudioSource;

#[cfg(test)]
use crate::live_delivery::IN_FLIGHT;
use crate::live_delivery::{
    CAPACITY, Credits, MAX_CONCURRENT_TARGETS as LIVE_MAX_TARGETS, Pending,
};

pub const MAX_TAKE_EVENTS: u64 = 1022;
pub const MAX_CONCURRENT_TARGETS: usize = LIVE_MAX_TARGETS;

/// Per-target release behavior matching `hex-engine`'s `LiveOverrideRelease`:
/// `Rejoin` ramps back to the underlying curve on pointer release (Touch),
/// while `HoldLatch` keeps holding the written value until explicitly flushed (Latch/Write).
pub use hex_engine::LiveOverrideRelease as ReleaseMode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub track_id: u64,
    pub control: hex_engine::MixerRecordingControl,
    pub project_generation: u64,
    pub canonical_revision: u64,
    pub audio_revision: u64,
    pub recording_epoch: u64,
    pub transport_epoch: u64,
    pub gesture_serial: u64,
    pub sample_rate: u32,
}

/// Fresh fixed channel payload quote; opaque allocator/OS costs are excluded.
pub(crate) fn constructor_storage_quote() -> Option<usize> {
    use crate::native_callback_owner::ChannelStorage;
    ChannelStorage::ring_bytes::<Command>(CAPACITY)?
        .checked_add(ChannelStorage::ring_bytes::<Receipt>(CAPACITY)?)?
        .checked_add(std::mem::size_of::<Callback>())
}

#[cfg(test)]
mod tests;

impl Target {
    fn valid(self) -> bool {
        self.track_id != 0
            && self.canonical_revision != 0
            && self.audio_revision != 0
            && self.recording_epoch != 0
            && self.transport_epoch != 0
            && self.gesture_serial != 0
            && hex_lattice_contract::is_supported_device_sample_rate(self.sample_rate)
    }

    fn same_control(self, other: Target) -> bool {
        self.track_id == other.track_id && self.control == other.control
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AbortReason {
    SourceChanged,
    TransportChanged,
    OutputFailed,
    Cancelled,
    ClockExhausted,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Receipt {
    /// The value first affects this content frame and reached the supplied sink.
    Applied {
        target: Target,
        sequence: u64,
        gain: f32,
        performance_frame: u64,
        content_frame: u64,
        loop_pass: u64,
    },
    /// A newer command at the same application boundary replaced this value.
    Superseded { target: Target, sequence: u64 },
    Finished {
        target: Target,
        performance_frame: u64,
        content_frame: u64,
        loop_pass: u64,
    },
    /// The entire uncommitted take must be discarded; the original lane survives.
    Aborted { target: Target, reason: AbortReason },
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

// A gesture's target is also its immutable receipt key. Only the source
// used to read the current mixer clock follows confirmed loop switches.
#[derive(Clone, Copy)]
struct MixerSource {
    editor: u64,
    audio: u64,
}

impl MixerSource {
    fn clock_target(self, target: Target) -> Target {
        Target {
            canonical_revision: self.editor,
            audio_revision: self.audio,
            ..target
        }
    }

    fn follow(&mut self, target: Target, before: AppliedAudioSource, after: AppliedAudioSource) {
        if target.project_generation == before.context.project_generation
            && self.editor == before.context.editor_revision
            && self.audio == before.audio_revision
        {
            self.editor = after.context.editor_revision;
            self.audio = after.audio_revision;
        }
    }
}

#[derive(Clone, Copy)]
struct Begin {
    gain: f32,
    release: ReleaseMode,
    source: MixerSource,
}

#[derive(Clone, Copy)]
enum Kind {
    Begin(Begin),
    Change(f32),
    Release,
    Cancel,
    FlushOwner(u64),
    FlushAll,
}

#[derive(Clone, Copy)]
struct Command {
    target: Target,
    sequence: u64,
    kind: Kind,
}

#[derive(Clone, Copy)]
struct ControlSlot {
    // Console switches already belong to a UI pass. Their audio override
    // must not claim the recording reservation or become a second take.
    monitor: bool,
    target: Target,
    release: ReleaseMode,
    sequence: u64,
    latched: bool,
    finishing: bool,
}

pub struct Control {
    commands: Producer<Command>,
    receipts: Consumer<Receipt>,
    slots: [Option<ControlSlot>; MAX_CONCURRENT_TARGETS],
    credits: Credits,
    status: Option<std::sync::Arc<crate::prepared::Status>>,
    #[cfg(test)]
    pub(crate) begin_gate: Option<std::sync::Arc<std::sync::Barrier>>,
}

#[derive(Clone, Copy)]
struct CallbackSlot {
    target: Target,
    source: MixerSource,
    release: ReleaseMode,
    value: Option<f32>,
    latched: bool,
    flushing: bool,
    staged: Option<(Command, Clock)>,
    terminal: Option<(Clock, bool)>,
}

/// Zero-allocation action emitted by [`Callback::prepare_slots`] to synchronize
/// `hex_engine`'s multi-slot `LiveMixerState`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PreparedAction {
    Set {
        track_id: u64,
        control: hex_engine::MixerRecordingControl,
        value: f32,
        release: ReleaseMode,
    },
    Release {
        track_id: u64,
        control: hex_engine::MixerRecordingControl,
    },
    Flush {
        track_id: u64,
        control: hex_engine::MixerRecordingControl,
    },
}

/// Fixed-capacity inline batch of mixer override updates for a single audio quantum.
#[derive(Clone, Copy)]
pub(crate) struct PreparedOverrides {
    actions: [Option<PreparedAction>; MAX_CONCURRENT_TARGETS * 2],
    len: usize,
}

impl PreparedOverrides {
    fn empty() -> Self {
        Self {
            actions: [None; MAX_CONCURRENT_TARGETS * 2],
            len: 0,
        }
    }

    fn push(&mut self, action: PreparedAction) {
        if let Some(slot) = self.actions.get_mut(self.len) {
            *slot = Some(action);
            self.len += 1;
        }
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = PreparedAction> + '_ {
        self.actions[..self.len].iter().flatten().copied()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }
}

pub(crate) struct Callback {
    commands: Consumer<Command>,
    receipts: Producer<Receipt>,
    slots: [Option<CallbackSlot>; MAX_CONCURRENT_TARGETS],
    pending: Pending<Receipt>,
    /// Defensive telemetry; reservation invariants make this unreachable in normal use.
    pub(crate) receipt_fault: bool,
}

/// A process/content clock from the active prepared renderer, never a wall clock.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Clock {
    pub performance_frame: u64,
    pub content_frame: u64,
    pub delivery_delay: u64,
    pub loop_pass: u64,
}

/// Allocate the callback state on control so its fixed multi-slot tables and
/// pending receipts never inflate outer prepared-callback stack frames.
pub(crate) fn channel() -> (Control, Box<Callback>) {
    let (commands, incoming) = RingBuffer::new(CAPACITY);
    let (returning, receipts) = RingBuffer::new(CAPACITY);
    (
        Control {
            commands,
            receipts,
            slots: [None; MAX_CONCURRENT_TARGETS],
            credits: Credits::default(),
            status: None,
            #[cfg(test)]
            begin_gate: None,
        },
        Box::new(Callback {
            commands: incoming,
            receipts: returning,
            slots: [None; MAX_CONCURRENT_TARGETS],
            pending: Pending::default(),
            receipt_fault: false,
        }),
    )
}

impl Control {
    pub(crate) fn bind_status(&mut self, status: std::sync::Arc<crate::prepared::Status>) {
        self.status = Some(status);
    }

    pub fn target(&self) -> Option<Target> {
        self.active_targets().next()
    }

    /// Includes monitors so a coordinated Stop flushes them even without a take.
    pub fn active_count(&self) -> usize {
        self.slots.iter().filter(|slot| slot.is_some()).count()
    }

    /// Only recording targets own delivered receipts and publication admission.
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

    pub fn begin(&mut self, target: Target, gain: f32) -> Result<(), &'static str> {
        self.begin_with_release(target, gain, ReleaseMode::Rejoin)
    }

    pub fn begin_with_release(
        &mut self,
        target: Target,
        gain: f32,
        release: ReleaseMode,
    ) -> Result<(), &'static str> {
        self.begin_slot(target, gain, release, false)
    }

    pub(crate) fn monitor_mute(&mut self, target: Target, muted: bool) -> Result<(), &'static str> {
        if target.control != hex_engine::MixerRecordingControl::Mute {
            return Err("invalid mute monitor target");
        }
        let value = if muted { 1.0 } else { 0.0 };
        if let Some(slot) = self
            .slots
            .iter()
            .flatten()
            .find(|slot| slot.monitor && slot.target.same_control(target))
        {
            let original = slot.target;
            let mut expected = original;
            if let Some(current) = self.status.as_ref().and_then(|status| {
                status.monitor_loop_source(original.audio_revision, original.transport_epoch)
            }) && current.context.project_generation == original.project_generation
            {
                expected.audio_revision = current.audio_revision;
                expected.canonical_revision = current.context.editor_revision;
            }
            if expected.audio_revision != target.audio_revision
                || expected.canonical_revision != target.canonical_revision
                || expected.project_generation != target.project_generation
                || expected.transport_epoch != target.transport_epoch
                || expected.sample_rate != target.sample_rate
            {
                return Err("mute monitoring source changed");
            }
            return self.change_for(slot.target, value);
        }
        self.begin_slot(target, value, ReleaseMode::HoldLatch, true)
    }

    fn begin_slot(
        &mut self,
        target: Target,
        gain: f32,
        release: ReleaseMode,
        monitor: bool,
    ) -> Result<(), &'static str> {
        let reserve = !monitor && self.target().is_none();
        if self.active_count() == 0 && !self.credits.is_empty() {
            return Err("prior gain recording receipts are still draining");
        }
        if self
            .slots
            .iter()
            .flatten()
            .any(|slot| slot.target == target || slot.target.same_control(target))
        {
            return Err("finish the current gain take first");
        }
        if !target.valid() {
            return Err("gain recording target is invalid");
        }
        validate_control_value(target.control, gain)?;
        if !self.credits.available() {
            return Err("gain recording is applying; retry the value");
        }
        let empty_index = self
            .slots
            .iter()
            .position(Option::is_none)
            .ok_or("concurrent gain recording capacity exceeded")?;
        // The first recorded take reserves against publication before enqueue.
        // Monitoring follows the active revision and may be invalidated by an
        // edit. It owns neither the reservation nor the recorded lane.
        let reserved = if reserve {
            self.status
                .as_ref()
                .map_or(Ok(false), |s| s.reserve_gain_begin())?
        } else {
            false
        };
        #[cfg(test)]
        if reserve && let Some(gate) = &self.begin_gate {
            gate.wait();
            gate.wait();
        }
        if self
            .commands
            .push(Command {
                target,
                sequence: 1,
                kind: Kind::Begin(Begin {
                    gain,
                    release,
                    source: MixerSource {
                        editor: target.canonical_revision,
                        audio: target.audio_revision,
                    },
                }),
            })
            .is_err()
        {
            if reserved && let Some(status) = &self.status {
                status.gain_end();
            }
            return Err("gain recording command queue is full");
        }
        if reserve && let Some(status) = &self.status {
            status.gain_begin_committed();
        }
        self.slots[empty_index] = Some(ControlSlot {
            monitor,
            target,
            release,
            sequence: 1,
            latched: false,
            finishing: false,
        });
        self.credits.issued();
        Ok(())
    }

    pub fn change(&mut self, gain: f32) -> Result<(), &'static str> {
        let target = self.target().ok_or("gain recording has not begun")?;
        self.change_for(target, gain)
    }

    pub fn change_for(&mut self, target: Target, gain: f32) -> Result<(), &'static str> {
        let slot_index = self
            .slots
            .iter()
            .position(|slot| slot.is_some_and(|s| s.target == target))
            .ok_or("gain recording has not begun")?;
        let slot = self.slots[slot_index].ok_or("gain recording has not begun")?;
        validate_control_value(target.control, gain)?;
        if slot.finishing {
            return Err("gain recording is finishing");
        }
        if slot.sequence >= MAX_TAKE_EVENTS {
            return Err("gain take is full; release to save it");
        }
        if !self.credits.available() {
            return Err("gain recording is applying; retry the value");
        }
        let sequence = slot.sequence + 1;
        self.commands
            .push(Command {
                target,
                sequence,
                kind: Kind::Change(gain),
            })
            .map_err(|_| "gain recording command queue is full")?;
        if let Some(slot) = &mut self.slots[slot_index] {
            slot.sequence = sequence;
            slot.latched = false;
        }
        self.credits.issued();
        Ok(())
    }

    pub fn release(&mut self) -> Result<(), &'static str> {
        let target = self.target().ok_or("gain recording has not begun")?;
        self.release_for(target)
    }

    pub fn release_for(&mut self, target: Target) -> Result<(), &'static str> {
        let slot_index = self
            .slots
            .iter()
            .position(|slot| slot.is_some_and(|s| s.target == target))
            .ok_or("gain recording has not begun")?;
        let slot = self.slots[slot_index].ok_or("gain recording has not begun")?;
        if slot.finishing {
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
                .map_err(|_| "gain recording terminal reservation is unavailable")?;
            if let Some(slot) = &mut self.slots[slot_index] {
                slot.latched = true;
            }
            return Ok(());
        }
        self.finish_slot(slot_index, Kind::Release)
    }

    pub fn cancel(&mut self) -> Result<(), &'static str> {
        let target = self.target().ok_or("gain recording has not begun")?;
        self.cancel_for(target)
    }

    pub fn cancel_for(&mut self, target: Target) -> Result<(), &'static str> {
        let slot_index = self
            .slots
            .iter()
            .position(|slot| slot.is_some_and(|s| s.target == target))
            .ok_or("gain recording has not begun")?;
        self.finish_slot(slot_index, Kind::Cancel)
    }

    /// Seal all active or latched takes owned by `track_id` at the exact
    /// current callback playback clock and emit valid `Finished` receipts.
    pub fn flush_owner(&mut self, track_id: u64) -> Result<(), &'static str> {
        let Some(first_target) = self
            .slots
            .iter()
            .flatten()
            .find(|slot| slot.target.track_id == track_id && !slot.finishing)
            .map(|slot| slot.target)
        else {
            return Ok(());
        };
        self.commands
            .push(Command {
                target: first_target,
                sequence: 0,
                kind: Kind::FlushOwner(track_id),
            })
            .map_err(|_| "gain recording terminal reservation is unavailable")?;
        for slot in self.slots.iter_mut().flatten() {
            if slot.target.track_id == track_id {
                slot.finishing = true;
            }
        }
        Ok(())
    }

    /// Seal all active or latched takes across every owner at the exact
    /// current callback playback clock and emit valid `Finished` receipts.
    pub fn flush_all(&mut self) -> Result<(), &'static str> {
        let Some(first_target) = self
            .slots
            .iter()
            .flatten()
            .find(|slot| !slot.finishing)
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
            .map_err(|_| "gain recording terminal reservation is unavailable")?;
        for slot in self.slots.iter_mut().flatten() {
            slot.finishing = true;
        }
        Ok(())
    }

    fn finish_slot(&mut self, slot_index: usize, kind: Kind) -> Result<(), &'static str> {
        let slot = self.slots[slot_index].ok_or("gain recording has not begun")?;
        if slot.finishing {
            return Ok(());
        }
        // Ordinary commands leave independent terminal capacity in both rings.
        self.commands
            .push(Command {
                target: slot.target,
                sequence: 0,
                kind,
            })
            .map_err(|_| "gain recording terminal reservation is unavailable")?;
        if let Some(slot) = &mut self.slots[slot_index] {
            slot.finishing = true;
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
                            status.gain_end();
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

fn validate_control_value(
    control: hex_engine::MixerRecordingControl,
    value: f32,
) -> Result<(), &'static str> {
    match control {
        hex_engine::MixerRecordingControl::Gain => {
            if value.is_finite() && (0.0..=2.0).contains(&value) {
                Ok(())
            } else {
                Err("recorded gain must be finite and within 0..2")
            }
        }
        hex_engine::MixerRecordingControl::Balance => {
            if value.is_finite() && (-1.0..=1.0).contains(&value) {
                Ok(())
            } else {
                Err("recorded balance must be finite and within -1..1")
            }
        }
        hex_engine::MixerRecordingControl::Mute => {
            if value.is_finite() && (0.0..=1.0).contains(&value) {
                Ok(())
            } else {
                Err("recorded mute must be finite and within 0..1")
            }
        }
        hex_engine::MixerRecordingControl::Send(_) => {
            if value.is_finite() && (0.0..=2.0).contains(&value) {
                Ok(())
            } else {
                Err("recorded send gain must be finite and within 0..2")
            }
        }
    }
}

impl Callback {
    pub(crate) fn follow_loop_switch(
        &mut self,
        before: AppliedAudioSource,
        after: AppliedAudioSource,
    ) {
        for slot in self.slots.iter_mut().flatten() {
            slot.source.follow(slot.target, before, after);
        }
        // Begin can already own admission before it has a slot. Update just
        // this bounded prefix in place, leaving consumption to prepare/Stop.
        let queued = self.commands.slots();
        if queued != 0
            && let Ok(mut chunk) = self.commands.read_chunk(queued)
        {
            let (first, second) = chunk.as_mut_slices();
            for cmd in first.iter_mut().chain(second) {
                if let Kind::Begin(begin) = &mut cmd.kind {
                    begin.source.follow(cmd.target, before, after);
                }
            }
        }
    }

    pub(crate) fn has_take(&self) -> bool {
        self.slots.iter().any(Option::is_some) || !self.pending.is_empty()
    }

    pub(crate) fn constructor_channel_storage(
        &self,
    ) -> Option<crate::native_callback_owner::ChannelStorage> {
        use crate::native_callback_owner::ChannelStorage;
        ChannelStorage::ring(self.commands.buffer())?
            .plus(ChannelStorage::ring(self.receipts.buffer())?)?
            .plus(ChannelStorage {
                data_bytes: std::mem::size_of_val(self),
                shared_groups: 0,
                shared_handles: 0,
            })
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

    // A refused start still owes both its value credit and a terminal
    // receipt, including when Stop consumes Begin before the first render.
    fn begin_slot(
        &mut self,
        command: Command,
        begin: Begin,
        admit: &mut impl FnMut(Target) -> Result<Clock, AbortReason>,
        flushing: bool,
    ) {
        let target = command.target;
        let Begin {
            gain,
            release,
            source,
        } = begin;
        let admitted = admit(source.clock_target(target)).and_then(|clock| {
            self.slots
                .iter_mut()
                .find(|slot| slot.is_none())
                .map(|slot| (slot, clock))
                .ok_or(AbortReason::OutputFailed)
        });
        match admitted {
            Ok((slot, clock)) => {
                *slot = Some(CallbackSlot {
                    target,
                    source,
                    release,
                    value: Some(gain),
                    latched: false,
                    flushing,
                    staged: Some((command, clock)),
                    terminal: None,
                });
            }
            Err(reason) => {
                self.discard(command);
                self.emit(Receipt::Aborted { target, reason });
            }
        }
    }

    fn abort_slot(&mut self, slot_index: usize, reason: AbortReason) -> Option<Target> {
        let slot = self.slots[slot_index].take()?;
        if let Some((command, _)) = slot.staged {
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
        self.emit(Receipt::Aborted { target, reason });
        Some(target)
    }

    /// Single-slot compatibility wrapper around [`Self::prepare_slots`].
    #[cfg(test)]
    pub(crate) fn prepare(
        &mut self,
        admit: impl FnMut(Target) -> Result<Clock, AbortReason>,
    ) -> Option<(u64, hex_engine::MixerRecordingControl, f32)> {
        let overrides = self.prepare_slots(admit);
        overrides.iter().find_map(|action| match action {
            PreparedAction::Set {
                track_id,
                control,
                value,
                ..
            } => Some((track_id, control, value)),
            PreparedAction::Release { .. } | PreparedAction::Flush { .. } => None,
        })
    }

    /// Captures one finite queue prefix across up to `MAX_CONCURRENT_TARGETS`
    /// concurrent slots. Values superseded before rendering are never reported
    /// as applied. Zero audio-thread allocations.
    pub(crate) fn prepare_slots(
        &mut self,
        mut admit: impl FnMut(Target) -> Result<Clock, AbortReason>,
    ) -> PreparedOverrides {
        let mut overrides = PreparedOverrides::empty();

        // Re-validate every existing active/latched slot against current playback state.
        for idx in 0..MAX_CONCURRENT_TARGETS {
            if let Some(slot) = self.slots[idx]
                && let Err(reason) = admit(slot.source.clock_target(slot.target))
            {
                let _ = self.abort_slot(idx, reason);
                overrides.push(PreparedAction::Flush {
                    track_id: slot.target.track_id,
                    control: slot.target.control,
                });
            }
        }

        let count = self.commands.slots().min(CAPACITY);
        for _ in 0..count {
            let Ok(command) = self.commands.pop() else {
                break;
            };
            match command.kind {
                Kind::Cancel => {
                    if let Some(idx) = self.find_slot(command.target) {
                        let _ = self.abort_slot(idx, AbortReason::Cancelled);
                        overrides.push(PreparedAction::Flush {
                            track_id: command.target.track_id,
                            control: command.target.control,
                        });
                    }
                }
                Kind::FlushOwner(track_id) => {
                    for idx in 0..MAX_CONCURRENT_TARGETS {
                        let Some(slot) = self.slots[idx] else {
                            continue;
                        };
                        if slot.target.track_id != track_id || slot.flushing {
                            continue;
                        }
                        match admit(slot.source.clock_target(slot.target)) {
                            Ok(clock) => {
                                if let Some(slot_mut) = &mut self.slots[idx] {
                                    slot_mut.value = None;
                                    slot_mut.latched = false;
                                    slot_mut.flushing = true;
                                    slot_mut.terminal = Some((clock, true));
                                }
                                overrides.push(PreparedAction::Flush {
                                    track_id: slot.target.track_id,
                                    control: slot.target.control,
                                });
                            }
                            Err(reason) => {
                                let _ = self.abort_slot(idx, reason);
                                overrides.push(PreparedAction::Flush {
                                    track_id: slot.target.track_id,
                                    control: slot.target.control,
                                });
                            }
                        }
                    }
                }
                Kind::FlushAll => {
                    for idx in 0..MAX_CONCURRENT_TARGETS {
                        let Some(slot) = self.slots[idx] else {
                            continue;
                        };
                        if slot.flushing {
                            continue;
                        }
                        match admit(slot.source.clock_target(slot.target)) {
                            Ok(clock) => {
                                if let Some(slot_mut) = &mut self.slots[idx] {
                                    slot_mut.value = None;
                                    slot_mut.latched = false;
                                    slot_mut.flushing = true;
                                    slot_mut.terminal = Some((clock, true));
                                }
                                overrides.push(PreparedAction::Flush {
                                    track_id: slot.target.track_id,
                                    control: slot.target.control,
                                });
                            }
                            Err(reason) => {
                                let _ = self.abort_slot(idx, reason);
                                overrides.push(PreparedAction::Flush {
                                    track_id: slot.target.track_id,
                                    control: slot.target.control,
                                });
                            }
                        }
                    }
                }
                Kind::Begin(begin) => {
                    let existing = self.slots.iter().flatten().any(|s| {
                        s.target == command.target || s.target.same_control(command.target)
                    });
                    if existing {
                        self.discard(command);
                        continue;
                    }
                    self.begin_slot(command, begin, &mut admit, false);
                }
                Kind::Change(gain) => {
                    let Some(idx) = self.find_slot(command.target) else {
                        self.discard(command);
                        continue;
                    };
                    let Some(slot) = self.slots[idx] else {
                        self.discard(command);
                        continue;
                    };
                    if slot.value.is_none() || slot.flushing {
                        self.discard(command);
                        continue;
                    }
                    let clock = match admit(slot.source.clock_target(slot.target)) {
                        Ok(clock) => clock,
                        Err(reason) => {
                            self.discard(command);
                            let _ = self.abort_slot(idx, reason);
                            overrides.push(PreparedAction::Flush {
                                track_id: command.target.track_id,
                                control: command.target.control,
                            });
                            continue;
                        }
                    };
                    if let Some((previous, _)) =
                        self.slots[idx].as_mut().and_then(|s| s.staged.take())
                    {
                        self.discard(previous);
                    }
                    if let Some(slot_mut) = &mut self.slots[idx] {
                        slot_mut.value = Some(gain);
                        slot_mut.latched = false;
                        slot_mut.staged = Some((command, clock));
                    }
                }
                Kind::Release => {
                    let Some(idx) = self.find_slot(command.target) else {
                        continue;
                    };
                    let Some(slot) = self.slots[idx] else {
                        continue;
                    };
                    if slot.flushing {
                        continue;
                    }
                    let clock = match admit(slot.source.clock_target(slot.target)) {
                        Ok(clock) => clock,
                        Err(reason) => {
                            let _ = self.abort_slot(idx, reason);
                            overrides.push(PreparedAction::Flush {
                                track_id: command.target.track_id,
                                control: command.target.control,
                            });
                            continue;
                        }
                    };
                    if slot.release == ReleaseMode::HoldLatch {
                        if let Some(slot_mut) = &mut self.slots[idx] {
                            slot_mut.latched = true;
                        }
                    } else {
                        if let Some((previous, _)) =
                            self.slots[idx].as_mut().and_then(|s| s.staged.take())
                        {
                            self.discard(previous);
                        }
                        if let Some(slot_mut) = &mut self.slots[idx] {
                            slot_mut.value = None;
                            slot_mut.terminal = Some((clock, false));
                        }
                        overrides.push(PreparedAction::Release {
                            track_id: command.target.track_id,
                            control: command.target.control,
                        });
                    }
                }
            }
        }

        for slot in self.slots.iter().flatten() {
            if let Some(value) = slot.value {
                overrides.push(PreparedAction::Set {
                    track_id: slot.target.track_id,
                    control: slot.target.control,
                    value,
                    release: slot.release,
                });
            }
        }
        overrides
    }

    /// Coordinated flush-before-stop: if a `FlushAll` command is queued in the
    /// command ring (or slots are already flushing), seals every active/latched
    /// slot at the exact current pre-stop playback clock and emits valid
    /// `Applied` + `Finished` receipts without discarding recorded data.
    /// Returns `true` if a coordinated flush ran; returns `false` without
    /// touching the command ring for uncoordinated transport changes.
    pub(crate) fn try_coordinated_flush(
        &mut self,
        mut admit: impl FnMut(Target) -> Result<Clock, AbortReason>,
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
        let has_flushing_slots = self.slots.iter().flatten().any(|slot| slot.flushing);
        if flush_pos.is_none() && !has_flushing_slots {
            return false;
        }
        if let Some(pos) = flush_pos {
            for _ in 0..=pos {
                let Ok(command) = self.commands.pop() else {
                    break;
                };
                match command.kind {
                    Kind::Begin(begin) => {
                        self.begin_slot(command, begin, &mut admit, true);
                    }
                    Kind::Change(gain) => {
                        if let Some(idx) = self.find_slot(command.target)
                            && let Some(slot) = self.slots[idx]
                            && let Ok(clock) = admit(slot.source.clock_target(command.target))
                        {
                            if let Some((prev, _)) =
                                self.slots[idx].as_mut().and_then(|s| s.staged.take())
                            {
                                self.discard(prev);
                            }
                            if let Some(slot_mut) = &mut self.slots[idx] {
                                slot_mut.value = Some(gain);
                                slot_mut.staged = Some((command, clock));
                            }
                        } else {
                            self.discard(command);
                        }
                    }
                    Kind::Cancel => {
                        if let Some(idx) = self.find_slot(command.target) {
                            let _ = self.abort_slot(idx, AbortReason::Cancelled);
                        }
                    }
                    Kind::FlushAll => {
                        for slot in self.slots.iter_mut().flatten() {
                            slot.flushing = true;
                        }
                    }
                    Kind::FlushOwner(track_id) => {
                        for slot in self.slots.iter_mut().flatten() {
                            if slot.target.track_id == track_id {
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
            if let Some((cmd, cmd_clock)) = slot.staged
                && let Kind::Begin(Begin { gain, .. }) | Kind::Change(gain) = cmd.kind
            {
                self.emit(Receipt::Applied {
                    target: cmd.target,
                    sequence: cmd.sequence,
                    gain,
                    performance_frame: cmd_clock.performance_frame,
                    content_frame: cmd_clock.content_frame,
                    loop_pass: cmd_clock.loop_pass,
                });
            }
            if !emitted_finished {
                let finish_clock = slot
                    .terminal
                    .map(|(clock, _)| Ok(clock))
                    .unwrap_or_else(|| admit(slot.source.clock_target(target)));
                match finish_clock {
                    Ok(clock) => {
                        self.emit(Receipt::Finished {
                            target,
                            performance_frame: clock.performance_frame,
                            content_frame: clock.content_frame,
                            loop_pass: clock.loop_pass,
                        });
                    }
                    Err(reason) => {
                        self.emit(Receipt::Aborted { target, reason });
                    }
                }
            }
            self.slots[idx] = None;
        }
        true
    }

    fn discard_marker_value(&mut self, receipt: Receipt) {
        if let Receipt::Applied {
            target, sequence, ..
        } = receipt
        {
            self.emit(Receipt::Superseded { target, sequence });
        }
    }

    fn queue_marker(&mut self, slot_index: usize, clock: Clock, receipt: Receipt) -> bool {
        let Some(due) = clock.performance_frame.checked_add(clock.delivery_delay) else {
            self.discard_marker_value(receipt);
            let _ = self.abort_slot(slot_index, AbortReason::ClockExhausted);
            return false;
        };
        if self.pending.push(due, receipt).is_err() {
            self.discard_marker_value(receipt);
            self.receipt_fault = true;
            let _ = self.abort_slot(slot_index, AbortReason::OutputFailed);
            return false;
        }
        true
    }

    /// Called AFTER final native conversion/write of this quantum. Receipt
    /// markers stay pending until their compensated Main sample was written.
    pub(crate) fn finish_quantum(&mut self, end_performance_frame: u64, valid: bool) {
        if !valid {
            self.abort(AbortReason::OutputFailed);
            return;
        }
        for idx in 0..MAX_CONCURRENT_TARGETS {
            let staged = self.slots[idx].as_mut().and_then(|slot| slot.staged.take());
            if let Some((command, clock)) = staged
                && let Kind::Begin(Begin { gain, .. }) | Kind::Change(gain) = command.kind
                && !self.queue_marker(
                    idx,
                    clock,
                    Receipt::Applied {
                        target: command.target,
                        sequence: command.sequence,
                        gain,
                        performance_frame: clock.performance_frame,
                        content_frame: clock.content_frame,
                        loop_pass: clock.loop_pass,
                    },
                )
            {
                continue;
            }
            let terminal = self.slots[idx]
                .as_mut()
                .and_then(|slot| slot.terminal.take().map(|t| (slot.target, t)));
            if let Some((target, (mut clock, flushed))) = terminal {
                if !flushed {
                    // Preserve the Touch release timestamp and delay publication
                    // through the initial rejoin window and downstream Main latency.
                    let Some(delay) = clock
                        .delivery_delay
                        .checked_add(u64::from(target.sample_rate.div_ceil(200).max(1) - 1))
                    else {
                        let _ = self.abort_slot(idx, AbortReason::ClockExhausted);
                        continue;
                    };
                    clock.delivery_delay = delay;
                }
                let _ = self.queue_marker(
                    idx,
                    clock,
                    Receipt::Finished {
                        target,
                        performance_frame: clock.performance_frame,
                        content_frame: clock.content_frame,
                        loop_pass: clock.loop_pass,
                    },
                );
            }
        }
        while let Some(receipt) = self.pending.pop_due(end_performance_frame) {
            self.emit(receipt);
            if let Receipt::Finished { target, .. } = receipt
                && let Some(idx) = self.find_slot(target)
            {
                self.slots[idx] = None;
            }
        }
    }

    pub(crate) fn abort(&mut self, reason: AbortReason) {
        let mut aborted_targets = [None; MAX_CONCURRENT_TARGETS];
        let mut aborted_len = 0usize;
        for idx in 0..MAX_CONCURRENT_TARGETS {
            if let Some(slot) = self.slots[idx].take() {
                if let Some((command, _)) = slot.staged {
                    self.discard(command);
                }
                if aborted_len < MAX_CONCURRENT_TARGETS {
                    aborted_targets[aborted_len] = Some(slot.target);
                    aborted_len += 1;
                }
            }
        }
        while let Some(receipt) = self.pending.pop() {
            self.discard_marker_value(receipt);
        }
        // Drain any remaining queued commands before emitting terminals so no
        // late normal receipt can release credits belonging to a subsequent take.
        let count = self.commands.slots().min(CAPACITY);
        for _ in 0..count {
            if let Ok(command) = self.commands.pop() {
                // Only a queued Begin still owes a terminal. Later commands
                // belong to a slot above or raced an earlier abort.
                if matches!(command.kind, Kind::Begin(_)) && aborted_len < MAX_CONCURRENT_TARGETS {
                    aborted_targets[aborted_len] = Some(command.target);
                    aborted_len += 1;
                }
                self.discard(command);
            }
        }
        for target in aborted_targets[..aborted_len].iter().flatten().copied() {
            self.emit(Receipt::Aborted { target, reason });
        }
    }
}
