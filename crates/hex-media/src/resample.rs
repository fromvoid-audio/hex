//! Bounded, deterministic sample-rate conversion for control-side work.
use crate::{ImportError, ResampleKernel, ResampleVersion};
use hex_engine::Audio;
use std::sync::atomic::AtomicBool;

mod kernels;
mod plan;
mod render;
#[cfg(test)]
mod tests;

/// Converted frames rendered between cooperative cancellation checks.
const CANCEL_CHECK_OUTPUT_FRAMES: usize = 64 * 1024;

/// Caller-owned bounds for one resampling operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResampleLimits {
    pub max_source_frames: usize,
    pub max_output_frames: usize,
}

/// Convert validated stereo PCM into the target rate using the v1 windowed-sinc kernel.
/// The input is only read and shared unchanged for identity-rate conversions.
pub fn resample(
    source: &Audio,
    target_rate: u32,
    limits: ResampleLimits,
) -> Result<Audio, ImportError> {
    resample_with_version(source, target_rate, limits, ResampleVersion::V1)
}

/// Convert validated stereo PCM into the target rate with an explicit
/// conversion law. Identity-rate conversions share the input unchanged.
pub fn resample_with_version(
    source: &Audio,
    target_rate: u32,
    limits: ResampleLimits,
    version: ResampleVersion,
) -> Result<Audio, ImportError> {
    resample_cancellable(source, target_rate, limits, version, &crate::NOT_CANCELLED)
}

/// [`resample_with_version`] with cooperative cancellation for superseded
/// control work. `cancel` is polled before allocation and before each window
/// of 65,536 converted frames; once observed, conversion stops and reports
/// [`ImportError::Cancelled`]. Windows share one global phase, so the output
/// is identical to an uninterrupted conversion.
pub fn resample_cancellable(
    source: &Audio,
    target_rate: u32,
    limits: ResampleLimits,
    version: ResampleVersion,
    cancel: &AtomicBool,
) -> Result<Audio, ImportError> {
    crate::cancelled(cancel)?;
    let source_frames = u64::try_from(source.frames().len())
        .map_err(|_| ImportError::Invalid("source frame count exceeds project range"))?;
    let max_source_frames = u64::try_from(limits.max_source_frames)
        .map_err(|_| ImportError::Invalid("source frame limit exceeds project range"))?;
    let max_output_frames = u64::try_from(limits.max_output_frames)
        .map_err(|_| ImportError::Invalid("output frame limit exceeds project range"))?;
    let output_frames = plan::validate_plan_dimensions(
        source.sample_rate(),
        target_rate,
        source_frames,
        max_source_frames,
        max_output_frames,
    )?;
    let output_capacity = usize::try_from(output_frames)
        .map_err(|_| ImportError::Invalid("converted frame count exceeds addressable range"))?;
    if source.sample_rate() == target_rate {
        return Ok(source.clone());
    }
    if !render::all_finite_frames(source.frames()) {
        return Err(ImportError::Invalid("source samples must be finite"));
    }
    let mut output = Vec::new();
    output
        .try_reserve_exact(output_capacity)
        .map_err(|_| ImportError::AllocationFailed)?;
    output.resize(output_capacity, [0.0; 2]);
    if source.frames().iter().all(|frame| *frame == [0.0; 2]) {
        return Audio::new(target_rate, output)
            .map_err(|_| ImportError::Invalid("resampler produced invalid audio"));
    }
    let kernel = crate::resample_kernel::CompactResampleKernel::for_output(
        source.sample_rate(),
        target_rate,
        version,
        output_frames,
    )?;
    let mut window_start = 0_u64;
    for window in output.chunks_mut(CANCEL_CHECK_OUTPUT_FRAMES) {
        crate::cancelled(cancel)?;
        render::render_compact_window(&kernel, source.frames(), window_start, window)?;
        let count = u64::try_from(window.len())
            .map_err(|_| ImportError::Invalid("output window frame count overflow"))?;
        window_start = window_start
            .checked_add(count)
            .ok_or(ImportError::Invalid("output window range overflow"))?;
    }
    Audio::new(target_rate, output)
        .map_err(|_| ImportError::Invalid("resampler produced invalid audio"))
}

/// Immutable global-phase conversion configuration for bounded output windows.
pub struct ResamplePlan {
    kernel: ResampleKernel,
    source_frames: u64,
    output_frames: u64,
    max_output_window_frames: usize,
}

#[derive(Clone, Copy)]
struct ReaderMetadata {
    sample_rate: u32,
    source_frames: u64,
    max_window_frames: usize,
}
