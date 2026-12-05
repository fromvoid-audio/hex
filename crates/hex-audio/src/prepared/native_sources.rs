//! Native source control entry points; actual owners stay inside CandidateRoot.
use super::*;
use crate::{
    NativeSourceDataReservation, NativeSourcePreparationProgress, NativeSourcePreparationReturn,
    plugin_worker::{
        NativeWorkerCapture, NativeWorkerControllerQuery, NativeWorkerGuardedCaptureProgress,
        NativeWorkerStateAfterGuardedWrite, NativeWorkerStateAfterParameter,
    },
};
use hex_lattice::ProcessorInstanceIdentity;
use hex_lattice_contract::{ForeignProcessorBinding as Binding, NativeDeviceState};
use hex_plugin_host::native;
use hex_plugin_worker::macos::build_identity::InstanceBuild;

mod callback;
mod capture_and_fences;
mod continuation;
mod parameter_delivery;
mod parameter_extension;
mod preparation;

pub(super) use callback::reserve_parameter_observation;
pub(super) use capture_and_fences::NativeEpochRuntimeTarget;
pub use continuation::{NativeParameterContinuationCapture, NativeParameterContinuationRequest};
#[cfg(test)]
use continuation::{allows_continuation_profile, stopped_program_frontier};

#[cfg(test)]
mod unit_tests;

#[cfg(test)]
mod continuation_profile_tests {
    use super::allows_continuation_profile;

    #[test]
    fn continuation_profile_allows_effects_and_enabled_guarded_or_stopped_idle_instruments() {
        // Effects allow both guarded and point continuations regardless of bypass.
        assert!(allows_continuation_profile(false, false, false, false));
        assert!(allows_continuation_profile(false, true, false, false));
        assert!(allows_continuation_profile(false, false, true, false));
        assert!(allows_continuation_profile(false, false, false, true));

        // Instruments allow enabled guarded editor captures and enabled stopped idle-flushed points.
        assert!(allows_continuation_profile(true, false, true, false));
        assert!(allows_continuation_profile(true, false, false, true));

        // Bypassed or playing/non-idle-flushed instrument point captures remain refused.
        assert!(!allows_continuation_profile(true, false, false, false));
        assert!(!allows_continuation_profile(true, true, true, false));
        assert!(!allows_continuation_profile(true, true, false, true));
    }
}

crate::include_vst3_sdk_tests! {
    #[cfg(test)]
    #[path = "../../tests/native_vst3_sdk/prepared_native_sources/mod.rs"]
    mod tests;
}

#[cfg(test)]
mod retired_delivery_tests;
