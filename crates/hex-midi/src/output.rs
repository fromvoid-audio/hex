//! Control-side hardware MIDI output owner, bounded nonblocking timestamped
//! event handoff, active-note ledger, and deterministic terminal cleanup.
//!
//! # Contract
//! - Endpoint discovery and selection run strictly on the control-side
//!   [`OutputWorker`] thread, keyed by stable platform endpoint identity
//!   ([`OutputPort::id`], never port index or name fallback).
//! - Real-time / audio-callback senders interact only with [`OutputProducer`],
//!   which is `Send + !Sync` with `&mut self` mutators to enforce the SPSC
//!   single-producer invariant at compile time; its operations are wait-free,
//!   allocation-free, lock-free, and syscall-free. [`OutputWorker`] retains a
//!   control-side strong reference to the ring storage so final deallocation
//!   remains on control.
//! - Every producer send and queued ring slot carries an `activation: u64`
//!   generation token; stale, zero, or disconnected activations are refused at
//!   enqueue and also filtered on worker drain so reconnects never bleed old
//!   MIDI into a new port.
//! - Saturation policy: ordinary messages (`NoteOn`, CC, expression, program
//!   change) use a fixed [`OUTPUT_NORMAL_CAPACITY`] SPSC ring. When saturated,
//!   ordinary messages return [`OutputEnqueueResult::Overflowed`], while
//!   `NoteOff` and channel-release messages spill into a dedicated
//!   [`OUTPUT_PRIORITY_CAPACITY`] ring so releases are not lost behind bursts.
//!   If even the priority ring saturates, an atomic panic-cleanup latch forces
//!   deterministic active-note cleanup on the worker.
//! - Stop priority: [`OutputProducer::request_stop`] bumps an atomic epoch
//!   that works under 100% queue saturation, discarding pending queued notes
//!   and immediately releasing all sounding notes and held sustain pedals.
//! - Failure preservation: invalid or failed `Connect` commands and stale
//!   `Disconnect` commands leave any currently active connection and sounding
//!   notes untouched.

mod cleanup;
mod protocol;
mod queue;
#[cfg(test)]
mod tests;
mod worker;

pub use protocol::{
    EncodedMidiMessage, MAX_OUTPUT_PORT_NAME_BYTES, MAX_OUTPUT_PORTS, OUTPUT_MAX_EVENTS_PER_DRAIN,
    OUTPUT_NORMAL_CAPACITY, OUTPUT_PRIORITY_CAPACITY, OutputBackend, OutputCommand,
    OutputConnectionState, OutputEnqueueResult, OutputError, OutputEvent, OutputMessage,
    OutputPort, OutputSendError, TimestampedOutputMessage,
};
pub use queue::OutputProducer;
pub use worker::{OutputHandle, OutputWorker};
