//! Service request/event DTOs, capacity constants, error types and request classifiers.
mod edits;
mod errors;
mod events;
mod request;
mod request_methods;
mod sampler;
mod waveforms;

use super::*;

pub(super) const REQUEST_CAPACITY: usize = 32;

pub(super) const EVENT_CAPACITY: usize = 64;
pub(super) const EXPORT_EVENT_CAPACITY: usize = 1;

pub use edits::{
    ArrangementDeviceDestination, ArrangementDeviceSource, DeviceClipboardAction,
    DeviceInsertCompletion, DeviceInsertOutcome, EffectBusDestination, GainLaneEdit,
    NativeDeviceDropSource, SourceUtilityMove, TrackCatalogPlacement, TrackClipboardAction,
};
pub use errors::{BusyReason, ServiceError, SubmitError};
pub use events::{
    ArrangementEditViewKind, ArrangementEditViewObservation, AudioBatchMemberFailure,
    DevicePreview, DevicePreviewIdentity, Event, ExportEvent, HistorySummary, MidiTakeCompletion,
    SaveCorrelation, TrackSwitchState, TrackSwitchViewObservation, TuningPreview,
    TuningPreviewIdentity,
};
pub use request::{BuildTarget, Request};
pub(super) use request_methods::ControlledExport;
pub use sampler::{
    SamplerClearEdit, SamplerHistoryEdit, SamplerLoadCompletion, SamplerLoadSlot,
    SamplerLoadTarget, SamplerLoopRegionEdit, SamplerMidiEdit, SamplerParameterEdit,
    SamplerParameterOwner, SamplerReplacementEdit, SamplerSliceAction, SamplerSliceEditRequest,
};
pub(super) use sampler::{new_sampler_load_destination, validate_sampler_load_target};
pub use waveforms::{
    AudioClipWaveform, AudioEventOccurrenceWaveforms, AudioEventSourceWaveform,
    AudioEventSourceWaveforms, AudioMusicalWaveform, AudioPreviewWaveform, ViewState,
};
