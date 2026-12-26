//! A short control-side probe. No playback state or queued audio is touched.
use super::{ReduxDefinition, bindings::decode};
use crate::inline_owned::InlinePreparedProcessor;
use hex_lattice::{EMPTY_DEVICE_RESOURCES, NativeProcessorRuntime};
use hex_lattice_contract::{DeviceContractError, NativeDeviceState};

const POINTS: usize = 48;

pub struct CrushPreview {
    pub input: [f32; POINTS],
    pub output: [f32; POINTS],
    pub dry: f32,
    pub span_ms: f32,
    sample_rate: u32,
    stride: usize,
}

impl CrushPreview {
    /// Keep a moving trace on the settings' time axis, even across a zoom boundary.
    pub fn with_state(&self, state: &NativeDeviceState) -> Result<Self, DeviceContractError> {
        probe(state, self.sample_rate, Some(self.stride))
    }
}

/// Process a repeatable reference through a fresh instance of the same reducer.
/// Expand the time window for slow clocks. Even at the lowest rate the probe
/// processes at most 3072 stereo frames and retains only 48 paired samples.
pub fn preview(
    state: &NativeDeviceState,
    sample_rate: u32,
) -> Result<CrushPreview, DeviceContractError> {
    probe(state, sample_rate, None)
}

fn probe(
    state: &NativeDeviceState,
    sample_rate: u32,
    fixed_stride: Option<usize>,
) -> Result<CrushPreview, DeviceContractError> {
    let prepared = ReduxDefinition::prepare_owned(state, sample_rate, &[])?;
    let settings = decode(state)?;
    let mut processor = prepared.create_inline_runtime();
    let rate = sample_rate as f32;
    let stride = fixed_stride.unwrap_or(if settings.rate_hz >= rate / 8. {
        1
    } else if settings.rate_hz >= rate / 32. {
        4
    } else if settings.rate_hz >= rate / 128. {
        16
    } else {
        64
    });
    let mut input = [0.; POINTS];
    let mut output = [0.; POINTS];
    for block in 0..stride {
        let start = block * POINTS;
        let mut frames: [[f32; 2]; POINTS] = std::array::from_fn(|i| {
            let t = (start + i) as f32 / (POINTS * stride) as f32;
            [0.85 * (2. * std::f32::consts::TAU * t + 0.3).sin(); 2]
        });
        let source = frames;
        processor.process_block(&mut frames, &EMPTY_DEVICE_RESOURCES);
        for i in 0..POINTS {
            if (start + i).is_multiple_of(stride) {
                let j = (start + i) / stride;
                input[j] = source[i][0];
                output[j] = frames[i][0];
            }
        }
    }
    Ok(CrushPreview {
        input,
        output,
        dry: 1. - settings.dry_wet,
        span_ms: (POINTS * stride) as f32 * 1000. / rate,
        sample_rate,
        stride,
    })
}
