//! Linked stereo phase propagation, identity peak locking and real spectral
//! envelope reimposition for formant-preserving transposition.
//!
//! Owns the single canonical STFT phase-vocoder engine ([`SpectralCore`]) shared
//! by both resident [`render`] and bounded sequential [`crate::SequentialSpectral`],
//! guaranteeing bit-identical Complex and ComplexPro synthesis across both paths.
use super::{
    fft::{self, Complex},
    resample::{Bandlimited, bank_bytes, f64_to_q32},
    *,
};

pub(crate) fn window_size(sample_rate: u32) -> usize {
    ((sample_rate as usize * 8 / 100).next_power_of_two()).clamp(512, 8_192)
}

/// Validate Complex / ComplexPro mode parameters shared by resident and sequential engines.
pub(crate) fn parse_spectral_mode(
    mode: Mode,
    sample_rate: u32,
) -> Result<Option<(f64, u16)>, Error> {
    let pro = match mode {
        Mode::Complex => None,
        Mode::ComplexPro { formants, envelope }
            if formants <= 100 && (32..=512).contains(&envelope) =>
        {
            Some((f64::from(formants) / 100.0, envelope))
        }
        _ => return Err(Error::Invalid("invalid sequential spectral mode")),
    };
    if !crate::is_supported_warp_sample_rate(sample_rate) {
        return Err(Error::Invalid("invalid sequential spectral sample rate"));
    }
    Ok(pro)
}

#[inline]
fn spectral_ring_len(n: usize, hop: usize) -> usize {
    n * 2 + hop + 4
}

#[inline(always)]
fn wrap(phase: f64) -> f64 {
    const PI: f64 = std::f64::consts::PI;
    const TAU: f64 = std::f64::consts::TAU;
    const INV_TAU: f64 = 1.0 / TAU;
    let shifted = phase + PI;
    if (0.0..TAU).contains(&shifted) {
        return shifted - PI;
    }
    if shifted.is_finite() && shifted.abs() < 1.0e12 {
        let mut q = (shifted * INV_TAU).floor();
        let mut r = (-q).mul_add(TAU, shifted);
        if r >= TAU {
            let r_next = (-(q + 1.0)).mul_add(TAU, shifted);
            if r_next >= 0.0 {
                r = r_next;
            }
        } else if r < 0.0 {
            q -= 1.0;
            r = (-q).mul_add(TAU, shifted);
        }
        if r == 0.0 {
            // `rem_euclid` returns `+0.0` (never `-0.0`) for exact multiples.
            r = 0.0;
        }
        return r - PI;
    }
    shifted.rem_euclid(TAU) - PI
}

fn spectral_envelope(magnitudes: &[f64], resolution: u16, prefix: &mut [f64], output: &mut [f64]) {
    prefix[0] = 0.0;
    for (index, magnitude) in magnitudes.iter().enumerate() {
        prefix[index + 1] = prefix[index] + magnitude.max(1e-12).ln();
    }
    let radius = (magnitudes.len() / usize::from(resolution)).max(2);
    for (index, value) in output.iter_mut().enumerate() {
        let first = index.saturating_sub(radius);
        let end = (index + radius + 1).min(magnitudes.len());
        *value = (prefix[end] - prefix[first]) / (end - first) as f64;
    }
}

fn interpolated(values: &[f64], position: f64) -> f64 {
    let index = (position.floor() as usize).min(values.len() - 1);
    let next = (index + 1).min(values.len() - 1);
    let fraction = (position - index as f64).clamp(0.0, 1.0);
    values[index] + (values[next] - values[index]) * fraction
}

#[inline(always)]
fn fast_magnitude(c: Complex, sq: f64) -> f64 {
    if sq > 1.0e-200 {
        sq.sqrt()
    } else if c.re == 0.0 && c.im == 0.0 {
        0.0
    } else {
        c.re.hypot(c.im)
    }
}

#[inline(always)]
fn interpolate_relative_phase(low: f64, high: f64, fraction: f64) -> f64 {
    if low == 0.0 && high == 0.0 {
        0.0
    } else {
        low + wrap(high - low) * fraction
    }
}

#[inline]
fn sum_bytes(items: &[(usize, usize)]) -> Option<usize> {
    items.iter().try_fold(0_usize, |acc, &(cap, elem)| {
        acc.checked_add(cap.checked_mul(elem)?)
    })
}

/// Complete cross-hop STFT cursor and per-bin phase/magnitude/channel history.
pub(crate) struct SpectralCoreState {
    center: i128,
    previous_center: Option<f64>,
    previous_phase: Vec<f64>,
    propagated: Vec<f64>,
    previous_magnitude: Vec<f64>,
    previous_channel: Vec<u8>,
}

impl SpectralCoreState {
    fn new(bins: usize, half: usize) -> Result<Self, Error> {
        Ok(Self {
            center: -(half as i128),
            previous_center: None,
            previous_phase: buffer(bins, 0.0_f64)?,
            propagated: buffer(bins, 0.0_f64)?,
            previous_magnitude: buffer(bins, 0.0_f64)?,
            previous_channel: buffer(bins, 0_u8)?,
        })
    }

    fn required_bytes(bins: usize) -> Option<usize> {
        bins.checked_mul(3 * std::mem::size_of::<f64>() + std::mem::size_of::<u8>())
    }

    pub(crate) fn backing_bytes(&self) -> Option<usize> {
        let f64_sz = std::mem::size_of::<f64>();
        sum_bytes(&[
            (self.previous_phase.capacity(), f64_sz),
            (self.propagated.capacity(), f64_sz),
            (self.previous_magnitude.capacity(), f64_sz),
            (self.previous_channel.capacity(), std::mem::size_of::<u8>()),
        ])
    }

    fn matches_bins(&self, bins: usize) -> bool {
        self.previous_phase.len() == bins
            && self.propagated.len() == bins
            && self.previous_magnitude.len() == bins
            && self.previous_channel.len() == bins
    }

    fn copy_from(&mut self, other: &Self) {
        self.center = other.center;
        self.previous_center = other.previous_center;
        self.previous_phase.copy_from_slice(&other.previous_phase);
        self.propagated.copy_from_slice(&other.propagated);
        self.previous_magnitude
            .copy_from_slice(&other.previous_magnitude);
        self.previous_channel
            .copy_from_slice(&other.previous_channel);
    }

    fn clone_snapshot(&self) -> Result<Self, Error> {
        let mut copy = Self::new(self.previous_phase.len(), 0)?;
        copy.copy_from(self);
        Ok(copy)
    }
}

/// Source representation for one STFT analysis window.
pub(crate) enum SpectralSource<'a> {
    Resident(Input<'a>),
    Slice { start: i128, frames: &'a [[f64; 2]] },
}

/// Overlap-add accumulation target shared by resident and sequential renderers.
pub(crate) enum SpectralSink<'a> {
    Resident(&'a mut Accumulator),
    Sequential(&'a mut GranularOverlap),
}

impl SpectralSink<'_> {
    fn add_spectral_window(
        &mut self,
        first: i128,
        left: &[Complex],
        right: &[Complex],
        window: &[f64],
    ) -> Result<(), Error> {
        match self {
            Self::Resident(acc) => acc.add_spectral_window(first, left, right, window),
            Self::Sequential(overlap) => overlap.add_spectral_window(first, left, right, window),
        }
    }
}

/// Canonical bounded STFT phase-vocoder engine shared by resident and sequential paths.
pub(crate) struct SpectralCore {
    bank: Bandlimited,
    n: usize,
    half: usize,
    bins: usize,
    hop: usize,
    pitch: f64,
    pro: Option<(f64, u16)>,
    window: Vec<f64>,
    analysis: [Vec<Complex>; 2],
    synthesis: [Vec<Complex>; 2],
    state: SpectralCoreState,
    reference_phase: Vec<f64>,
    magnitude: Vec<f64>,
    envelope_buf: Vec<f64>,
    prefix: Vec<f64>,
    reference_channel: Vec<u8>,
    peaks: Vec<usize>,
}

impl SpectralCore {
    pub(crate) fn new(
        sample_rate: u32,
        pitch: f64,
        pro: Option<(f64, u16)>,
        work: &mut Work<'_>,
    ) -> Result<Self, Error> {
        let bank = Bandlimited::new(1.0, work)?;
        let n = window_size(sample_rate);
        let half = n / 2;
        let bins = half + 1;
        let hop = n / 4;
        let mut window = buffer(n, 0.0_f64)?;
        for (index, value) in window.iter_mut().enumerate() {
            *value = 0.5 - 0.5 * (2.0 * std::f64::consts::PI * index as f64 / (n - 1) as f64).cos();
        }
        let mut peaks = Vec::new();
        peaks
            .try_reserve_exact(bins)
            .map_err(|_| Error::Allocation)?;
        Ok(Self {
            bank,
            n,
            half,
            bins,
            hop,
            pitch,
            pro,
            window,
            analysis: [
                buffer(n, Complex::default())?,
                buffer(n, Complex::default())?,
            ],
            synthesis: [
                buffer(n, Complex::default())?,
                buffer(n, Complex::default())?,
            ],
            state: SpectralCoreState::new(bins, half)?,
            reference_phase: buffer(bins, 0.0_f64)?,
            magnitude: buffer(bins, 0.0_f64)?,
            envelope_buf: buffer(bins, 0.0_f64)?,
            prefix: buffer(bins + 1, 0.0_f64)?,
            reference_channel: buffer(bins, 0_u8)?,
            peaks,
        })
    }

    pub(crate) fn half(&self) -> usize {
        self.half
    }

    pub(crate) fn center(&self) -> i128 {
        self.state.center
    }

    pub(crate) fn is_pristine(&self) -> bool {
        self.state.previous_center.is_none() && self.state.center == -(self.half as i128)
    }

    pub(crate) fn ring_len(&self) -> usize {
        spectral_ring_len(self.n, self.hop)
    }

    pub(crate) fn max_source_frames(&self) -> usize {
        self.n + V2_MAX_TAPS + 4
    }

    pub(crate) fn hop_work_units(&self) -> u64 {
        (self.n * self.n.ilog2() as usize * 4 + self.n * 64) as u64
    }

    pub(crate) fn checkpoint_state_bytes(&self) -> Option<usize> {
        SpectralCoreState::required_bytes(self.bins)
    }

    pub(crate) fn backing_bytes(&self) -> Option<usize> {
        let f64_sz = std::mem::size_of::<f64>();
        let c_sz = std::mem::size_of::<Complex>();
        let extra = sum_bytes(&[
            (self.window.capacity(), f64_sz),
            (self.analysis[0].capacity(), c_sz),
            (self.analysis[1].capacity(), c_sz),
            (self.synthesis[0].capacity(), c_sz),
            (self.synthesis[1].capacity(), c_sz),
            (self.reference_phase.capacity(), f64_sz),
            (self.magnitude.capacity(), f64_sz),
            (self.envelope_buf.capacity(), f64_sz),
            (self.prefix.capacity(), f64_sz),
            (self.reference_channel.capacity(), std::mem::size_of::<u8>()),
            (self.peaks.capacity(), std::mem::size_of::<usize>()),
        ])?;
        self.bank
            .backing_bytes()?
            .checked_add(self.state.backing_bytes()?)?
            .checked_add(extra)
    }

    /// Compute the tap-padded `(start, count)` source span needed to resample
    /// one STFT analysis window centered at `source_center`.
    pub(crate) fn source_window_span(&self, source_center: f64) -> Result<(i128, usize), Error> {
        let half_f = self.half as f64;
        let first_pos = source_center - half_f;
        let last_pos = source_center + (self.n - 1) as f64 - half_f;
        let first_int = f64_to_q32(first_pos).div_euclid(Q32);
        let last_int = f64_to_q32(last_pos).div_euclid(Q32);
        let start = first_int - (V2_MAX_TAPS as i128 / 2) - 1;
        let end = last_int + (V2_MAX_TAPS as i128 / 2) + 2;
        let count = usize::try_from(end - start).map_err(|_| Error::ScratchLimit)?;
        Ok((start, count))
    }

    pub(crate) fn snapshot_state(&self) -> Result<SpectralCoreState, Error> {
        self.state.clone_snapshot()
    }

    pub(crate) fn validate_state(&self, state: &SpectralCoreState) -> Result<(), Error> {
        if !state.matches_bins(self.bins) {
            return Err(Error::Invalid("incompatible spectral checkpoint"));
        }
        Ok(())
    }

    pub(crate) fn refresh_state(&self, state: &mut SpectralCoreState) -> Result<(), Error> {
        self.validate_state(state)?;
        state.copy_from(&self.state);
        Ok(())
    }

    pub(crate) fn restore_state(&mut self, state: &SpectralCoreState) -> Result<(), Error> {
        self.validate_state(state)?;
        self.state.copy_from(state);
        Ok(())
    }

    /// Execute one canonical STFT hop: fill analysis window, run phase-vocoder
    /// analysis/synthesis, accumulate into `sink`, commit history and advance
    /// the hop cursor. Returns the exact newly completed output frame cursor.
    pub(crate) fn step_hop<'c>(
        &mut self,
        source_center: f64,
        source: SpectralSource<'_>,
        mut sink: SpectralSink<'_>,
        mut cancel: Option<&mut (dyn FnMut() -> bool + 'c)>,
    ) -> Result<i128, Error> {
        self.fill_analysis(source_center, source, cancel.as_deref_mut())?;
        self.synthesize_hop(source_center, cancel)?;
        let first = self.state.center - self.half as i128;
        sink.add_spectral_window(first, &self.synthesis[0], &self.synthesis[1], &self.window)?;
        self.commit_hop(source_center);
        Ok((self.state.center - self.half as i128).max(0))
    }

    fn fill_analysis<'c>(
        &mut self,
        source_center: f64,
        source: SpectralSource<'_>,
        mut cancel: Option<&mut (dyn FnMut() -> bool + 'c)>,
    ) -> Result<(), Error> {
        let [analysis_l, analysis_r] = &mut self.analysis;
        match source {
            SpectralSource::Resident(input) => {
                self.bank.sample_unit_step_window(
                    input,
                    source_center,
                    self.half,
                    &self.window,
                    analysis_l,
                    analysis_r,
                );
                Ok(())
            }
            SpectralSource::Slice { start, frames } => {
                let half_f = self.half as f64;
                let n = self.n;
                let mut index = 0_usize;
                while index < n {
                    if index > 0
                        && index.is_multiple_of(1_024)
                        && let Some(check) = cancel.as_deref_mut()
                        && check()
                    {
                        return Err(Error::Cancelled);
                    }
                    let next_check = ((index / 1_024) + 1) * 1_024;
                    if index + 4 <= n.min(next_check) {
                        let positions_q32 = [
                            f64_to_q32(source_center + index as f64 - half_f),
                            f64_to_q32(source_center + (index + 1) as f64 - half_f),
                            f64_to_q32(source_center + (index + 2) as f64 - half_f),
                            f64_to_q32(source_center + (index + 3) as f64 - half_f),
                        ];
                        let Some(samples) =
                            self.bank
                                .sample_batch4_slice_f64(positions_q32, start, frames)
                        else {
                            return Err(Error::Invalid(
                                "spectral source window missed a filter tap",
                            ));
                        };
                        for k in 0..4 {
                            let weight = self.window[index + k];
                            analysis_l[index + k] = Complex::new(samples[k][0] * weight, 0.0);
                            analysis_r[index + k] = Complex::new(samples[k][1] * weight, 0.0);
                        }
                        index += 4;
                    } else {
                        let weight = self.window[index];
                        let position = source_center + index as f64 - half_f;
                        let Some(sample) =
                            self.bank
                                .sample_slice_f64(f64_to_q32(position), start, frames)
                        else {
                            return Err(Error::Invalid(
                                "spectral source window missed a filter tap",
                            ));
                        };
                        analysis_l[index] = Complex::new(sample[0] * weight, 0.0);
                        analysis_r[index] = Complex::new(sample[1] * weight, 0.0);
                        index += 1;
                    }
                }
                Ok(())
            }
        }
    }

    fn analyze_stereo_bins(&mut self) -> bool {
        let mut increase = 0.0;
        let mut previous_total = 0.0;
        for bin in 0..self.bins {
            let left_c = self.analysis[0][bin];
            let right_c = self.analysis[1][bin];
            let left_sq = left_c.re.mul_add(left_c.re, left_c.im * left_c.im);
            let right_sq = right_c.re.mul_add(right_c.re, right_c.im * right_c.im);
            let total_sq = left_sq + right_sq;
            let (left, right, mag) = if total_sq > 1.0e-200 && total_sq < 1.0e200 {
                (
                    fast_magnitude(left_c, left_sq),
                    fast_magnitude(right_c, right_sq),
                    total_sq.sqrt(),
                )
            } else {
                let left = left_c.re.hypot(left_c.im);
                let right = right_c.re.hypot(right_c.im);
                (left, right, left.hypot(right))
            };
            self.magnitude[bin] = mag;
            let ref_ch = usize::from(right > left);
            self.reference_channel[bin] = ref_ch as u8;
            let ref_phase = if ref_ch == 0 {
                left_c.phase()
            } else {
                right_c.phase()
            };
            self.reference_phase[bin] = ref_phase;
            // Reuse `analysis` in place for the gather pass: `.re` holds
            // per-channel magnitude and `.im` holds `wrap(phase - ref_phase)`.
            if ref_ch == 0 {
                self.analysis[0][bin] = Complex::new(left, 0.0);
                let other_rel = if right == 0.0 && left == 0.0 {
                    0.0
                } else {
                    wrap(right_c.phase() - ref_phase)
                };
                self.analysis[1][bin] = Complex::new(right, other_rel);
            } else {
                let other_rel = wrap(left_c.phase() - ref_phase);
                self.analysis[0][bin] = Complex::new(left, other_rel);
                self.analysis[1][bin] = Complex::new(right, 0.0);
            }
            increase += (self.magnitude[bin] - self.state.previous_magnitude[bin]).max(0.0);
            previous_total += self.state.previous_magnitude[bin];
        }
        previous_total > 1e-9 && increase / previous_total > 0.6
    }

    fn propagate_phase(&mut self, source_center: f64, transient: bool) {
        if self.state.previous_center.is_none() || transient {
            self.state.propagated[..self.bins].copy_from_slice(&self.reference_phase[..self.bins]);
            return;
        }
        let analysis_hop = self
            .state
            .previous_center
            .map_or(self.hop as f64, |old| source_center - old)
            .max(1e-9);
        let bin_scale = 2.0 * std::f64::consts::PI / self.n as f64;
        let hop_scale = self.pitch * self.hop as f64;
        let ref_phase = &self.reference_phase[..self.bins];
        let prev_phase = &self.state.previous_phase[..self.bins];
        let prev_ch = &self.state.previous_channel[..self.bins];
        let ref_ch = &self.reference_channel[..self.bins];
        let propagated = &mut self.state.propagated[..self.bins];
        for bin in 0..self.bins {
            if prev_ch[bin] != ref_ch[bin] {
                propagated[bin] = ref_phase[bin];
            } else {
                let bin_frequency = bin as f64 * bin_scale;
                let residual =
                    wrap(ref_phase[bin] - prev_phase[bin] - bin_frequency * analysis_hop);
                let frequency = bin_frequency + residual / analysis_hop;
                propagated[bin] = wrap(propagated[bin] + frequency * hop_scale);
            }
        }
    }

    fn lock_peak_phases(&mut self) -> Option<f64> {
        self.peaks.clear();
        let magnitudes = &self.magnitude[..self.bins];
        for bin in 1..self.half {
            let m = magnitudes[bin];
            if m >= magnitudes[bin - 1] && m > magnitudes[bin + 1] && m > 1e-12 {
                self.peaks.push(bin);
            }
        }
        if self.peaks.is_empty() {
            self.peaks.push(0);
        }
        let pro_strength = self
            .pro
            .filter(|&(strength, _)| strength > 0.0 && self.pitch != 1.0)
            .map(|(strength, resolution)| {
                spectral_envelope(
                    &self.magnitude,
                    resolution,
                    &mut self.prefix,
                    &mut self.envelope_buf,
                );
                strength
            });
        // Reuse the now-unneeded envelope prefix buffer for locked source phases.
        let mut peak_index = 0;
        let peaks = &self.peaks;
        let propagated = &self.state.propagated[..self.bins];
        let ref_phase = &self.reference_phase[..self.bins];
        let prefix = &mut self.prefix[..self.bins];
        for bin in 0..self.bins {
            while peak_index + 1 < peaks.len()
                && bin.abs_diff(peaks[peak_index + 1]) < bin.abs_diff(peaks[peak_index])
            {
                peak_index += 1;
            }
            let peak = peaks[peak_index];
            prefix[bin] = propagated[peak] + wrap(ref_phase[bin] - ref_phase[peak]);
        }
        pro_strength
    }

    // Gather at fractional source-bin positions. Scattering to integer bins
    // leaves spectral holes during upward transposition and biases off-bin tones.
    // Only positive-frequency bins `0..self.bins` are read by `transform_real_inverse`;
    // any tail beyond `written` is zeroed without clearing the full `n`-element buffer.
    fn gather_bins<const FORMANT: bool>(&mut self, pro_strength: f64) {
        let half_f = self.half as f64;
        let [analysis_l, analysis_r] = &self.analysis;
        let [synth_l, synth_r] = &mut self.synthesis;
        let prefix = &self.prefix[..self.bins];
        let envelope_buf = &self.envelope_buf[..self.bins];
        let mut written = 0_usize;
        for target in 0..self.bins {
            let source = target as f64 / self.pitch;
            if source > half_f {
                break;
            }
            written = target + 1;
            let lower = source.floor() as usize;
            let upper = (lower + 1).min(self.half);
            let fraction = source - lower as f64;
            let locked = prefix[lower] + wrap(prefix[upper] - prefix[lower]) * fraction;
            let low_l = analysis_l[lower];
            let high_l = analysis_l[upper];
            let low_r = analysis_r[lower];
            let high_r = analysis_r[upper];
            let mut mag_l = low_l.re + (high_l.re - low_l.re) * fraction;
            let mut mag_r = low_r.re + (high_r.re - low_r.re) * fraction;
            if FORMANT {
                let correction = (pro_strength
                    * (envelope_buf[target] - interpolated(envelope_buf, source)))
                .clamp(-2.079_441_541_679_835_7, 2.079_441_541_679_835_7)
                .exp();
                mag_l *= correction;
                mag_r *= correction;
            }
            let angle_l = locked + interpolate_relative_phase(low_l.im, high_l.im, fraction);
            let angle_r = locked + interpolate_relative_phase(low_r.im, high_r.im, fraction);
            if angle_l.to_bits() == angle_r.to_bits() {
                let (sin, cos) = angle_l.sin_cos();
                synth_l[target] = Complex::new(mag_l * cos, mag_l * sin);
                synth_r[target] = Complex::new(mag_r * cos, mag_r * sin);
            } else {
                synth_l[target] = Complex::polar(mag_l, angle_l);
                synth_r[target] = Complex::polar(mag_r, angle_r);
            }
        }
        if written < self.bins {
            synth_l[written..self.bins].fill(Complex::default());
            synth_r[written..self.bins].fill(Complex::default());
        }
    }

    fn synthesize_hop<'c>(
        &mut self,
        source_center: f64,
        mut cancel: Option<&mut (dyn FnMut() -> bool + 'c)>,
    ) -> Result<(), Error> {
        for channel in &mut self.analysis {
            fft::transform_real_forward(channel)?;
        }
        if let Some(check) = cancel.as_deref_mut()
            && check()
        {
            return Err(Error::Cancelled);
        }
        let transient = self.analyze_stereo_bins();
        self.propagate_phase(source_center, transient);
        if let Some(strength) = self.lock_peak_phases() {
            self.gather_bins::<true>(strength);
        } else {
            self.gather_bins::<false>(0.0);
        }
        for channel in &mut self.synthesis {
            channel[0].im = 0.0;
            channel[self.half].im = 0.0;
            fft::transform_real_inverse(channel)?;
        }
        if let Some(check) = cancel
            && check()
        {
            return Err(Error::Cancelled);
        }
        Ok(())
    }

    fn commit_hop(&mut self, source_center: f64) {
        self.state
            .previous_phase
            .copy_from_slice(&self.reference_phase);
        self.state
            .previous_channel
            .copy_from_slice(&self.reference_channel);
        self.state
            .previous_magnitude
            .copy_from_slice(&self.magnitude);
        self.state.previous_center = Some(source_center);
        self.state.center += self.hop as i128;
    }
}

pub(super) fn render(
    request: &Request<'_>,
    pitch: f64,
    work: &mut Work<'_>,
) -> Result<Vec<Frame>, Error> {
    let pro = parse_spectral_mode(request.mode, request.input.sample_rate)?;
    let n = window_size(request.input.sample_rate);
    let bytes = n
        .checked_mul(112)
        .and_then(|n| n.checked_add(bank_bytes(work.resampler)))
        .ok_or(Error::ScratchLimit)?;
    let mut accumulator = Accumulator::new(
        request.output_frames,
        spectral_ring_len(n, n / 4),
        work,
        bytes,
    )?;
    let mut core = SpectralCore::new(request.input.sample_rate, pitch, pro, work)?;
    let end_center = (request.output_frames + core.half()) as i128;
    let hop_work = core.hop_work_units();
    while core.center() < end_center {
        work.check(hop_work)?;
        let source_center = request.map.position(core.center())?;
        let ready = core.step_hop(
            source_center,
            SpectralSource::Resident(request.input),
            SpectralSink::Resident(&mut accumulator),
            None,
        )?;
        accumulator.finish_until(ready as usize)?;
    }
    accumulator.finish()
}

#[cfg(test)]
mod tests;
