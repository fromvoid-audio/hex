//! Effect-preparation, plugin-parameter, and resident-publication contract
//! types shared across `WorkerAudioSink`.
use super::super::*;

mod effect_preparation;
mod publication;

pub use effect_preparation::OfflineBounceSource;
pub(in crate::service) use effect_preparation::{requires_plugin_profile, sole_hosted_return};
pub(super) use publication::default_publish_resident_refusal;
pub use publication::{
    ArrangementEditPosition, DeviceInsertAudioReceipt, DeviceInsertAudioState,
    PausedInputMonitorRequest, PausedNoteGraph, ResidentFreshRuntimeFence, ResidentGraphSubmission,
    ResidentPublicationAcceptance, ResidentPublicationFailure, ResidentPublicationInputs,
    ResidentPublicationMetadata, ResidentPublicationPolicy, ResidentPublicationReadiness,
    ResidentPublicationRefusal, ResidentPublicationRequest, ResidentRuntimeLoop,
    ResidentSourceOrigin, ResidentTempoEdit, ResidentTempoEditOutcome,
};

/// Synchronous read-only identities in the exact candidate project. Native
/// state validation stays in the borrowed compiler; consumers receive neither
/// project editing access nor a registry or native owner.
pub struct ResidentEffectPreparation<'a> {
    pub(in crate::service) project: &'a Project,
    pub(in crate::service) context: hex_engine::AudioSourceContext,
    pub(in crate::service) restoring_plugin_state: bool,
    pub(in crate::service) preparing_edit: bool,
    pub(in crate::service) import_cancellation: Option<&'a RequestCancellation>,
    pub(in crate::service) reload_plugin_device: Option<u64>,
    pub(in crate::service) power_on: Option<ResidentPowerOn>,
    pub(in crate::service) running_power_off: Option<ResidentRunningPowerOff>,
    pub(in crate::service) hosted_move: Option<ResidentHostedMove>,
}

/// Copied original source/binding for one explicit running hosted Off command.
/// This is not custody; only Session can attach it to compiler preparation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResidentRunningPowerOff {
    pub owner: hex_engine::ProcessorChainOwner,
    pub device: u64,
    pub source: ResidentGraphSubmission,
    pub binding: hex_lattice_contract::ForeignProcessorBinding,
}

/// The exact canonical receiver of a staged Resident command, with the
/// original installed source stamp. This grants no native source custody.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResidentHostedInstrumentMove {
    pub donor: hex_project::TrackId,
    pub receiver: hex_project::TrackId,
    pub device: hex_project::DeviceId,
    pub source: hex_project::SourceId,
    pub predecessor: ResidentRuntimeLoop,
}

/// An exact running direct Track effect move staged from the installed source.
/// Desktop must prove the same physical worker before using this observation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResidentHostedTrackEffectMove {
    pub donor: hex_project::TrackId,
    pub receiver: hex_project::TrackId,
    pub device: hex_project::DeviceId,
    pub predecessor: ResidentRuntimeLoop,
}

/// The authored endpoint of an exact direct reorder and its running predecessor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResidentHostedTrackEffectReorder {
    pub track: hex_project::TrackId,
    pub device: hex_project::DeviceId,
    pub predecessor: ResidentRuntimeLoop,
}

#[derive(Clone, Copy)]
pub(in crate::service) enum ResidentHostedMove {
    Instrument(ResidentHostedInstrumentMove),
    TrackEffect(ResidentHostedTrackEffectMove),
    Reorder(ResidentHostedTrackEffectReorder),
    /// A surviving track effect shifts left past one zero-latency native stage.
    ShiftAfterRemoval {
        track: hex_project::TrackId,
        removed: hex_project::DeviceId,
        predecessor: hex_engine::AudioSourceContext,
    },
}

/// The explicit PowerDevice command's nonowning Off predecessor.
/// Desktop revalidates the observed interval before fresh SDK preparation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResidentPowerOn {
    pub(in crate::service) device: u64,
    pub(in crate::service) interval: ResidentPowerOnInterval,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentPowerOnInterval {
    Stopped {
        owner: hex_engine::ProcessorChainOwner,
        context: hex_engine::AudioSourceContext,
        fence: ResidentFreshRuntimeFence,
    },
    Running {
        owner: hex_engine::ProcessorChainOwner,
        source: ResidentGraphSubmission,
    },
}
impl ResidentPowerOn {
    pub fn device(&self) -> u64 {
        self.device
    }
    pub fn owner(&self) -> hex_engine::ProcessorChainOwner {
        match self.interval {
            ResidentPowerOnInterval::Stopped { owner, .. }
            | ResidentPowerOnInterval::Running { owner, .. } => owner,
        }
    }
    pub fn source_context(&self) -> hex_engine::AudioSourceContext {
        match self.interval {
            ResidentPowerOnInterval::Stopped { context, .. } => context,
            ResidentPowerOnInterval::Running { source, .. } => source.context,
        }
    }
    pub fn interval(&self) -> ResidentPowerOnInterval {
        self.interval
    }
}

/// One ordered plugin gesture request and its exact canonical baseline. This
/// is borrowed DATA, never native source/endpoint custody or SDK admission.
pub struct PluginParameterGestureInput<'a> {
    pub(in crate::service) context: hex_engine::AudioSourceContext,
    pub(in crate::service) operation: crate::device_gesture::PluginGesturePreparation,
    pub(in crate::service) canonical_state: &'a NativeDeviceState,
    pub(in crate::service) reading_class: Option<[u8; 16]>,
    pub(in crate::service) isolated_class: Option<[u8; 16]>,
    pub(in crate::service) instrument: bool,
    pub(in crate::service) confirm_delivery: bool,
    pub(in crate::service) record_touch: bool,
}
impl<'a> PluginParameterGestureInput<'a> {
    /// Recorded touches require a playing reading lane and return admission
    /// before input, then exclusive restoration instead of an opaque edit.
    pub fn with_touch_recording(mut self) -> Self {
        self.confirm_delivery = true;
        self.record_touch = true;
        self
    }
    pub fn records_touch(&self) -> bool {
        self.record_touch
    }

    /// Request actual final-output point receipts. This copied request grants
    /// no source/SDK authority; the adapter must admit its exact loaded worker.
    pub fn with_delivery_confirmation(mut self) -> Self {
        self.confirm_delivery = true;
        self
    }
    pub fn requires_delivery_confirmation(&self) -> bool {
        self.confirm_delivery
    }

    pub fn context(&self) -> hex_engine::AudioSourceContext {
        self.context
    }
    pub fn operation(&self) -> crate::device_gesture::PluginGesturePreparation {
        self.operation
    }
    /// Exact class of the reading Arrangement lane, for the ordinary processor.
    pub fn reading_class(&self) -> Option<[u8; 16]> {
        self.reading_class
    }
    /// A retained lane on this exact processor requires an isolated manual base,
    /// including when the edited parameter has no lane of its own.
    pub fn isolated_class(&self) -> Option<[u8; 16]> {
        self.isolated_class
    }
    /// Canonical slot role only; the host validates its actual SDK profile.
    pub fn is_instrument(&self) -> bool {
        self.instrument
    }
    pub fn canonical_state(&self) -> &'a NativeDeviceState {
        self.canonical_state
    }
}
/// Canonical target selected for one original editor take. Desktop must bind
/// these copied facts to the exact playing worker and its frozen base.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PluginEditorRecordingInput {
    pub key: crate::device_gesture::GestureKey,
    pub context: hex_engine::AudioSourceContext,
    pub target: super::PluginEditorRecordingTarget,
}

/// Control-side observation copied only after matching the complete private
/// final-output receipt. Persist `application.origin`, not the later delivery
/// processing frame. A caller requesting these records owns their retention.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PluginParameterDelivery {
    pub key: crate::device_gesture::GestureKey,
    pub context: hex_engine::AudioSourceContext,
    pub target: super::automation_draft::Vst3CaptureTarget,
    pub source: super::DeviceAutomationSource,
    pub sequence: u64,
    pub application: super::automation_draft::Vst3ParameterApplication,
    pub delivery_performance_frame: u64,
}
/// A confirmed point or a conservative interruption with no invented clock.
#[derive(Clone, Debug, PartialEq)]
pub enum PluginParameterObservation {
    Grouped(super::Vst3EditorGroupObservation),
    Ready {
        /// Verified base for fitting a continuous lane. Unknown and discrete
        /// parameters retain exact touches, including during draft recovery.
        continuous_base: Option<crate::device_gesture::PluginParameterValue>,
        key: crate::device_gesture::GestureKey,
        context: hex_engine::AudioSourceContext,
        target: super::automation_draft::Vst3CaptureTarget,
        source: super::DeviceAutomationSource,
    },
    Delivered(PluginParameterDelivery),
    Restored(PluginParameterDelivery),
    /// No point was admitted; no audio clock is invented for this no-op.
    Unchanged {
        key: crate::device_gesture::GestureKey,
    },
    Interrupted {
        key: crate::device_gesture::GestureKey,
        context: hex_engine::AudioSourceContext,
        target: super::automation_draft::Vst3CaptureTarget,
        source: super::DeviceAutomationSource,
        sequence: u64,
    },
}
pub enum PluginParameterGestureResult {
    /// Validated Begin or completed Preview/Restore, not physical delivery or
    /// an assertion that a plugin returned the exact requested normalized value.
    /// SDK readback remains separate from the client's lossless intent.
    Applied,
    /// Actual host capture. The host retains its private matching receipt and
    /// staged compiler permission until finish_plugin_parameter_commit.
    Captured(Box<PluginParameterCapture>),
    /// A manual base prepared from the exact canonical plug-in state in
    /// isolation from the live authored processor. This does not authorize
    /// changing another parameter's read selection or using live DSP state
    /// as the Undo preimage.
    OverrideCaptured(Box<PluginParameterOverride>),
}
pub struct PluginParameterOverride {
    pub source: hex_engine::AudioSourceContext,
    pub class: [u8; 16],
    pub parameter: u32,
    pub base: NativeDeviceState,
}
pub struct PluginParameterCapture {
    pub before: NativeDeviceState,
    pub after: NativeDeviceState,
}
#[derive(Debug)]
pub enum PluginParameterGestureError {
    Refused(String),
    SourceLost(String),
}
