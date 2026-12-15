//! Generic declarative native-device panel renderer and binding contract for
//! installable Hex-native device packages (`#2994`).
//!
//! # Purpose
//! Render bounded, validated [`PackageUiSchema`] descriptions using Hex's
//! shared native GPUI controls (`NumericControl`, `Toggle`, `Selector`) and
//! existing `#2675` parameter bindings (`bindings::render_parameter`) without
//! executing package code, loading JS/webviews, or branching on `DeviceTypeId`.
//!
//! # Guarantees
//! - **Zero type-ID special cases**: layout, widget choice, numeric codecs,
//!   conditional visibility, and read-only meters come strictly from the
//!   validated schema and canonical [`NativeDeviceView`] descriptors.
//! - **Explicit capability refusal + functional fallback**: unsupported
//!   `ui_version`, unknown capability bits, unknown widget kinds, or schema
//!   validation failures refuse clearly with a lowercase status banner above
//!   functional generic [`parameter_rows::body`] controls (never decorative).
//! - **Generation-pinned identity**: every bound control carries
//!   `(project_generation, owner, DeviceId, ParameterId, type_id, package_sha256)`
//!   via `bindings::CapturedBinding`, so late UI events cannot edit removed,
//!   replaced, generation-swapped, or unavailable devices.
//! - **Presentation separation**: live meters, active voice counts, and status
//!   text come only from read-only [`PackagePresentationSnapshot`] telemetry
//!   and never mutate authored [`NativeDeviceState`] or Undo history.

mod render;
mod sample;
pub(super) use render::OutputMeter;
#[cfg(all(test, feature = "ui-test-support"))]
pub(in crate::editor) use render::output_meter;
pub(super) use sample::{SAMPLE_WIDTH, accepts_sample, with_sample};

#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests;

pub use hex_session::package_ingress::parse_package_ui_json;

pub(in crate::editor) fn installed_schema(
    id: hex_lattice_contract::DeviceTypeId,
) -> Option<&'static Result<hex_lattice_contract::package_ui::PackageUiSchema, String>> {
    hex_devices::installed_presentation(id)?.panel.as_ref()
}
pub(in crate::editor) use render::{PackageRenderInput, frame_width, render_body, with_sidechain};
