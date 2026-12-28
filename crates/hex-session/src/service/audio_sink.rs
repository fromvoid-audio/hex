//! Desktop-injected native publication, driven only by the canonical worker.
//! Session owns no device or page endpoints and never interprets their tokens.
use super::*;

mod file_sources;
pub(super) mod native_sampler;
mod sink_trait;
#[cfg(test)]
mod tests;
mod types;
mod worker_events;

pub use file_sources::{
    ResidentFileInput, ResidentFileMetadata, ResidentFilePitch, ResidentFilePublication,
    ResidentFileSeekPreparer, ResidentFileSeekRequest, ResidentFileSet,
};
pub use native_sampler::{
    NativeSamplerInput, NativeSamplerReservationHold, NativeSamplerRetryFacts,
};
pub use sink_trait::{ScenePages, WorkerAudioSink};
pub(in crate::service) use types::ResidentHostedMove;
pub use types::{
    ArrangementEditPosition, DeviceInsertAudioReceipt, DeviceInsertAudioState, OfflineBounceSource,
    PausedInputMonitorRequest, PausedNoteGraph, PluginEditorRecordingInput, PluginParameterCapture,
    PluginParameterDelivery, PluginParameterGestureError, PluginParameterGestureInput,
    PluginParameterGestureResult, PluginParameterObservation, PluginParameterOverride,
    ResidentEffectPreparation, ResidentFreshRuntimeFence, ResidentGraphSubmission,
    ResidentHostedInstrumentMove, ResidentHostedTrackEffectMove, ResidentHostedTrackEffectReorder,
    ResidentPowerOn, ResidentPowerOnInterval, ResidentPublicationAcceptance,
    ResidentPublicationFailure, ResidentPublicationInputs, ResidentPublicationMetadata,
    ResidentPublicationPolicy, ResidentPublicationReadiness, ResidentPublicationRefusal,
    ResidentPublicationRequest, ResidentRunningPowerOff, ResidentRuntimeLoop, ResidentSourceOrigin,
    ResidentTempoEdit, ResidentTempoEditOutcome,
};
pub(super) use types::{requires_plugin_profile, sole_hosted_return};
#[cfg(test)]
use worker_events::poll_interval;
pub(super) use worker_events::{ControlPoll, ControlPollContext, PendingOutcome, WorkerEvents};
