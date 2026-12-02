//! Bounded owned rings with O(written interval) commit/rollback and O(1) reset.
//! A live retiring-donor transfer exchanges preallocated buffers; ordinary copy
//! inheritance remains available for independent control/offline oracles.
//! Musical delays use exact host local tempo, falling back to the last observed
//! tempo (initially 120 bpm) only when the borrowed clock is unavailable. Sync
//! times are bounded to 16 seconds; free time remains 1 ms–5 s. No callback work,
//! storage or tail duration grows with project duration. Repitch is a 10 ms
//! one-pole (20 ms with high quality); Fade crossfades taps over 50 ms, Jump
//! is immediate. Feedback, mix, filter enable/frequency/width ramp over 10 ms
//! on compatible authored edits. Mapped feedback and mix adopt their canonical
//! values on the same sample without restarting another control's ramp. Mapped
//! oscillator depth and free rate also adopt each sample's value. The internal
//! oscillator scales time by 1 + depth * oscillator and
//! filter center by 2^(4 * depth * oscillator); both are range-clamped. Filter
//! coefficients update every 16 frames independent of block partitions.
//! Ping-pong averages stereo input into the left line and crossfeeds outputs.
//! Linear and equal-power mix laws preserve exact dry/wet endpoints. Freeze is deliberately
//! unbounded until released/Stop/seek; it suppresses input, bypasses loop filtering
//! and uses integer taps to preserve a cycle without interpolation decay.
use super::*;
use super::{filter::BandPass, lfo::Lfo};

mod block;
mod factory;
mod frame;
mod lifecycle;
mod settled;
mod state;
mod tap;

pub use factory::Factory;
use state::{BlockSettings, Scalar, finite, lfo_increment, mix_gains, time_alpha, timing_times};
use tap::{cubic_interp, tap_stereo};

pub struct Runtime {
    settings: Settings,
    rate: u32,
    /// L1-hot speculative rollback undo log of the same fixed ring capacity as
    /// `scratch`. While an open block overwrites `scratch` sequentially from
    /// `dirty_start`, the overwritten committed slots are saved into
    /// `undo[0..dirty_len]` (typically the same 2 KiB L1-resident prefix),
    /// making `commit_block()` zero-copy and leaving `scratch` as the canonical
    /// committed ring whenever `!open`.
    undo: Vec<StereoFrame>,
    scratch: Vec<StereoFrame>,
    primary: Scalar,
    speculative: Scalar,
    dirty_start: usize,
    dirty_len: usize,
    open: bool,
    releasing: bool,
    // Reset intentionally leaves old bytes in the rings; only constructor-owned
    // rings are known to be empty without a callback-time scan.
    pristine: bool,
    direct_commit: bool,
}
