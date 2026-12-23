//! Canonical stereo physical onset detector shared by `detect_transients`,
//! resident `beats::render`, and streaming `SequentialBeats`.
//!
//! Combines a fast stereo energy-spike tracker with a 4-band stereo spectral flux
//! and phase-error detector plus sample-level innovation refinement, using only
//! bounded per-step scratch and no full-file side buffer.
use super::*;
use crate::beats_sequential::checkpoint::{prepare_vec_within, reserve_vec_for_copy};
use crate::fft::{self, Complex};
use std::ops::Range;

pub(crate) const MAX_DETECTED_TRANSIENTS: usize = MAX_MAP_SEGMENTS;
pub(crate) const MAX_CACHED_LOOP_REGION: u64 = 262_144;
const ENERGY_CHUNK_FRAMES: u64 = 4_096;
const MAX_SPECTRAL_HOPS_PER_STEP: usize = 8;

pub(super) fn separation(sample_rate: u32) -> u64 {
    u64::from((sample_rate / 1000).max(1))
}

pub(crate) fn fft_length(rate: u32) -> usize {
    ((rate as usize * 16 / 1000).next_power_of_two()).clamp(128, 4096)
}

pub(super) fn scratch(rate: u32) -> usize {
    let n = fft_length(rate);
    // One FFT/window, two generations of stereo complex bins, and one bounded frame window.
    n * (std::mem::size_of::<Complex>()
        + std::mem::size_of::<f64>()
        + std::mem::size_of::<[f64; 2]>())
        + (n / 2 + 1) * std::mem::size_of::<[Complex; 2]>() * 2
}

fn band_ranges(sample_rate: u32, n: usize, bins: usize) -> [(usize, Range<usize>); 4] {
    let hz_per_bin = f64::from(sample_rate) / n as f64;
    let mut band_end = [bins; 3];
    for (slot, cutoff) in band_end.iter_mut().zip([200.0_f64, 2_000.0, 6_000.0]) {
        *slot = (0..bins)
            .find(|&bin| bin as f64 * hz_per_bin >= cutoff)
            .unwrap_or(bins);
    }
    [
        (0, 0..band_end[0]),
        (1, band_end[0]..band_end[1]),
        (2, band_end[1]..band_end[2]),
        (3, band_end[2]..bins),
    ]
}

#[derive(Clone, Copy, Default)]
struct ScannerState {
    boundary_attack: Option<bool>,
    energy_warmup_done: bool,
    energy_slow: f64,
    energy_last: Option<u64>,
    energy_pos: u64,
    spec_mean: [f64; 4],
    spec_deviation: [f64; 4],
    spec_last_score: f64,
    spec_before_score: f64,
    spec_center: u64,
    spec_count: u64,
    region_complete: bool,
    evicted: bool,
}

#[derive(Clone)]
pub(crate) struct OnsetScannerCheckpoint {
    state: ScannerState,
    spec_previous: Vec<[Complex; 2]>,
    spec_older: Vec<[Complex; 2]>,
    onsets: Vec<u64>,
}

impl OnsetScannerCheckpoint {
    pub(crate) fn backing_bytes(&self) -> Option<usize> {
        let complex_pair = std::mem::size_of::<[Complex; 2]>();
        self.spec_previous
            .capacity()
            .checked_mul(complex_pair)?
            .checked_add(self.spec_older.capacity().checked_mul(complex_pair)?)?
            .checked_add(
                self.onsets
                    .capacity()
                    .checked_mul(std::mem::size_of::<u64>())?,
            )
    }
}

pub(crate) struct OnsetScanner {
    sample_rate: u32,
    region_length: u64,
    looping: bool,
    resident_limit: Option<usize>,
    separation: u64,
    n: usize,
    half: usize,
    bins: usize,
    hop: usize,
    bands: [(usize, Range<usize>); 4],
    window: Vec<f64>,
    fft_buf: Vec<Complex>,
    spec_previous: Vec<[Complex; 2]>,
    spec_older: Vec<[Complex; 2]>,
    onsets: Vec<u64>,
    state: ScannerState,
}

impl OnsetScanner {
    pub(crate) fn new(sample_rate: u32, region_length: u64, looping: bool) -> Result<Self, Error> {
        Self::new_inner(sample_rate, region_length, looping, true, None)
    }

    pub(super) fn new_resident(
        sample_rate: u32,
        region_length: u64,
        looping: bool,
        seed_zero: bool,
        limit: usize,
    ) -> Result<Self, Error> {
        Self::new_inner(sample_rate, region_length, looping, seed_zero, Some(limit))
    }

    fn new_inner(
        sample_rate: u32,
        region_length: u64,
        looping: bool,
        seed_zero: bool,
        resident_limit: Option<usize>,
    ) -> Result<Self, Error> {
        let n = fft_length(sample_rate);
        let half = n / 2;
        let bins = half + 1;
        let hop = n / 4;

        let mut window = buffer(n, 0.0_f64)?;
        for (i, value) in window.iter_mut().enumerate() {
            *value = 0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / (n - 1) as f64).cos();
        }
        let mut onsets = Vec::new();
        onsets
            .try_reserve_exact(resident_limit.unwrap_or(64))
            .map_err(|_| Error::Allocation)?;
        if seed_zero {
            onsets.push(0);
        }
        Ok(Self {
            sample_rate,
            region_length,
            looping,
            resident_limit,
            separation: separation(sample_rate),
            n,
            half,
            bins,
            hop,
            bands: band_ranges(sample_rate, n, bins),
            window,
            fft_buf: buffer(n, Complex::default())?,
            spec_previous: buffer(bins, [Complex::default(); 2])?,
            spec_older: buffer(bins, [Complex::default(); 2])?,
            onsets,
            state: ScannerState::default(),
        })
    }

    pub(crate) fn backing_bytes(&self) -> Option<usize> {
        let complex_pair = std::mem::size_of::<[Complex; 2]>();
        self.window
            .capacity()
            .checked_mul(std::mem::size_of::<f64>())?
            .checked_add(
                self.fft_buf
                    .capacity()
                    .checked_mul(std::mem::size_of::<Complex>())?,
            )?
            .checked_add(self.spec_previous.capacity().checked_mul(complex_pair)?)?
            .checked_add(self.spec_older.capacity().checked_mul(complex_pair)?)?
            .checked_add(
                self.onsets
                    .capacity()
                    .checked_mul(std::mem::size_of::<u64>())?,
            )
    }

    pub(crate) fn checkpoint(&self, budget: usize) -> Result<OnsetScannerCheckpoint, Error> {
        let complex_pair = std::mem::size_of::<[Complex; 2]>();
        let needed = self
            .bins
            .checked_mul(complex_pair)
            .and_then(|v| v.checked_mul(2))
            .and_then(|v| {
                self.onsets
                    .len()
                    .checked_mul(std::mem::size_of::<u64>())
                    .and_then(|o| v.checked_add(o))
            })
            .ok_or(Error::ScratchLimit)?;
        if needed > budget {
            return Err(Error::ScratchLimit);
        }
        let mut spec_previous = buffer(self.bins, [Complex::default(); 2])?;
        let mut spec_older = buffer(self.bins, [Complex::default(); 2])?;
        spec_previous.copy_from_slice(&self.spec_previous);
        spec_older.copy_from_slice(&self.spec_older);
        let mut onsets = Vec::new();
        onsets
            .try_reserve_exact(self.onsets.len())
            .map_err(|_| Error::Allocation)?;
        onsets.extend_from_slice(&self.onsets);
        let cp = OnsetScannerCheckpoint {
            state: self.state,
            spec_previous,
            spec_older,
            onsets,
        };
        if cp.backing_bytes().is_none_or(|b| b > budget) {
            return Err(Error::ScratchLimit);
        }
        Ok(cp)
    }

    pub(crate) fn prepare_refresh_onsets(
        &self,
        cp: &OnsetScannerCheckpoint,
        budget: usize,
    ) -> Result<(Option<Vec<u64>>, usize), Error> {
        if cp.spec_previous.len() != self.bins || cp.spec_older.len() != self.bins {
            return Err(Error::Invalid("incompatible beats onset checkpoint"));
        }
        let complex_pair = std::mem::size_of::<[Complex; 2]>();
        let fixed_bytes = cp
            .spec_previous
            .capacity()
            .checked_mul(complex_pair)
            .and_then(|v| v.checked_add(cp.spec_older.capacity().checked_mul(complex_pair)?))
            .ok_or(Error::ScratchLimit)?;
        let rem = budget.checked_sub(fixed_bytes).ok_or(Error::ScratchLimit)?;
        let (replacement, vec_bytes) = prepare_vec_within(&self.onsets, cp.onsets.capacity(), rem)?;
        Ok((
            replacement,
            fixed_bytes
                .checked_add(vec_bytes)
                .ok_or(Error::ScratchLimit)?,
        ))
    }

    pub(crate) fn commit_refresh(
        &self,
        cp: &mut OnsetScannerCheckpoint,
        replacement_onsets: Option<Vec<u64>>,
    ) {
        cp.state = self.state;
        cp.spec_previous.copy_from_slice(&self.spec_previous);
        cp.spec_older.copy_from_slice(&self.spec_older);
        match replacement_onsets {
            Some(fresh) => cp.onsets = fresh,
            None => {
                cp.onsets.clear();
                cp.onsets.extend_from_slice(&self.onsets);
            }
        }
    }

    pub(crate) fn prepare_restore(&mut self, cp: &OnsetScannerCheckpoint) -> Result<(), Error> {
        if cp.spec_previous.len() != self.bins || cp.spec_older.len() != self.bins {
            return Err(Error::Invalid("incompatible beats onset checkpoint"));
        }
        reserve_vec_for_copy(&cp.onsets, &mut self.onsets)
    }

    pub(crate) fn restore_prepared(&mut self, cp: &OnsetScannerCheckpoint) {
        self.onsets.clear();
        self.onsets.extend_from_slice(&cp.onsets);
        self.state = cp.state;
        self.spec_previous.copy_from_slice(&cp.spec_previous);
        self.spec_older.copy_from_slice(&cp.spec_older);
    }

    pub(crate) fn boundary_attack(&self) -> bool {
        self.state.boundary_attack.unwrap_or(!self.looping)
    }

    pub(crate) fn onsets(&self) -> &[u64] {
        &self.onsets
    }

    pub(super) fn into_onsets(self) -> Vec<u64> {
        self.onsets
    }

    pub(crate) fn needs_rescan_on_wrap(&self) -> bool {
        self.state.evicted
    }

    pub(crate) fn reset_for_next_cycle(&mut self) {
        let boundary = self.state.boundary_attack;
        self.state = ScannerState {
            boundary_attack: boundary,
            ..ScannerState::default()
        };
        self.spec_previous.fill([Complex::default(); 2]);
        self.spec_older.fill([Complex::default(); 2]);
        self.onsets.clear();
        self.onsets.push(0);
    }

    /// Prune onsets strictly below `floor` when scanning a non-looping long region.
    pub(crate) fn prune_before(&mut self, floor: u64) {
        if self.looping {
            return;
        }
        let keep_from = floor.saturating_sub(self.separation + self.n as u64);
        let idx = self.onsets.partition_point(|&x| x < keep_from);
        if idx > 0 {
            self.onsets.drain(..idx);
        }
    }

    /// Highest region-relative frame through which all onsets are finalized.
    pub(crate) fn finalized_through(&self) -> u64 {
        if self.state.region_complete {
            return self.region_length;
        }
        let spec_safe = self
            .state
            .spec_center
            .saturating_sub(self.hop as u64 + self.half as u64);
        spec_safe.min(self.state.energy_pos.saturating_sub(self.separation))
    }

    /// Run only the spectral detector across the entire region (used by `detect_transients`).
    pub(super) fn detect_spectral_all<S: GranularSource, B: BeatsBudget>(
        &mut self,
        source: &mut S,
        scratch: &mut [[f64; 2]],
        budget: &mut B,
    ) -> Result<(), S::Error> {
        while self.state.spec_center < self.region_length {
            self.step_spectral_hop(source, scratch, budget)?;
        }
        self.state.region_complete = true;
        Ok(())
    }

    /// Run complete two-pass resident onset detection (energy, then spectral, plus loop seam).
    pub(super) fn detect_full<S: GranularSource, B: BeatsBudget>(
        &mut self,
        source: &mut S,
        scratch: &mut [[f64; 2]],
        budget: &mut B,
    ) -> Result<bool, S::Error> {
        self.run_energy_warmup(source, scratch, budget)?;
        self.advance_energy(source, scratch, self.region_length, budget)?;
        self.detect_spectral_all(source, scratch, budget)?;
        let boundary = self.compute_cycle_boundary(source, budget)?;
        self.state.boundary_attack = Some(boundary);
        Ok(boundary)
    }

    /// Perform one bounded scan step toward finalizing onsets through `target_local`.
    /// Returns `Ok(true)` once all onsets up to `target_local.min(region_length)` are final.
    pub(crate) fn step_toward<S: GranularSource, B: BeatsBudget>(
        &mut self,
        source: &mut S,
        scratch: &mut [[f64; 2]],
        target_local: u64,
        budget: &mut B,
    ) -> Result<bool, S::Error> {
        let clamped_target = target_local.min(self.region_length);
        if self.state.boundary_attack.is_none() {
            budget.check(0).map_err(S::Error::from)?;
            self.state.boundary_attack = Some(self.compute_cycle_boundary(source, budget)?);
        }
        if self.state.region_complete || self.finalized_through() >= clamped_target {
            return Ok(true);
        }
        if !self.state.energy_warmup_done {
            self.run_energy_warmup(source, scratch, budget)?;
        }
        // Keep energy ahead of spectral by `n + separation + 1` so spectral
        // insert sees every energy onset within +-separation.
        let required_energy = clamped_target
            .saturating_add(self.n as u64 + self.separation + 1)
            .min(self.region_length);
        if self.state.energy_pos < required_energy {
            let chunk_end = (self.state.energy_pos + ENERGY_CHUNK_FRAMES).min(required_energy);
            self.advance_energy(source, scratch, chunk_end, budget)?;
            if self.state.energy_pos < required_energy {
                return Ok(false);
            }
        }
        let mut hops_done = 0;
        let required_spec_center = clamped_target
            .saturating_add(self.hop as u64 + self.half as u64 + 1)
            .min(self.region_length);
        while self.state.spec_center < required_spec_center
            && hops_done < MAX_SPECTRAL_HOPS_PER_STEP
        {
            self.step_spectral_hop(source, scratch, budget)?;
            hops_done += 1;
        }
        if self.state.spec_center >= self.region_length
            && self.state.energy_pos >= self.region_length
        {
            self.state.region_complete = true;
        }
        Ok(self.state.region_complete || self.finalized_through() >= clamped_target)
    }

    fn visit_frames<S: GranularSource, B: BeatsBudget>(
        start: u64,
        end: u64,
        source: &mut S,
        scratch: &mut [[f64; 2]],
        budget: &mut B,
        mut on_sample: impl FnMut(u64, [f64; 2]) -> Result<(), Error>,
    ) -> Result<(), S::Error> {
        let mut i = start;
        let mut single = [[0.0; 2]; 1];
        while i < end {
            let use_single = scratch.is_empty();
            let buf: &mut [[f64; 2]] = if use_single { &mut single } else { scratch };
            let chunk = ((end - i) as usize).min(buf.len()).min(1024);
            if chunk > 1 || (i - start).is_multiple_of(1024) {
                budget
                    .check(if chunk > 1 { chunk as u64 } else { 1024 })
                    .map_err(S::Error::from)?;
            }
            if use_single {
                buf[0] = source.frame(i128::from(i))?;
            } else {
                source.window(i128::from(i), &mut buf[..chunk])?;
            }
            for (offset, &x) in buf[..chunk].iter().enumerate() {
                on_sample(i + offset as u64, x).map_err(S::Error::from)?;
            }
            i += chunk as u64;
        }
        Ok(())
    }

    fn run_energy_warmup<S: GranularSource, B: BeatsBudget>(
        &mut self,
        source: &mut S,
        scratch: &mut [[f64; 2]],
        budget: &mut B,
    ) -> Result<(), S::Error> {
        let warmup = self
            .region_length
            .min(u64::from((self.sample_rate / 200).max(1)))
            .max(1);
        let mut slow = 0.0;
        Self::visit_frames(0, warmup, source, scratch, budget, |_, x| {
            slow += (x[0] * x[0] + x[1] * x[1]) / warmup as f64;
            Ok(())
        })?;
        self.state.energy_slow = slow;
        self.state.energy_warmup_done = true;
        Ok(())
    }

    fn advance_energy<S: GranularSource, B: BeatsBudget>(
        &mut self,
        source: &mut S,
        scratch: &mut [[f64; 2]],
        end: u64,
        budget: &mut B,
    ) -> Result<(), S::Error> {
        let coefficient = 1.0 - (-1.0 / (f64::from(self.sample_rate) * 0.020)).exp();
        let start = self.state.energy_pos;
        Self::visit_frames(start, end, source, scratch, budget, |at, x| {
            let energy = x[0] * x[0] + x[1] * x[1];
            if self
                .state
                .energy_last
                .is_none_or(|last| at >= last + self.separation)
                && energy > 1e-12
                && energy > self.state.energy_slow * 8.0
            {
                if at != 0 {
                    self.insert_raw(at)?;
                }
                self.state.energy_last = Some(at);
            }
            self.state.energy_slow += (energy - self.state.energy_slow) * coefficient;
            Ok(())
        })?;
        self.state.energy_pos = end;
        Ok(())
    }

    /// A region wrap is not itself an onset. Compare its innovation against the
    /// same cyclic neighborhood without privileging either stereo channel.
    fn compute_cycle_boundary<S: GranularSource, B: BeatsBudget>(
        &self,
        source: &mut S,
        budget: &mut B,
    ) -> Result<bool, S::Error> {
        if !self.looping {
            return Ok(true);
        }
        let count = i128::from((self.sample_rate / 500).max(1));
        budget.check(count as u64 * 32).map_err(S::Error::from)?;
        let mut difference = |at: i128| -> Result<f64, S::Error> {
            let x = source.frame(at)?;
            let y = source.frame(at - 1)?;
            Ok((0..2).map(|c| (x[c] - y[c]).powi(2)).sum::<f64>())
        };
        let seam = difference(0)?;
        let mut neighborhood = 0.0;
        for at in -count..=count {
            if at != 0 {
                neighborhood += difference(at)?;
            }
        }
        Ok(seam > 1e-12 && seam > neighborhood / (count * 2) as f64 * 8.0)
    }

    fn insert_raw(&mut self, at: u64) -> Result<(), Error> {
        let index = self.onsets.partition_point(|&x| x < at);
        if index < self.onsets.len() && self.onsets[index] == at {
            return Ok(());
        }
        if self.onsets.len() >= self.resident_limit.unwrap_or(MAX_DETECTED_TRANSIENTS) {
            if self.resident_limit.is_some()
                || (self.looping && self.region_length <= MAX_CACHED_LOOP_REGION)
            {
                return Err(Error::Invalid("transients exceed bounded source plan"));
            }
            // Sliding long-file window: drop oldest entry outside active neighborhood.
            self.onsets.remove(0);
            let new_idx = self.onsets.partition_point(|&x| x < at);
            self.onsets.insert(new_idx, at);
            self.state.evicted = true;
            return Ok(());
        }
        self.onsets.try_reserve(1).map_err(|_| Error::Allocation)?;
        self.onsets.insert(index, at);
        Ok(())
    }

    fn insert_spectral(&mut self, at: u64) -> Result<(), Error> {
        let index = self.onsets.partition_point(|&x| x < at);
        if index > 0 && at - self.onsets[index - 1] < self.separation
            || index < self.onsets.len() && self.onsets[index] - at < self.separation
        {
            return Ok(());
        }
        self.insert_raw(at)
    }

    fn step_spectral_hop<S: GranularSource, B: BeatsBudget>(
        &mut self,
        source: &mut S,
        scratch: &mut [[f64; 2]],
        budget: &mut B,
    ) -> Result<(), S::Error> {
        budget
            .check((self.n * (self.n.ilog2() as usize * 12 + 16) + self.bins * 40) as u64)
            .map_err(S::Error::from)?;
        let center = self.state.spec_center;
        let use_scratch = scratch.len() >= self.n;
        if use_scratch {
            let slice = &mut scratch[..self.n];
            let window_start = i128::from(center) - self.half as i128;
            let window_end = window_start + self.n as i128;
            let region_end = i128::from(self.region_length);
            let valid_start = window_start.max(0).min(window_end);
            let valid_end = window_end.min(region_end).max(valid_start);
            let lead_zeros = (valid_start - window_start) as usize;
            let valid_len = (valid_end - valid_start) as usize;
            slice[..lead_zeros].fill([0.0; 2]);
            if valid_len > 0 {
                source.window(valid_start, &mut slice[lead_zeros..lead_zeros + valid_len])?;
            }
            slice[lead_zeros + valid_len..].fill([0.0; 2]);
        }
        let mut increase = [0.0; 4];
        let mut magnitude = [0.0; 4];
        let mut old_magnitude = [0.0; 4];
        let mut phase_error = [0.0; 4];
        for channel in [0_usize, 1] {
            if use_scratch {
                for ((value, frame), &w) in self
                    .fft_buf
                    .iter_mut()
                    .zip(&scratch[..self.n])
                    .zip(&self.window)
                {
                    *value = Complex::new(frame[channel] * w, 0.0);
                }
            } else {
                for (i, (value, &w)) in self.fft_buf.iter_mut().zip(&self.window).enumerate() {
                    let at = i128::from(center) + i as i128 - self.half as i128;
                    let x = if at >= 0 && at < i128::from(self.region_length) {
                        source.frame(at)?[channel]
                    } else {
                        0.0
                    };
                    *value = Complex::new(x * w, 0.0);
                }
            }
            fft::transform_real_forward(&mut self.fft_buf).map_err(S::Error::from)?;
            for &(band, ref range) in &self.bands {
                let (mut inc, mut mag, mut old_mag, mut err) = (0.0, 0.0, 0.0, 0.0);
                for bin in range.clone() {
                    let now = self.fft_buf[bin];
                    let old = self.spec_previous[bin][channel];
                    let oldest = self.spec_older[bin][channel];
                    let m = now.magnitude();
                    let p = old.magnitude();
                    inc += (m - p).max(0.0);
                    mag += m;
                    old_mag += p;
                    let denominator = p * oldest.magnitude();
                    if denominator > 1e-20 {
                        let predicted = old.mul(old).mul(Complex::new(oldest.re, -oldest.im));
                        err += fft::fast_hypot(
                            now.re - predicted.re / denominator,
                            now.im - predicted.im / denominator,
                        );
                    }
                    self.spec_older[bin][channel] = old;
                    self.spec_previous[bin][channel] = now;
                }
                increase[band] += inc;
                magnitude[band] += mag;
                old_magnitude[band] += old_mag;
                phase_error[band] += err;
            }
        }
        let mut score = 0.0_f64;
        for band in 0..4 {
            let total = magnitude[band] + old_magnitude[band];
            let flux = if total > 1e-7 * self.n as f64 {
                increase[band] / total * (0.75 + 0.25 * (phase_error[band] / total).min(1.0))
            } else {
                0.0
            };
            let threshold =
                (0.15 + self.state.spec_mean[band] * 1.5 + self.state.spec_deviation[band] * 3.0)
                    .min(0.70);
            score = score.max(flux - threshold);
            let delta = flux - self.state.spec_mean[band];
            self.state.spec_mean[band] += 0.05 * delta;
            self.state.spec_deviation[band] +=
                0.05 * (delta.abs() - self.state.spec_deviation[band]);
        }
        if self.state.spec_count >= 3
            && self.state.spec_last_score > 0.0
            && self.state.spec_last_score >= self.state.spec_before_score
            && self.state.spec_last_score > score
            && let Some(at) = self.refine(source, scratch, center - self.hop as u64, budget)?
        {
            budget
                .charge(self.onsets.len() as u64)
                .map_err(S::Error::from)?;
            self.insert_spectral(at).map_err(S::Error::from)?;
        }
        self.state.spec_before_score = self.state.spec_last_score;
        self.state.spec_last_score = score;
        self.state.spec_count += 1;
        self.state.spec_center = self
            .state
            .spec_center
            .checked_add(self.hop as u64)
            .ok_or_else(|| S::Error::from(Error::WorkLimit))?;
        Ok(())
    }

    fn refine<S: GranularSource, B: BeatsBudget>(
        &self,
        source: &mut S,
        scratch: &mut [[f64; 2]],
        center: u64,
        budget: &mut B,
    ) -> Result<Option<u64>, S::Error> {
        let half = self.half as u64;
        let start = center.saturating_sub(half);
        let end = center.saturating_add(half).min(self.region_length);
        if end <= start {
            return Ok(None);
        }
        let block = u64::from((self.sample_rate / 1000).max(1));
        let span = (end - start) as usize;
        let cached = span < scratch.len();
        if cached {
            source.window(i128::from(start) - 1, &mut scratch[..span + 1])?;
        }
        let innovation_at = |i: usize, source: &mut S| -> Result<f64, S::Error> {
            let (previous, now) = if cached {
                (scratch[i], scratch[i + 1])
            } else {
                let at = i128::from(start) + i as i128;
                (source.frame(at - 1)?, source.frame(at)?)
            };
            let d0 = now[0] - previous[0];
            let d1 = now[1] - previous[1];
            Ok(d0 * d0 + d1 * d1)
        };
        let mut maximum = 0.0_f64;
        let mut sum = 0.0;
        for i in 0..span {
            if (i as u64).is_multiple_of(block) {
                budget.check(block * 16).map_err(S::Error::from)?;
            }
            let x = innovation_at(i, source)?;
            maximum = maximum.max(x);
            sum += x;
        }
        // Require sample-level concentration before turning spectral novelty into an anchor.
        let floor = sum / (end - start).max(1) as f64 * 4.0;
        if maximum <= floor.max(1e-14) {
            return Ok(None);
        }
        let threshold = (maximum * 0.10).max(floor).max(1e-14);
        for i in 0..span {
            if (i as u64).is_multiple_of(block) {
                budget.check(block * 16).map_err(S::Error::from)?;
            }
            if innovation_at(i, source)? >= threshold {
                return Ok(Some(start + i as u64));
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_transients_report_stereo_attacks_without_inventing_boundaries() {
        let mut source = vec![[0.0; 2]; 16_000];
        source[2_300] = [0.7, -0.7];
        source[7_300] = [0.0, 0.5];
        assert_eq!(
            detect_transients(&source, 16_000, &mut || false).unwrap(),
            [2_300, 7_300]
        );
        assert_eq!(
            detect_transients(&source, 16_000, &mut || true),
            Err(Error::Cancelled)
        );
        source[2_300][0] = f32::NAN;
        assert!(matches!(
            detect_transients(&source, 16_000, &mut || false),
            Err(Error::Invalid(_))
        ));
    }

    fn physical(source: &[Frame], rate: u32) -> (Vec<u64>, u64) {
        let mut cancel = || false;
        let mut work = Work {
            cancel: &mut cancel,
            used: 0,
            limit: MAX_WORK_UNITS,
            scratch: 0,
            base_scratch: 0,
            resampler: Resampler::V1,
        };
        work.scratch(scratch(rate) + MAX_DETECTED_TRANSIENTS * 8)
            .unwrap();
        let mut scanner = OnsetScanner::new_resident(
            rate,
            source.len() as u64,
            false,
            true,
            MAX_DETECTED_TRANSIENTS,
        )
        .unwrap();
        let mut src = InputSource(Input {
            frames: source,
            sample_rate: rate,
            region_start: 0,
            region_length: source.len() as u64,
            phase: 0,
            looping: false,
            envelope: &[],
        });
        let mut buf = vec![[0.0; 2]; fft_length(rate)];
        scanner
            .detect_spectral_all(&mut src, &mut buf, &mut WorkBudget(&mut work))
            .unwrap();
        (scanner.into_onsets(), work.used)
    }

    #[test]
    fn spectral_physical_onsets_detect_quiet_antiphase_percussion_above_bass_without_grid_attacks()
    {
        for rate in [16_000, 44_100, 48_000, 96_000] {
            let at = rate as usize / 4;
            let mut source: Vec<_> = (0..rate as usize / 2)
                .map(|i| {
                    let x = (std::f64::consts::TAU * 55.0 * i as f64 / f64::from(rate)).sin()
                        as f32
                        * 0.4;
                    [x, -x]
                })
                .collect();
            let (stable, _) = physical(&source, rate);
            assert_eq!(
                stable,
                [0],
                "sustained bass is not an attack: {rate} {stable:?}"
            );
            for (i, frame) in source
                .iter_mut()
                .enumerate()
                .skip(at)
                .take(rate as usize / 50)
            {
                let age = (i - at) as f64 / f64::from(rate);
                let noise = (((i as u64 * 1_664_525 + 1_013_904_223) ^ (i as u64 * 7_919)) % 65_521)
                    as f64
                    / 32_760.0
                    - 1.0;
                let hat = noise * (-250.0 * age).exp() * 0.08;
                frame[0] += hat as f32;
                frame[1] -= hat as f32;
            }
            let (attacks, work) = physical(&source, rate);
            eprintln!("spectral onset rate={rate} attacks={attacks:?} work={work}");
            assert!(
                attacks
                    .iter()
                    .any(|x| x.abs_diff(at as u64) <= u64::from(rate / 1000)),
                "quiet antiphase percussion missing {rate}: {attacks:?}"
            );
            assert!(
                attacks.len() <= 3,
                "one burst may not manufacture dense anchors"
            );
        }
    }
}
