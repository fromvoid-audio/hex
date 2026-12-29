//! Public capture targets, take scopes, actions, progress, and completion types for device automation recording.
use super::super::automation_draft::{
    DraftProvenance, GroupDraftEvent, RecoveryCopyReceipt, Vst3CaptureTarget,
    Vst3GroupCaptureTarget, Vst3ParameterApplication,
};
use super::{NativeRecoveryContinuation, SealedAutomationRecoveryFile};
use hex_engine::{AudioSourceContext, NativeParameterApplication, NativeParameterInputTarget};
use hex_storage::automation_draft::{CaptureClock, DraftAbortReason, DraftClock};
use std::{path::PathBuf, sync::Arc};

/// Each captured target owns its draft and writer through adoption.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceCaptureTarget {
    Native(NativeParameterInputTarget),
    Vst3(Vst3CaptureTarget),
    Vst3Group(Vst3GroupCaptureTarget),
}

impl DeviceCaptureTarget {
    /// Durable target identity; this does not grant live worker admission.
    pub fn draft_target(self) -> super::super::automation_draft::DraftTarget {
        use super::super::automation_draft::DraftTarget;
        match self {
            Self::Native(target) => DraftTarget::Device {
                device: target.device(),
                target: target.target(),
            },
            Self::Vst3(target) => DraftTarget::Device {
                device: target.device,
                target: hex_project::DeviceAutomationTarget::Vst3 {
                    parameter: target.parameter,
                },
            },
            Self::Vst3Group(target) => DraftTarget::Vst3Group(target.draft),
        }
    }

    pub fn native(self) -> Option<NativeParameterInputTarget> {
        match self {
            Self::Native(target) => Some(target),
            Self::Vst3(_) | Self::Vst3Group(_) => None,
        }
    }
}

impl From<NativeParameterInputTarget> for DeviceCaptureTarget {
    fn from(target: NativeParameterInputTarget) -> Self {
        Self::Native(target)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceAutomationTakeScope {
    pub target: DeviceCaptureTarget,
    pub stamp: DraftProvenance,
}

impl DeviceAutomationTakeScope {
    pub(in super::super) fn context(self) -> AudioSourceContext {
        AudioSourceContext {
            project_generation: self.stamp.project_generation,
            editor_revision: self.stamp.editor_revision,
        }
    }
}

/// Publication needs the native preparation identity or foreign confirmation,
/// not the historical live worker binding embedded in a capture receipt.
#[derive(Clone, Copy)]
pub(in super::super) enum TakePublication {
    Native(NativeParameterInputTarget),
    Vst3,
}

impl TakePublication {
    pub(in super::super) fn native(self) -> Option<NativeParameterInputTarget> {
        match self {
            Self::Native(target) => Some(target),
            Self::Vst3 => None,
        }
    }
}

impl From<DeviceCaptureTarget> for TakePublication {
    fn from(target: DeviceCaptureTarget) -> Self {
        match target {
            DeviceCaptureTarget::Native(target) => Self::Native(target),
            DeviceCaptureTarget::Vst3(_) | DeviceCaptureTarget::Vst3Group(_) => Self::Vst3,
        }
    }
}

/// Copied observation of the applied and playing resident output. The
/// callback still checks the actual source and epoch when admitting Begin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceAutomationSource {
    pub target: DeviceCaptureTarget,
    pub sample_rate: u32,
    pub output_identity: u64,
    pub audio_revision: u64,
    pub transport_epoch: u64,
    pub section_loop: Option<hex_project::LoopRegion>,
}

impl DeviceAutomationSource {
    pub(super) fn matches(self, scope: DeviceAutomationTakeScope) -> bool {
        self.target == scope.target
            && self.sample_rate == scope.stamp.sample_rate
            && self.output_identity == scope.stamp.output_identity
            && self.audio_revision == scope.stamp.audio_revision
            && self.transport_epoch == scope.stamp.transport_epoch
    }

    // A single control can follow a later saved Loop switch. The writer
    // needs the bounds only for passes actually reported by the renderer.
    pub(super) fn draft_clock(
        self,
        project: &hex_project::Project,
    ) -> Result<CaptureClock, &'static str> {
        let mut clock = self.capture_clock(project);
        if !matches!(self.target, DeviceCaptureTarget::Vst3Group(_))
            && clock.loop_region.is_none()
            && let Some(region) = project.loop_region()
        {
            clock.loop_region = Some(
                hex_project::LoopRegion::new(region.start(), region.end(), true)
                    .map_err(|e| e.0)?,
            );
        }
        Ok(clock)
    }

    pub(super) fn matches_draft_clock(
        self,
        project: &hex_project::Project,
        saved: Option<CaptureClock>,
    ) -> bool {
        // Older drafts omit a disabled range. Accept the exact clock of
        // either writer, including any section override and sample rate.
        saved.is_some_and(|clock| {
            clock == self.capture_clock(project)
                || self
                    .draft_clock(project)
                    .is_ok_and(|expected| expected == clock)
        })
    }

    pub(super) fn capture_clock(self, project: &hex_project::Project) -> CaptureClock {
        CaptureClock {
            sample_rate: self.sample_rate,
            loop_region: self
                .section_loop
                .or_else(|| project.loop_region().filter(|region| region.enabled())),
        }
    }
}

#[derive(Debug)]
pub enum DeviceAutomationTakeAction {
    Begin,
    /// Join distinct native lanes on the same live transport. Seal each
    /// with PollDeferred before publishing a revision for any sibling.
    BeginLatch,
    /// Host controls keep a separate SDK hold per lane until pass release.
    BeginPluginLatch(crate::device_gesture::PluginParameterOrigin),
    ChangePluginLatch(crate::device_gesture::PluginParameterValue),
    ReleasePluginLatch,
    /// Per-take deterministic writer refusal, available only in explicit fixtures.
    #[cfg(feature = "recording-fault-test-support")]
    InjectWriterFailure,
    Append(Arc<[(u64, NativeParameterApplication)]>),
    Finish(NativeParameterApplication),
    AppendVst3(Arc<[(u64, Vst3ParameterApplication)]>),
    FinishVst3(Vst3ParameterApplication),
    /// Group rows carry actual Main clocks in delivery order, with one SDK
    /// gesture per member and an independent file ordinal.
    AppendVst3Group(Arc<[GroupDraftEvent]>),
    FinishVst3Group(DraftClock),
    /// Original SDK/final-output observation. Retain it until Appended or
    /// Sealing; Backpressured does not consume its sequence or original clock.
    PluginObservation(Box<super::super::PluginParameterObservation>),
    Abort(DraftAbortReason),
    Interrupt,
    /// Poll without waiting for disk. A sealed matching take commits during
    /// this request through the ordinary Session edit transaction.
    Poll,
    /// Poll without waiting for disk, queuing a validated commit for later
    /// adoption while concurrent audio or MIDI recording owns the audio source.
    PollDeferred,
    /// Commit the next queued deferred take once concurrent recording finishes.
    CommitDeferred,
    /// Start a non-adoptable checkpoint of the retained failed writer custody.
    CopyFailed {
        destination: PathBuf,
        max_events: u64,
    },
    /// Copy failed VST3 custody together with the quiesced SDK observations.
    /// Session obtains observations from their owner rather than the caller.
    CopyFailedPlugin {
        destination: PathBuf,
        max_events: u64,
    },
    /// Poll the one failed-writer copy without waiting for disk.
    PollFailedCopy,
    /// Retrieve the last successful VST3 copy's identity without releasing custody.
    InspectFailedPluginCopy,
    /// Adopt a verified failed VST3 copy on its unchanged live source.
    AdoptFailedPluginCopy {
        max_events: u64,
    },
    /// Explicitly keep the verified copy instead of adopting its trajectory.
    /// Release original memory custody only after revalidation; keep both files.
    KeepFailedPluginCopy {
        path: PathBuf,
        receipt: RecoveryCopyReceipt,
        max_events: u64,
    },
    /// Quiesce an exact native writer after its caller has retired the input.
    /// Repeat while Pending; this never adopts the outcome or drops custody.
    PrepareNativeRecovery,
    /// Copy the retained writer and the caller's bounded, quiescent continuation.
    CopyNativeRecovery {
        destination: PathBuf,
        max_events: u64,
        continuation: NativeRecoveryContinuation,
    },
    /// Resolve only the exact verified copy selected by the caller. Both files
    /// remain durable; no canonical edit is made.
    KeepNativeRecoveryCopy {
        path: PathBuf,
        receipt: RecoveryCopyReceipt,
        max_events: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceAutomationTakeProgress {
    Started,
    Appended,
    Backpressured,
    Sealing,
    Pending,
    /// The take sealed cleanly and its validated edit is queued until
    /// concurrent recording ends.
    Deferred,
    /// The original editor scope ended without a confirmed point or edit.
    Unchanged,
    Committed,
    /// The edit committed but a custody recheck refused release.
    CommittedWithRetainedCustody(PathBuf),
    /// No failed VST3 writer or SDK custody is currently retained.
    FailedPluginUnavailable,
    /// Original custody has not yet become quiescent.
    FailedPluginPending,
    /// Exact retained identity; querying it never changes custody.
    FailedPluginCustody {
        scope: Box<DeviceAutomationTakeScope>,
        path: PathBuf,
    },
    /// Fully validated identity of a selected finished durable file.
    SealedFile(Box<SealedAutomationRecoveryFile>),
    /// An ordered observation found no automation or retiring editor custody.
    CloseSafe,
    /// Device automation custody is active, retained or being copied.
    CloseBlocked,
    /// The Session is still needed to dispose of a retiring editor source.
    CloseRetiringEditor(super::super::RetiringEditorCloseBlocker),
    ClosePluginEditor(super::super::PluginEditorCloseAdmission),
    Retained(PathBuf),
    /// Poll found a failed native writer that still owns original observations.
    /// Retain the caller's exact take scope for explicit recovery.
    NativeWriterRetained {
        path: PathBuf,
        reason: String,
    },
    VerifiedCopy {
        path: PathBuf,
        receipt: RecoveryCopyReceipt,
    },
    /// Original memory custody was resolved by keeping the verified durable copy.
    CopyKept(PathBuf),
    Refused,
}

pub struct DeviceAutomationTakeCompletion {
    pub request_id: u64,
    pub progress: DeviceAutomationTakeProgress,
}
