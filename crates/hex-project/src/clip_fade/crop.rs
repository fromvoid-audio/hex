//! Cropping a corner-anchored fade without changing how the rest of it sounds.
//!
//! A cut through a ramp leaves a part that no longer reaches both silence and
//! unity. The part that keeps the ramp's top needs one ramp: its bottom handle
//! rises to the level the original curve had at the cut. A part from inside the
//! ramp reaches neither end, and every ramp's top is unity, so it uses both
//! ramps over its whole length. Their product starts and ends on the two raised
//! bottom handles.
//!
//! Linear and rationally bent ramps are Mobius curves. Cropping keeps them in
//! that family, so both forms reproduce them up to the stored thousandths. S
//! curves and horizontally moved curves have no exact crop; the closest stored
//! shape is fitted. The `tests` module states the measured error bounds.
//!
//! Control-side only. The search is bounded and allocates nothing.
use super::{ClipFade, FadeCurveLaw, bend, shaped};
use crate::Invalid;

/// Curve samples compared by a fit, including both endpoints.
const SAMPLES: usize = 49;
/// Gain error that stored thousandths cannot improve on.
const EXACT: f64 = 0.0005;
type Curve = [f64; SAMPLES];

/// One ramp's stored shape, rising from its bottom handle to unity.
#[derive(Clone, Copy)]
struct Ramp {
    floor: u16,
    curve: i16,
    position: u16,
    law: FadeCurveLaw,
}

impl Ramp {
    const LINEAR: Self = Self {
        floor: 0,
        curve: 0,
        position: 500,
        law: FadeCurveLaw::Linear,
    };

    fn of(fade: ClipFade, out: bool) -> Self {
        if out {
            Self {
                floor: fade.out_floor,
                curve: fade.out_curve,
                position: 1000 - fade.out_position,
                law: fade.laws[1],
            }
        } else {
            Self {
                floor: fade.in_floor,
                curve: fade.in_curve,
                position: fade.in_position,
                law: fade.laws[0],
            }
        }
    }

    fn gain(self, t: f64) -> f64 {
        let floor = f64::from(self.floor) / 1000.0;
        floor + (1.0 - floor) * shaped(t, self.curve, self.position, self.law)
    }
}

/// How much of one ramp an interval keeps.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kept {
    /// Nothing audible remains.
    None,
    Whole,
    /// The top of the ramp, over this many frames.
    Top(u64),
    /// Neither the top nor the whole ramp.
    Inside,
}

/// `near` and `far` are the kept interval's distances from the ramp's bottom
/// corner, so both ramps share one rising direction.
fn kept(length: u64, near: u64, far: u64) -> Kept {
    if near == 0 && far >= length {
        Kept::Whole
    } else if near >= length || length < 2 {
        Kept::None
    } else if far < length {
        Kept::Inside
    } else if length - near < 2 {
        // Only the ramp's unity sample remains.
        Kept::None
    } else {
        Kept::Top(length - near)
    }
}

impl ClipFade {
    /// Fade for the part of this envelope inside `[start, end)`, anchored to
    /// that part's own corners. Both endpoints use this fade's span and the
    /// silent endpoint offsets must be zero.
    pub(crate) fn crop_to_corners(self, start: u64, end: u64) -> Result<Self, Invalid> {
        if start >= end || end > self.span || self.in_start != 0 || self.out_end_offset != 0 {
            return Err(Invalid("fade crop must be inside its corner domain"));
        }
        let length = end - start;
        let fade_in = kept(self.fade_in, start, end);
        let fade_out = kept(self.fade_out, self.span - end, self.span - start);
        if fade_in == Kept::Inside || fade_out == Kept::Inside {
            return self.crop_between_levels(start, length);
        }
        let ramp = |out: bool, kept| -> (u64, Ramp) {
            let source = Ramp::of(self, out);
            let total = if out { self.fade_out } else { self.fade_in };
            match kept {
                // A raised handle without a ramp keeps only its level.
                Kept::Whole if total == 0 => (
                    0,
                    Ramp {
                        floor: source.floor,
                        ..Ramp::LINEAR
                    },
                ),
                Kept::Whole => (total, source),
                Kept::Top(frames) => {
                    let from = (total - frames) as f64 / (total - 1) as f64;
                    let target = samples(|t| source.gain(from + (1.0 - from) * t));
                    let [ramp] = polish([fit(&target, target[0], source)], &target, |[r], t| {
                        r.gain(t)
                    })
                    .1;
                    (frames, ramp)
                }
                Kept::None | Kept::Inside => (0, Ramp::LINEAR),
            }
        };
        self.assemble(length, ramp(false, fade_in), ramp(true, fade_out))
    }

    /// Fit both ramps across a part that touches neither end of a cut ramp.
    fn crop_between_levels(self, start: u64, length: u64) -> Result<Self, Invalid> {
        let envelope = Self {
            offset: start,
            ..self
        };
        if length == 1 {
            let floor = thousandths(f64::from(envelope.gain_at(0)));
            return self.assemble(
                1,
                (0, Ramp::LINEAR),
                (
                    1,
                    Ramp {
                        floor,
                        ..Ramp::LINEAR
                    },
                ),
            );
        }
        let target = samples(|t| self.continuous_gain(start as f64 + t * (length - 1) as f64));
        // Solve in the direction that falls, so the main ramp is always the
        // one descending from unity and the other only supplies the start.
        let rising = target[0] < target[SAMPLES - 1];
        let falling = if rising { reversed(target) } else { target };
        let (start_ramp, main_ramp) = fit_pair(&falling);
        let (fade_in, fade_out) = if rising {
            (main_ramp, start_ramp)
        } else {
            (start_ramp, main_ramp)
        };
        self.assemble(length, (length, fade_in), (length, fade_out))
    }

    /// `gain_at` between frames, without its silent endpoints.
    fn continuous_gain(self, position: f64) -> f64 {
        let ramp = |out: bool, length: u64, distance: f64| {
            if length < 2 || distance >= (length - 1) as f64 {
                1.0
            } else {
                Ramp::of(self, out).gain((distance / (length - 1) as f64).clamp(0.0, 1.0))
            }
        };
        ramp(false, self.fade_in, position)
            * ramp(true, self.fade_out, (self.span - 1) as f64 - position)
    }

    fn assemble(
        self,
        span: u64,
        (fade_in, rise): (u64, Ramp),
        (fade_out, fall): (u64, Ramp),
    ) -> Result<Self, Invalid> {
        Ok(Self::new(span, 0, fade_in, fade_out)?
            .with_shape(0, 0, rise.curve, fall.curve)?
            .with_curve_positions(rise.position, 1000 - fall.position)?
            .with_endpoint_floors(rise.floor, fall.floor)?
            .with_curve_laws([rise.law, fall.law]))
    }
}

fn thousandths(gain: f64) -> u16 {
    (gain * 1000.0).round().clamp(0.0, 1000.0) as u16
}

/// Denser toward both ends, where a moved curve can turn within a thousandth
/// of the ramp. The spacing is symmetric, so a curve can be reversed in place.
fn samples(mut at: impl FnMut(f64) -> f64) -> Curve {
    std::array::from_fn(|index| {
        let t = index as f64 / (SAMPLES - 1) as f64;
        at(t * t * (3.0 - 2.0 * t))
    })
}

fn reversed(mut curve: Curve) -> Curve {
    curve.reverse();
    curve
}

fn worst(a: &Curve, b: &Curve) -> f64 {
    a.iter()
        .zip(b)
        .fold(0.0, |worst, (a, b)| f64::max(worst, (a - b).abs()))
}

/// Closest stored ramp rising from `bottom` to unity along `target`.
fn fit(target: &Curve, bottom: f64, source: Ramp) -> Ramp {
    let floor = thousandths(bottom);
    if floor == 1000 {
        return Ramp {
            floor,
            ..Ramp::LINEAR
        };
    }
    let level = f64::from(floor) / 1000.0;
    let unit = target.map(|gain| ((gain - level) / (1.0 - level)).clamp(0.0, 1.0));
    let mut best = (f64::INFINITY, Ramp { floor, ..source });
    let mut consider = |law, position| -> f64 {
        let base = samples(|t| shaped(t, 0, position, law));
        let curve = closest_bend(&base, &unit);
        let error = worst(&base.map(|t| bend(t, curve)), &unit);
        if error < best.0 {
            best = (
                error,
                Ramp {
                    floor,
                    curve,
                    position,
                    law,
                },
            );
        }
        error
    };
    // Ties keep the earlier candidate: an exact centered bend wins, then the
    // authored law, so a crop never swaps the law without a closer result.
    for law in [FadeCurveLaw::Linear, FadeCurveLaw::SmoothStep] {
        let mut center = (consider(law, 500), 500_u16);
        if center.0 <= EXACT {
            break;
        }
        for position in (100..1000).step_by(100) {
            let error = consider(law, position);
            if error < center.0 {
                center = (error, position);
            }
        }
        for step in [50, 25, 12, 6, 3, 2, 1, 1] {
            for position in [
                center.1.saturating_sub(step).max(1),
                (center.1 + step).min(999),
            ] {
                let error = consider(law, position);
                if error < center.0 {
                    center = (error, position);
                }
            }
        }
    }
    best.1
}

/// Lower the largest gain error by stepping every curve control in turn.
/// Least squares alone can trade one bad sample for many good ones.
fn polish<const N: usize>(
    mut ramps: [Ramp; N],
    target: &Curve,
    gain: impl Fn(&[Ramp; N], f64) -> f64,
) -> (f64, [Ramp; N]) {
    let error = |ramps: &[Ramp; N]| worst(&samples(|t| gain(ramps, t)), target);
    let mut best = error(&ramps);
    for step in [64_i16, 32, 16, 8, 4, 2, 1, 1] {
        for index in 0..N {
            for (curve, position) in [(-step, 0), (step, 0), (0, -step), (0, step)] {
                if best <= EXACT {
                    return (best, ramps);
                }
                let mut next = ramps;
                let ramp = &mut next[index];
                ramp.curve = (ramp.curve + curve).clamp(-1000, 1000);
                ramp.position = ramp.position.saturating_add_signed(position).clamp(1, 999);
                let error = error(&next);
                if error < best {
                    (best, ramps) = (error, next);
                }
            }
        }
    }
    (best, ramps)
}

/// Least-squares rational bend taking `base` onto `target`.
///
/// A bend is `k t / (1 - (1 - k) t)`, so `y (1 - t) = k t (1 - y)` is linear in
/// `k`. Reweighting by the denominator measures the residual as gain.
fn closest_bend(base: &Curve, target: &Curve) -> i16 {
    let mut k = 1.0_f64;
    for _ in 0..3 {
        let (mut top, mut bottom) = (0.0, 0.0);
        for (&t, &y) in base.iter().zip(target) {
            let scale = 1.0 - (1.0 - k) * t;
            let weight = 1.0 / (scale * scale).max(1e-9);
            let slope = t * (1.0 - y);
            top += weight * y * (1.0 - t) * slope;
            bottom += weight * slope * slope;
        }
        if bottom <= 0.0 {
            return 0;
        }
        k = (top / bottom).clamp(1e-6, 1e6);
    }
    (1001.0 * (1.0 - k) / (1.0 + k))
        .round()
        .clamp(-1000.0, 1000.0) as i16
}

/// Ramps whose product follows a falling `target` between two levels: the
/// first rises from the starting level, the second falls to the final one.
fn fit_pair(target: &Curve) -> (Ramp, Ramp) {
    let first = target[0];
    let last = target[SAMPLES - 1];
    let divided = |by: Curve| -> Curve {
        std::array::from_fn(|index| {
            if by[index] > 1e-9 {
                (target[index] / by[index]).clamp(0.0, 1.0)
            } else {
                1.0
            }
        })
    };
    let rise = |ramp: Ramp| samples(|t| ramp.gain(t));
    let fall = |ramp: Ramp| samples(|t| ramp.gain(1.0 - t));
    // With the original's bend mirrored on the rising ramp, the quotient of a
    // rational curve is rational too. This start is exact for those curves.
    let whole = (first - last).max(1e-9);
    let unit = reversed(target.map(|gain| ((gain - last) / whole).clamp(0.0, 1.0)));
    let mirrored = -closest_bend(&samples(|t| t), &unit);
    const PASSES: usize = 2;
    let floor = thousandths(first);
    let mut best = (f64::INFINITY, (Ramp::LINEAR, Ramp::LINEAR));
    for (curve, law) in [
        (mirrored, FadeCurveLaw::Linear),
        (0, FadeCurveLaw::Linear),
        (0, FadeCurveLaw::SmoothStep),
    ] {
        let mut start = Ramp {
            floor,
            curve,
            position: 500,
            law,
        };
        for pass in 0..PASSES {
            let end = fit(&reversed(divided(rise(start))), last, Ramp::LINEAR);
            let falling = fall(end);
            let rising = rise(start);
            let product = std::array::from_fn(|index| rising[index] * falling[index]);
            let error = worst(&product, target);
            if error < best.0 {
                best = (error, (start, end));
            }
            if best.0 <= EXACT {
                return best.1;
            }
            if pass + 1 < PASSES {
                start = fit(&divided(falling), first, start);
            }
        }
    }
    let (start, end) = best.1;
    let [start, end] = polish([start, end], target, |[start, end], t| {
        start.gain(t) * end.gain(1.0 - t)
    })
    .1;
    (start, end)
}

#[cfg(test)]
mod tests;
