//! Native adapter for canonical compiled playback and host sample conversion.
//!
//! A complete bounded stereo chunk is validated through its final channel/sample conversion before
//! host copying, gain-delivery confirmation or spectrum capture. Failure silences/stops the failed
//! chunk and latches its cause; already committed prefix output remains intact. Float output
//! preserves finite range, integer output uses the native conversion law, and extra channels
//! receive silence. Stream setup, reopen and final teardown stay on the lifecycle/control lane,
//! not the callback.

mod callback;
mod open;
#[cfg(target_os = "macos")]
mod output_presentation;
mod plan;
mod transport;

#[cfg(target_os = "macos")]
pub use output_presentation::PluginOutputObservation;
pub use plan::{PluginBridgeQuantum, PreparedOutput, WorkerOutputProfile, WorkerPreparedOutput};

use callback::build;
#[cfg(test)]
use callback::{callback_start_interval, render_host_callback};
use open::bridge_callback_request;
pub(crate) use open::{Opened, open_prepared, open_prepared_with_selection};
pub(crate) use plan::PreparedOutputKind;
use plan::{BridgeStreamPlan, negotiate_output_buffer_plan};
use transport::record_callback_timing_optional;
#[cfg(test)]
use transport::{copy_host_chunk, finish_transport_copy, mono_mean, record_callback_timing};
pub(crate) use transport::{finish_host_chunk, valid_transport_buffer};
#[cfg(feature = "worker-test-support")]
pub(crate) use transport::{
    headless_worker_output, headless_worker_output_with_options,
    headless_worker_output_with_outcomes,
};

#[cfg(test)]
use crate::prepared;
#[cfg(test)]
use hex_engine::Frame;
#[cfg(test)]
use std::{sync::Arc, time::Instant};

#[cfg(test)]
mod handoff_profile;
#[cfg(test)]
#[path = "device_midi_recording_tests.rs"]
mod midi_recording_tests;
#[cfg(test)]
#[path = "device_native_parameter_input_tests.rs"]
pub(crate) mod native_parameter_input_tests;
#[cfg(test)]
mod physical_callback_tests;
#[cfg(test)]
mod plugin_transport_tests;
#[cfg(test)]
mod tests;
