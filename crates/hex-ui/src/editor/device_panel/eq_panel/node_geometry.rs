//! Re-exported from `hex_ui_model::eq_panel::node_geometry` and `hex_ui_kit::eq_panel::node_geometry`.
pub(super) use hex_ui_kit::eq_panel::node_geometry::{creation_gesture, creation_hint};
#[cfg(all(test, not(feature = "ui-test-support")))]
pub(super) use hex_ui_model::eq_panel::node_geometry::{
    CreationGesture, NOTCH_CREATION_EDGE, SIDE_CREATION_EDGE,
};
pub(super) use hex_ui_model::eq_panel::node_geometry::{creation_kind, node_position};
