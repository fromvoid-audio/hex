//! Stream control/callback pairing and shutdown error types.
use super::*;

/// Typed ownership-preserving error returned when control/pages from different
/// runtimes are paired during shutdown.
pub struct StreamPairMismatch {
    pub(super) control: StreamControl,
    pub(super) pages: StreamCallbackPages,
}

/// A matching pair cannot shut down while any catalog lease remains. Both
/// halves are retained so the caller can retry after releasing graph leases.
pub struct StreamBusy {
    pub(super) control: StreamControl,
    pub(super) pages: StreamCallbackPages,
    pub(super) external_references: usize,
}

impl StreamBusy {
    pub fn external_references(&self) -> usize {
        self.external_references
    }

    pub fn into_parts(self) -> (StreamControl, StreamCallbackPages) {
        (self.control, self.pages)
    }
}

impl StreamPairMismatch {
    pub fn into_parts(self) -> (StreamControl, StreamCallbackPages) {
        (self.control, self.pages)
    }
}

/// Shutdown can fail either before touching a mismatched pair, or after
/// matching shutdown encounters a worker/accounting failure.
pub enum ShutdownError {
    PairMismatch(Box<StreamPairMismatch>),
    Busy(Box<StreamBusy>),
    Runtime(StreamRuntimeError),
}

impl ShutdownError {
    /// Recover both halves for a mismatch or active catalog leases. Runtime
    /// teardown errors occur after shutdown has begun and cannot return parts.
    pub fn into_parts(self) -> Result<(StreamControl, StreamCallbackPages), Self> {
        match self {
            Self::PairMismatch(mismatch) => Ok((*mismatch).into_parts()),
            Self::Busy(busy) => Ok((*busy).into_parts()),
            other => Err(other),
        }
    }
}

impl fmt::Debug for ShutdownError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PairMismatch(_) => formatter.write_str("ShutdownError::PairMismatch"),
            Self::Busy(busy) => formatter
                .debug_tuple("ShutdownError::Busy")
                .field(&busy.external_references)
                .finish(),
            Self::Runtime(error) => formatter
                .debug_tuple("ShutdownError::Runtime")
                .field(error)
                .finish(),
        }
    }
}

impl fmt::Display for ShutdownError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PairMismatch(_) => formatter.write_str("stream control and pages do not match"),
            Self::Busy(busy) => write!(
                formatter,
                "stream catalog still has {} external lease(s)",
                busy.external_references
            ),
            Self::Runtime(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for ShutdownError {}
