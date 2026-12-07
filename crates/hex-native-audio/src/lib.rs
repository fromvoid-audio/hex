//! # Purpose
//! Provide the native desktop audio host-adapter library boundary (`native_audio`,
//! `audio_policy`, `granular_sources`, `native_sources`, and `streamed_export`)
//! binding canonical `hex-session` work to `hex-audio`, `hex-stream`, and
//! `hex-export` without pulling in GPUI, update supervision, or crash reporting.
//!
//! # Dependencies
//! Uses `hex-session`, `hex-audio`, `hex-engine`, `hex-stream`, `hex-media`,
//! `hex-export`, `hex-diagnostics`, `hex-plugin-catalog`, `hex-preferences`,
//! and `hex-editor-backend`'s editor-audio trait/event contracts at their existing
//! boundaries. Injects `hex-export` with independently verified control-worker
//! stream pages for offline output. Reads `hex-plugin-catalog`'s copied source
//! metadata at `hex-preferences`' existing application-support location;
//! neither grants native source admission.
//!
//! # Does not own
//! Does not own GPUI windows/chrome, application startup or panic hooks, update
//! leases/supervision, crash-report transport, project edits, codecs, or
//! musical DSP. Native source/publication adapters retain exact document and
//! output identity; UI clients never acquire source owners.

mod audio_policy;
mod granular_sources;
pub mod native_audio;
mod native_sources;
mod streamed_export;
#[cfg(test)]
pub(crate) mod test_temp;
