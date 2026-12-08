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

/// Outer five percent of the plot; far-left/right cuts take precedence over
/// bottom notches and shelves.
pub const CUT_CREATION_EDGE: f32 = 0.05;

/// Outer fifteen percent of the plot; between `CUT_CREATION_EDGE` and
/// `SHELF_CREATION_EDGE`, creation resolves to low/high shelves unless inside
/// the bottom notch strip.
pub const SHELF_CREATION_EDGE: f32 = 0.15;

/// Device-independent classification of an EQ plot creation zone, shared by
/// canonical node creation (`creation_kind`) and widget hover hints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreationZone {
    LowCut,
    LowShelf,
    Bell,
    HighShelf,
    HighCut,
    Notch,
}

pub fn creation_zone([x, y]: [f32; 2]) -> CreationZone {
    if x <= CUT_CREATION_EDGE {
        CreationZone::LowCut
    } else if x >= 1.0 - CUT_CREATION_EDGE {
        CreationZone::HighCut
    } else if y <= CUT_CREATION_EDGE {
        CreationZone::Notch
    } else if x <= SHELF_CREATION_EDGE {
        CreationZone::LowShelf
    } else if x >= 1.0 - SHELF_CREATION_EDGE {
        CreationZone::HighShelf
    } else {
        CreationZone::Bell
    }
}

pub fn creation_kind(position: [f32; 2]) -> NodeKind {
    match creation_zone(position) {
        CreationZone::LowCut => NodeKind::LowCut,
        CreationZone::LowShelf => NodeKind::LowShelf,
        CreationZone::Bell => NodeKind::Bell,
        CreationZone::HighShelf => NodeKind::HighShelf,
        CreationZone::HighCut => NodeKind::HighCut,
        CreationZone::Notch => NodeKind::Notch,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creation_zones_split_far_cuts_near_shelves_bottom_notch_and_interior_bell() {
        assert_eq!(creation_kind([0.0, 0.5]), NodeKind::LowCut);
        assert_eq!(creation_kind([CUT_CREATION_EDGE, 0.5]), NodeKind::LowCut);
        assert_eq!(
            creation_kind([CUT_CREATION_EDGE + 0.001, 0.5]),
            NodeKind::LowShelf
        );
        assert_eq!(
            creation_kind([SHELF_CREATION_EDGE, 0.5]),
            NodeKind::LowShelf
        );
        assert_eq!(
            creation_kind([SHELF_CREATION_EDGE + 0.001, 0.5]),
            NodeKind::Bell
        );
        assert_eq!(creation_kind([0.5, 0.5]), NodeKind::Bell);
        assert_eq!(
            creation_kind([1.0 - SHELF_CREATION_EDGE - 0.001, 0.5]),
            NodeKind::Bell
        );
        assert_eq!(
            creation_kind([1.0 - SHELF_CREATION_EDGE, 0.5]),
            NodeKind::HighShelf
        );
        assert_eq!(
            creation_kind([1.0 - CUT_CREATION_EDGE - 0.001, 0.5]),
            NodeKind::HighShelf
        );
        assert_eq!(
            creation_kind([1.0 - CUT_CREATION_EDGE, 0.5]),
            NodeKind::HighCut
        );
        assert_eq!(creation_kind([1.0, 0.5]), NodeKind::HighCut);

        // Side cuts override the bottom notch strip; bottom notch overrides shelves and bell.
        for x in [0.0, CUT_CREATION_EDGE] {
            assert_eq!(creation_kind([x, 0.0]), NodeKind::LowCut);
        }
        for x in [1.0 - CUT_CREATION_EDGE, 1.0] {
            assert_eq!(creation_kind([x, 0.0]), NodeKind::HighCut);
        }
        for x in [
            CUT_CREATION_EDGE + 0.001,
            SHELF_CREATION_EDGE,
            0.5,
            1.0 - SHELF_CREATION_EDGE,
            1.0 - CUT_CREATION_EDGE - 0.001,
        ] {
            for y in [0.0, CUT_CREATION_EDGE] {
                assert_eq!(creation_kind([x, y]), NodeKind::Notch);
            }
        }
        assert_eq!(
            creation_kind([SHELF_CREATION_EDGE, CUT_CREATION_EDGE + 0.001]),
            NodeKind::LowShelf
        );
        assert_eq!(
            creation_kind([1.0 - SHELF_CREATION_EDGE, CUT_CREATION_EDGE + 0.001]),
            NodeKind::HighShelf
        );
        assert_eq!(
            creation_kind([0.5, CUT_CREATION_EDGE + 0.001]),
            NodeKind::Bell
        );
    }
}
