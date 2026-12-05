//! Exact-pair installed/protected extents, separate from engine demand or publication.
//!
//! A readiness receipt covers the actual endpoint/catalog incarnation and exact engine-generated
//! chunk extents, including short final pages. Decoded or queued PCM alone is not readiness.
//! Active, Candidate and Transition roles retain preallocated wanted/protected buffers; promotion
//! prevalidates every affected role before the nonfallible commit. Stale epochs/windows and
//! capacity refusal leave active protection intact. Native callers buffer only the uncommitted
//! remainder on missing readiness; already committed chunks and their clocks remain authoritative.
//! Complete pages for a pending intent are held separately from installed-role protection until
//! its atomic receipt or cancellation; a partially arrived set is never exposed as ready.
mod extents;
mod machine;
mod promotion;
mod protected_pages;

use super::StreamCallbackPages;

pub use extents::{
    ProtectionRole, ReadinessArtifact, ReadinessProgress, ReadinessRefusal, ReadinessStamp,
    RenderPageRefusal, RenderPageReservation, StreamReadinessReservation,
};
pub(super) use machine::PreparedReadiness;
pub use promotion::PreparedRolePromotion;
pub use protected_pages::ProtectedStreamPages;

/// One actual factory endpoint, moved once into the participating callback's
/// domain slot. Generations borrow it; none receive another request producer.
/// Return it to its constructor domain before normal joining disposal. Dropping
/// this owning capsule is control-only, like StreamCallbackPages itself.
pub struct ConstructorPageLoan {
    pub(super) pages: StreamCallbackPages,
    pub(super) readiness: PreparedReadiness,
}

#[cfg(test)]
mod tests;
