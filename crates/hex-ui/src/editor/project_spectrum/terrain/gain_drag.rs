//! Vertical travel on a track uses the same amplitude scale as its fader.
use hex_widgets::{NumericScale, NumericSpec};

pub(super) fn gain_at(start: f32, delta: f32) -> Option<f32> {
    let scale = NumericSpec::new(
        0.,
        2.,
        1.,
        NumericScale::LinearAmplitudeDecibels,
        1,
        Some("db"),
    )
    .ok()?;
    let origin = scale.to_normalized(f64::from(start)).ok()?;
    scale
        .from_normalized(origin - f64::from(delta) / 180.)
        .ok()
        .map(|value| value as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terrain_drag_raises_and_lowers_from_the_pressed_gain_without_a_jump() {
        assert_eq!(gain_at(0.5, 0.), Some(0.5));
        assert!(gain_at(0.5, -12.).unwrap() > 0.5);
        assert!(gain_at(0.5, 12.).unwrap() < 0.5);
        assert_eq!(gain_at(0.5, -512.), Some(2.));
        assert_eq!(gain_at(0.5, 512.), Some(0.));
        assert!(gain_at(0., -8.).unwrap() > 0.);
        assert_eq!(gain_at(0.5, f32::NAN), None);
    }
}
