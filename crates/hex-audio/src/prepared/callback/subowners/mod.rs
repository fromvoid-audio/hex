//! Encapsulated sub-owners for [`super::Callback`]:
//! - [`PublicationCustody`]: active/deferred publication slots, retirement rings, stream pins & fades.
//! - [`NativePluginBank`]: native endpoint banks, output transport, and parameter/editor delivery.
//! - [`CaptureAndPreview`]: sample preview/recording, rolling recorder, monitor, gain/MIDI/spectrum capture, audition.
//! - [`TransportAndDiagnostics`]: commands, status, clock, fault latches, diagnostics, wave pool.
//! - [`CallbackTestHooks`]: test-only barriers and instrumentation hooks (`#[cfg(test)]`).
use crate::prepared::*;

pub type DomainPages = [Option<crate::candidate_custody::DomainEnvelope>; 2];
pub type StreamInstallParts<'a> = (
    Option<&'a mut DeferredPublication>,
    Option<&'a mut ActivePublication>,
    &'a mut DomainPages,
    &'a crate::candidate_custody::CandidateRoot,
    bool,
    u64,
);
pub type DeviceInsertParts<'a> = (
    Option<&'a mut ActivePublication>,
    &'a mut DomainPages,
    &'a mut Option<device_insert_consent::ColdDeviceFade>,
    &'a mut Option<crate::candidate_custody::QuantumPins>,
    u64,
);

mod capture_and_preview;
mod native_plugin_bank;
mod publication_custody;
mod transport_and_diagnostics;

pub(in crate::prepared) use capture_and_preview::CaptureAndPreview;
pub(super) use capture_and_preview::{CaptureAndPreviewInit, CaptureRenderParts};
pub(in crate::prepared) use native_plugin_bank::NativePluginBank;
pub(in crate::prepared) use publication_custody::PublicationCustody;
pub(in crate::prepared) use transport_and_diagnostics::TransportAndDiagnostics;

#[cfg(test)]
#[derive(Default)]
pub(in crate::prepared) struct CallbackTestHooks {
    pub(in crate::prepared) route_slot_visits: usize,
    pub(in crate::prepared) test_transient_handoff_refusals: usize,
    #[cfg(feature = "allocation-probe")]
    pub(in crate::prepared) test_eligible_transfer_allowance: Option<usize>,
    pub(in crate::prepared) test_after_fresh_fence_validation:
        Option<std::sync::Arc<std::sync::Barrier>>,
    pub(in crate::prepared) test_before_fresh_runtime_apply:
        Option<std::sync::Arc<std::sync::Barrier>>,
    pub(in crate::prepared) test_after_fresh_runtime_apply_decision:
        Option<std::sync::Arc<std::sync::Barrier>>,
    pub(in crate::prepared) test_after_spectrum_target_boundary:
        Option<std::sync::Arc<std::sync::Barrier>>,
    pub(in crate::prepared) test_before_action_outcome_status:
        Option<std::sync::Arc<std::sync::Barrier>>,
}
