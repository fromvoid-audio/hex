//! Linked stereo phase propagation, identity peak locking and real spectral
//! envelope reimposition for formant-preserving transposition.
//!
//! Owns the shared STFT phase-vocoder core (`SpectralVocoder`) used by both
//! resident [`render`] and bounded sequential [`crate::SequentialSpectral`],
//! guaranteeing bit-identical synthesis across both paths.
use super::{
    fft::{self, Complex},
    resample::{Bandlimited, bank_bytes},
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
    if !(8_000..=192_000).contains(&sample_rate) {
        return Err(Error::Invalid("invalid sequential spectral sample rate"));
    }
    Ok(pro)
}

/// Overlap ring capacity shared by resident and sequential STFT synthesis.
#[inline]
pub(crate) fn spectral_ring_len(n: usize, hop: usize) -> usize {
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

/// Shared bounded STFT phase-vocoder buffers and per-hop synthesis core.
pub(crate) struct SpectralVocoder {
    pub(crate) n: usize,
    pub(crate) half: usize,
    pub(crate) bins: usize,
    pub(crate) hop: usize,
    pitch: f64,
    pro: Option<(f64, u16)>,
    pub(crate) window: Vec<f64>,
    pub(crate) analysis: [Vec<Complex>; 2],
    pub(crate) synthesis: [Vec<Complex>; 2],
    pub(crate) previous_phase: Vec<f64>,
    pub(crate) propagated: Vec<f64>,
    reference_phase: Vec<f64>,
    pub(crate) previous_magnitude: Vec<f64>,
    magnitude: Vec<f64>,
    envelope_buf: Vec<f64>,
    prefix: Vec<f64>,
    reference_channel: Vec<u8>,
    pub(crate) previous_channel: Vec<u8>,
    peaks: Vec<usize>,
}

impl SpectralVocoder {
    pub(crate) fn new(
        sample_rate: u32,
        pitch: f64,
        pro: Option<(f64, u16)>,
    ) -> Result<Self, Error> {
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
            previous_phase: buffer(bins, 0.0_f64)?,
            propagated: buffer(bins, 0.0_f64)?,
            reference_phase: buffer(bins, 0.0_f64)?,
            previous_magnitude: buffer(bins, 0.0_f64)?,
            magnitude: buffer(bins, 0.0_f64)?,
            envelope_buf: buffer(bins, 0.0_f64)?,
            prefix: buffer(bins + 1, 0.0_f64)?,
            reference_channel: buffer(bins, 0_u8)?,
            previous_channel: buffer(bins, 0_u8)?,
            peaks,
        })
    }

    pub(crate) fn backing_bytes(&self) -> Option<usize> {
        let add_vec = |acc: usize, cap: usize, elem: usize| -> Option<usize> {
            acc.checked_add(cap.checked_mul(elem)?)
        };
        let mut total = add_vec(0, self.window.capacity(), std::mem::size_of::<f64>())?;
        for buf in &self.analysis {
            total = add_vec(total, buf.capacity(), std::mem::size_of::<Complex>())?;
        }
        for buf in &self.synthesis {
            total = add_vec(total, buf.capacity(), std::mem::size_of::<Complex>())?;
        }
        for buf in [
            &self.previous_phase,
            &self.propagated,
            &self.reference_phase,
            &self.previous_magnitude,
            &self.magnitude,
            &self.envelope_buf,
            &self.prefix,
        ] {
            total = add_vec(total, buf.capacity(), std::mem::size_of::<f64>())?;
        }
        total = add_vec(
            total,
            self.reference_channel.capacity(),
            std::mem::size_of::<u8>(),
        )?;
        total = add_vec(
            total,
            self.previous_channel.capacity(),
            std::mem::size_of::<u8>(),
        )?;
        total = add_vec(total, self.peaks.capacity(), std::mem::size_of::<usize>())?;
        Some(total)
    }

    /// Analyze windowed input already staged in `self.analysis` and produce time-domain
    /// synthesis frames in `self.synthesis`.
    pub(crate) fn synthesize_hop(
        &mut self,
        source_center: f64,
        previous_center: Option<f64>,
        mut cancel: Option<&mut dyn FnMut() -> bool>,
    ) -> Result<(), Error> {
        for channel in &mut self.analysis {
            fft::transform_real_forward(channel)?;
        }
        if let Some(check) = cancel.as_deref_mut()
            && check()
        {
            return Err(Error::Cancelled);
        }
        let mut increase = 0.0;
        let mut previous_total = 0.0;
        for bin in 0..self.bins {
            let left_c = self.analysis[0][bin];
            let right_c = self.analysis[1][bin];
            let left_sq = left_c.re.mul_add(left_c.re, left_c.im * left_c.im);
            let right_sq = right_c.re.mul_add(right_c.re, right_c.im * right_c.im);
            let total_sq = left_sq + right_sq;
            let (left, right, mag) = if total_sq > 1.0e-200 && total_sq < 1.0e200 {
                let left = if left_sq > 1.0e-200 {
                    left_sq.sqrt()
                } else if left_c.re == 0.0 && left_c.im == 0.0 {
                    0.0
                } else {
                    left_c.re.hypot(left_c.im)
                };
                let right = if right_sq > 1.0e-200 {
                    right_sq.sqrt()
                } else if right_c.re == 0.0 && right_c.im == 0.0 {
                    0.0
                } else {
                    right_c.re.hypot(right_c.im)
                };
                (left, right, total_sq.sqrt())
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
            increase += (self.magnitude[bin] - self.previous_magnitude[bin]).max(0.0);
            previous_total += self.previous_magnitude[bin];
        }
        let transient = previous_total > 1e-9 && increase / previous_total > 0.6;
        if previous_center.is_none() || transient {
            self.propagated[..self.bins].copy_from_slice(&self.reference_phase[..self.bins]);
        } else {
            let analysis_hop = previous_center
                .map_or(self.hop as f64, |old| source_center - old)
                .max(1e-9);
            let bin_scale = 2.0 * std::f64::consts::PI / self.n as f64;
            let hop_scale = self.pitch * self.hop as f64;
            let ref_phase = &self.reference_phase[..self.bins];
            let prev_phase = &self.previous_phase[..self.bins];
            let prev_ch = &self.previous_channel[..self.bins];
            let ref_ch = &self.reference_channel[..self.bins];
            let propagated = &mut self.propagated[..self.bins];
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
        if let Some((strength, resolution)) = self.pro
            && strength > 0.0
            && self.pitch != 1.0
        {
            spectral_envelope(
                &self.magnitude,
                resolution,
                &mut self.prefix,
                &mut self.envelope_buf,
            );
        }
        let mut peak_index = 0;
        // Reuse the now-unneeded envelope prefix buffer for locked source phases.
        let peaks = &self.peaks;
        let propagated = &self.propagated[..self.bins];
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
        // Gather at fractional source-bin positions. Scattering to integer bins
        // leaves spectral holes during upward transposition and biases off-bin tones.
        // Only positive-frequency bins `0..self.bins` are read by `transform_real_inverse`;
        // any tail beyond `written` is zeroed without clearing the full `n`-element buffer.
        let pro_strength = self
            .pro
            .filter(|&(strength, _)| strength > 0.0 && self.pitch != 1.0)
            .map(|(strength, _)| strength);
        let half_f = self.half as f64;
        let [analysis_l, analysis_r] = &self.analysis;
        let [synth_l, synth_r] = &mut self.synthesis;
        let prefix = &self.prefix[..self.bins];
        let mut written = 0_usize;
        if let Some(strength) = pro_strength {
            let envelope_buf = &self.envelope_buf[..self.bins];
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
                let correction = (strength
                    * (envelope_buf[target] - interpolated(envelope_buf, source)))
                .clamp(-2.079_441_541_679_835_7, 2.079_441_541_679_835_7)
                .exp();
                let low_l = analysis_l[lower];
                let high_l = analysis_l[upper];
                let mag_l = (low_l.re + (high_l.re - low_l.re) * fraction) * correction;
                let inter_l = if low_l.im == 0.0 && high_l.im == 0.0 {
                    0.0
                } else {
                    low_l.im + wrap(high_l.im - low_l.im) * fraction
                };
                let low_r = analysis_r[lower];
                let high_r = analysis_r[upper];
                let mag_r = (low_r.re + (high_r.re - low_r.re) * fraction) * correction;
                let inter_r = if low_r.im == 0.0 && high_r.im == 0.0 {
                    0.0
                } else {
                    low_r.im + wrap(high_r.im - low_r.im) * fraction
                };
                let angle_l = locked + inter_l;
                let angle_r = locked + inter_r;
                if angle_l.to_bits() == angle_r.to_bits() {
                    let (sin, cos) = angle_l.sin_cos();
                    synth_l[target] = Complex::new(mag_l * cos, mag_l * sin);
                    synth_r[target] = Complex::new(mag_r * cos, mag_r * sin);
                } else {
                    synth_l[target] = Complex::polar(mag_l, angle_l);
                    synth_r[target] = Complex::polar(mag_r, angle_r);
                }
            }
        } else {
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
                let mag_l = low_l.re + (high_l.re - low_l.re) * fraction;
                let inter_l = if low_l.im == 0.0 && high_l.im == 0.0 {
                    0.0
                } else {
                    low_l.im + wrap(high_l.im - low_l.im) * fraction
                };
                let low_r = analysis_r[lower];
                let high_r = analysis_r[upper];
                let mag_r = low_r.re + (high_r.re - low_r.re) * fraction;
                let inter_r = if low_r.im == 0.0 && high_r.im == 0.0 {
                    0.0
                } else {
                    low_r.im + wrap(high_r.im - low_r.im) * fraction
                };
                let angle_l = locked + inter_l;
                let angle_r = locked + inter_r;
                if angle_l.to_bits() == angle_r.to_bits() {
                    let (sin, cos) = angle_l.sin_cos();
                    synth_l[target] = Complex::new(mag_l * cos, mag_l * sin);
                    synth_r[target] = Complex::new(mag_r * cos, mag_r * sin);
                } else {
                    synth_l[target] = Complex::polar(mag_l, angle_l);
                    synth_r[target] = Complex::polar(mag_r, angle_r);
                }
            }
        }
        if written < self.bins {
            synth_l[written..self.bins].fill(Complex::default());
            synth_r[written..self.bins].fill(Complex::default());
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

    /// Commit current hop's reference phase, channel and magnitude history.
    pub(crate) fn commit_hop(&mut self) {
        self.previous_phase.copy_from_slice(&self.reference_phase);
        self.previous_channel
            .copy_from_slice(&self.reference_channel);
        self.previous_magnitude.copy_from_slice(&self.magnitude);
    }
}

pub(super) fn render(
    request: &Request<'_>,
    pitch: f64,
    work: &mut Work<'_>,
) -> Result<Vec<Frame>, Error> {
    let n = window_size(request.input.sample_rate);
    let half = n / 2;
    let hop = n / 4;
    let bytes = n
        .checked_mul(112)
        .and_then(|n| n.checked_add(bank_bytes(work.resampler)))
        .ok_or(Error::ScratchLimit)?;
    let mut accumulator = Accumulator::new(
        request.output_frames,
        spectral_ring_len(n, hop),
        work,
        bytes,
    )?;
    let bank = Bandlimited::new(1.0, work)?;
    let pro = parse_spectral_mode(request.mode, request.input.sample_rate)?;
    let mut vocoder = SpectralVocoder::new(request.input.sample_rate, pitch, pro)?;
    let mut center = -(half as i128);
    let mut previous_center = None;
    while center < (request.output_frames + half) as i128 {
        work.check((n * n.ilog2() as usize * 4 + n * 64) as u64)?;
        let source_center = request.map.position(center)?;
        let [analysis_l, analysis_r] = &mut vocoder.analysis;
        bank.sample_unit_step_window(
            request.input,
            source_center,
            half,
            &vocoder.window,
            analysis_l,
            analysis_r,
        );
        vocoder.synthesize_hop(source_center, previous_center, None)?;
        let first = center - half as i128;
        accumulator.add_spectral_window(
            first,
            &vocoder.synthesis[0],
            &vocoder.synthesis[1],
            &vocoder.window,
        )?;
        vocoder.commit_hop();
        previous_center = Some(source_center);
        center += hop as i128;
        accumulator.finish_until((center - half as i128).max(0) as usize)?;
    }
    accumulator.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct SliceSource<'a> {
        frames: &'a [Frame],
    }

    impl GranularSource for SliceSource<'_> {
        type Error = Error;

        fn window(&mut self, start: i128, output: &mut [[f64; 2]]) -> Result<(), Self::Error> {
            for (offset, slot) in output.iter_mut().enumerate() {
                *slot = self.frame(start + offset as i128)?;
            }
            Ok(())
        }

        fn frame(&mut self, index: i128) -> Result<[f64; 2], Self::Error> {
            let sample = if index < 0 || index >= self.frames.len() as i128 {
                [0.0; 2]
            } else {
                let frame = self.frames[index as usize];
                [f64::from(frame[0]), f64::from(frame[1])]
            };
            Ok(sample)
        }
    }

    fn verify_bit_identical(mode: Mode, pitch_cents: i16) {
        let sample_rate = 16_000;
        let len = 4_096usize;
        let frames: Vec<Frame> = (0..len)
            .map(|i| {
                let t = i as f64 / f64::from(sample_rate);
                let l = (2.0 * std::f64::consts::PI * 220.0 * t).sin() * 0.5
                    + (2.0 * std::f64::consts::PI * 660.0 * t).sin() * 0.25;
                let r = (2.0 * std::f64::consts::PI * 330.0 * t).cos() * 0.45
                    + (2.0 * std::f64::consts::PI * 880.0 * t).sin() * 0.2;
                [l as f32, r as f32]
            })
            .collect();
        let output_frames = 5_120usize;
        let map = TimeMap::new(
            vec![MapSegment {
                output_start: 0,
                output_end: output_frames as u64,
                source_start_q32: 0,
                source_end_q32: i128::from(len as u64) * Q32,
            }],
            output_frames,
        )
        .unwrap();
        let input = Input {
            frames: &frames,
            sample_rate,
            region_start: 0,
            region_length: len as u64,
            phase: 0,
            looping: false,
            envelope: &[],
        };
        let request = Request {
            attacks: &[],
            input,
            map: &map,
            output_frames,
            mode,
            pitch_cents,
        };
        let mut never_cancel = || false;
        let resident =
            crate::render_with_resampler(&request, Resampler::V2, &mut never_cancel).unwrap();

        let mut seq = SequentialSpectral::new(
            SequentialSpectralConfig {
                map,
                sample_rate,
                mode,
                pitch_cents,
                resampler: Resampler::V2,
            },
            &mut never_cancel,
        )
        .unwrap();
        let mut source = SliceSource { frames: &frames };
        let mut scratch = vec![[0.0_f64; 2]; seq.max_source_frames()];
        let mut sequential = Vec::with_capacity(output_frames);
        while !seq.is_complete() {
            let _ = seq
                .advance(&mut source, &mut scratch, &mut never_cancel)
                .unwrap();
            let avail = seq.available();
            if avail > 0 {
                let start = sequential.len();
                sequential.resize(start + avail, [0.0; 2]);
                seq.drain(&mut sequential[start..]).unwrap();
            }
        }
        assert_eq!(resident.frames.len(), sequential.len());
        for (idx, (a, b)) in resident.frames.iter().zip(&sequential).enumerate() {
            assert_eq!(
                [a[0].to_bits(), a[1].to_bits()],
                [b[0].to_bits(), b[1].to_bits()],
                "sample mismatch at frame {idx} for {mode:?}"
            );
        }
    }

    #[test]
    fn complex_resident_and_sequential_outputs_are_bit_identical() {
        verify_bit_identical(Mode::Complex, 300);
    }

    #[test]
    fn wrap_matches_rem_euclid_bit_for_bit() {
        const PI: f64 = std::f64::consts::PI;
        const TAU: f64 = std::f64::consts::TAU;
        let oracle = |phase: f64| (phase + PI).rem_euclid(TAU) - PI;
        let edge_cases = [
            0.0,
            -0.0,
            PI,
            -PI,
            TAU,
            -TAU,
            2.0 * TAU,
            -2.0 * TAU,
            PI.next_up(),
            PI.next_down(),
            (-PI).next_up(),
            (-PI).next_down(),
            1e-15,
            -1e-15,
            1e-300,
            -1e-300,
            12_345.678_9,
            -12_345.678_9,
            1e13,
            -1e13,
        ];
        for phase in edge_cases {
            assert_eq!(
                wrap(phase).to_bits(),
                oracle(phase).to_bits(),
                "edge phase={phase}"
            );
        }
        assert!(wrap(f64::NAN).is_nan());
        assert!(wrap(f64::INFINITY).is_nan());
        assert!(wrap(f64::NEG_INFINITY).is_nan());
        for i in -2_000..=2_000 {
            let phase = i as f64 * 0.371_928_374_615;
            assert_eq!(
                wrap(phase).to_bits(),
                oracle(phase).to_bits(),
                "sweep i={i} phase={phase}"
            );
        }
    }

    #[test]
    fn complex_pro_resident_and_sequential_outputs_are_bit_identical() {
        verify_bit_identical(
            Mode::ComplexPro {
                formants: 80,
                envelope: 128,
            },
            -400,
        );
    }
}
