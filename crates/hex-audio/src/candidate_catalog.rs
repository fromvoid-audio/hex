//! Paired stream control and callback page endpoints moved through candidate custody.
use hex_stream::{StreamCallbackPages, StreamControl};

pub type CandidateDomain = (StreamControl, StreamCallbackPages);
