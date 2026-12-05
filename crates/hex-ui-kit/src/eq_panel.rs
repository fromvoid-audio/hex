//! GPUI/widget-facing EQ display adapters (axes formatting, creation-hint
//! shapes, and slope metadata) with no direct dependency on `hex-devices`.
//! Pure EQ math (node coordinates, response sampling, selection, group moves)
//! lives in `hex-ui-model::eq_panel`.

pub mod axes;
pub mod node_geometry;
pub use hex_ui_model::eq_panel::slope;
