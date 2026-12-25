//! Typed error variants and callback-safe diagnostic messages for session playback.
use super::capture;
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionPlaybackError {
    Capture(capture::OutputCaptureError),
    RevisionTrackMismatch,
    RevisionSampleRateMismatch,
    Allocation,
    UnknownTrack,
    UnknownScene,
    UnknownClip,
    ClipTrackMismatch,
    InvalidCommand,
    ArithmeticOverflow,
    TempoConversion,
    SessionTempoUnavailable(crate::PreparedTempoError),
    ReleaseBankFull,
    DeviceRuntime,
    /// An incompatible latency history cannot be transferred while transport
    /// retains its current position and processing state.
    LatencyLayoutChanged,
    /// An insertion cannot inherit the running clock and audio continuously.
    DeviceInsertNeedsConfirmation,
    /// Active source history cannot be adopted by the replacement provider.
    SourceHistoryUnavailable,
    /// The active detached receiver still owns effect history that must not
    /// be replaced by a live reset/chase. The prior graph keeps rendering.
    DetachedReceiverHistoryUnavailable,
    /// The exact foreign endpoint is still needed by an outgoing tail. A
    /// publication owner may retry pure handoff planning after real rendering
    /// advances that tail; it must not duplicate, reset or substitute the source.
    ForeignTailSourceBusy,
    /// The predecessor currently renders no device chains, so retrying the
    /// streamed handoff cannot advance the outgoing foreign effect tail.
    ForeignTailSourcePaused,
    /// The retained group path is still processing an outgoing tail. The
    /// publication owner can retry once the predecessor drains or stops.
    GroupTailRoutingBusy,
    /// A device runtime's fixed live-transition capacity (outgoing routing or
    /// audition branches) is full (Pulse #4178). The pure preflight refused
    /// before any ownership change; the publication owner retries after
    /// rendering advances the committed transitions. Never answered by a
    /// reset, detached tail or fresh runtime, which would drop or duplicate
    /// an audible branch. An idle predecessor that renders no device chains
    /// (paused, no monitoring) is never left busy: the planner settles its
    /// silent transitions instead (Pulse #4558).
    DeviceTransitionBusy,
    MutableInstrumentRuntime,
    /// Existing authored and live voices leave insufficient room for the launch.
    SharedSourceVoiceCapacity,
    /// A retained hosted Arrangement note lost its authored occurrence or deadline.
    /// The predecessor still owns delivery of its original NoteOff.
    HeldArrangementGateChanged,
    MutableInstrumentDiagnostic(&'static str),
    MutableInstrumentEvents,
    MutableInstrumentLoopDensity,
    MutableInstrumentActive,
    MutableInstrumentLoopBoundsActive,
    MutableInstrumentRouteBoundary,
    MutableInstrumentChase,
    SharedAnalyticContext,
    MediaPagesUnavailable,
    CandidateAlreadyUsed,
    Midi(crate::MidiTemplateError),
    ProcessorMidiRouting(crate::processor_midi_routing::ProcessorMidiRoutingError),
    MultiOutputRouting(crate::multi_output_routing::MultiOutputError),
    Arrangement(&'static str),
}

impl SessionPlaybackError {
    /// Why a processor chain that ran on a wave executor came back with an error.
    pub(crate) fn from_wave_task(error: hex_lattice_contract::DeviceContractError) -> Self {
        Self::Arrangement(match error {
            hex_lattice_contract::DeviceContractError::ProcessingStalled => {
                "audio processing stalled · restart audio"
            }
            _ => "native effect processing failed",
        })
    }

    /// Static render cause: safe to propagate without formatting or allocating
    /// in the audio callback. Detailed numeric timing formatting stays on control.
    pub(crate) fn diagnostic_message(self) -> &'static str {
        match self {
            Self::Capture(error) => error.message(),
            Self::RevisionTrackMismatch => "prepared arrangement and session tracks differ",
            Self::RevisionSampleRateMismatch => "session playback revision sample rates differ",
            Self::Allocation => "could not reserve session playback runtime storage",
            Self::UnknownTrack => "session playback track no longer exists",
            Self::UnknownScene => "session playback scene no longer exists",
            Self::UnknownClip => "session playback clip no longer exists",
            Self::ClipTrackMismatch => "session playback clip belongs to another track",
            Self::InvalidCommand => "session playback command is invalid for this operation",
            Self::ArithmeticOverflow => "session playback frame or beat overflow",
            Self::TempoConversion => "session playback timing conversion failed",
            Self::ReleaseBankFull => "session playback outgoing release bank is full",
            Self::DeviceRuntime => "session playback native device runtime is unavailable",
            Self::LatencyLayoutChanged => {
                "latency layout could not change live · previous audio continues"
            }
            Self::DeviceInsertNeedsConfirmation => {
                "device insertion needs confirmation before interrupting playback"
            }
            Self::SourceHistoryUnavailable | Self::DetachedReceiverHistoryUnavailable => {
                "source history cannot transfer live · previous audio continues"
            }
            Self::ForeignTailSourceBusy => {
                "native effect endpoint is still owned by an outgoing tail"
            }
            Self::ForeignTailSourcePaused => {
                "native effect tail is paused · resume playback, then retry"
            }
            Self::GroupTailRoutingBusy => {
                "group routing change is waiting for an outgoing tail · stop or wait for it to finish"
            }
            Self::DeviceTransitionBusy => {
                "device change is waiting for an audible transition to finish"
            }
            Self::MutableInstrumentRuntime => {
                "session playback mutable instrument runtime is unavailable"
            }
            Self::SharedSourceVoiceCapacity => {
                "shared source voice capacity is full · release notes or wait for tails, then retry"
            }
            Self::HeldArrangementGateChanged => {
                crate::PlaybackHandoffRejection::HeldArrangementGateChanged.message()
            }
            Self::MutableInstrumentDiagnostic(message) => message,
            Self::MutableInstrumentEvents => {
                "session playback mutable instrument event query is invalid"
            }
            Self::MutableInstrumentLoopDensity => {
                "mutable instrument transport loop exceeds bounded event or voice density"
            }
            Self::MutableInstrumentActive => {
                "mutable instrument must become quiescent before this route change"
            }
            Self::MutableInstrumentLoopBoundsActive => {
                "transport loop bounds cannot change while a mutable Arrangement gate is active"
            }
            Self::MutableInstrumentRouteBoundary => {
                "quantized route changes are not admitted for mutable instruments"
            }
            Self::MutableInstrumentChase => {
                "mutable instrument seek or revision requires unsupported note history"
            }
            Self::SharedAnalyticContext => {
                "shared analytic instrument context lease is unavailable"
            }
            Self::MediaPagesUnavailable => {
                "streamed session playback requires a media page provider"
            }
            Self::CandidateAlreadyUsed => "session playback candidate has already been used",
            Self::Midi(error) => error.diagnostic_message(),
            Self::ProcessorMidiRouting(error) => error.message(),
            Self::MultiOutputRouting(error) => error.message(),
            Self::Arrangement(message) => message,
            Self::SessionTempoUnavailable(error) => match error {
                crate::PreparedTempoError::BeatToFrame(message)
                | crate::PreparedTempoError::FrameToBeat(message)
                | crate::PreparedTempoError::BeatLowerBound(message)
                | crate::PreparedTempoError::InvalidLoop(message) => message,
                crate::PreparedTempoError::SampleRateMismatch { .. } => {
                    "session tempo sample rates differ"
                }
                crate::PreparedTempoError::PointCountOutOfRange { .. } => {
                    "session tempo point count is out of range"
                }
            },
        }
    }
}

impl fmt::Display for SessionPlaybackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SessionTempoUnavailable(error) => {
                write!(f, "session tempo is unavailable: {error}")
            }
            _ => f.write_str(self.diagnostic_message()),
        }
    }
}

impl std::error::Error for SessionPlaybackError {}

#[cfg(test)]
mod render_diagnostic_tests {
    use super::*;
    #[test]
    fn callback_messages_retain_nested_causes_instead_of_a_generic_render_failure() {
        assert_eq!(
            SessionPlaybackError::Midi(crate::MidiTemplateError::TooManyEdges).diagnostic_message(),
            "ongoing midi query exceeds 256 edges"
        );
        assert_eq!(
            SessionPlaybackError::Arrangement("missing source page").diagnostic_message(),
            "missing source page"
        );
        assert_eq!(
            SessionPlaybackError::SessionTempoUnavailable(crate::PreparedTempoError::BeatToFrame(
                "beat overflow"
            ))
            .diagnostic_message(),
            "beat overflow"
        );
        use crate::mutable_instrument::MutableInstrumentRuntimeError;
        assert_eq!(
            MutableInstrumentRuntimeError::Runtime(
                hex_lattice::NativeInstrumentRuntimeError::InvalidEventBatch
            )
            .render_error()
            .diagnostic_message(),
            "native instrument event batch is invalid"
        );
        assert_eq!(
            MutableInstrumentRuntimeError::OrphanedGate
                .render_error()
                .diagnostic_message(),
            "mutable instrument note-off has no occurrence"
        );
        assert_eq!(
            MutableInstrumentRuntimeError::EventCapacity
                .render_error()
                .diagnostic_message(),
            "mutable instrument event query capacity exceeded"
        );
        // Render diagnostics do not change the admission/retry classification.
        assert_eq!(
            SessionPlaybackError::from(MutableInstrumentRuntimeError::OrphanedGate),
            SessionPlaybackError::MutableInstrumentEvents
        );
        assert_eq!(
            SessionPlaybackError::ReleaseBankFull.diagnostic_message(),
            "session playback outgoing release bank is full"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_lattice_contract::DeviceContractError;

    #[test]
    fn a_lost_worker_is_not_reported_as_a_failed_effect() {
        let message = |error| SessionPlaybackError::from_wave_task(error).diagnostic_message();
        assert_eq!(
            message(DeviceContractError::ProcessingStalled),
            "audio processing stalled · restart audio"
        );
        assert_eq!(
            message(DeviceContractError::ForeignProcessingFailed),
            "native effect processing failed"
        );
    }
}
