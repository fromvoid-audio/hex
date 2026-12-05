//! Shared GPUI-free EQ node coordinates and edge-creation classification.
use super::{axes, group_move::edits_q};
use hex_devices::eq::{Node, NodeKind};

/// Normalized graph position, matching the editor's inverse drag mapping.
pub fn node_position(node: &Node, rate: u32) -> [f32; 2] {
    [
        axes::x(node.frequency_hz, rate),
        if edits_q(node.kind) {
            (node.q / 0.1).ln() / (18.0_f32 / 0.1).ln()
        } else {
            (node.gain_db + 24.0) / 48.0
        },
    ]
}

// Outer five percent of the plot; side cuts take precedence over bottom notches.
pub const CUT_CREATION_EDGE: f32 = 0.05;

pub fn creation_kind([x, y]: [f32; 2]) -> NodeKind {
    if x <= CUT_CREATION_EDGE {
        NodeKind::LowCut
    } else if x >= 1.0 - CUT_CREATION_EDGE {
        NodeKind::HighCut
    } else if y <= CUT_CREATION_EDGE {
        NodeKind::Notch
    } else {
        NodeKind::Bell
    }
}
