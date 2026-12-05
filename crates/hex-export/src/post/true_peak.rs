//! Export cancellation/progress wrapper over `hex_dsp`'s 4× Blackman-sinc true-peak FIR.

use super::{ExportControl, ExportError, Frame, POST_CANCEL_CHUNK_FRAMES};

pub(super) fn upper_bound(sample_peak: f64) -> f64 {
    hex_dsp::true_peak_4x_upper_bound(sample_peak)
}

/// Measure 4× oversampled inter-sample true peak using `hex_dsp`'s 4-phase,
/// 12-tap-per-phase Blackman-windowed sinc polyphase FIR. Zero heap allocations.
pub(super) fn measure_true_peak_4x(
    frames: &[Frame],
    sample_peak: f64,
    control: &ExportControl,
) -> Result<f64, ExportError> {
    measure_true_peak_4x_with_hook(frames, sample_peak, control, |_| {})
}

pub(super) fn measure_true_peak_4x_with_hook(
    frames: &[Frame],
    sample_peak: f64,
    control: &ExportControl,
    mut after_chunk: impl FnMut(usize),
) -> Result<f64, ExportError> {
    control.check()?;
    if frames.len() < 2 {
        return Ok(sample_peak);
    }
    let len = frames.len();
    control.add_total(len as u64);
    let mut true_peak = sample_peak;
    for (chunk_index, chunk_start) in (0..len).step_by(POST_CANCEL_CHUNK_FRAMES).enumerate() {
        control.check()?;
        let chunk_end = (chunk_start + POST_CANCEL_CHUNK_FRAMES).min(len);
        true_peak = hex_dsp::measure_true_peak_4x_chunk(frames, chunk_start, chunk_end, true_peak);
        control.advance(chunk_end - chunk_start);
        after_chunk(chunk_index);
    }
    control.check()?;
    Ok(true_peak)
}
