//! Windowed V1/V2 polyphase resampling inner loop.
use super::kernels::{
    advance_resample_cursor, checked_sample, dot_v1_batch4, dot_v2_batch4, render_v1_frame,
    render_v2_frame, v1_frame_position, v2_frame_position,
};
use super::*;
use crate::resample_kernel::{PHASE_COUNT, V2_PHASE_COUNT};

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
        if halo.iter().flatten().any(|sample| !sample.is_finite()) {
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
        if halo.iter().all(|frame| *frame == [0.0; 2]) {
            output.fill([0.0; 2]);
            return Ok(());
        }

        let taps = self.kernel.inner.taps;
        let radius = u64::try_from(self.kernel.inner.radius)
            .map_err(|_| ImportError::Invalid("resampling radius exceeds project range"))?;
        let table = &self.kernel.inner.weights;
        let expected_rows = match self.kernel.version() {
            ResampleVersion::V1 => PHASE_COUNT,
            ResampleVersion::V2 => V2_PHASE_COUNT + 1,
        };
        if table.len() < expected_rows.saturating_mul(taps) {
            return Err(ImportError::Invalid(
                "resampling kernel table is incomplete",
            ));
        }

        let source_rate = u64::from(self.source_rate());
        let target_rate = u64::from(self.target_rate());
        let initial_pos = u128::from(global_output_start)
            .checked_mul(u128::from(source_rate))
            .ok_or(ImportError::Invalid("resampling position overflow"))?;
        let mut raw_center = u64::try_from(initial_pos / u128::from(target_rate))
            .map_err(|_| ImportError::Invalid("resampling position exceeds project range"))?;
        let mut remainder = (initial_pos % u128::from(target_rate)) as u64;
        let step_whole = source_rate / target_rate;
        let step_rem = source_rate % target_rate;
        let interior_end = self.source_frames.saturating_sub(radius);

        let last_offset = output.len() - 1;
        match self.kernel.version() {
            ResampleVersion::V1 => {
                let half_target = target_rate / 2;
                let mut offset = 0_usize;
                while offset + 4 <= output.len() {
                    let (c0, p0) =
                        v1_frame_position(raw_center, remainder, half_target, target_rate)?;
                    advance_resample_cursor(
                        &mut raw_center,
                        &mut remainder,
                        step_whole,
                        step_rem,
                        target_rate,
                    )?;
                    let (c1, p1) =
                        v1_frame_position(raw_center, remainder, half_target, target_rate)?;
                    advance_resample_cursor(
                        &mut raw_center,
                        &mut remainder,
                        step_whole,
                        step_rem,
                        target_rate,
                    )?;
                    let (c2, p2) =
                        v1_frame_position(raw_center, remainder, half_target, target_rate)?;
                    advance_resample_cursor(
                        &mut raw_center,
                        &mut remainder,
                        step_whole,
                        step_rem,
                        target_rate,
                    )?;
                    let (c3, p3) =
                        v1_frame_position(raw_center, remainder, half_target, target_rate)?;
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
                        let row_starts = [p0 * taps, p1 * taps, p2 * taps, p3 * taps];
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
                                self.source_frames,
                                center,
                                phase_index,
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
                        v1_frame_position(raw_center, remainder, half_target, target_rate)?;
                    output[offset] = render_v1_frame(
                        table,
                        source,
                        source_start,
                        self.source_frames,
                        center,
                        phase_index,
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
                    let (c0, p0, f0) =
                        v2_frame_position(raw_center, remainder, target_rate, target_rate_f64);
                    advance_resample_cursor(
                        &mut raw_center,
                        &mut remainder,
                        step_whole,
                        step_rem,
                        target_rate,
                    )?;
                    let (c1, p1, f1) =
                        v2_frame_position(raw_center, remainder, target_rate, target_rate_f64);
                    advance_resample_cursor(
                        &mut raw_center,
                        &mut remainder,
                        step_whole,
                        step_rem,
                        target_rate,
                    )?;
                    let (c2, p2, f2) =
                        v2_frame_position(raw_center, remainder, target_rate, target_rate_f64);
                    advance_resample_cursor(
                        &mut raw_center,
                        &mut remainder,
                        step_whole,
                        step_rem,
                        target_rate,
                    )?;
                    let (c3, p3, f3) =
                        v2_frame_position(raw_center, remainder, target_rate, target_rate_f64);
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
                        let row_starts = [p0 * taps, p1 * taps, p2 * taps, p3 * taps];
                        let source_offsets = [
                            (c0 - radius - source_start) as usize,
                            (c1 - radius - source_start) as usize,
                            (c2 - radius - source_start) as usize,
                            (c3 - radius - source_start) as usize,
                        ];
                        let accumulators = dot_v2_batch4(
                            table,
                            source,
                            row_starts,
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
                                self.source_frames,
                                center,
                                phase_index,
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
                    let (center, phase_index, fraction) =
                        v2_frame_position(raw_center, remainder, target_rate, target_rate_f64);
                    output[offset] = render_v2_frame(
                        table,
                        source,
                        source_start,
                        self.source_frames,
                        center,
                        phase_index,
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
}
