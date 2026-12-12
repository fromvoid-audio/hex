//! Control-worker rendering through one canonical linear Arrangement owner.
#[cfg(test)]
mod clap_parity_tests;
mod control;
mod foreign;
#[cfg(test)]
mod foreign_linear_tests;
#[cfg(test)]
mod multi_output_tests;
mod render;
mod runtime_prep;
#[cfg(test)]
mod tests;

use super::*;
use hex_engine::{Frame, OutputCapture, OutputCaptureId, OutputCapturePlan};
use std::sync::atomic::{AtomicBool, AtomicU8};

pub use control::{
    BOUNCE_PREVIEW_BINS, BounceItemProgress, BounceItemState, BounceWaveform, ExportControl,
    ExportProgress, ExportSignal, MAX_EXPORT_PREROLL_SECONDS, control_storage_allowance,
    control_storage_allowance_for_format, controlled_frame_count, max_export_preroll_frames,
};
pub(super) use foreign::foreign_linear_runtime;
use foreign::{compensated_frames, main_compensation, render_prepared_using_pages};
pub use foreign::{
    render_control_sampler_with_policy, render_linear_main_with_foreign,
    render_prepared_with_foreign,
};
pub use render::{
    ExportJobSpec, ForeignLinearExportSpec, render_prepared_controlled,
    render_prepared_controlled_with_device_resources,
    render_prepared_with_device_resources_and_policy, render_prepared_with_options,
    render_prepared_with_pages_and_policy, render_prepared_with_policy,
};
#[cfg(test)]
use runtime_prep::prepare_runtime_observed;
use runtime_prep::{ControlledRenderer, prepare_runtime_with_inputs};
pub(super) use runtime_prep::{
    RuntimePrepSpec, prepare_bounce_runtime, prepare_bounce_runtime_with_inputs, prepare_runtime,
    prepare_runtime_with_foreign, prepare_runtime_with_pages,
};

/// Sum only complete outputs, in plan order. Fusing the first add with
/// initialization avoids clearing a separate block and preserves +0 + -0.
fn mix_outputs<'a>(
    frames: &mut [Frame],
    outputs: impl Iterator<Item = Option<&'a [Frame]>>,
) -> Result<(), ExportError> {
    let len = frames.len();
    let mut outputs = outputs.map(|output| {
        output
            .filter(|slice| slice.len() == len)
            .ok_or(ExportError::Invalid("export capture was not committed"))
    });
    let first = outputs
        .next()
        .ok_or(ExportError::Invalid("empty export capture"))??;
    for (out, source) in frames.iter_mut().zip(first) {
        *out = [0.0 + source[0], 0.0 + source[1]];
    }
    for output in outputs {
        for (out, source) in frames.iter_mut().zip(output?) {
            out[0] += source[0];
            out[1] += source[1];
        }
    }
    Ok(())
}
