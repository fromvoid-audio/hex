//! # Purpose
//! Provide the native desktop audio host-adapter library boundary (`native_audio`,
//! `audio_policy`, `native_sources`, `streamed_export`, and `startup_failure`) so
//! the `hex-desktop` binary (`main.rs`) remains a thin application composition root.
//!
//! # Dependencies
//! Uses hex-ui/GPUI, hex-session, hex-audio, hex-engine, hex-stream, hex-media,
//! hex-diagnostics, hex-report, hex-midi and hex-mts at their existing boundaries.
//! Injects hex-export with independently verified control-worker stream pages for
//! offline output. Reads hex-plugin-catalog's copied source metadata at
//! hex-preferences' existing application-support location; neither grants native
//! source admission.
//!
//! # Does not own
//! Does not implement project edits, codecs, musical DSP, window/menu chrome,
//! update supervision, or process entry-point startup. Native source/publication
//! adapters retain exact document and output identity; UI clients never acquire
//! source owners.

mod audio_policy;
mod granular_sources;
pub mod native_audio;
mod native_sources;
pub mod startup_failure;
mod streamed_export;
#[cfg(test)]
pub(crate) mod test_temp;
