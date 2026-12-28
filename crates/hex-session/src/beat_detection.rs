//! Offline steady-tempo proposal for a complete imported source.
//!
//! Run on a cancellable control worker. All positions are in the original
//! playback clock, before clip edits, pitch or Warp. A strong pulse is evidence
//! for a grid, not a time signature, downbeat or proof of the intended octave.
use crate::{AudioSourceBinding, SessionError};

mod grid;
#[cfg(test)]
mod tests;

const HZ: usize = 200;
const MAX_SECONDS: usize = 3600;
const NO_PULSE: &str = "no consistent beat found";

/// Alignment of the strongest local attack near a beat in one third of the source.
#[derive(Clone, Copy, Debug)]
pub struct BeatCheck {
    pub beat_seconds: f64,
    /// Positive values mean the attack is later than the grid.
    pub offset_ms: Option<f64>,
    /// Fraction of grid beats supported by an attack within 25 ms.
    pub support: f64,
}

/// A candidate for review. The phase is the first nonnegative beat, even
/// when the recording begins with silence.
#[derive(Debug)]
pub struct BeatDetection {
    pub bpm: f64,
    pub first_beat_seconds: f64,
    /// Requires evidence in all three regions, with no strong competing subdivision.
    pub steady: bool,
    pub checks: [BeatCheck; 3],
}

fn check_cancel(cancelled: &mut impl FnMut() -> bool) -> Result<(), SessionError> {
    if cancelled() {
        return Err(SessionError::Invalid("beat detection cancelled"));
    }
    Ok(())
}

/// Scan at most one hour in bounded PCM windows. Retain one novelty value per
/// five milliseconds and a sparse attack list, never a second full audio buffer.
pub fn detect(
    source: &AudioSourceBinding,
    mut cancelled: impl FnMut() -> bool,
) -> Result<BeatDetection, SessionError> {
    check_cancel(&mut cancelled)?;
    let (rate, frames) = match source {
        AudioSourceBinding::Resident(audio) => (audio.sample_rate(), audio.frames().len() as u64),
        AudioSourceBinding::VerifiedFile(file) => (file.project_rate(), file.playback_frames()),
    };
    if !(8000..=384_000).contains(&rate) || frames > u64::from(rate) * MAX_SECONDS as u64 {
        return Err(SessionError::Invalid(
            "beat detection requires up to one hour at 8–384 kHz",
        ));
    }
    let duration = frames as f64 / f64::from(rate);
    if duration < 6.0 {
        return Err(SessionError::Invalid(
            "beat detection needs at least six seconds",
        ));
    }
    let mut flux = Vec::new();
    flux.try_reserve_exact((frames * HZ as u64 / u64::from(rate)) as usize)
        .map_err(|_| SessionError::Allocation)?;
    // Two complementary splits prevent high-frequency attacks from masking kicks.
    // Accumulate channel energies separately to preserve anti-phase transients.
    let coefficient = |hz: f32| 1.0 - (-std::f32::consts::TAU * hz / rate as f32).exp();
    let bass = coefficient(180.0);
    let mid = coefficient(2400.0);
    let mut low = [0.0; 2];
    let mut smooth = [0.0; 2];
    let mut energy = [0.0_f32; 3];
    let mut previous = [0.0_f32; 3];
    let mut clock = 0;
    let mut scan = |chunk: &[[f32; 2]]| {
        for frame in chunk {
            for ch in 0..2 {
                let x = frame[ch].clamp(-8.0, 8.0);
                low[ch] += bass * (x - low[ch]);
                smooth[ch] += mid * (x - smooth[ch]);
                energy[0] += low[ch] * low[ch];
                energy[1] += (smooth[ch] - low[ch]).powi(2);
                energy[2] += (x - smooth[ch]).powi(2);
            }
            // Fractional hop sizes (e.g. at 44.1 kHz) must not accumulate drift.
            clock += HZ as u32;
            if clock >= rate {
                clock -= rate;
                let mut rise = 0.0;
                for (band, weight) in [1.8, 1.0, 0.8].into_iter().enumerate() {
                    let level =
                        (1.0 + 100.0 * (energy[band] * HZ as f32 / rate as f32).sqrt()).ln();
                    rise += weight * (level - previous[band]).max(0.0);
                    previous[band] = level;
                    energy[band] = 0.0;
                }
                flux.push(rise);
            }
        }
        Ok(())
    };
    match source {
        AudioSourceBinding::Resident(audio) => {
            for chunk in audio.frames().chunks(4096) {
                check_cancel(&mut cancelled)?;
                scan(chunk)?;
            }
        }
        AudioSourceBinding::VerifiedFile(file) => {
            file.for_each_playback_chunk(0, frames, &mut cancelled, &mut scan)?;
        }
    }
    grid::estimate(&flux, duration, &mut cancelled)
}
