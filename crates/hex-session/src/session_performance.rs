//! Control-side admission and atomic Arrangement commit for a captured Session
//! performance (Pulse #3456).
//!
//! # Ownership and contract
//! - Delivery observations (`DeliveredRouteTransition`) originate strictly from
//!   confirmed callback-applied route transitions (`hex-engine` + `hex-audio`
//!   `#3455`), never UI intent or command enqueue timestamps.
//! - `SessionPerformanceBinding` freezes the canonical project history revision,
//!   sample rate, tempo map, active Arrangement loop region, affected track IDs,
//!   initial applied route owners, and referenced Session MIDI/audio source
//!   identities before capture begins.
//! - `SessionPerformanceCapture` validates every delivered batch against the
//!   frozen output/revision/generation/transport-epoch envelope, rejects stale
//!   observations, overflow, cancellation, and non-monotonic timing or seek
//!   discontinuities, and bounds retained transitions to
//!   `MAX_SESSION_PERFORMANCE_EVENTS`.
//! - `Session::commit_session_performance` derives validated `hex-project`
//!   Arrangement edits (`PlaceMidiClipWithNotes`, `PlaceClip`, `DeleteTimeRange`)
//!   preserving original audio `AssetId` custody and MIDI note timing across
//!   Session clip loops, then prepares and commits the complete batch in one
//!   atomic Undo/Redo step via `Editor::execute_many_prepared`. Any validation
//!   or preparation refusal leaves the canonical project and history untouched.
//!
//! # Arrangement overlap, loop, quantization, and cancellation rules
//! - **Overlap**: Session MIDI/audio clip placements overwrite overlapped
//!   Arrangement clips on the same track (`PlaceMidiClipWithNotes` / `PlaceClip`);
//!   `Silence` (`StopTrack` / `StopAllClips`) clears overlapped Arrangement clips
//!   via `DeleteTimeRange`; `Arrangement` (`BackToArrangement`) leaves existing
//!   Arrangement clips untouched.
//! - **Same-block events**: Multiple transitions on one track at the same
//!   performance frame keep FIFO delivery order; zero-duration segments are
//!   superseded without emitting empty clips.
//! - **Arrangement loop**: When an Arrangement loop region is active, each
//!   performance segment is mapped onto its wrapped `[content_start, content_end)`
//!   window (split across loop wraps), so later passes cleanly overwrite earlier
//!   passes on the looped range without producing out-of-range clips.
//! - **Quantization**: Placement timing comes strictly from the delivered
//!   transition frames/beats applied by `SessionPlayback`; no second scheduler
//!   or re-quantization runs here.
//! - **Cancellation / overflow / stale project**: Any cancelled, overflowed,
//!   unfinished, or stale-revision capture refuses atomically with zero mutation.

mod binding;
mod capture;
mod commit;
mod projection;
#[cfg(test)]
mod tests;

pub use self::binding::{
    DeliveredRouteTransition, SessionPerformanceBinding, SessionPerformanceEnvelope,
    SessionPerformanceError,
};
pub use self::capture::{MAX_SESSION_PERFORMANCE_EVENTS, SessionPerformanceCapture};
pub use self::commit::SessionPerformanceCommit;
