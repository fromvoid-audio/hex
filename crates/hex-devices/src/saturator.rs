//! Original nonlinear stereo saturation for the native Lattice device chain.
//!
//! Supports all eight Ableton Live 12–equivalent shaping modes (`analog clip`,
//! `digital clip`, `soft sine`, `medium curve`, `hard curve`, `sinoid fold`,
//! `bass shaper`, and the 6-parameter `waveshaper`), pre/post complementary
//! `base` low-shelf and `color` peaking EQ stages, a post-shaper `dc` blocker,
//! and a post-output 0 dB `soft clip` ceiling.
//!
//! Drive and curve shaping run inside the shared 8x oversampled ADAA stage
//! (`crate::oversampling`, Pulse #4146) so monotonic curves stay below -60 dB of
//! aliasing at +36 dB drive. The device declares the stage's 11 frames of
//! latency; the dry path is delayed by the same 11 frames, so the zero-wet
//! endpoint is the exact dry signal, delayed. Bypass advances every history and
//! passes the input through undelayed (the host counts bypass as zero latency).
//! Non-finite input samples pass through to the host's audio fault boundary
//! without entering the histories.
//!
//! Saved state format:
//! - v1 (`13` bytes): `drive_db`, `output_db`, `dry_wet` (`f32` LE) + `curve`
//!   (`0 = analog clip`, `1 = digital clip`). Migrates losslessly in memory to
//!   v2 with transparent defaults (`base = 0 dB`, `color = false`,
//!   `soft_clip_out = false`, `dc_filter = false`), rendering bit-identically
//!   to v1.
//! - v2 (`56` bytes): 13 `f32` LE fields (`drive_db`, `output_db`, `dry_wet`,
//!   `base_db`, `color_freq_hz`, `color_width`, `color_depth_db`, `ws_drive`,
//!   `ws_curve`, `ws_depth`, `ws_lin`, `ws_damp`, `ws_period`) followed by 4
//!   tag bytes (`curve: 0..=7`, `color: 0..=1`, `soft_clip_out: 0..=1`,
//!   `dc_filter: 0..=1`).

use crate::oversampling::{
    BLOCK_CHUNK, Kernel, LATENCY_FRAMES, OversampleScratch, Oversampler, Shaper,
};
use hex_lattice::{
    NativeDeviceDefinition, NativeProcessorRuntime, OutputTail, PreparedNativeProcessor,
    StereoFrame, StereoMatrix,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterKind, ParameterPresentation, ParameterValue,
};
use std::any::Any;
use std::f64::consts::{FRAC_1_SQRT_2, FRAC_2_PI, FRAC_PI_2, LN_2, PI};
mod automation;

pub const SATURATOR_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.saturator");
pub const SATURATOR_STATE_VERSION: u32 = 2;
const STATE_BYTES_V1: usize = 13;
const STATE_BYTES: usize = 56;
const PARAM_COUNT: usize = 17;

const BASE_SHELF_HZ: f64 = 150.0;
const DC_BLOCKER_HZ: f64 = 10.0;
const BASS_SHAPER_BIAS: f64 = 0.14;
const WS_DAMP_SLOPE: f64 = 4.0;
const WS_TAG_A: u8 = 8;
const WS_TAG_B: u8 = 9;

/// Automation mask bits for parameters that can activate IIR/DC filter tails.
const FILTER_AUTOMATION_MASK: u32 = (1u32 << (parameter::BASE.value() - 1))
    | (1u32 << (parameter::COLOR.value() - 1))
    | (1u32 << (parameter::COLOR_DEPTH.value() - 1))
    | (1u32 << (parameter::DC_FILTER.value() - 1));

const CURVE_LABELS: &[&str] = &[
    "analog clip",
    "digital clip",
    "soft sine",
    "medium curve",
    "hard curve",
    "sinoid fold",
    "bass shaper",
    "waveshaper",
];

mod bindings;
mod definition;
mod runtime;
mod settings;
mod shapers;

pub use bindings::parameter;
use bindings::{BINDINGS, DESCRIPTORS};
pub use definition::{PreparedSaturator, SATURATOR_DEFINITION, SaturatorDefinition};
use definition::{
    amplitude_from_db, base_filter_pair, color_filter_pair, dc_blocker_pole,
    runtime_parameter_automation_supported, tail_limit_frames,
};
pub use runtime::{SaturatorBlockScratch, SaturatorRuntime};
use runtime::{TAIL_FRAMES, gain_ramp_frames};
use settings::{SaturationCurve, SaturatorSettings, decode, encode};
use shapers::{
    AnalogClip, BassShaper, DigitalClip, HardCurve, MediumCurve, SinoidFold, SoftSine, Waveshaper,
    soft_clip,
};
pub use shapers::{SaturatorTransferCurve, transfer_curve};

#[cfg(test)]
mod tests;
