//! Plan validation, required source ranges, and reader-backed window dispatch.
use super::*;
use crate::resample_kernel::{PHASE_COUNT, V2_PHASE_COUNT, validate_rates};
use hex_project::converted_frame_count;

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

    pub(super) fn check_output_range(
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
