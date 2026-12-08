//! Authored decay, smoothstep curves, and local background estimation shared by
//! resident and sequential Beats engines.
use super::*;

#[inline]
pub(crate) fn decay_scale(decay: u8) -> f64 {
    -12.0 * f64::from(100 - decay) / 100.0
}

#[inline]
pub(crate) fn smooth_cubic(x: f64) -> f64 {
    x * x * (3.0 - 2.0 * x)
}

#[inline]
pub(crate) fn smooth_quintic(x: f64) -> f64 {
    x * x * x * (10.0 + x * (-15.0 + 6.0 * x))
}

/// Estimate the outgoing output background over `count` recent frames.
/// A locally predictable background uses its final sample; incoherent noise uses
/// its local mean so a random last sample does not inject a decaying low-frequency pulse.
pub(crate) fn output_background_stats(
    count: usize,
    mut sample_at: impl FnMut(usize) -> [f64; 2],
    previous: [f64; 2],
) -> [f64; 2] {
    if count == 0 {
        return [0.0; 2];
    }
    let center = (count - 1) as f64 * 0.5;
    let mut sum = [0.0; 2];
    let mut square = [0.0; 2];
    let mut slope = [0.0; 2];
    let mut denominator = 0.0;
    for i in 0..count {
        let x = sample_at(i);
        let t = i as f64 - center;
        denominator += t * t;
        for c in 0..2 {
            let sample = x[c];
            sum[c] += sample;
            square[c] += sample * sample;
            slope[c] += t * sample;
        }
    }
    let variance: f64 = (0..2)
        .map(|c| (square[c] - sum[c] * sum[c] / count as f64).max(0.0))
        .sum();
    let fitted = if denominator > 0.0 {
        slope.iter().map(|x| x * x / denominator).sum()
    } else {
        0.0
    };
    if variance - fitted <= variance * 0.05 + 1e-16 {
        previous
    } else {
        sum.map(|x| x / count as f64)
    }
}

pub(super) fn apply(
    schedule: &plan::Schedule<'_>,
    pcm: &mut [Frame],
    decay: u8,
    work: &mut Work<'_>,
) -> Result<(), Error> {
    if decay == 100 {
        return Ok(());
    }
    let scale = decay_scale(decay);
    for index in 0..schedule.len() - 1 {
        let start = schedule.point(index).output as usize;
        let end = schedule.point(index + 1).output as usize;
        let len = end.saturating_sub(start);
        if len == 0 {
            continue;
        }
        let rate = scale / len as f64;
        let step_factor = rate.exp();
        let mut gain = 1.0_f64;
        for (age, frame) in pcm[start..end].iter_mut().enumerate() {
            if age % 1024 == 0 {
                work.check(1024 * 8)?;
                if age > 0 && age % 4096 == 0 {
                    gain = (rate * age as f64).exp();
                }
            }
            *frame = finite(frame.map(|x| f64::from(x) * gain))?;
            gain *= step_factor;
        }
    }
    Ok(())
}
