//! Windowed V1/V2 polyphase resampling inner loop.
use super::kernels::{
    advance_resample_cursor, checked_sample, dot_v1_batch4, dot_v2_batch4, render_v1_frame,
    render_v2_frame, target_rate_recip, v1_frame_position, v2_frame_position,
};
use super::*;
use crate::resample_kernel::{CompactResampleKernel, PHASE_COUNT, V2_PHASE_COUNT};

/// Branchless 16-lane SIMD finiteness check across stereo `f32` frames.
/// Exact across all 2^32 IEEE-754 `f32` bit patterns and immune to FTZ/DAZ.
#[inline]
pub(super) fn all_finite_frames(frames: &[[f32; 2]]) -> bool {
    const EXP_MASK: u32 = 0x7f80_0000;
    const EXP_ADD: u32 = 0x0080_0000;
    const SIGN_BIT: u32 = 0x8000_0000;
    let samples = frames.as_flattened();
    let mut chunks = samples.chunks_exact(16);
    let mut bad = [0_u32; 16];
    for chunk in &mut chunks {
        for (acc, &sample) in bad.iter_mut().zip(chunk) {
            *acc |= ((sample.to_bits() & EXP_MASK) + EXP_ADD) & SIGN_BIT;
        }
    }
    let mut any_bad = 0_u32;
    for acc in bad {
        any_bad |= acc;
    }
    for &sample in chunks.remainder() {
        any_bad |= ((sample.to_bits() & EXP_MASK) + EXP_ADD) & SIGN_BIT;
    }
    any_bad == 0
}

impl ResamplePlan {
    pub(super) fn render_window_inner(
        &self,
        source_start: u64,
        source: &[[f32; 2]],
        global_output_start: u64,
        output: &mut [[f32; 2]],
    ) -> Result<(), ImportError> {
        self.check_output_range(global_output_start, output.len())?;
        if output.is_empty() {
            return Ok(());
        }
        let source_count = u64::try_from(source.len())
            .map_err(|_| ImportError::Invalid("source window frame count overflow"))?;
        let source_end = source_start
            .checked_add(source_count)
            .ok_or(ImportError::Invalid("source window range overflow"))?;
        if source_end > self.source_frames {
            return Err(ImportError::Invalid("source window exceeds end"));
        }
        let (required_start, required_end) =
            self.required_source_range(global_output_start, output.len())?;
        if source_start > required_start || source_end < required_end {
            return Err(ImportError::Invalid(
                "source window is missing resampling halo",
            ));
        }
        let required_start_index = usize::try_from(required_start - source_start)
            .map_err(|_| ImportError::Invalid("source window offset exceeds addressable range"))?;
        let required_end_index = usize::try_from(required_end - source_start)
            .map_err(|_| ImportError::Invalid("source window end exceeds addressable range"))?;
        let halo = &source[required_start_index..required_end_index];
        if !all_finite_frames(halo) {
            return Err(ImportError::Invalid("source samples must be finite"));
        }
        if self.source_rate() == self.target_rate() {
            let source_offset =
                usize::try_from(global_output_start - source_start).map_err(|_| {
                    ImportError::Invalid("identity source offset exceeds addressable range")
                })?;
            let source_end = source_offset
                .checked_add(output.len())
                .ok_or(ImportError::Invalid("identity source range overflow"))?;
            let identity_source = source
                .get(source_offset..source_end)
                .ok_or(ImportError::Invalid("identity source window is incomplete"))?;
            output.copy_from_slice(identity_source);
            return Ok(());
        }

        // Both kernels accumulate from +0. A silent *complete* halo therefore
        // yields zero output, including at source and window edges.
        if silent_frames(halo) {
            output.fill([0.0; 2]);
            return Ok(());
        }

        let taps = self.kernel.inner.taps;
        let expected_rows = match self.kernel.version() {
            ResampleVersion::V1 => PHASE_COUNT,
            ResampleVersion::V2 => V2_PHASE_COUNT + 1,
        };
        if self.kernel.inner.weights.len() < expected_rows.saturating_mul(taps) {
            return Err(ImportError::Invalid(
                "resampling kernel table is incomplete",
            ));
        }
        render_window_with_table(
            self.source_rate(),
            self.target_rate(),
            self.source_frames,
            self.kernel.version(),
            self.kernel.inner.radius,
            taps,
            &self.kernel.inner.weights,
            |phase| phase * taps,
            source_start,
            source,
            global_output_start,
            output,
        )
    }
}

pub(super) fn render_compact_window(
    kernel: &CompactResampleKernel,
    source: &[[f32; 2]],
    global_output_start: u64,
    output: &mut [[f32; 2]],
) -> Result<(), ImportError> {
    if output.is_empty() {
        return Ok(());
    }
    let source_frames = u64::try_from(source.len())
        .map_err(|_| ImportError::Invalid("source window frame count overflow"))?;
    let (first, end) = plan::source_halo(
        kernel.source_rate,
        kernel.target_rate,
        kernel.version,
        kernel.radius,
        source_frames,
        global_output_start,
        output.len(),
    )?;
    if silent_frames(&source[first as usize..end as usize]) {
        output.fill([0.0; 2]);
        return Ok(());
    }
    let row_starts = kernel.row_starts.as_slice();
    render_window_with_table(
        kernel.source_rate,
        kernel.target_rate,
        source_frames,
        kernel.version,
        kernel.radius,
        kernel.taps,
        &kernel.weights,
        |phase| row_starts[phase],
        0,
        source,
        global_output_start,
        output,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_window_with_table(
    source_rate_u32: u32,
    target_rate_u32: u32,
    source_frames: u64,
    version: ResampleVersion,
    radius_usize: usize,
    taps: usize,
    table: &[f64],
    row_start: impl Fn(usize) -> usize,
    source_start: u64,
    source: &[[f32; 2]],
    global_output_start: u64,
    output: &mut [[f32; 2]],
) -> Result<(), ImportError> {
    let radius = u64::try_from(radius_usize)
        .map_err(|_| ImportError::Invalid("resampling radius exceeds project range"))?;
    let source_rate = u64::from(source_rate_u32);
    let target_rate = u64::from(target_rate_u32);
    let target_recip = target_rate_recip(target_rate);
    let initial_pos = u128::from(global_output_start)
        .checked_mul(u128::from(source_rate))
        .ok_or(ImportError::Invalid("resampling position overflow"))?;
    let mut raw_center = u64::try_from(initial_pos / u128::from(target_rate))
        .map_err(|_| ImportError::Invalid("resampling position exceeds project range"))?;
    let mut remainder = (initial_pos % u128::from(target_rate)) as u64;
    let step_whole = source_rate / target_rate;
    let step_rem = source_rate % target_rate;
    let interior_end = source_frames.saturating_sub(radius);
    let last_offset = output.len() - 1;

    match version {
        ResampleVersion::V1 => {
            let half_target = target_rate / 2;
            let mut offset = 0_usize;
            while offset + 4 <= output.len() {
                let (c0, p0) = v1_frame_position(raw_center, remainder, half_target, target_recip)?;
                advance_resample_cursor(
                    &mut raw_center,
                    &mut remainder,
                    step_whole,
                    step_rem,
                    target_rate,
                )?;
                let (c1, p1) = v1_frame_position(raw_center, remainder, half_target, target_recip)?;
                advance_resample_cursor(
                    &mut raw_center,
                    &mut remainder,
                    step_whole,
                    step_rem,
                    target_rate,
                )?;
                let (c2, p2) = v1_frame_position(raw_center, remainder, half_target, target_recip)?;
                advance_resample_cursor(
                    &mut raw_center,
                    &mut remainder,
                    step_whole,
                    step_rem,
                    target_rate,
                )?;
                let (c3, p3) = v1_frame_position(raw_center, remainder, half_target, target_recip)?;
                if offset + 3 < last_offset {
                    advance_resample_cursor(
                        &mut raw_center,
                        &mut remainder,
                        step_whole,
                        step_rem,
                        target_rate,
                    )?;
                }
                let all_interior = c0 >= radius
                    && c1 >= radius
                    && c2 >= radius
                    && c3 >= radius
                    && c0 < interior_end
                    && c1 < interior_end
                    && c2 < interior_end
                    && c3 < interior_end;
                if all_interior {
                    let row_starts = [row_start(p0), row_start(p1), row_start(p2), row_start(p3)];
                    let source_offsets = [
                        (c0 - radius - source_start) as usize,
                        (c1 - radius - source_start) as usize,
                        (c2 - radius - source_start) as usize,
                        (c3 - radius - source_start) as usize,
                    ];
                    let accumulators =
                        dot_v1_batch4(table, source, row_starts, source_offsets, taps);
                    for (slot, acc) in output[offset..offset + 4].iter_mut().zip(accumulators) {
                        *slot = [checked_sample(acc[0])?, checked_sample(acc[1])?];
                    }
                } else {
                    for (slot, (center, phase_index)) in output[offset..offset + 4]
                        .iter_mut()
                        .zip([(c0, p0), (c1, p1), (c2, p2), (c3, p3)])
                    {
                        *slot = render_v1_frame(
                            table,
                            source,
                            source_start,
                            source_frames,
                            center,
                            row_start(phase_index),
                            radius,
                            interior_end,
                            taps,
                        )?;
                    }
                }
                offset += 4;
            }
            while offset < output.len() {
                let (center, phase_index) =
                    v1_frame_position(raw_center, remainder, half_target, target_recip)?;
                output[offset] = render_v1_frame(
                    table,
                    source,
                    source_start,
                    source_frames,
                    center,
                    row_start(phase_index),
                    radius,
                    interior_end,
                    taps,
                )?;
                if offset < last_offset {
                    advance_resample_cursor(
                        &mut raw_center,
                        &mut remainder,
                        step_whole,
                        step_rem,
                        target_rate,
                    )?;
                }
                offset += 1;
            }
        }
        ResampleVersion::V2 => {
            let target_rate_f64 = target_rate as f64;
            let mut offset = 0_usize;
            while offset + 4 <= output.len() {
                let (c0, p0, f0) = v2_frame_position(
                    raw_center,
                    remainder,
                    target_rate,
                    target_rate_f64,
                    target_recip,
                );
                advance_resample_cursor(
                    &mut raw_center,
                    &mut remainder,
                    step_whole,
                    step_rem,
                    target_rate,
                )?;
                let (c1, p1, f1) = v2_frame_position(
                    raw_center,
                    remainder,
                    target_rate,
                    target_rate_f64,
                    target_recip,
                );
                advance_resample_cursor(
                    &mut raw_center,
                    &mut remainder,
                    step_whole,
                    step_rem,
                    target_rate,
                )?;
                let (c2, p2, f2) = v2_frame_position(
                    raw_center,
                    remainder,
                    target_rate,
                    target_rate_f64,
                    target_recip,
                );
                advance_resample_cursor(
                    &mut raw_center,
                    &mut remainder,
                    step_whole,
                    step_rem,
                    target_rate,
                )?;
                let (c3, p3, f3) = v2_frame_position(
                    raw_center,
                    remainder,
                    target_rate,
                    target_rate_f64,
                    target_recip,
                );
                if offset + 3 < last_offset {
                    advance_resample_cursor(
                        &mut raw_center,
                        &mut remainder,
                        step_whole,
                        step_rem,
                        target_rate,
                    )?;
                }
                let all_interior = c0 >= radius
                    && c1 >= radius
                    && c2 >= radius
                    && c3 >= radius
                    && c0 < interior_end
                    && c1 < interior_end
                    && c2 < interior_end
                    && c3 < interior_end;
                if all_interior {
                    let lo_starts = [row_start(p0), row_start(p1), row_start(p2), row_start(p3)];
                    let hi_starts = [
                        row_start(p0 + 1),
                        row_start(p1 + 1),
                        row_start(p2 + 1),
                        row_start(p3 + 1),
                    ];
                    let source_offsets = [
                        (c0 - radius - source_start) as usize,
                        (c1 - radius - source_start) as usize,
                        (c2 - radius - source_start) as usize,
                        (c3 - radius - source_start) as usize,
                    ];
                    let accumulators = dot_v2_batch4(
                        table,
                        source,
                        lo_starts,
                        hi_starts,
                        source_offsets,
                        [f0, f1, f2, f3],
                        taps,
                    );
                    for (slot, acc) in output[offset..offset + 4].iter_mut().zip(accumulators) {
                        *slot = [checked_sample(acc[0])?, checked_sample(acc[1])?];
                    }
                } else {
                    for (slot, (center, phase_index, fraction)) in output[offset..offset + 4]
                        .iter_mut()
                        .zip([(c0, p0, f0), (c1, p1, f1), (c2, p2, f2), (c3, p3, f3)])
                    {
                        *slot = render_v2_frame(
                            table,
                            source,
                            source_start,
                            source_frames,
                            center,
                            row_start(phase_index),
                            row_start(phase_index + 1),
                            fraction,
                            radius,
                            interior_end,
                            taps,
                        )?;
                    }
                }
                offset += 4;
            }
            while offset < output.len() {
                let (center, phase_index, fraction) = v2_frame_position(
                    raw_center,
                    remainder,
                    target_rate,
                    target_rate_f64,
                    target_recip,
                );
                output[offset] = render_v2_frame(
                    table,
                    source,
                    source_start,
                    source_frames,
                    center,
                    row_start(phase_index),
                    row_start(phase_index + 1),
                    fraction,
                    radius,
                    interior_end,
                    taps,
                )?;
                if offset < last_offset {
                    advance_resample_cursor(
                        &mut raw_center,
                        &mut remainder,
                        step_whole,
                        step_rem,
                        target_rate,
                    )?;
                }
                offset += 1;
            }
        }
    }
    Ok(())
}

// Reduce the magnitude bits in small blocks. Both signs of zero are
// silent. Subnormals and non-finite values must reach normal validation.
pub(super) fn silent_frames(frames: &[[f32; 2]]) -> bool {
    frames
        .as_flattened()
        .chunks(128)
        .all(|block| block.iter().fold(0, |bits, x| bits | x.to_bits()) & 0x7fff_ffff == 0)
}
