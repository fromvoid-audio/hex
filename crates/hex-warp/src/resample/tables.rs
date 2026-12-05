//! Polyphase sinc/Kaiser coefficient table builders (delegated to `hex-dsp`)
//! and control-only unity-rate caches.

use super::super::*;
use super::{PHASES, TAPS, V2_BASE_TAPS, V2_STOPBAND_DB};
use std::sync::OnceLock;

#[cfg(test)]
pub(super) use hex_dsp::bessel_i0;

pub(super) fn build_v1_table_into(coefficients: &mut [f64], cutoff: f64) -> Result<(), Error> {
    hex_dsp::polyphase_blackman_sinc_table(coefficients, PHASES, TAPS, cutoff)
        .map_err(Error::Invalid)
}

pub(super) fn build_v2_table_into(
    coefficients: &mut [f64],
    taps: usize,
    cutoff: f64,
) -> Result<(), Error> {
    hex_dsp::polyphase_kaiser_sinc_table(coefficients, PHASES, taps, cutoff, V2_STOPBAND_DB)
        .map_err(Error::Invalid)
}

/// Control-only lazy cache for the unity-rate V1 Blackman-sinc polyphase table.
/// Must never be initialized from an audio callback thread.
static UNITY_V1_TABLE: OnceLock<Vec<f64>> = OnceLock::new();
/// Control-only lazy cache for the unity-rate V2 Kaiser-sinc polyphase table.
/// Must never be initialized from an audio callback thread.
static UNITY_V2_TABLE: OnceLock<Vec<f64>> = OnceLock::new();

pub(super) fn unity_v1_table() -> Result<&'static [f64], Error> {
    if let Some(table) = UNITY_V1_TABLE.get() {
        return Ok(table.as_slice());
    }
    let mut table = buffer(TAPS * PHASES, 0.0)?;
    build_v1_table_into(&mut table, 1.0)?;
    Ok(UNITY_V1_TABLE.get_or_init(|| table).as_slice())
}

pub(super) fn unity_v2_table() -> Result<&'static [f64], Error> {
    if let Some(table) = UNITY_V2_TABLE.get() {
        return Ok(table.as_slice());
    }
    let mut table = buffer(V2_BASE_TAPS * (PHASES + 1), 0.0)?;
    build_v2_table_into(&mut table, V2_BASE_TAPS, 1.0)?;
    Ok(UNITY_V2_TABLE.get_or_init(|| table).as_slice())
}
