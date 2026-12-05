//! # Purpose
//! Own Hex's zero-dependency PCM frame/buffer contracts ([`Frame`], [`Audio`],
//! [`AudioData`], [`AudioReceipt`], [`SparseFrameMap`], [`all_finite_frames`])
//! and shared zero-extra-open audio container header metadata scanner
//! ([`header`]) shared by `hex-media`, `hex-library`, and `hex-engine`.
//!
//! # Dependencies
//! None (pure Rust standard library only).
//!
//! # Does not own
//! Does not decode compressed audio payloads, perform DSP/resampling/rendering,
//! schedule playback, edit projects, or touch filesystem policies.

mod audio;
pub mod header;
mod sparse;

pub use audio::{Audio, AudioData, AudioReceipt, Frame, PcmError, all_finite_frames};
pub use sparse::{SparseFrameMap, SparseFrameSpan};
