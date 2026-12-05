//! GPUI/widget-facing EQ display adapters (axes formatting, creation-hint
//! shapes, and slope metadata) with no dependency on `hex-devices`.
//! Pure EQ math (node coordinates, response sampling, selection, group moves)
//! lives in `hex-devices::eq_panel`.

pub mod axes;
pub mod node_geometry;
pub use hex_ui_model::eq_panel::slope;
