//! Calibrated EQ frequency normalization matching authored curves and nodes.

pub fn upper(rate: u32) -> f32 {
    (rate as f32 * 0.49).min(20_000.0)
}

pub fn x(frequency: f32, rate: u32) -> f32 {
    x_with_upper(frequency, upper(rate))
}

pub fn x_with_upper(frequency: f32, upper: f32) -> f32 {
    ((frequency / 20.0).ln() / (upper / 20.0).ln()).clamp(0.0, 1.0)
}
