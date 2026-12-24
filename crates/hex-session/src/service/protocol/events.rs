//! Worker response events, preview snapshots, and export completion payloads.
use super::*;

/// Control-side batch failure metadata; no decoded media crosses this boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioBatchMemberFailure {
    pub member: usize,
    pub path: PathBuf,
    pub explanation: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MidiTakeCompletion {
    pub request_id: u64,
    pub accepted: bool,
}

/// Identifies one requested save against the exact canonical document revision.
/// The caller supplies a unique nonzero request ID for its in-flight saves.
/// The worker returns this identity for both successful and refused saves.
/// Finishing that request's admitted recorded gesture may advance the revision
/// before saving; a private exact transition receipt preserves the original identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SaveCorrelation {
    pub request_id: u64,
    pub project_generation: u64,
    pub revision: u64,
}

/// Bounded read-only snapshot of committed Undo and Redo stack descriptions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HistorySummary {
    /// Oldest to newest undo entries (the last entry is the next Undo target).
    pub undo: Vec<String>,
    /// Next Redo target first, farthest Redo entry last.
    pub redo: Vec<String>,
}

impl HistorySummary {
    pub fn next_undo(&self) -> Option<&str> {
        self.undo.last().map(String::as_str)
    }

    pub fn next_redo(&self) -> Option<&str> {
        self.redo.first().map(String::as_str)
    }
}

/// A worker response. `playback` is present only when a new graph was compiled.
pub struct Event {
    pub state: Arc<ViewState>,
    pub playback: Option<Playback>,
    /// Brief action description only after the history transition commits.
    /// Pending installs, empty stacks and refusals do not produce feedback.
    pub history_feedback: Option<String>,
    /// Current Undo/Redo stack descriptions emitted alongside canonical events.
    pub history_summary: Option<Arc<HistorySummary>>,
    pub status: Option<String>,
    pub error: Option<String>,
    /// This range copy or audio clip view resize was refused before canonical commit because
    /// native source custody was unavailable. Ordered request completion and
    /// source context correlate the receipt; it does not establish the cause.
    pub resident_edit_source_unavailable: Option<hex_engine::AudioSourceContext>,
    /// Persistent automatic-recovery failure; successful edits need not clear it.
    pub recovery_failure: Option<Arc<RecoveryFailure>>,
    /// Original failing batch member, kept separate from app-owned explanation.
    pub audio_batch_failure: Option<AudioBatchMemberFailure>,
    /// A single-file import refused because its WAV data is truncated; a
    /// consumer may offer `Request::RecoverTruncatedImport`.
    pub import_truncation: Option<ImportTruncation>,
    /// A submitted request has reached its terminal event. For edits this
    /// acknowledges the canonical change. The journal checkpoint can finish
    /// later and publish a separate recovery notice with this flag clear.
    pub request_complete: bool,
    /// Metadata-only completion of one first-load action, on success or refusal.
    pub sampler_load_complete: Option<SamplerLoadCompletion>,
    pub sampler_edit_complete: Option<u64>,
    /// At most two exact terminals: a refused new request and an invalidated pending one.
    pub plugin_effect_complete: Vec<PluginEffectCompletion>,
    /// Built-in insertion intent and its canonical terminal, even when
    /// validation refused it before an audio receipt could exist.
    pub device_insert_proposal_complete: Option<PluginEffectCompletion>,
    /// The staged graph edit is waiting for a one-shot decision from the editor.
    pub device_insert_confirmation: Option<DeviceInsertConfirmation>,
    /// Terminal for the exact audio-confirmed graph edit.
    pub device_insert_complete: Option<DeviceInsertCompletion>,
    /// This response consumed a read-only parameter or failed-take query.
    /// Its request completion never acknowledges an editor mutation. Canonical
    /// state and unrelated completions still follow the normal ordered contract.
    pub plugin_parameter_observation: bool,
    pub plugin_parameters: Option<PluginParameterResult>,
    pub plugin_parameter_conversion: Option<PluginParameterConversionResult>,
    pub computer_keyboard_complete: Option<u64>,
    /// Exact terminal for a retained MIDI take commit, including refusal.
    pub midi_take_complete: Option<MidiTakeCompletion>,
    /// A bounded delivered-device take request completed or needs the caller to retry.
    pub device_automation_take_complete: Option<DeviceAutomationTakeCompletion>,
    pub tuning_audition_complete: Option<Arc<hex_engine::tuning_audition::TuningAuditionInput>>,
    /// When paired with a keyboard receipt, the same accepted publication
    /// bound this controller lease. Only that keyboard request may claim it.
    pub live_expression_complete: Option<Arc<hex_engine::live_expression::LiveExpressionInput>>,
    /// The target instrument is valid and enabled, but its current compiled runtime
    /// accepts live notes only (e.g., an empty Sampler, Sine, or analytic mode).
    /// No expression lease was bound (`input` is cancelled) and no error occurred.
    pub live_expression_note_only: Option<Arc<hex_engine::live_expression::LiveExpressionInput>>,
    /// Correlates the final bounce result with its shared cancellation control.
    pub bounce_complete: Option<hex_export::ExportControl>,
    /// Correlates one final batch result; contains metadata only, never PCM.
    pub audio_batch_complete: Option<Arc<AudioBatchControl>>,
    /// True for each processed Save As or Save Current request, including refusal.
    pub save_complete: bool,
    /// Exact identity of a correlated save terminal, including refusal.
    pub save_correlation: Option<SaveCorrelation>,
    /// Replacing the current file changes its reader compatibility. Opening never writes.
    pub document_format_upgrade_required: bool,
    /// This save was refused pending reader-compatibility consent. The UI may
    /// present its existing Save As/cancel/overwrite flow for this document.
    pub save_confirmation_required: bool,
    pub open_complete: bool,
    pub project_replaced: bool,
    /// Completion of explicit Stop recovery, including refusal. A returned graph
    /// must install with fresh histories; this never replaces the project.
    pub stopped_playback_restore_complete: bool,
    /// True when the worker cancelled a pending stopped-playback restore
    /// without submitting a resident restore graph (for example because the
    /// project context changed). UI consumers must retire any pending stopped
    /// restore gate because no `stopped_restore` audio publication will follow.
    pub stopped_playback_restore_cancelled: bool,
    pub created: Option<Created>,
    pub duplicate_complete: bool,
    /// Generation echoed for each processed restore request, including errors.
    pub restore_complete: Option<u64>,
    /// The preview graph's exact read-only source view, kept separate from
    /// canonical project state and its revision/history.
    pub device_preview: Option<DevicePreview>,
    /// Acknowledgment for a direct gesture request or an automatic rebase.
    pub gesture_ack: Option<GestureAck>,
    /// True when this event consumed a queued gesture protocol request.
    pub gesture_protocol_ack: bool,
    /// True only when this event completes a directly submitted gesture request.
    pub gesture_request: bool,
    pub active_device_gesture: Option<GestureSnapshot>,
    pub tuning_preview: Option<TuningPreview>,
    pub tuning_gesture_ack: Option<TuningGestureAck>,
    /// True only when the worker consumed a directly submitted tuning gesture.
    pub tuning_gesture_request: bool,
    pub active_tuning_gesture: Option<TuningGestureSnapshot>,
    pub tuning_library: Option<TuningLibraryResult>,
    /// Current availability of a saved default project template, emitted on
    /// startup and after `SaveDefaultTemplate` / `ResetDefaultTemplate`.
    pub default_template_exists: Option<bool>,
}

/// Best-effort display observation after a track mute or solo edit commits and before its
/// ordinary terminal. The bounded mailbox coalesces contiguous revisions and
/// may drop incompatible observations; only the ordered Event acknowledges the request.
/// Consumers must match the generation and place their installed or retained
/// revision within the contiguous span before painting, then retire the view
/// on its terminal or project replacement. It
/// never acknowledges recovery, transfers project custody or proves audio application.
pub struct TrackSwitchViewObservation {
    pub project_generation: u64,
    /// First predecessor in a contiguous run of coalesced observations.
    pub first_previous_revision: u64,
    pub previous_revision: u64,
    pub revision: u64,
    pub tracks: Vec<TrackSwitchState>,
}

/// Authored switches. Effective audibility remains owned by the audio mixer.
#[derive(Clone, Copy)]
pub struct TrackSwitchState {
    pub track: hex_project::TrackId,
    pub muted: bool,
    pub soloed: bool,
    pub solo_locked: bool,
}

#[derive(Clone, Copy)]
pub enum ArrangementEditViewKind {
    Duplicate(Created),
    Paste,
    TimeRangeCopy,
    /// A locator identity in the exact committed view.
    LocatorAdd(hex_project::LocatorId),
}

/// A committed Arrangement edit, available before checkpoint I/O. Delivery is
/// bounded and best effort. Only the ordinary terminal acknowledges completion
/// and recovery or installs canonical authoring state. Consumers may act on a
/// matched view while retaining terminal custody. A missed observation does not
/// keep an old project's media alive.
pub struct ArrangementEditViewObservation {
    pub project_generation: u64,
    /// First predecessor in a contiguous run of coalesced paste revisions.
    pub first_previous_revision: u64,
    pub previous_revision: u64,
    pub kind: ArrangementEditViewKind,
    pub state: std::sync::Weak<ViewState>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DevicePreviewIdentity {
    pub project_generation: u64,
    pub key: crate::device_gesture::GestureKey,
    pub sequence: u64,
    pub canonical_revision: u64,
}

pub struct DevicePreview {
    pub identity: DevicePreviewIdentity,
    pub state: Arc<ViewState>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TuningPreviewIdentity {
    pub project_generation: u64,
    pub key: crate::tuning_gesture::TuningGestureKey,
    pub sequence: u64,
    pub canonical_revision: u64,
}

pub struct TuningPreview {
    pub identity: TuningPreviewIdentity,
    pub state: Arc<ViewState>,
}

/// Export completion is separate from canonical view events, so an older render
/// can never reinstall stale project, transport, or dirty state.
pub struct ExportEvent {
    pub revision: u64,
    pub path: PathBuf,
    /// A failure retains publisher paths and any completed publication report.
    /// Delivery remains bounded and is not durable across a full/disconnected
    /// channel or application exit.
    pub result: Result<ExportReport, ExportFailure>,
}

#[cfg(test)]
mod history_summary_tests {
    use super::*;

    #[test]
    fn history_summary_accessors_return_adjacent_undo_and_redo_labels() {
        let empty = HistorySummary::default();
        assert_eq!(empty.next_undo(), None);
        assert_eq!(empty.next_redo(), None);

        let summary = HistorySummary {
            undo: vec!["add track".into(), "set tempo".into()],
            redo: vec!["split clip".into(), "delete clip".into()],
        };
        assert_eq!(summary.next_undo(), Some("set tempo"));
        assert_eq!(summary.next_redo(), Some("split clip"));
    }
}
