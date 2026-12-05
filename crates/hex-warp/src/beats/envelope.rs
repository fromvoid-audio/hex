//! Authored decay and smoothstep curves shared by resident and sequential Beats engines.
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
        let start = schedule.point(index).output;
        let end = schedule.point(index + 1).output;
        for (age, frame) in pcm[start..end].iter_mut().enumerate() {
            if age % 1024 == 0 {
                work.check(1024 * 8)?;
            }
            let gain = (scale * age as f64 / (end - start) as f64).exp();
            *frame = finite(frame.map(|x| f64::from(x) * gain))?;
        }
    }
    Ok(())
}
