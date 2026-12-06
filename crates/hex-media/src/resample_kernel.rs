//! Explicitly shared immutable storage for one resampling rate pair.
//!
//! **v1** (`SINC_CONVERSION_V1`): Hann-windowed sinc, base radius 32, cutoff
//! 0.94 of the lower Nyquist, 1,024 phase rows chosen by rounding. Its output
//! is pinned bit-for-bit and must never change.
//!
//! **v2**: Kaiser-windowed sinc designed for [`V2_STOPBAND_DB`] attenuation,
//! base radius 64, 512 phase rows plus a closing row, linearly interpolated
//! between adjacent rows by the exact rational phase. The transition band is
//! placed below the lower Nyquist so every frequency that would alias into the
//! output lies in the stopband. Measured limits live in `resample_quality_tests`.
use crate::ImportError;
use std::{fmt, sync::Arc};

pub(crate) const PHASE_COUNT: usize = 1_024;
pub(crate) const V2_PHASE_COUNT: usize = 512;
const BASE_SUPPORT_RADIUS: u64 = 32;
const V2_BASE_SUPPORT_RADIUS: u64 = 64;
/// Design attenuation for the v2 Kaiser window (dB).
pub const V2_STOPBAND_DB: f64 = 100.0;
const MAX_KERNEL_TABLE_BYTES: usize = 13 * 1_024 * 1_024;

/// Versioned sample-rate conversion law. Each version's output is fixed once
/// shipped. Callers must add saved-format support before persisting v2 media.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResampleVersion {
    V1,
    V2,
}

impl ResampleVersion {
    /// The conversion law a saved asset's `conversion_version` names.
    /// Identity assets never reach kernel weights, so they select v1, whose
    /// identity plan shares the input unchanged. Unknown versions refuse.
    pub fn for_conversion(conversion_version: u32) -> Result<Self, ImportError> {
        match conversion_version {
            hex_project::IDENTITY_CONVERSION | hex_project::SINC_CONVERSION_V1 => Ok(Self::V1),
            hex_project::SINC_CONVERSION_V2 => Ok(Self::V2),
            _ => Err(ImportError::Invalid("unsupported media conversion version")),
        }
    }
}

/// Cloneable, control-side handle to a prepared sinc kernel.
///
/// Clones share one immutable table. There is no global cache; callers decide
/// when to reuse a kernel and must keep its final drop off the audio callback.
#[derive(Clone)]
pub struct ResampleKernel {
    pub(crate) inner: Arc<KernelData>,
}

pub(crate) struct KernelData {
    pub(crate) source_rate: u32,
    pub(crate) target_rate: u32,
    pub(crate) version: ResampleVersion,
    pub(crate) radius: usize,
    pub(crate) taps: usize,
    pub(crate) weights: Vec<f64>,
}

impl fmt::Debug for ResampleKernel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResampleKernel")
            .field("source_rate", &self.source_rate())
            .field("target_rate", &self.target_rate())
            .field("version", &self.version())
            .field("table_payload_bytes", &self.table_payload_bytes())
            .finish()
    }
}

impl ResampleKernel {
    /// Bounded table allocation for one specific rate pair and saved law.
    /// The constructor uses these same dimensions and checks actual capacity.
    pub fn table_reservation_bytes(
        source_rate: u32,
        target_rate: u32,
        version: ResampleVersion,
    ) -> Result<usize, ImportError> {
        let (_, _, count) = Self::dimensions(source_rate, target_rate, version)?;
        Ok(count * std::mem::size_of::<f64>())
    }

    fn dimensions(
        source_rate: u32,
        target_rate: u32,
        version: ResampleVersion,
    ) -> Result<(usize, usize, usize), ImportError> {
        validate_rates(source_rate, target_rate)?;
        let (base_radius, rows) = match version {
            ResampleVersion::V1 => (BASE_SUPPORT_RADIUS, PHASE_COUNT),
            ResampleVersion::V2 => (V2_BASE_SUPPORT_RADIUS, V2_PHASE_COUNT + 1),
        };
        if source_rate == target_rate {
            return Ok((0, 0, 0));
        }
        let radius = support_radius(base_radius, source_rate, target_rate)?;
        let taps = radius
            .checked_mul(2)
            .and_then(|count| count.checked_add(1))
            .ok_or(ImportError::Invalid("resampling kernel size overflow"))?;
        let weight_count = rows
            .checked_mul(taps)
            .ok_or(ImportError::Invalid("resampling table size overflow"))?;
        let requested_bytes = weight_count
            .checked_mul(std::mem::size_of::<f64>())
            .ok_or(ImportError::Invalid("resampling table size overflow"))?;
        if requested_bytes > MAX_KERNEL_TABLE_BYTES {
            return Err(ImportError::LimitExceeded("resampling kernel table"));
        }
        Ok((radius, taps, weight_count))
    }

    /// Prepares the v1 table for one source/target rate pair.
    pub fn new(source_rate: u32, target_rate: u32) -> Result<Self, ImportError> {
        Self::with_version(source_rate, target_rate, ResampleVersion::V1)
    }

    /// Prepares the table of `version` for one source/target rate pair.
    pub fn with_version(
        source_rate: u32,
        target_rate: u32,
        version: ResampleVersion,
    ) -> Result<Self, ImportError> {
        let (radius, taps, weight_count) = Self::dimensions(source_rate, target_rate, version)?;
        let weights = if source_rate == target_rate {
            Vec::new()
        } else {
            let ratio = if target_rate < source_rate {
                f64::from(target_rate) / f64::from(source_rate)
            } else {
                1.0
            };
            let weights = match version {
                ResampleVersion::V1 => build_kernel_table(radius, taps, ratio, weight_count)?,
                ResampleVersion::V2 => build_v2_kernel_table(radius, taps, ratio, weight_count)?,
            };
            if weights.capacity() > weight_count {
                return Err(ImportError::LimitExceeded("resampling kernel table"));
            }
            weights
        };
        Ok(Self {
            inner: Arc::new(KernelData {
                source_rate,
                target_rate,
                version,
                radius,
                taps,
                weights,
            }),
        })
    }

    pub fn source_rate(&self) -> u32 {
        self.inner.source_rate
    }

    pub fn target_rate(&self) -> u32 {
        self.inner.target_rate
    }

    pub fn version(&self) -> ResampleVersion {
        self.inner.version
    }

    /// Source frames read on each side of an output frame's center (already
    /// scaled for downsampling); callers size source halos from this.
    pub fn support_radius(&self) -> usize {
        self.inner.radius
    }

    /// Actual capacity of the immutable f64 weight allocation, excluding Arc metadata.
    pub fn table_payload_bytes(&self) -> usize {
        self.inner.weights.capacity() * std::mem::size_of::<f64>()
    }
}

pub(crate) fn validate_rates(source_rate: u32, target_rate: u32) -> Result<(), ImportError> {
    if !crate::is_supported_media_sample_rate(source_rate)
        || !crate::is_supported_media_sample_rate(target_rate)
    {
        return Err(ImportError::Invalid(
            "sample rates must be within 8000..192000 hz",
        ));
    }
    Ok(())
}

fn support_radius(base: u64, source_rate: u32, target_rate: u32) -> Result<usize, ImportError> {
    let radius = if target_rate >= source_rate {
        base
    } else {
        let numerator = base
            .checked_mul(u64::from(source_rate))
            .ok_or(ImportError::Invalid("resampling support radius overflow"))?;
        numerator.div_ceil(u64::from(target_rate))
    };
    usize::try_from(radius)
        .map_err(|_| ImportError::Invalid("resampling support radius exceeds addressable range"))
}

fn normalize_row(row: &mut [f64]) -> Result<(), ImportError> {
    let sum: f64 = row.iter().copied().sum();
    if !sum.is_finite() || sum.abs() < f64::EPSILON {
        return Err(ImportError::Invalid(
            "resampling kernel cannot be normalized",
        ));
    }
    for weight in row {
        *weight /= sum;
    }
    Ok(())
}

fn mirror_row(weights: &mut [f64], source_start: usize, mirror_start: usize, taps: usize) {
    weights[mirror_start] = 0.0;
    for tap_index in 1..taps {
        weights[mirror_start + tap_index] = weights[source_start + (taps - tap_index)];
    }
}

fn gcd_u32(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

fn fill_v1_unnormalized_row(
    row: &mut [f64],
    phase_index: usize,
    radius: usize,
    cutoff_nyquist: f64,
) -> Result<(), ImportError> {
    let phase = phase_index as f64 / PHASE_COUNT as f64;
    let radius_f64 = radius as f64;
    let radius_i64 = radius as i64;
    for (tap_index, slot) in row.iter_mut().enumerate() {
        let offset = tap_index as i64 - radius_i64;
        let distance = offset as f64 - phase;
        let weight = if distance.abs() < radius_f64 {
            let window = 0.5 * (1.0 + (std::f64::consts::PI * distance / radius_f64).cos());
            cutoff_nyquist * sinc(cutoff_nyquist * distance) * window
        } else {
            0.0
        };
        if !weight.is_finite() {
            return Err(ImportError::Invalid("resampling kernel is non-finite"));
        }
        *slot = weight;
    }
    Ok(())
}

fn fill_v2_unnormalized_row(
    row: &mut [f64],
    phase_index: usize,
    radius: usize,
    beta: f64,
    cutoff_nyquist: f64,
    normalizer: f64,
) -> Result<(), ImportError> {
    let phase = phase_index as f64 / V2_PHASE_COUNT as f64;
    let radius_f64 = radius as f64;
    let radius_i64 = radius as i64;
    for (tap_index, slot) in row.iter_mut().enumerate() {
        let offset = tap_index as i64 - radius_i64;
        let distance = offset as f64 - phase;
        let relative = distance / radius_f64;
        let weight = if relative.abs() < 1.0 {
            let window = bessel_i0(beta * (1.0 - relative * relative).sqrt()) / normalizer;
            cutoff_nyquist * sinc(cutoff_nyquist * distance) * window
        } else {
            0.0
        };
        if !weight.is_finite() {
            return Err(ImportError::Invalid("resampling kernel is non-finite"));
        }
        *slot = weight;
    }
    Ok(())
}

fn copy_mirrored_row(source: &[f64], dest: &mut [f64]) {
    let taps = source.len();
    dest[0] = 0.0;
    for tap_index in 1..taps {
        dest[tap_index] = source[taps - tap_index];
    }
}

/// Ephemeral packed weight table storing only the phase rows reachable for a
/// specific `(source_rate, target_rate, version, output_frames)` conversion.
/// Every stored row is bit-identical to the corresponding row of [`ResampleKernel`].
pub(crate) struct CompactResampleKernel {
    pub(crate) source_rate: u32,
    pub(crate) target_rate: u32,
    pub(crate) version: ResampleVersion,
    pub(crate) radius: usize,
    pub(crate) taps: usize,
    pub(crate) row_starts: Vec<usize>,
    pub(crate) weights: Vec<f64>,
}

impl CompactResampleKernel {
    pub(crate) fn for_output(
        source_rate: u32,
        target_rate: u32,
        version: ResampleVersion,
        output_frames: u64,
    ) -> Result<Self, ImportError> {
        validate_rates(source_rate, target_rate)?;
        if source_rate == target_rate {
            return Ok(Self {
                source_rate,
                target_rate,
                version,
                radius: 0,
                taps: 0,
                row_starts: Vec::new(),
                weights: Vec::new(),
            });
        }
        let (base_radius, rows) = match version {
            ResampleVersion::V1 => (BASE_SUPPORT_RADIUS, PHASE_COUNT),
            ResampleVersion::V2 => (V2_BASE_SUPPORT_RADIUS, V2_PHASE_COUNT + 1),
        };
        let ratio = if target_rate < source_rate {
            f64::from(target_rate) / f64::from(source_rate)
        } else {
            1.0
        };
        let radius = support_radius(base_radius, source_rate, target_rate)?;
        let taps = radius
            .checked_mul(2)
            .and_then(|count| count.checked_add(1))
            .ok_or(ImportError::Invalid("resampling kernel size overflow"))?;
        let full_weight_count = rows
            .checked_mul(taps)
            .ok_or(ImportError::Invalid("resampling table size overflow"))?;
        let full_requested_bytes = full_weight_count
            .checked_mul(std::mem::size_of::<f64>())
            .ok_or(ImportError::Invalid("resampling table size overflow"))?;
        if full_requested_bytes > MAX_KERNEL_TABLE_BYTES {
            return Err(ImportError::LimitExceeded("resampling kernel table"));
        }

        let used = reachable_phase_rows(source_rate, target_rate, version, output_frames);
        let mut row_starts = vec![usize::MAX; rows];
        let mut used_rows = 0_usize;
        for (phase, &is_used) in used.iter().enumerate() {
            if is_used {
                row_starts[phase] = used_rows * taps;
                used_rows += 1;
            }
        }
        let compact_weight_count = used_rows
            .checked_mul(taps)
            .ok_or(ImportError::Invalid("resampling table size overflow"))?;
        let mut weights = Vec::new();
        weights
            .try_reserve_exact(compact_weight_count)
            .map_err(|_| ImportError::AllocationFailed)?;
        weights.resize(compact_weight_count, 0.0);
        let allocated_bytes = weights
            .capacity()
            .checked_mul(std::mem::size_of::<f64>())
            .ok_or(ImportError::Invalid("resampling table size overflow"))?;
        if allocated_bytes > MAX_KERNEL_TABLE_BYTES {
            return Err(ImportError::LimitExceeded("resampling kernel table"));
        }

        match version {
            ResampleVersion::V1 => {
                populate_compact_v1_weights(radius, taps, ratio, &row_starts, &mut weights)?;
            }
            ResampleVersion::V2 => {
                populate_compact_v2_weights(radius, taps, ratio, &row_starts, &mut weights)?;
            }
        }
        Ok(Self {
            source_rate,
            target_rate,
            version,
            radius,
            taps,
            row_starts,
            weights,
        })
    }
}

fn reachable_phase_rows(
    source_rate: u32,
    target_rate: u32,
    version: ResampleVersion,
    output_frames: u64,
) -> Vec<bool> {
    let rows = match version {
        ResampleVersion::V1 => PHASE_COUNT,
        ResampleVersion::V2 => V2_PHASE_COUNT + 1,
    };
    let g = gcd_u32(source_rate, target_rate);
    let period = u64::from(target_rate / g);
    if output_frames >= period && period >= (rows as u64) * 2 {
        return vec![true; rows];
    }
    let mut used = vec![false; rows];
    let target_u64 = u64::from(target_rate);
    let half_target = target_u64 / 2;
    let mark = |used: &mut [bool], rem: u64| match version {
        ResampleVersion::V1 => {
            let scaled = (rem * PHASE_COUNT as u64 + half_target) / target_u64;
            let phase = if scaled >= PHASE_COUNT as u64 {
                0
            } else {
                scaled as usize
            };
            used[phase] = true;
        }
        ResampleVersion::V2 => {
            let phase = ((rem * V2_PHASE_COUNT as u64) / target_u64) as usize;
            used[phase] = true;
            used[phase + 1] = true;
        }
    };
    if output_frames >= period {
        let g_u64 = u64::from(g);
        for k in 0..period {
            mark(&mut used, k * g_u64);
        }
    } else {
        let step_rem = u64::from(source_rate) % target_u64;
        let mut rem = 0_u64;
        for _ in 0..output_frames {
            mark(&mut used, rem);
            rem += step_rem;
            if rem >= target_u64 {
                rem -= target_u64;
            }
        }
    }
    used
}

fn populate_compact_v1_weights(
    radius: usize,
    taps: usize,
    ratio: f64,
    row_starts: &[usize],
    weights: &mut [f64],
) -> Result<(), ImportError> {
    let cutoff_nyquist = 0.94 * ratio;
    let half_phases = PHASE_COUNT / 2;
    let mut scratch = vec![0.0_f64; taps];
    for phase_index in 0..=half_phases {
        let direct_start = row_starts[phase_index];
        let mirror_start = if phase_index > 0 && phase_index < half_phases {
            row_starts[PHASE_COUNT - phase_index]
        } else {
            usize::MAX
        };
        if direct_start == usize::MAX && mirror_start == usize::MAX {
            continue;
        }
        fill_v1_unnormalized_row(&mut scratch, phase_index, radius, cutoff_nyquist)?;
        if mirror_start != usize::MAX {
            let dest = &mut weights[mirror_start..mirror_start + taps];
            copy_mirrored_row(&scratch, dest);
            normalize_row(dest)?;
        }
        if direct_start != usize::MAX {
            let dest = &mut weights[direct_start..direct_start + taps];
            dest.copy_from_slice(&scratch);
            normalize_row(dest)?;
        }
    }
    Ok(())
}

fn populate_compact_v2_weights(
    radius: usize,
    taps: usize,
    ratio: f64,
    row_starts: &[usize],
    weights: &mut [f64],
) -> Result<(), ImportError> {
    let beta = 0.1102 * (V2_STOPBAND_DB - 8.7);
    let transition = (V2_STOPBAND_DB - 7.95) / (2.285 * 2.0 * radius as f64 * std::f64::consts::PI);
    let cutoff_nyquist = ratio - transition / 2.0;
    if cutoff_nyquist.is_nan() || cutoff_nyquist <= 0.0 {
        return Err(ImportError::Invalid("resampling kernel cutoff is empty"));
    }
    let normalizer = bessel_i0(beta);
    let half_phases = V2_PHASE_COUNT / 2;
    let mut scratch = vec![0.0_f64; taps];
    for phase_index in 0..=half_phases {
        let direct_start = row_starts[phase_index];
        let closing_start = if phase_index == 0 {
            row_starts[V2_PHASE_COUNT]
        } else {
            usize::MAX
        };
        let mirror_start = if phase_index > 0 && phase_index < half_phases {
            row_starts[V2_PHASE_COUNT - phase_index]
        } else {
            usize::MAX
        };
        if direct_start == usize::MAX && closing_start == usize::MAX && mirror_start == usize::MAX {
            continue;
        }
        fill_v2_unnormalized_row(
            &mut scratch,
            phase_index,
            radius,
            beta,
            cutoff_nyquist,
            normalizer,
        )?;
        if closing_start != usize::MAX {
            let dest = &mut weights[closing_start..closing_start + taps];
            dest[0] = 0.0;
            dest[1..taps].copy_from_slice(&scratch[..taps - 1]);
            normalize_row(dest)?;
        } else if mirror_start != usize::MAX {
            let dest = &mut weights[mirror_start..mirror_start + taps];
            copy_mirrored_row(&scratch, dest);
            normalize_row(dest)?;
        }
        if direct_start != usize::MAX {
            let dest = &mut weights[direct_start..direct_start + taps];
            dest.copy_from_slice(&scratch);
            normalize_row(dest)?;
        }
    }
    Ok(())
}

fn build_kernel_table(
    radius: usize,
    taps: usize,
    ratio: f64,
    weight_count: usize,
) -> Result<Vec<f64>, ImportError> {
    // c is normalized to Nyquist; with normalized sinc, the cycles/sample cutoff is c / 2.
    let cutoff_nyquist = 0.94 * ratio;
    let mut weights = Vec::new();
    weights
        .try_reserve_exact(weight_count)
        .map_err(|_| ImportError::AllocationFailed)?;
    weights.resize(weight_count, 0.0);
    // `PHASE_COUNT` is a power of two, so `1 - k / PHASE_COUNT == (PHASE_COUNT - k) / PHASE_COUNT`
    // is exact in IEEE-754 and `distance(mirror, tap) == -distance(phase, taps - tap)`.
    // Because both Hann window and sinc are even, compute only `0..=PHASE_COUNT / 2`,
    // mirror-fill the upper half, and normalize every row in ascending tap order.
    let half_phases = PHASE_COUNT / 2;
    for phase_index in 0..=half_phases {
        let row_start = phase_index * taps;
        fill_v1_unnormalized_row(
            &mut weights[row_start..row_start + taps],
            phase_index,
            radius,
            cutoff_nyquist,
        )?;
        if phase_index > 0 && phase_index < half_phases {
            let mirror_start = (PHASE_COUNT - phase_index) * taps;
            mirror_row(&mut weights, row_start, mirror_start, taps);
            normalize_row(&mut weights[mirror_start..mirror_start + taps])?;
        }
        normalize_row(&mut weights[row_start..row_start + taps])?;
    }
    Ok(weights)
}

/// Kaiser-windowed sinc rows for phases `0, 1/P, .., 1` (P = [`V2_PHASE_COUNT`]);
/// the closing row lets the renderer interpolate every fractional phase.
fn build_v2_kernel_table(
    radius: usize,
    taps: usize,
    ratio: f64,
    weight_count: usize,
) -> Result<Vec<f64>, ImportError> {
    let beta = 0.1102 * (V2_STOPBAND_DB - 8.7);
    // Kaiser estimate of the transition width for 2 * radius taps, as a
    // fraction of the source Nyquist, placed wholly below the lower Nyquist.
    let transition = (V2_STOPBAND_DB - 7.95) / (2.285 * 2.0 * radius as f64 * std::f64::consts::PI);
    let cutoff_nyquist = ratio - transition / 2.0;
    if cutoff_nyquist.is_nan() || cutoff_nyquist <= 0.0 {
        return Err(ImportError::Invalid("resampling kernel cutoff is empty"));
    }
    let normalizer = bessel_i0(beta);
    let mut weights = Vec::new();
    weights
        .try_reserve_exact(weight_count)
        .map_err(|_| ImportError::AllocationFailed)?;
    weights.resize(weight_count, 0.0);
    let half_phases = V2_PHASE_COUNT / 2;
    for phase_index in 0..=half_phases {
        let row_start = phase_index * taps;
        fill_v2_unnormalized_row(
            &mut weights[row_start..row_start + taps],
            phase_index,
            radius,
            beta,
            cutoff_nyquist,
            normalizer,
        )?;
        if phase_index == 0 {
            // Closing row (`phase = 1.0`) is row `0` shifted right by one tap
            // (with tap 0 outside support and tap `taps - 1` of row 0 equal to 0).
            let closing_start = V2_PHASE_COUNT * taps;
            weights[closing_start] = 0.0;
            for tap_index in 1..taps {
                weights[closing_start + tap_index] = weights[row_start + tap_index - 1];
            }
            normalize_row(&mut weights[closing_start..closing_start + taps])?;
        } else if phase_index < half_phases {
            let mirror_start = (V2_PHASE_COUNT - phase_index) * taps;
            mirror_row(&mut weights, row_start, mirror_start, taps);
            normalize_row(&mut weights[mirror_start..mirror_start + taps])?;
        }
        normalize_row(&mut weights[row_start..row_start + taps])?;
    }
    Ok(weights)
}

/// Zeroth-order modified Bessel function of the first kind, by its power series.
fn bessel_i0(x: f64) -> f64 {
    let quarter = x * x / 4.0;
    let mut term = 1.0_f64;
    let mut sum = 1.0_f64;
    for k in 1..64 {
        term *= quarter / (k * k) as f64;
        sum += term;
        if term < sum * 1.0e-17 {
            break;
        }
    }
    sum
}

fn sinc(value: f64) -> f64 {
    if value.abs() < 1.0e-12 {
        1.0
    } else {
        let angle = std::f64::consts::PI * value;
        angle.sin() / angle
    }
}

/// Real sized owner payload and actual Vec backing, not allocator/Arc overhead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResampleKernelDataLayout {
    pub owner_payload_bytes: usize,
    pub owner_payload_alignment: usize,
    pub weight_capacity: usize,
    pub weight_element_bytes: usize,
}
impl ResampleKernel {
    /// Fixed sized DATA payload for one constructor kernel allocation, excluding
    /// its separately bounded table and opaque Arc/allocator metadata.
    pub const fn owner_payload_bytes() -> usize {
        std::mem::size_of::<KernelData>()
    }
    /// Constructor table ceiling used before any source worker starts.
    pub const fn max_table_payload_bytes() -> usize {
        MAX_KERNEL_TABLE_BYTES
    }
    pub fn control_data_layout(&self) -> ResampleKernelDataLayout {
        let KernelData {
            source_rate: _,
            target_rate: _,
            version: _,
            radius: _,
            taps: _,
            weights,
        } = self.inner.as_ref();
        ResampleKernelDataLayout {
            owner_payload_bytes: std::mem::size_of::<KernelData>(),
            owner_payload_alignment: std::mem::align_of::<KernelData>(),
            weight_capacity: weights.capacity(),
            weight_element_bytes: std::mem::size_of::<f64>(),
        }
    }
    pub fn shares_allocation_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symmetric_v1_and_v2_tables_are_bit_identical_to_direct_row_generation() {
        for (source_rate, target_rate) in [(44_100, 48_000), (48_000, 44_100), (48_000, 16_000)] {
            let ratio = if target_rate < source_rate {
                f64::from(target_rate) / f64::from(source_rate)
            } else {
                1.0
            };

            let v1 = ResampleKernel::with_version(source_rate, target_rate, ResampleVersion::V1)
                .unwrap();
            let r1 = v1.inner.radius;
            let t1 = v1.inner.taps;
            let cutoff1 = 0.94 * ratio;
            for phase_index in 0..PHASE_COUNT {
                let phase = phase_index as f64 / PHASE_COUNT as f64;
                let mut row = Vec::with_capacity(t1);
                let mut sum = 0.0_f64;
                for tap_index in 0..t1 {
                    let distance = (tap_index as i64 - r1 as i64) as f64 - phase;
                    let w = if distance.abs() < r1 as f64 {
                        let win = 0.5 * (1.0 + (std::f64::consts::PI * distance / r1 as f64).cos());
                        cutoff1 * sinc(cutoff1 * distance) * win
                    } else {
                        0.0
                    };
                    sum += w;
                    row.push(w);
                }
                for (tap_index, expected) in row.into_iter().enumerate() {
                    let actual = v1.inner.weights[phase_index * t1 + tap_index];
                    assert_eq!(
                        actual.to_bits(),
                        (expected / sum).to_bits(),
                        "V1 {source_rate}->{target_rate} phase={phase_index} tap={tap_index}"
                    );
                }
            }

            let v2 = ResampleKernel::with_version(source_rate, target_rate, ResampleVersion::V2)
                .unwrap();
            let r2 = v2.inner.radius;
            let t2 = v2.inner.taps;
            let beta = 0.1102 * (V2_STOPBAND_DB - 8.7);
            let transition =
                (V2_STOPBAND_DB - 7.95) / (2.285 * 2.0 * r2 as f64 * std::f64::consts::PI);
            let cutoff2 = ratio - transition / 2.0;
            let normalizer = bessel_i0(beta);
            for phase_index in 0..=V2_PHASE_COUNT {
                let phase = phase_index as f64 / V2_PHASE_COUNT as f64;
                let mut row = Vec::with_capacity(t2);
                let mut sum = 0.0_f64;
                for tap_index in 0..t2 {
                    let distance = (tap_index as i64 - r2 as i64) as f64 - phase;
                    let relative = distance / r2 as f64;
                    let w = if relative.abs() < 1.0 {
                        let win = bessel_i0(beta * (1.0 - relative * relative).sqrt()) / normalizer;
                        cutoff2 * sinc(cutoff2 * distance) * win
                    } else {
                        0.0
                    };
                    sum += w;
                    row.push(w);
                }
                for (tap_index, expected) in row.into_iter().enumerate() {
                    let actual = v2.inner.weights[phase_index * t2 + tap_index];
                    assert_eq!(
                        actual.to_bits(),
                        (expected / sum).to_bits(),
                        "V2 {source_rate}->{target_rate} phase={phase_index} tap={tap_index}"
                    );
                }
            }
        }
    }
}
