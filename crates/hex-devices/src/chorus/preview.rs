//! The two quadrature delay times in each channel over one second.
use super::{MAX_MOD_EXCURSION_MS, TAU, scalar::compute_width_rotation, settings};
use hex_lattice_contract::{DeviceContractError, NativeDeviceState};

pub struct ChorusPreview {
    pub delay_ms: f32,
    pub range_ms: [f32; 2],
    /// In milliseconds, left pair followed by right pair, starting at phase zero.
    pub voices: [[f32; 129]; 4],
}

pub fn preview(state: &NativeDeviceState) -> Result<ChorusPreview, DeviceContractError> {
    let settings = settings::decode(state)?;
    let (sin, cos) = compute_width_rotation(settings.stereo_width.into());
    let depth = f64::from(settings.amount) * MAX_MOD_EXCURSION_MS * 0.5;
    let delay = |phase: f64| (f64::from(settings.delay_ms) + depth * phase).max(0.5) as f32;
    let mut voices = [[0.; 129]; 4];
    let [left_sin, left_cos, right_sin, right_cos] = &mut voices;
    for (i, sample) in left_sin.iter_mut().enumerate() {
        let phase = i as f64 / 128. * TAU * f64::from(settings.rate_hz);
        let (s, c) = phase.sin_cos();
        *sample = delay(s);
        left_cos[i] = delay(c);
        right_sin[i] = delay(s * cos + c * sin);
        right_cos[i] = delay(c * cos - s * sin);
    }
    Ok(ChorusPreview {
        delay_ms: settings.delay_ms,
        range_ms: [delay(-1.), delay(1.)],
        voices,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use settings::{ChorusSettings, encode};

    #[test]
    fn quadrature_voices_follow_rate_width_and_minimum_delay() {
        let mut settings = ChorusSettings {
            amount: 1.,
            delay_ms: 2.,
            rate_hz: 1.,
            stereo_width: 1.,
            ..Default::default()
        };
        let draw = |s| preview(&encode(s).unwrap()).unwrap();
        let p = draw(settings);
        assert_eq!(p.range_ms, [0.5, 8.]);
        assert_eq!(p.voices[0][32], 8.);
        assert_eq!(p.voices[0][96], 0.5);
        assert_eq!(p.voices[1], p.voices[2]);
        settings.stereo_width = 0.;
        settings.rate_hz = 2.;
        let p = draw(settings);
        assert_eq!(p.voices[0][16], 8.);
        assert_eq!(p.voices[..2], p.voices[2..]);
        settings.amount = 0.;
        assert_eq!(draw(settings).voices, [[2.; 129]; 4]);
    }
}
