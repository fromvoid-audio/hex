// Compile the real axes and response owners within their production module path.
use hex_devices::eq::{self, EqState, Node, NodeId};
use hex_lattice_contract::NativeDeviceState;
use hex_ui_model::eq_panel::sampling;
use hex_widgets::ResponseGraphModel;

#[path = "../../src/editor/device_panel/eq_panel/response.rs"]
mod response;
