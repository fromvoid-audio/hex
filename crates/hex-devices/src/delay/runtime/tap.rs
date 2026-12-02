//! Delay-line ring sampling and linear/cubic stereo tap interpolation.
use super::*;

#[inline(always)]
pub(super) fn sample(ring: &[StereoFrame], s: &Scalar, age: usize, lane: usize) -> f64 {
    if age == 0 || age > s.valid {
        return 0.0;
    }
    let len = ring.len();
    let idx = if s.next >= age {
        s.next - age
    } else {
        s.next + len - age
    };
    f64::from(ring[idx][lane])
}

#[inline(always)]
pub(super) fn cubic_interp(previous: f64, a: f64, b: f64, next: f64, f: f64) -> f64 {
    a + 0.5
        * f
        * (b - previous
            + f * (2.0 * previous - 5.0 * a + 4.0 * b - next
                + f * (3.0 * (a - b) + next - previous)))
}

#[inline(always)]
pub(super) fn tap(
    ring: &[StereoFrame],
    s: &Scalar,
    time: f64,
    lane: usize,
    hq: bool,
    freeze: bool,
) -> f64 {
    if freeze {
        return sample(ring, s, time.round() as usize, lane);
    }
    let whole = time.floor() as usize;
    let f = time - whole as f64;
    if hq && f != 0.0 && whole >= 2 && whole + 2 <= s.valid {
        let len = ring.len();
        let lag0 = whole - 1;
        let i0 = if s.next >= lag0 {
            s.next - lag0
        } else {
            s.next + len - lag0
        };
        if i0 >= 3 {
            let slice = &ring[i0 - 3..=i0];
            return cubic_interp(
                f64::from(slice[3][lane]),
                f64::from(slice[2][lane]),
                f64::from(slice[1][lane]),
                f64::from(slice[0][lane]),
                f,
            );
        }
        let i1 = if i0 == 0 { len - 1 } else { i0 - 1 };
        let i2 = if i1 == 0 { len - 1 } else { i1 - 1 };
        let i3 = if i2 == 0 { len - 1 } else { i2 - 1 };
        return cubic_interp(
            f64::from(ring[i0][lane]),
            f64::from(ring[i1][lane]),
            f64::from(ring[i2][lane]),
            f64::from(ring[i3][lane]),
            f,
        );
    }
    let a = sample(ring, s, whole, lane);
    let b = sample(ring, s, whole + 1, lane);
    if !hq || f == 0.0 {
        return a + (b - a) * f;
    }
    let previous = sample(ring, s, whole - 1, lane);
    let next = sample(ring, s, whole + 2, lane);
    cubic_interp(previous, a, b, next, f)
}

#[inline(always)]
pub(super) fn tap_stereo(
    ring: &[StereoFrame],
    s: &Scalar,
    times: [f64; 2],
    hq: bool,
    freeze: bool,
) -> [f64; 2] {
    if !freeze && times[0] == times[1] {
        let whole = times[0].floor() as usize;
        let f = times[0] - whole as f64;
        if hq && f != 0.0 && whole >= 2 && whole + 2 <= s.valid {
            let len = ring.len();
            let lag0 = whole - 1;
            let i0 = if s.next >= lag0 {
                s.next - lag0
            } else {
                s.next + len - lag0
            };
            if i0 >= 3 {
                let slice = &ring[i0 - 3..=i0];
                return [
                    cubic_interp(
                        f64::from(slice[3][0]),
                        f64::from(slice[2][0]),
                        f64::from(slice[1][0]),
                        f64::from(slice[0][0]),
                        f,
                    ),
                    cubic_interp(
                        f64::from(slice[3][1]),
                        f64::from(slice[2][1]),
                        f64::from(slice[1][1]),
                        f64::from(slice[0][1]),
                        f,
                    ),
                ];
            }
            let i1 = if i0 == 0 { len - 1 } else { i0 - 1 };
            let i2 = if i1 == 0 { len - 1 } else { i1 - 1 };
            let i3 = if i2 == 0 { len - 1 } else { i2 - 1 };
            return [
                cubic_interp(
                    f64::from(ring[i0][0]),
                    f64::from(ring[i1][0]),
                    f64::from(ring[i2][0]),
                    f64::from(ring[i3][0]),
                    f,
                ),
                cubic_interp(
                    f64::from(ring[i0][1]),
                    f64::from(ring[i1][1]),
                    f64::from(ring[i2][1]),
                    f64::from(ring[i3][1]),
                    f,
                ),
            ];
        }
        if (!hq || f == 0.0) && whole >= 1 && whole < s.valid {
            let len = ring.len();
            let i1 = if s.next >= whole {
                s.next - whole
            } else {
                s.next + len - whole
            };
            let i2 = if i1 == 0 { len - 1 } else { i1 - 1 };
            let a0 = f64::from(ring[i1][0]);
            let b0 = f64::from(ring[i2][0]);
            let a1 = f64::from(ring[i1][1]);
            let b1 = f64::from(ring[i2][1]);
            return [a0 + (b0 - a0) * f, a1 + (b1 - a1) * f];
        }
    }
    [
        tap(ring, s, times[0], 0, hq, freeze),
        tap(ring, s, times[1], 1, hq, freeze),
    ]
}
