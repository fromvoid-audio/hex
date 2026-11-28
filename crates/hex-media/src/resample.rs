//! Bounded, deterministic sample-rate conversion for control-side work.
use crate::{
    ImportError, ResampleKernel, ResampleVersion,
    resample_kernel::{PHASE_COUNT, V2_PHASE_COUNT, validate_rates},
};
use hex_engine::Audio;
use hex_project::converted_frame_count;
use std::sync::atomic::AtomicBool;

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
    let plan = ResamplePlan::with_kernel(
        ResampleKernel::with_version(source.sample_rate(), target_rate, version)?,
        source_frames,
        max_source_frames,
        max_output_frames,
        usize::MAX,
    )?;
    let output_capacity = usize::try_from(plan.output_frames())
        .map_err(|_| ImportError::Invalid("converted frame count exceeds addressable range"))?;
    if source.sample_rate() == target_rate {
        return Ok(source.clone());
    }
    let mut output = Vec::new();
    output
        .try_reserve_exact(output_capacity)
        .map_err(|_| ImportError::AllocationFailed)?;
    output.resize(output_capacity, [0.0; 2]);
    let mut window_start = 0_u64;
    for window in output.chunks_mut(CANCEL_CHECK_OUTPUT_FRAMES) {
        crate::cancelled(cancel)?;
        plan.render_window(0, source.frames(), window_start, window)?;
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

impl ResamplePlan {
    /// Read-only DATA layout of this plan's captured conversion kernel. Shared
    /// plans may report the same allocation; this does not transfer a handle
    /// or account for Arc/allocator metadata or external aliases.
    pub fn control_kernel_data_layout(&self) -> crate::ResampleKernelDataLayout {
        self.kernel.control_data_layout()
    }

    /// Control-only identity check for the actual captured kernel owner. No
    /// owner/Arc is returned and no source value or content infers identity.
    pub fn uses_kernel_allocation(&self, other: &ResampleKernel) -> bool {
        let Self {
            kernel,
            source_frames: _,
            output_frames: _,
            max_output_window_frames: _,
        } = self;
        kernel.shares_allocation_with(other)
    }

    /// Source halo on each side of an output center for this plan's kernel.
    pub fn kernel_support_radius(&self) -> usize {
        self.kernel.support_radius()
    }

    pub fn new(
        source_rate: u32,
        target_rate: u32,
        source_frames: u64,
        max_source_frames: u64,
        max_output_frames: u64,
        max_output_window_frames: usize,
    ) -> Result<Self, ImportError> {
        let output_frames = validate_plan_dimensions(
            source_rate,
            target_rate,
            source_frames,
            max_source_frames,
            max_output_frames,
        )?;
        let kernel = ResampleKernel::new(source_rate, target_rate)?;
        Ok(Self {
            kernel,
            source_frames,
            output_frames,
            max_output_window_frames,
        })
    }

    /// Creates a per-source plan that shares a caller-prepared rate-pair kernel.
    pub fn with_kernel(
        kernel: ResampleKernel,
        source_frames: u64,
        max_source_frames: u64,
        max_output_frames: u64,
        max_output_window_frames: usize,
    ) -> Result<Self, ImportError> {
        let output_frames = validate_plan_dimensions(
            kernel.source_rate(),
            kernel.target_rate(),
            source_frames,
            max_source_frames,
            max_output_frames,
        )?;
        Ok(Self {
            kernel,
            source_frames,
            output_frames,
            max_output_window_frames,
        })
    }

    pub fn source_rate(&self) -> u32 {
        self.kernel.source_rate()
    }

    pub fn target_rate(&self) -> u32 {
        self.kernel.target_rate()
    }

    /// The immutable kernel version; identity conversion does not use weights.
    pub fn version(&self) -> ResampleVersion {
        self.kernel.version()
    }

    pub const fn source_frames(&self) -> u64 {
        self.source_frames
    }

    pub const fn output_frames(&self) -> u64 {
        self.output_frames
    }

    pub const fn max_output_window_frames(&self) -> usize {
        self.max_output_window_frames
    }

    /// Returns the whole-source half-open span required for a global output window.
    pub fn required_source_range(
        &self,
        global_output_start: u64,
        output_count: usize,
    ) -> Result<(u64, u64), ImportError> {
        self.check_output_range(global_output_start, output_count)?;
        if output_count == 0 {
            return Ok((0, 0));
        }
        let last_output = global_output_start
            .checked_add(
                u64::try_from(output_count - 1)
                    .map_err(|_| ImportError::Invalid("output window frame count overflow"))?,
            )
            .ok_or(ImportError::Invalid("output window range overflow"))?;
        let (first_center, _, _) = self.position(global_output_start)?;
        let (last_center, _, _) = self.position(last_output)?;
        let radius = u64::try_from(self.kernel.inner.radius)
            .map_err(|_| ImportError::Invalid("resampling support exceeds project range"))?;
        let start = first_center.saturating_sub(radius);
        let end = last_center
            .saturating_add(radius)
            .saturating_add(1)
            .min(self.source_frames);
        Ok((start.min(self.source_frames), end))
    }

    /// Converts one global output window from a whole-source indexed input slice.
    /// The supplied slice must include every real source frame in the queried halo.
    /// A failed call clears all of `output`.
    pub fn render_window(
        &self,
        source_start: u64,
        source: &[[f32; 2]],
        global_output_start: u64,
        output: &mut [[f32; 2]],
    ) -> Result<(), ImportError> {
        let result = self.render_window_inner(source_start, source, global_output_start, output);
        if result.is_err() {
            output.fill([0.0; 2]);
        }
        result
    }

    /// Reads exactly the required source halo from a bounded WAV reader, then
    /// converts without allocating. Both scratch capacities and metadata are
    /// checked before the reader performs payload I/O.
    pub fn render_wav_window(
        &self,
        reader: &mut crate::WavFrameReader,
        global_output_start: u64,
        output: &mut [[f32; 2]],
        source_scratch: &mut [[f32; 2]],
    ) -> Result<(), ImportError> {
        self.render_reader_window(
            ReaderMetadata {
                sample_rate: reader.sample_rate(),
                source_frames: reader.source_frames(),
                max_window_frames: reader.max_window_frames(),
            },
            global_output_start,
            output,
            source_scratch,
            |source_start, scratch| {
                reader.read_frames_into(source_start, scratch)?;
                Ok(())
            },
        )
    }

    /// Reads a globally phased source halo from a verified WAV descriptor and
    /// converts it into caller-owned output without allocating.
    pub fn render_verified_wav_window(
        &self,
        reader: &mut crate::VerifiedWavReader,
        global_output_start: u64,
        output: &mut [[f32; 2]],
        source_scratch: &mut [[f32; 2]],
    ) -> Result<(), ImportError> {
        self.render_reader_window(
            ReaderMetadata {
                sample_rate: reader.sample_rate(),
                source_frames: reader.source_frames(),
                max_window_frames: reader.max_window_frames(),
            },
            global_output_start,
            output,
            source_scratch,
            |source_start, scratch| {
                reader.read_frames_into(source_start, scratch)?;
                Ok(())
            },
        )
    }

    /// Render from a tracked verified reader, preserving complete-page coverage
    /// for the caller's later `VerifiedWavCoverage::finish`.
    pub fn render_verified_coverage_window(
        &self,
        reader: &mut crate::VerifiedWavCoverage<'_>,
        global_output_start: u64,
        output: &mut [[f32; 2]],
        source_scratch: &mut [[f32; 2]],
    ) -> Result<(), ImportError> {
        let (sample_rate, source_frames, max_window_frames) = reader.reader_metadata();
        self.render_reader_window(
            ReaderMetadata {
                sample_rate,
                source_frames,
                max_window_frames,
            },
            global_output_start,
            output,
            source_scratch,
            |source_start, scratch| {
                reader.read_frames_into_with_cancel(source_start, scratch, || false)?;
                Ok(())
            },
        )
    }

    fn render_reader_window(
        &self,
        reader: ReaderMetadata,
        global_output_start: u64,
        output: &mut [[f32; 2]],
        source_scratch: &mut [[f32; 2]],
        read_source: impl FnOnce(u64, &mut [[f32; 2]]) -> Result<(), ImportError>,
    ) -> Result<(), ImportError> {
        output.fill([0.0; 2]);
        let result = (|| {
            if reader.sample_rate != self.source_rate()
                || reader.source_frames != self.source_frames
            {
                return Err(ImportError::Invalid(
                    "wav reader metadata does not match resample plan",
                ));
            }
            let (source_start, source_end) =
                self.required_source_range(global_output_start, output.len())?;
            let source_count = usize::try_from(source_end - source_start)
                .map_err(|_| ImportError::Invalid("source window exceeds addressable range"))?;
            if source_count > reader.max_window_frames {
                return Err(ImportError::LimitExceeded("wav reader window frames"));
            }
            if source_count > source_scratch.len() {
                return Err(ImportError::LimitExceeded("source scratch frames"));
            }
            let scratch = &mut source_scratch[..source_count];
            read_source(source_start, scratch)?;
            self.render_window(source_start, scratch, global_output_start, output)
        })();
        if result.is_err() {
            output.fill([0.0; 2]);
        }
        result
    }

    fn check_output_range(
        &self,
        global_output_start: u64,
        output_count: usize,
    ) -> Result<u64, ImportError> {
        if output_count > self.max_output_window_frames {
            return Err(ImportError::LimitExceeded("output window frames"));
        }
        let output_count = u64::try_from(output_count)
            .map_err(|_| ImportError::Invalid("output window frame count overflow"))?;
        let output_end = global_output_start
            .checked_add(output_count)
            .ok_or(ImportError::Invalid("output window range overflow"))?;
        if global_output_start > self.output_frames || output_end > self.output_frames {
            return Err(ImportError::Invalid("output window exceeds end"));
        }
        Ok(output_end)
    }

    fn render_window_inner(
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

#[inline(always)]
fn advance_resample_cursor(
    raw_center: &mut u64,
    remainder: &mut u64,
    step_whole: u64,
    step_rem: u64,
    target_rate: u64,
) -> Result<(), ImportError> {
    *raw_center = raw_center
        .checked_add(step_whole)
        .ok_or(ImportError::Invalid("resampling position overflow"))?;
    *remainder += step_rem;
    if *remainder >= target_rate {
        *remainder -= target_rate;
        *raw_center = raw_center
            .checked_add(1)
            .ok_or(ImportError::Invalid("resampling position overflow"))?;
    }
    Ok(())
}

#[inline(always)]
fn v1_frame_position(
    raw_center: u64,
    remainder: u64,
    half_target: u64,
    target_rate: u64,
) -> Result<(u64, usize), ImportError> {
    let phase_scaled = (remainder * PHASE_COUNT as u64 + half_target) / target_rate;
    if phase_scaled >= PHASE_COUNT as u64 {
        Ok((
            raw_center
                .checked_add(1)
                .ok_or(ImportError::Invalid("resampling position overflow"))?,
            0_usize,
        ))
    } else {
        Ok((raw_center, phase_scaled as usize))
    }
}

#[inline(always)]
fn v2_frame_position(
    raw_center: u64,
    remainder: u64,
    target_rate: u64,
    target_rate_f64: f64,
) -> (u64, usize, f64) {
    let scaled = remainder * V2_PHASE_COUNT as u64;
    let phase_index = (scaled / target_rate) as usize;
    let fraction = (scaled % target_rate) as f64 / target_rate_f64;
    (raw_center, phase_index, fraction)
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn render_v1_frame(
    table: &[f64],
    source: &[[f32; 2]],
    source_start: u64,
    source_frames: u64,
    center: u64,
    phase_index: usize,
    radius: u64,
    interior_end: u64,
    taps: usize,
) -> Result<[f32; 2], ImportError> {
    let row_start = phase_index * taps;
    let (weights, frames) = if center >= radius && center < interior_end {
        let source_offset = (center - radius - source_start) as usize;
        (
            &table[row_start..row_start + taps],
            &source[source_offset..source_offset + taps],
        )
    } else {
        let first_source = center.saturating_sub(radius);
        let end_source = center
            .saturating_add(radius)
            .saturating_add(1)
            .min(source_frames);
        let first_weight = (radius.saturating_sub(center)) as usize;
        let count = (end_source.saturating_sub(first_source)) as usize;
        let source_offset = (first_source - source_start) as usize;
        (
            &table[row_start + first_weight..row_start + first_weight + count],
            &source[source_offset..source_offset + count],
        )
    };
    // Every halo sample is already verified finite above, and `left`/`right`
    // start at +0.0, so multiplying by a 0.0 weight preserves exact IEEE-754
    // bits without branching.
    let mut left = 0.0_f64;
    let mut right = 0.0_f64;
    for (&weight, frame) in weights.iter().zip(frames) {
        left += f64::from(frame[0]) * weight;
        right += f64::from(frame[1]) * weight;
    }
    Ok([checked_sample(left)?, checked_sample(right)?])
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn render_v2_frame(
    table: &[f64],
    source: &[[f32; 2]],
    source_start: u64,
    source_frames: u64,
    center: u64,
    phase_index: usize,
    fraction: f64,
    radius: u64,
    interior_end: u64,
    taps: usize,
) -> Result<[f32; 2], ImportError> {
    let row_start = phase_index * taps;
    let next_start = row_start + taps;
    let (weights, next, frames) = if center >= radius && center < interior_end {
        let source_offset = (center - radius - source_start) as usize;
        (
            &table[row_start..row_start + taps],
            &table[next_start..next_start + taps],
            &source[source_offset..source_offset + taps],
        )
    } else {
        let first_source = center.saturating_sub(radius);
        let end_source = center
            .saturating_add(radius)
            .saturating_add(1)
            .min(source_frames);
        let first_weight = (radius.saturating_sub(center)) as usize;
        let count = (end_source.saturating_sub(first_source)) as usize;
        let source_offset = (first_source - source_start) as usize;
        (
            &table[row_start + first_weight..row_start + first_weight + count],
            &table[next_start + first_weight..next_start + first_weight + count],
            &source[source_offset..source_offset + count],
        )
    };
    let mut left = 0.0_f64;
    let mut right = 0.0_f64;
    for ((&low, &high), frame) in weights.iter().zip(next).zip(frames) {
        let weight = low + (high - low) * fraction;
        left += f64::from(frame[0]) * weight;
        right += f64::from(frame[1]) * weight;
    }
    Ok([checked_sample(left)?, checked_sample(right)?])
}

/// Evaluates 4 interior v1 output frames in lockstep across `0..taps`,
/// preserving exact left-to-right IEEE-754 accumulation per output channel
/// while keeping multiple independent stereo chains in flight.
#[inline]
fn dot_v1_batch4(
    table: &[f64],
    source: &[[f32; 2]],
    row_starts: [usize; 4],
    source_offsets: [usize; 4],
    taps: usize,
) -> [[f64; 2]; 4] {
    let w0 = &table[row_starts[0]..row_starts[0] + taps];
    let w1 = &table[row_starts[1]..row_starts[1] + taps];
    let w2 = &table[row_starts[2]..row_starts[2] + taps];
    let w3 = &table[row_starts[3]..row_starts[3] + taps];

    let base = source_offsets[0];
    if source_offsets[1] == base + 1
        && source_offsets[2] == base + 2
        && source_offsets[3] == base + 3
    {
        let src = &source[base..base + taps + 3];
        let mut f0 = [f64::from(src[0][0]), f64::from(src[0][1])];
        let mut f1 = [f64::from(src[1][0]), f64::from(src[1][1])];
        let mut f2 = [f64::from(src[2][0]), f64::from(src[2][1])];
        let mut acc0 = [0.0_f64; 2];
        let mut acc1 = [0.0_f64; 2];
        let mut acc2 = [0.0_f64; 2];
        let mut acc3 = [0.0_f64; 2];
        let pairs = taps / 2;
        for pair in 0..pairs {
            let t0 = pair * 2;
            let t1 = t0 + 1;
            let raw3 = src[t0 + 3];
            let raw4 = src[t0 + 4];
            let f3 = [f64::from(raw3[0]), f64::from(raw3[1])];
            let f4 = [f64::from(raw4[0]), f64::from(raw4[1])];

            let wt0_a = w0[t0];
            let wt1_a = w1[t0];
            let wt2_a = w2[t0];
            let wt3_a = w3[t0];
            acc0[0] += f0[0] * wt0_a;
            acc0[1] += f0[1] * wt0_a;
            acc1[0] += f1[0] * wt1_a;
            acc1[1] += f1[1] * wt1_a;
            acc2[0] += f2[0] * wt2_a;
            acc2[1] += f2[1] * wt2_a;
            acc3[0] += f3[0] * wt3_a;
            acc3[1] += f3[1] * wt3_a;

            let wt0_b = w0[t1];
            let wt1_b = w1[t1];
            let wt2_b = w2[t1];
            let wt3_b = w3[t1];
            acc0[0] += f1[0] * wt0_b;
            acc0[1] += f1[1] * wt0_b;
            acc1[0] += f2[0] * wt1_b;
            acc1[1] += f2[1] * wt1_b;
            acc2[0] += f3[0] * wt2_b;
            acc2[1] += f3[1] * wt2_b;
            acc3[0] += f4[0] * wt3_b;
            acc3[1] += f4[1] * wt3_b;

            f0 = f2;
            f1 = f3;
            f2 = f4;
        }
        if taps % 2 == 1 {
            let t = taps - 1;
            let raw3 = src[t + 3];
            let f3 = [f64::from(raw3[0]), f64::from(raw3[1])];
            let wt0 = w0[t];
            let wt1 = w1[t];
            let wt2 = w2[t];
            let wt3 = w3[t];
            acc0[0] += f0[0] * wt0;
            acc0[1] += f0[1] * wt0;
            acc1[0] += f1[0] * wt1;
            acc1[1] += f1[1] * wt1;
            acc2[0] += f2[0] * wt2;
            acc2[1] += f2[1] * wt2;
            acc3[0] += f3[0] * wt3;
            acc3[1] += f3[1] * wt3;
        }
        return [acc0, acc1, acc2, acc3];
    }

    let s0 = &source[source_offsets[0]..source_offsets[0] + taps];
    let s1 = &source[source_offsets[1]..source_offsets[1] + taps];
    let s2 = &source[source_offsets[2]..source_offsets[2] + taps];
    let s3 = &source[source_offsets[3]..source_offsets[3] + taps];

    let mut acc0 = [0.0_f64; 2];
    let mut acc1 = [0.0_f64; 2];
    let mut acc2 = [0.0_f64; 2];
    let mut acc3 = [0.0_f64; 2];
    let pairs = taps / 2;
    for pair in 0..pairs {
        let t0 = pair * 2;
        let t1 = t0 + 1;

        let wt0_a = w0[t0];
        let wt1_a = w1[t0];
        let wt2_a = w2[t0];
        let wt3_a = w3[t0];
        let f0_a = s0[t0];
        let f1_a = s1[t0];
        let f2_a = s2[t0];
        let f3_a = s3[t0];
        acc0[0] += f64::from(f0_a[0]) * wt0_a;
        acc0[1] += f64::from(f0_a[1]) * wt0_a;
        acc1[0] += f64::from(f1_a[0]) * wt1_a;
        acc1[1] += f64::from(f1_a[1]) * wt1_a;
        acc2[0] += f64::from(f2_a[0]) * wt2_a;
        acc2[1] += f64::from(f2_a[1]) * wt2_a;
        acc3[0] += f64::from(f3_a[0]) * wt3_a;
        acc3[1] += f64::from(f3_a[1]) * wt3_a;

        let wt0_b = w0[t1];
        let wt1_b = w1[t1];
        let wt2_b = w2[t1];
        let wt3_b = w3[t1];
        let f0_b = s0[t1];
        let f1_b = s1[t1];
        let f2_b = s2[t1];
        let f3_b = s3[t1];
        acc0[0] += f64::from(f0_b[0]) * wt0_b;
        acc0[1] += f64::from(f0_b[1]) * wt0_b;
        acc1[0] += f64::from(f1_b[0]) * wt1_b;
        acc1[1] += f64::from(f1_b[1]) * wt1_b;
        acc2[0] += f64::from(f2_b[0]) * wt2_b;
        acc2[1] += f64::from(f2_b[1]) * wt2_b;
        acc3[0] += f64::from(f3_b[0]) * wt3_b;
        acc3[1] += f64::from(f3_b[1]) * wt3_b;
    }
    if taps % 2 == 1 {
        let t = taps - 1;
        let wt0 = w0[t];
        let wt1 = w1[t];
        let wt2 = w2[t];
        let wt3 = w3[t];
        let f0 = s0[t];
        let f1 = s1[t];
        let f2 = s2[t];
        let f3 = s3[t];
        acc0[0] += f64::from(f0[0]) * wt0;
        acc0[1] += f64::from(f0[1]) * wt0;
        acc1[0] += f64::from(f1[0]) * wt1;
        acc1[1] += f64::from(f1[1]) * wt1;
        acc2[0] += f64::from(f2[0]) * wt2;
        acc2[1] += f64::from(f2[1]) * wt2;
        acc3[0] += f64::from(f3[0]) * wt3;
        acc3[1] += f64::from(f3[1]) * wt3;
    }
    [acc0, acc1, acc2, acc3]
}

/// Evaluates 4 interior v2 output frames in lockstep across `0..taps`,
/// interpolating adjacent phase rows per tap in exact left-to-right IEEE-754
/// accumulation order.
#[inline]
fn dot_v2_batch4(
    table: &[f64],
    source: &[[f32; 2]],
    row_starts: [usize; 4],
    source_offsets: [usize; 4],
    fractions: [f64; 4],
    taps: usize,
) -> [[f64; 2]; 4] {
    let w0_lo = &table[row_starts[0]..row_starts[0] + taps];
    let w0_hi = &table[row_starts[0] + taps..row_starts[0] + 2 * taps];
    let w1_lo = &table[row_starts[1]..row_starts[1] + taps];
    let w1_hi = &table[row_starts[1] + taps..row_starts[1] + 2 * taps];
    let w2_lo = &table[row_starts[2]..row_starts[2] + taps];
    let w2_hi = &table[row_starts[2] + taps..row_starts[2] + 2 * taps];
    let w3_lo = &table[row_starts[3]..row_starts[3] + taps];
    let w3_hi = &table[row_starts[3] + taps..row_starts[3] + 2 * taps];

    let [frac0, frac1, frac2, frac3] = fractions;
    let base = source_offsets[0];
    if source_offsets[1] == base + 1
        && source_offsets[2] == base + 2
        && source_offsets[3] == base + 3
    {
        let src = &source[base..base + taps + 3];
        let mut f0 = [f64::from(src[0][0]), f64::from(src[0][1])];
        let mut f1 = [f64::from(src[1][0]), f64::from(src[1][1])];
        let mut f2 = [f64::from(src[2][0]), f64::from(src[2][1])];
        let mut acc0 = [0.0_f64; 2];
        let mut acc1 = [0.0_f64; 2];
        let mut acc2 = [0.0_f64; 2];
        let mut acc3 = [0.0_f64; 2];
        let pairs = taps / 2;
        for pair in 0..pairs {
            let t0 = pair * 2;
            let t1 = t0 + 1;
            let raw3 = src[t0 + 3];
            let raw4 = src[t0 + 4];
            let f3 = [f64::from(raw3[0]), f64::from(raw3[1])];
            let f4 = [f64::from(raw4[0]), f64::from(raw4[1])];

            let wt0_a = w0_lo[t0] + (w0_hi[t0] - w0_lo[t0]) * frac0;
            let wt0_b = w0_lo[t1] + (w0_hi[t1] - w0_lo[t1]) * frac0;
            let wt1_a = w1_lo[t0] + (w1_hi[t0] - w1_lo[t0]) * frac1;
            let wt1_b = w1_lo[t1] + (w1_hi[t1] - w1_lo[t1]) * frac1;
            let wt2_a = w2_lo[t0] + (w2_hi[t0] - w2_lo[t0]) * frac2;
            let wt2_b = w2_lo[t1] + (w2_hi[t1] - w2_lo[t1]) * frac2;
            let wt3_a = w3_lo[t0] + (w3_hi[t0] - w3_lo[t0]) * frac3;
            let wt3_b = w3_lo[t1] + (w3_hi[t1] - w3_lo[t1]) * frac3;

            acc0[0] += f0[0] * wt0_a;
            acc0[1] += f0[1] * wt0_a;
            acc1[0] += f1[0] * wt1_a;
            acc1[1] += f1[1] * wt1_a;
            acc2[0] += f2[0] * wt2_a;
            acc2[1] += f2[1] * wt2_a;
            acc3[0] += f3[0] * wt3_a;
            acc3[1] += f3[1] * wt3_a;

            acc0[0] += f1[0] * wt0_b;
            acc0[1] += f1[1] * wt0_b;
            acc1[0] += f2[0] * wt1_b;
            acc1[1] += f2[1] * wt1_b;
            acc2[0] += f3[0] * wt2_b;
            acc2[1] += f3[1] * wt2_b;
            acc3[0] += f4[0] * wt3_b;
            acc3[1] += f4[1] * wt3_b;

            f0 = f2;
            f1 = f3;
            f2 = f4;
        }
        if taps % 2 == 1 {
            let t = taps - 1;
            let raw3 = src[t + 3];
            let f3 = [f64::from(raw3[0]), f64::from(raw3[1])];
            let wt0 = w0_lo[t] + (w0_hi[t] - w0_lo[t]) * frac0;
            let wt1 = w1_lo[t] + (w1_hi[t] - w1_lo[t]) * frac1;
            let wt2 = w2_lo[t] + (w2_hi[t] - w2_lo[t]) * frac2;
            let wt3 = w3_lo[t] + (w3_hi[t] - w3_lo[t]) * frac3;
            acc0[0] += f0[0] * wt0;
            acc0[1] += f0[1] * wt0;
            acc1[0] += f1[0] * wt1;
            acc1[1] += f1[1] * wt1;
            acc2[0] += f2[0] * wt2;
            acc2[1] += f2[1] * wt2;
            acc3[0] += f3[0] * wt3;
            acc3[1] += f3[1] * wt3;
        }
        return [acc0, acc1, acc2, acc3];
    }

    let s0 = &source[source_offsets[0]..source_offsets[0] + taps];
    let s1 = &source[source_offsets[1]..source_offsets[1] + taps];
    let s2 = &source[source_offsets[2]..source_offsets[2] + taps];
    let s3 = &source[source_offsets[3]..source_offsets[3] + taps];

    let mut acc0 = [0.0_f64; 2];
    let mut acc1 = [0.0_f64; 2];
    let mut acc2 = [0.0_f64; 2];
    let mut acc3 = [0.0_f64; 2];
    let pairs = taps / 2;
    for pair in 0..pairs {
        let t0 = pair * 2;
        let t1 = t0 + 1;

        let wt0_a = w0_lo[t0] + (w0_hi[t0] - w0_lo[t0]) * frac0;
        let wt0_b = w0_lo[t1] + (w0_hi[t1] - w0_lo[t1]) * frac0;
        let wt1_a = w1_lo[t0] + (w1_hi[t0] - w1_lo[t0]) * frac1;
        let wt1_b = w1_lo[t1] + (w1_hi[t1] - w1_lo[t1]) * frac1;
        let wt2_a = w2_lo[t0] + (w2_hi[t0] - w2_lo[t0]) * frac2;
        let wt2_b = w2_lo[t1] + (w2_hi[t1] - w2_lo[t1]) * frac2;
        let wt3_a = w3_lo[t0] + (w3_hi[t0] - w3_lo[t0]) * frac3;
        let wt3_b = w3_lo[t1] + (w3_hi[t1] - w3_lo[t1]) * frac3;

        let f0_a = s0[t0];
        let f1_a = s1[t0];
        let f2_a = s2[t0];
        let f3_a = s3[t0];
        acc0[0] += f64::from(f0_a[0]) * wt0_a;
        acc0[1] += f64::from(f0_a[1]) * wt0_a;
        acc1[0] += f64::from(f1_a[0]) * wt1_a;
        acc1[1] += f64::from(f1_a[1]) * wt1_a;
        acc2[0] += f64::from(f2_a[0]) * wt2_a;
        acc2[1] += f64::from(f2_a[1]) * wt2_a;
        acc3[0] += f64::from(f3_a[0]) * wt3_a;
        acc3[1] += f64::from(f3_a[1]) * wt3_a;

        let f0_b = s0[t1];
        let f1_b = s1[t1];
        let f2_b = s2[t1];
        let f3_b = s3[t1];
        acc0[0] += f64::from(f0_b[0]) * wt0_b;
        acc0[1] += f64::from(f0_b[1]) * wt0_b;
        acc1[0] += f64::from(f1_b[0]) * wt1_b;
        acc1[1] += f64::from(f1_b[1]) * wt1_b;
        acc2[0] += f64::from(f2_b[0]) * wt2_b;
        acc2[1] += f64::from(f2_b[1]) * wt2_b;
        acc3[0] += f64::from(f3_b[0]) * wt3_b;
        acc3[1] += f64::from(f3_b[1]) * wt3_b;
    }
    if taps % 2 == 1 {
        let t = taps - 1;
        let wt0 = w0_lo[t] + (w0_hi[t] - w0_lo[t]) * frac0;
        let wt1 = w1_lo[t] + (w1_hi[t] - w1_lo[t]) * frac1;
        let wt2 = w2_lo[t] + (w2_hi[t] - w2_lo[t]) * frac2;
        let wt3 = w3_lo[t] + (w3_hi[t] - w3_lo[t]) * frac3;
        let f0 = s0[t];
        let f1 = s1[t];
        let f2 = s2[t];
        let f3 = s3[t];
        acc0[0] += f64::from(f0[0]) * wt0;
        acc0[1] += f64::from(f0[1]) * wt0;
        acc1[0] += f64::from(f1[0]) * wt1;
        acc1[1] += f64::from(f1[1]) * wt1;
        acc2[0] += f64::from(f2[0]) * wt2;
        acc2[1] += f64::from(f2[1]) * wt2;
        acc3[0] += f64::from(f3[0]) * wt3;
        acc3[1] += f64::from(f3[1]) * wt3;
    }
    [acc0, acc1, acc2, acc3]
}

impl ResamplePlan {
    /// Source center, phase row and the fraction toward the next row for one
    /// output frame. v1 rounds to the nearest of its rows (fraction 0); v2
    /// floors to its row and interpolates by the exact rational remainder.
    fn position(&self, output_index: u64) -> Result<(u64, usize, f64), ImportError> {
        match self.kernel.version() {
            ResampleVersion::V1 => {
                let (center, phase) =
                    source_position(output_index, self.source_rate(), self.target_rate())?;
                Ok((center, phase, 0.0))
            }
            ResampleVersion::V2 => {
                let target = u128::from(self.target_rate());
                let position = u128::from(output_index)
                    .checked_mul(u128::from(self.source_rate()))
                    .ok_or(ImportError::Invalid("resampling position overflow"))?;
                let center = u64::try_from(position / target).map_err(|_| {
                    ImportError::Invalid("resampling position exceeds project range")
                })?;
                let scaled = (position % target)
                    .checked_mul(V2_PHASE_COUNT as u128)
                    .ok_or(ImportError::Invalid("resampling phase overflow"))?;
                // remainder < target, so the row is below V2_PHASE_COUNT.
                let row = (scaled / target) as usize;
                let fraction = (scaled % target) as f64 / target as f64;
                Ok((center, row, fraction))
            }
        }
    }
}

fn source_position(
    output_index: u64,
    source_rate: u32,
    target_rate: u32,
) -> Result<(u64, usize), ImportError> {
    let target_rate_u128 = u128::from(target_rate);
    let source_rate_u128 = u128::from(source_rate);
    let source_position = u128::from(output_index)
        .checked_mul(source_rate_u128)
        .ok_or(ImportError::Invalid("resampling position overflow"))?;
    let mut center = u64::try_from(source_position / target_rate_u128)
        .map_err(|_| ImportError::Invalid("resampling position exceeds project range"))?;
    let remainder = source_position % target_rate_u128;
    let phase_scaled = remainder
        .checked_mul(PHASE_COUNT as u128)
        .and_then(|value| value.checked_add(target_rate_u128 / 2))
        .ok_or(ImportError::Invalid("resampling phase overflow"))?
        / target_rate_u128;
    let phase_index = if phase_scaled >= PHASE_COUNT as u128 {
        center = center
            .checked_add(1)
            .ok_or(ImportError::Invalid("resampling position overflow"))?;
        0
    } else {
        phase_scaled as usize
    };
    Ok((center, phase_index))
}

fn validate_plan_dimensions(
    source_rate: u32,
    target_rate: u32,
    source_frames: u64,
    max_source_frames: u64,
    max_output_frames: u64,
) -> Result<u64, ImportError> {
    validate_rates(source_rate, target_rate)?;
    if source_frames == 0 {
        return Err(ImportError::Invalid("source audio must contain frames"));
    }
    if source_frames > max_source_frames {
        return Err(ImportError::LimitExceeded("source frames"));
    }
    let output_frames = converted_frame_count(source_frames, source_rate, target_rate)
        .map_err(|error| ImportError::Invalid(error.0))?;
    if output_frames > max_output_frames {
        return Err(ImportError::LimitExceeded("output frames"));
    }
    Ok(output_frames)
}

fn checked_sample(value: f64) -> Result<f32, ImportError> {
    if !value.is_finite() || value.abs() > f64::from(f32::MAX) {
        return Err(ImportError::Invalid(
            "resampled sample is non-finite or out of range",
        ));
    }
    let sample = value as f32;
    if !sample.is_finite() {
        return Err(ImportError::Invalid(
            "resampled sample is non-finite or out of range",
        ));
    }
    Ok(sample)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: ResampleLimits = ResampleLimits {
        max_source_frames: 100_000,
        max_output_frames: 200_000,
    };

    fn audio(rate: u32, frames: Vec<[f32; 2]>) -> Audio {
        Audio::new(rate, frames).expect("valid source audio")
    }

    fn sine(rate: u32, frames: usize, frequency: f64, right: bool) -> Audio {
        let samples = (0..frames)
            .map(|index| {
                let value = (std::f64::consts::TAU * frequency * index as f64 / f64::from(rate))
                    .sin() as f32
                    * 0.8;
                if right { [0.0, value] } else { [value, 0.0] }
            })
            .collect();
        audio(rate, samples)
    }

    fn amplitude(frames: &[[f32; 2]], rate: u32, frequency: f64, channel: usize) -> f64 {
        let start = 256;
        let end = frames.len() - 256;
        let count = (end - start) as f64;
        let (mut sine, mut cosine) = (0.0, 0.0);
        for (index, frame) in frames.iter().enumerate().take(end).skip(start) {
            let phase = std::f64::consts::TAU * frequency * index as f64 / f64::from(rate);
            sine += f64::from(frame[channel]) * phase.sin();
            cosine += f64::from(frame[channel]) * phase.cos();
        }
        2.0 * sine.hypot(cosine) / count
    }

    #[test]
    fn windowed_cancellable_conversion_matches_one_window_and_honours_cancel() {
        use std::sync::atomic::AtomicBool;
        // Several cancellation windows; the global phase must be continuous.
        let source = sine(44_100, 3 * CANCEL_CHECK_OUTPUT_FRAMES / 2, 997.0, false);
        let limits = ResampleLimits {
            max_source_frames: 1 << 20,
            max_output_frames: 1 << 20,
        };
        let running = AtomicBool::new(false);
        let windowed =
            resample_cancellable(&source, 48_000, limits, ResampleVersion::V1, &running).unwrap();
        let plan = ResamplePlan::with_kernel(
            ResampleKernel::with_version(44_100, 48_000, ResampleVersion::V1).unwrap(),
            source.frames().len() as u64,
            u64::MAX,
            u64::MAX,
            usize::MAX,
        )
        .unwrap();
        let mut whole = vec![[0.0; 2]; plan.output_frames() as usize];
        plan.render_window(0, source.frames(), 0, &mut whole)
            .unwrap();
        assert!(whole.len() > CANCEL_CHECK_OUTPUT_FRAMES);
        assert_eq!(windowed.frames(), whole.as_slice());
        let cancel = AtomicBool::new(true);
        assert!(matches!(
            resample_cancellable(&source, 48_000, limits, ResampleVersion::V1, &cancel),
            Err(ImportError::Cancelled)
        ));
    }

    #[test]
    fn kernel_table_stays_below_the_documented_cap_at_extreme_rate_ratio() {
        let kernel = ResampleKernel::new(192_000, 8_000).expect("extreme ratio kernel");
        assert!(kernel.table_payload_bytes() <= 13 * 1_024 * 1_024);
    }

    #[test]
    fn one_rate_pair_kernel_is_shared_across_many_source_plans() {
        let kernel = ResampleKernel::new(44_100, 48_000).expect("shared kernel");
        let kernel_bytes = kernel.table_payload_bytes();
        assert!(kernel_bytes > 0);
        let plans = (1..=100_u64)
            .map(|source_frames| {
                ResamplePlan::with_kernel(
                    kernel.clone(),
                    source_frames,
                    source_frames,
                    source_frames + 10,
                    usize::try_from(source_frames).expect("frame count fits usize") + 64,
                )
                .expect("bounded source plan")
            })
            .collect::<Vec<_>>();

        assert_eq!(plans.len(), 100);
        assert!(
            plans
                .iter()
                .all(|plan| std::sync::Arc::ptr_eq(&kernel.inner, &plan.kernel.inner))
        );
        assert_eq!(kernel.table_payload_bytes(), kernel_bytes);
        assert!(plans.iter().all(|plan| plan.source_rate() == 44_100));
        assert!(plans.iter().all(|plan| plan.target_rate() == 48_000));
        assert!(
            plans
                .iter()
                .all(|plan| { plan.control_kernel_data_layout() == kernel.control_data_layout() })
        );
    }

    #[test]
    fn shared_kernel_windows_match_resident_v1_conversion_bits() {
        let frames = (0..257)
            .map(|index| {
                [
                    ((index * 37 + 11) % 101) as f32 / 128.0 - 0.375,
                    ((index * 19 + 7) % 67) as f32 / 64.0 - 0.5,
                ]
            })
            .collect::<Vec<_>>();
        let source = audio(48_000, frames);
        let expected = resample(&source, 44_100, LIMITS).expect("resident conversion");
        let kernel = ResampleKernel::new(48_000, 44_100).expect("shared kernel");
        let plan = ResamplePlan::with_kernel(
            kernel,
            source.frames().len() as u64,
            100_000,
            200_000,
            200_000,
        )
        .expect("shared plan");
        let mut actual = vec![[0.0; 2]; expected.frames().len()];
        plan.render_window(0, source.frames(), 0, &mut actual)
            .expect("shared plan render");
        assert_eq!(actual.len(), expected.frames().len());
        for (actual, expected) in actual
            .iter()
            .flatten()
            .zip(expected.frames().iter().flatten())
        {
            assert_eq!(actual.to_bits(), expected.to_bits());
        }
    }

    #[test]
    fn shared_kernel_lives_until_the_last_plan_is_dropped() {
        let kernel = ResampleKernel::new(48_000, 44_100).expect("kernel");
        let weak = std::sync::Arc::downgrade(&kernel.inner);
        let plan =
            ResamplePlan::with_kernel(kernel.clone(), 48_000, 48_000, 44_100, 512).expect("plan");
        drop(kernel);
        assert!(weak.upgrade().is_some());
        drop(plan);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn identity_kernel_has_no_weight_payload_and_plan_rates_come_from_kernel() {
        let kernel = ResampleKernel::new(48_000, 48_000).expect("identity kernel");
        assert_eq!(kernel.table_payload_bytes(), 0);
        let plan = ResamplePlan::with_kernel(kernel.clone(), 16, 16, 16, 16).expect("plan");
        assert_eq!((plan.source_rate(), plan.target_rate()), (48_000, 48_000));
        assert!(std::sync::Arc::ptr_eq(&kernel.inner, &plan.kernel.inner));
    }

    #[test]
    fn shared_kernel_plan_rejects_source_and_output_budgets() {
        let kernel = ResampleKernel::new(44_100, 48_000).expect("kernel");
        assert!(matches!(
            ResamplePlan::with_kernel(kernel.clone(), 0, 100, 200, 128),
            Err(ImportError::Invalid("source audio must contain frames"))
        ));
        assert!(matches!(
            ResamplePlan::with_kernel(kernel.clone(), 101, 100, 200, 128),
            Err(ImportError::LimitExceeded("source frames"))
        ));
        assert!(matches!(
            ResamplePlan::with_kernel(kernel, 100, 100, 108, 128),
            Err(ImportError::LimitExceeded("output frames"))
        ));
        assert!(matches!(
            ResampleKernel::new(7_999, 48_000),
            Err(ImportError::Invalid(_))
        ));
    }

    #[test]
    fn identity_conversion_preserves_bits_and_shares_pcm_storage() {
        let source = audio(48_000, vec![[0.0, -0.0], [0.125, -0.75], [1.0, -1.0]]);
        let converted = resample(&source, 48_000, LIMITS).expect("identity conversion");
        assert_eq!(source.frames().as_ptr(), converted.frames().as_ptr());
        assert_eq!(source.frames().len(), converted.frames().len());
        for (source, converted) in source.frames().iter().zip(converted.frames()) {
            assert_eq!(source[0].to_bits(), converted[0].to_bits());
            assert_eq!(source[1].to_bits(), converted[1].to_bits());
        }
    }

    #[test]
    fn output_lengths_use_project_rounding_and_keep_tiny_sources_nonempty() {
        let source = audio(44_100, vec![[0.25, -0.25]; 441]);
        let converted = resample(&source, 48_000, LIMITS).expect("44.1 to 48 khz");
        assert_eq!(converted.frames().len(), 480);
        let tiny = audio(192_000, vec![[0.75, -0.75]]);
        let converted = resample(&tiny, 8_000, LIMITS).expect("tiny downsample");
        assert_eq!(converted.frames().len(), 1);
    }

    #[test]
    fn enforces_rate_and_source_output_frame_limits_before_filter_allocation() {
        let source = audio(48_000, vec![[0.0, 0.0]; 10]);
        assert!(matches!(
            resample(
                &source,
                48_000,
                ResampleLimits {
                    max_source_frames: 9,
                    max_output_frames: 10,
                }
            ),
            Err(ImportError::LimitExceeded("source frames"))
        ));
        assert!(matches!(
            resample(
                &source,
                96_000,
                ResampleLimits {
                    max_source_frames: 10,
                    max_output_frames: 19,
                }
            ),
            Err(ImportError::LimitExceeded("output frames"))
        ));
        let unsupported = audio(7_999, vec![[0.0, 0.0]; 2]);
        assert!(matches!(
            resample(&unsupported, 48_000, LIMITS),
            Err(ImportError::Invalid(
                "sample rates must be within 8000..192000 hz"
            ))
        ));
        assert!(matches!(
            resample(&source, 192_001, LIMITS),
            Err(ImportError::Invalid(
                "sample rates must be within 8000..192000 hz"
            ))
        ));
    }

    #[test]
    fn centered_impulse_keeps_its_expected_output_position() {
        let mut input = vec![[0.0, 0.0]; 256];
        input[128] = [1.0, -0.5];
        let converted = resample(&audio(48_000, input), 96_000, LIMITS).expect("upsample impulse");
        let peak = converted
            .frames()
            .iter()
            .enumerate()
            .max_by(|(_, left), (_, right)| left[0].abs().total_cmp(&right[0].abs()))
            .map(|(index, _)| index)
            .expect("peak");
        assert_eq!(peak, 256);
        let left = converted.frames()[256][0];
        let right = converted.frames()[256][1];
        assert!(left > 0.8);
        assert!((right / left + 0.5).abs() < 1.0e-6);
    }

    #[test]
    fn normalized_kernel_preserves_interior_dc_and_zero_pads_edges() {
        let source = audio(48_000, vec![[1.0, 1.0]; 1_000]);
        let converted = resample(&source, 96_000, LIMITS).expect("upsample dc");
        assert!(converted.frames()[0][0] < 0.99);
        for frame in &converted.frames()[128..1_872] {
            assert!((frame[0] - 1.0).abs() < 1.0e-5);
            assert!((frame[1] - 1.0).abs() < 1.0e-5);
        }
    }

    #[test]
    fn stereo_channels_remain_isolated() {
        let source = sine(44_100, 1_000, 1_000.0, false);
        let converted = resample(&source, 48_000, LIMITS).expect("resample left-only signal");
        assert!(converted.frames().iter().any(|frame| frame[0].abs() > 0.1));
        assert!(converted.frames().iter().all(|frame| frame[1] == 0.0));
    }

    #[test]
    fn downsampling_preserves_passband_and_rejects_alias_band() {
        let passband = resample(&sine(48_000, 48_000, 1_000.0, false), 16_000, LIMITS)
            .expect("downsample passband signal");
        let stopband = resample(&sine(48_000, 48_000, 12_000.0, false), 16_000, LIMITS)
            .expect("downsample stopband signal");
        let passband_amplitude = amplitude(passband.frames(), 16_000, 1_000.0, 0);
        let alias_amplitude = amplitude(stopband.frames(), 16_000, 4_000.0, 0);
        assert!(
            passband_amplitude > 0.79,
            "passband amplitude {passband_amplitude}"
        );
        assert!(
            alias_amplitude <= 1.0e-3,
            "alias amplitude {alias_amplitude}"
        );
    }

    #[test]
    fn non_integer_and_extreme_rate_conversions_remain_finite() {
        let non_integer =
            resample(&sine(44_100, 4_410, 997.0, true), 48_000, LIMITS).expect("44.1 to 48 khz");
        let extreme =
            resample(&sine(192_000, 4_096, 997.0, true), 8_000, LIMITS).expect("192 to 8 khz");
        assert!(
            non_integer
                .frames()
                .iter()
                .flatten()
                .all(|sample| sample.is_finite())
        );
        assert!(
            extreme
                .frames()
                .iter()
                .flatten()
                .all(|sample| sample.is_finite())
        );
    }

    #[test]
    fn non_finite_or_out_of_range_accumulators_are_rejected() {
        assert!(checked_sample(f64::INFINITY).is_err());
        assert!(checked_sample(f64::NAN).is_err());
        assert!(checked_sample(f64::from(f32::MAX) * 1.01).is_err());
        assert!(checked_sample(-f64::from(f32::MAX) * 1.01).is_err());
    }

    #[test]
    fn batched_interior_windows_match_single_frame_rendering_bit_for_bit() {
        for version in [ResampleVersion::V1, ResampleVersion::V2] {
            for (source_rate, target_rate, frame_count) in [
                (44_100, 48_000, 409),
                (48_000, 44_100, 413),
                (48_000, 16_000, 777),
            ] {
                let frames = (0..frame_count)
                    .map(|index| {
                        let t = index as f64 / f64::from(source_rate);
                        [
                            ((std::f64::consts::TAU * 997.0 * t).sin() * 0.7) as f32,
                            ((std::f64::consts::TAU * 1_501.0 * t).cos() * 0.6) as f32,
                        ]
                    })
                    .collect::<Vec<_>>();
                let kernel = ResampleKernel::with_version(source_rate, target_rate, version)
                    .expect("kernel");
                let plan = ResamplePlan::with_kernel(
                    kernel,
                    frames.len() as u64,
                    100_000,
                    200_000,
                    200_000,
                )
                .expect("plan");
                let output_len = plan.output_frames() as usize;
                let mut batched = vec![[0.0; 2]; output_len];
                plan.render_window(0, &frames, 0, &mut batched)
                    .expect("batched render");

                let mut single = vec![[0.0; 2]; output_len];
                for (index, slot) in single.iter_mut().enumerate() {
                    plan.render_window(0, &frames, index as u64, std::slice::from_mut(slot))
                        .expect("single-frame render");
                }
                for (index, (actual, expected)) in batched.iter().zip(single.iter()).enumerate() {
                    assert_eq!(
                        actual[0].to_bits(),
                        expected[0].to_bits(),
                        "{version:?} {source_rate}->{target_rate} frame {index} left mismatch"
                    );
                    assert_eq!(
                        actual[1].to_bits(),
                        expected[1].to_bits(),
                        "{version:?} {source_rate}->{target_rate} frame {index} right mismatch"
                    );
                }
            }
        }
    }
}
