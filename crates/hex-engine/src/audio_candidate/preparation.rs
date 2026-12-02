//! A host's persistent, unpublished construction destination. No Drop cleanup
//! and no owner getter: cancellation must retain this cell until explicit normal
//! cleanup, while a failed cell remains quarantined by its host.

mod collection;
mod effects;
mod prepare_and_cleanup;
#[cfg(feature = "instrument-test-support")]
mod test_foreign_hosts;
#[cfg(test)]
mod tests;

use super::*;
use hex_project::AssetId;

/// Control-only borrowed compiler context. The host retains the actual source
/// owners behind these definitions; this view grants no native admission and
/// never escapes into the prepared graph. Session consumers use the Engine
/// contract without acquiring a device registry or native lifecycle of their own.
/// The same borrowed facts may compile ordinary registered resources and file
/// catalogs; that does not opt those owners into the closed constructor.
pub struct AudioCandidateEffects<'a, 'definitions> {
    registry: &'a hex_lattice::NativeDeviceRegistry<'definitions>,
}

pub struct AudioCandidatePreparation {
    sources: Vec<(AssetId, crate::OwnedAudioSource)>,
    resident_draft: Vec<crate::Frame>,
    reservation: crate::AudioStorageReservation,
    bank: Option<OwnedAudioInputs>,
    custody: Option<AudioPreparationCustody>,
    token: Option<AudioPreparationToken>,
    draft: Option<AudioCandidateDraft>,
    owner: Option<AudioCandidateOwner>,
    owner_runtime_done: bool,
    cleaning: bool,
    complete: bool,
    failed: bool,
    first_panic: Option<Box<dyn Any + Send>>,
}

#[cfg(test)]
#[path = "current_sampler/tests.rs"]
mod current_sampler_tests;
