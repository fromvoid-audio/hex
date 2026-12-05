//! Request submission errors, busy reasons, service startup errors, and protocol unit tests.
use super::*;

/// A rejected request is returned intact so the caller can retry or report it.
#[derive(Debug)]
pub enum SubmitError {
    /// The bounded request queue is full; the same request may be retried.
    Full(Box<Request>),
    /// The session worker has stopped; no request will be processed.
    Closed(Box<Request>),
    /// The service refused this request before queueing it, for the stated
    /// reason. No terminal event will arrive for it.
    Busy(Box<Request>, BusyReason),
}

impl SubmitError {
    pub fn full(request: Request) -> Self {
        Self::Full(Box::new(request))
    }

    pub fn closed(request: Request) -> Self {
        Self::Closed(Box::new(request))
    }

    pub fn busy(request: Request, reason: BusyReason) -> Self {
        Self::Busy(Box::new(request), reason)
    }
}

/// Why [`Service`] refused a request with [`SubmitError::Busy`]. Each reason
/// names one admission rule, so callers can report the actual refusal instead
/// of assuming the most common one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BusyReason {
    /// The single export job reservation is already held.
    ExportPending,
    /// A bounce clip target was empty or exceeded the project clip limit.
    InvalidBounceTarget,
    /// A dedicated Arrangement seek worker owns seeking for this service, so
    /// resident scalar seek intents are not accepted.
    SeekWorkerActive,
    /// The bounded number of in-flight resident seek intents is reached.
    SeekQueueFull,
    /// The document-replacement intent counter cannot advance further.
    DocumentIntentExhausted,
    /// A correlated save carried a non-save request or a zero request id.
    InvalidSaveCorrelation,
}

#[derive(Debug)]
pub enum ServiceError {
    Session(SessionError),
    Worker(io::Error),
}

impl fmt::Display for ServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Session(error) => write!(f, "could not create project session: {error}"),
            Self::Worker(error) => write!(f, "could not start project worker: {error}"),
        }
    }
}

impl std::error::Error for ServiceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Session(error) => Some(error),
            Self::Worker(error) => Some(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_open_classifier_distinguishes_open_from_non_open_requests() {
        assert!(!Request::ContinueRecovery.is_project_open());
        assert!(Request::Open(PathBuf::from("demo.hex")).is_project_open());
        assert_eq!(format!("{:?}", BusyReason::SeekQueueFull), "SeekQueueFull");
    }

    #[test]
    fn sampler_load_target_returns_canonical_track() {
        let mut session = Session::new(48_000, 4, 0).expect("session");
        let (hex_project::Created::Track(track), _) = session
            .command_prepared_revision(
                Command::from(hex_project::TrackCommand::AddTrack {
                    name: "synth".into(),
                }),
                None,
            )
            .expect("track")
        else {
            panic!("expected track");
        };
        let target = SamplerLoadTarget::Track {
            track,
            slot: SamplerLoadSlot::New(hex_project::InstrumentLoadPlacement::Append),
        };
        assert_eq!(target.track(), Some(track));
        let new_track = SamplerLoadTarget::NewTrack { before_track: None };
        assert_eq!(new_track.track(), None);
    }

    #[test]
    fn request_size_stays_compact_without_inline_gesture_bloat() {
        assert!(
            std::mem::size_of::<Request>() <= 512,
            "Request grew to {} bytes (expected <= 512 bytes)",
            std::mem::size_of::<Request>()
        );
        assert!(
            std::mem::size_of::<Request>() < std::mem::size_of::<GestureRequest>(),
            "Request ({} bytes) must remain smaller than inline GestureRequest ({} bytes)",
            std::mem::size_of::<Request>(),
            std::mem::size_of::<GestureRequest>()
        );
    }
}
