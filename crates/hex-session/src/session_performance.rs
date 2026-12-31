//! Record what the Console played, as confirmed by the audio callback, and
//! resolve it into one Arrangement edit.
//!
//! - Only applied route transitions count, never clicks or queued launches.
//! - Editing while recording is fine. The take uses the clips as they are when
//!   it is resolved. A changed tempo or a removed clip refuses the whole take.
//! - A seek, a section jump, a changed loop or a stopped transport ends the
//!   take at the last confirmed frame before it.
//! - In an Arrangement loop, later passes replace earlier ones.
//! - Stopped tracks clear the Arrangement while recording. Tracks that play
//!   the Arrangement leave it alone.
//! - Control moves are written as they were heard: a moved control holds its
//!   value until its next move or the end of the take, also over loop passes.
//! - A lost observation refuses normal placement. Explicit recovery can
//!   place the confirmed prefix up to the last complete drain.

mod capture;
mod moves;
#[cfg(test)]
mod tests;
mod timeline;

pub use self::capture::{
    DeliveredRouteTransition, MAX_SESSION_PERFORMANCE_EVENTS, SessionPerformanceCapture,
    SessionPerformanceClock, SessionPerformanceError, SessionPerformanceStart,
};
pub use self::timeline::SessionPerformanceTake;
