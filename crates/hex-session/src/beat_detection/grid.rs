//! Estimate a period from short-range attack pairs, then fit a single clock
//! over the entire track so hop rounding cannot accumulate over long imports.
use super::{BeatCheck, BeatDetection, HZ, NO_PULSE, SessionError, check_cancel};

#[derive(Clone, Copy)]
struct Attack {
    seconds: f64,
    weight: f64,
}

fn peaks(flux: &[f32]) -> Result<Vec<Attack>, SessionError> {
    let mut attacks = Vec::new();
    attacks
        .try_reserve_exact(flux.len().div_ceil(8))
        .map_err(|_| SessionError::Allocation)?;
    for (i, &rise) in flux.iter().enumerate() {
        if rise < 0.08
            || flux[i.saturating_sub(8)..i].iter().any(|&v| v >= rise)
            || flux[i + 1..(i + 9).min(flux.len())]
                .iter()
                .any(|&v| v > rise)
        {
            continue;
        }
        let local = &flux[i.saturating_sub(20)..(i + 21).min(flux.len())];
        let floor = local.iter().sum::<f32>() / local.len() as f32;
        let strength = rise - 1.5 * floor;
        if strength > 0.05 {
            attacks.push(Attack {
                seconds: (i as f64 + 0.5) / HZ as f64,
                weight: f64::from(strength.min(8.0)),
            });
        }
    }
    Ok(attacks)
}

const HARMONICS: usize = 8;
const MAX_LAG: usize = HZ * HARMONICS;

// A full beat train should explain short and long intervals. A gentle
// preference for denser grids breaks ties between a pulse and every other beat.
fn coarse_bpm(
    attacks: &[Attack],
    cancelled: &mut impl FnMut() -> bool,
) -> Result<f64, SessionError> {
    let mut histogram = [0.0; MAX_LAG + 6];
    for (i, a) in attacks.iter().enumerate() {
        if i % 256 == 0 {
            check_cancel(cancelled)?;
        }
        for b in &attacks[i + 1..] {
            let lag = ((b.seconds - a.seconds) * HZ as f64).round() as usize;
            if lag >= histogram.len() {
                break;
            }
            histogram[lag] += a.weight * b.weight;
        }
    }
    let mut best = (0.0, 0.0);
    for step in 1200..=4000 {
        let bpm = f64::from(step) / 20.0;
        let period = 60.0 * HZ as f64 / bpm;
        let mut score = 0.0;
        for multiple in 1..=HARMONICS {
            let center = period * multiple as f64;
            let index = center.round() as usize;
            for (i, &count) in histogram[index - 5..=index + 5].iter().enumerate() {
                let distance = (index + i - 5) as f64 - center;
                score += count * (1.0 - (distance / 5.0).abs()).max(0.0);
            }
        }
        score *= (bpm / 120.0).powf(0.28);
        if score > best.0 {
            best = (score, bpm);
        }
    }
    if best.0 == 0.0 {
        return Err(SessionError::Invalid(NO_PULSE));
    }
    Ok(best.1)
}

// Fold the onset sequence onto one beat. Choose the most consistent phase
// across the full duration, then remove the residual slope by weighted fitting.
fn fit(
    attacks: &[Attack],
    bpm: f64,
    duration: f64,
    cancelled: &mut impl FnMut() -> bool,
) -> Result<(f64, f64), SessionError> {
    const BINS: usize = 64;
    let step = (4.0 / duration).min(0.08);
    let radius = (0.55 / step).ceil() as i32;
    let mut best = (0.0, 60.0 / bpm, 0.0);
    for i in -radius..=radius {
        if i % 8 == 0 {
            check_cancel(cancelled)?;
        }
        let period = 60.0 / (bpm + f64::from(i) * step);
        let mut bins = [0.0; BINS];
        for a in attacks {
            let index = ((a.seconds / period).fract() * BINS as f64).round() as usize;
            bins[index % BINS] += a.weight;
        }
        for k in 0..BINS {
            let score = bins[k]
                + 0.75 * (bins[(k + 1) % BINS] + bins[(k + BINS - 1) % BINS])
                + 0.35 * (bins[(k + 2) % BINS] + bins[(k + BINS - 2) % BINS]);
            if score > best.0 {
                best = (score, period, period * k as f64 / BINS as f64);
            }
        }
    }
    let (_, mut period, mut phase) = best;
    for width in [0.042, 0.025, 0.016] {
        let (mut w, mut x, mut y, mut xx, mut xy) = (0.0, 0.0, 0.0, 0.0, 0.0);
        for a in attacks {
            let beat = ((a.seconds - phase) / period).round();
            let residual = a.seconds - (phase + period * beat);
            if residual.abs() < width {
                w += a.weight;
                x += a.weight * beat;
                y += a.weight * residual;
                xx += a.weight * beat * beat;
                xy += a.weight * beat * residual;
            }
        }
        let denominator = w * xx - x * x;
        if denominator <= 1e-8 {
            return Err(SessionError::Invalid(NO_PULSE));
        }
        let slope = (w * xy - x * y) / denominator;
        phase += (y - slope * x) / w;
        period += slope;
    }
    Ok((period, phase.rem_euclid(period)))
}

pub(super) fn estimate(
    flux: &[f32],
    duration: f64,
    cancelled: &mut impl FnMut() -> bool,
) -> Result<BeatDetection, SessionError> {
    let attacks = peaks(flux)?;
    if attacks.len() < 8 {
        return Err(SessionError::Invalid(NO_PULSE));
    }
    let bpm = coarse_bpm(&attacks, cancelled)?;
    let (period, phase) = fit(&attacks, bpm, duration, cancelled)?;
    check_cancel(cancelled)?;
    let mut on = 0.0;
    let mut off = 0.0;
    let mut matches = [0_usize; 3];
    let mut errors = [0.0; 3];
    let targets = [0.05, 0.5, 0.95].map(|fraction| duration * fraction);
    let mut checks = targets.map(|at| {
        let seconds = phase + ((at - phase) / period).round().max(0.0) * period;
        BeatCheck {
            beat_seconds: seconds,
            offset_ms: None,
            support: 0.0,
        }
    });
    let mut nearest = [f64::INFINITY; 3];
    for a in &attacks {
        let third = ((a.seconds / duration * 3.0) as usize).min(2);
        let beat = phase + ((a.seconds - phase) / period).round() * period;
        let delta = a.seconds - beat;
        if delta.abs() < 0.025 && beat >= 0.0 && beat < duration {
            on += a.weight;
            matches[third] += 1;
            errors[third] += delta.abs();
            let distance = (beat - targets[third]).abs();
            if distance < nearest[third] && distance < duration * 0.12 {
                nearest[third] = distance;
                checks[third].beat_seconds = beat;
                checks[third].offset_ms = Some(delta * 1000.0);
            }
        } else if (delta.abs() - period * 0.5).abs() < 0.025 {
            off += a.weight;
        }
    }
    let mut steady = on > 1.25 * off;
    for (i, check) in checks.iter_mut().enumerate() {
        check.support = (matches[i] as f64 * period * 3.0 / duration).min(1.0);
        steady &= check.support >= 0.6
            && errors[i] < matches[i] as f64 * 0.009
            && check.offset_ms.is_some();
    }
    if matches.iter().sum::<usize>() < 8 {
        return Err(SessionError::Invalid(NO_PULSE));
    }
    Ok(BeatDetection {
        bpm: 60.0 / period,
        first_beat_seconds: phase,
        steady,
        checks,
    })
}
