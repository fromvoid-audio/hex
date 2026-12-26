//! Control-side geometry, independent of the two runtime delay buffers.
use super::{MAX_DELAY_MS, MIN_DB, dsp, settings};
use hex_lattice_contract::{
    DeviceContractError, NativeDeviceState, is_supported_device_sample_rate,
};

#[derive(Clone, Copy)]
pub struct FilterDelayTap(settings::TapSettings);

/// Left, summed, right, in panel order.
pub fn preview(state: &NativeDeviceState) -> Result<[FilterDelayTap; 3], DeviceContractError> {
    Ok(settings::decode(state)?.taps.map(FilterDelayTap))
}

impl FilterDelayTap {
    /// Small-signal repeat positions in the first second, with levels scaled
    /// from -60 to +12 dB. Bound the work for sub-pixel intervals.
    pub fn echoes(self) -> Vec<[f32; 2]> {
        let tap = self.0;
        if !tap.on || tap.volume_db <= MIN_DB {
            return Vec::new();
        }
        let mut echoes = Vec::new();
        let mut level = tap.volume_db;
        let decay = 20. * tap.feedback.max(f32::MIN_POSITIVE).log10();
        for n in 1..=64 {
            let time = tap.time_ms * n as f32;
            if time > MAX_DELAY_MS || level <= MIN_DB {
                break;
            }
            echoes.push([time / MAX_DELAY_MS, (level - MIN_DB) / (12. - MIN_DB)]);
            level += decay;
        }
        echoes
    }

    /// Linear magnitude on the panel's log axis, from 20 Hz to 20 kHz.
    pub fn band(self, sample_rate: u32) -> Result<Vec<[f32; 2]>, DeviceContractError> {
        if !is_supported_device_sample_rate(sample_rate) {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let tap = self.0;
        if !tap.on {
            return Ok(Vec::new());
        }
        let filter = dsp::tap_bandpass(
            tap.filter_freq_hz.into(),
            tap.filter_width.into(),
            sample_rate,
        );
        let rate = f64::from(sample_rate);
        Ok((0..=192)
            .map(|i| {
                let x = i as f64 / 192.;
                let hz = 20. * 1000_f64.powf(x);
                let gain = filter.magnitude_at_hz(hz, rate).unwrap_or(0.);
                [x as f32, gain.clamp(0., 1.) as f32]
            })
            .collect())
    }
}
