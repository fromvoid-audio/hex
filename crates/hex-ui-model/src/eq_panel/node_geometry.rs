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

/// Outer fifteen percent of the plot reserved for side-band creation:
/// curve/Command grabs always create low/high shelves, while double-clicks
/// create low/high cuts. Side zones take precedence over the bottom notch strip.
pub const SIDE_CREATION_EDGE: f32 = 0.15;

/// Bottom five percent of the interior plot reserved for notch creation.
pub const NOTCH_CREATION_EDGE: f32 = 0.05;

/// Focused Bell Q used when creating a band from a grabbed spectrum peak.
pub const SPECTRUM_PEAK_BELL_Q: f32 = 3.0;

/// Gesture mode used to classify EQ node creation on the plot sides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreationGesture {
    /// Blank-space double-click (creates cuts on the sides).
    DoubleClick,
    /// Direct curve grab or Command-drag (always creates shelves on the sides).
    Grab,
    /// Grabbing a frozen spectrum peak (always creates a Bell across the full plot).
    SpectrumPeak,
}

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

pub fn creation_zone([x, y]: [f32; 2], gesture: CreationGesture) -> CreationZone {
    if gesture == CreationGesture::SpectrumPeak {
        return CreationZone::Bell;
    }
    if x <= SIDE_CREATION_EDGE {
        match gesture {
            CreationGesture::DoubleClick => CreationZone::LowCut,
            CreationGesture::Grab => CreationZone::LowShelf,
            CreationGesture::SpectrumPeak => CreationZone::Bell,
        }
    } else if x >= 1.0 - SIDE_CREATION_EDGE {
        match gesture {
            CreationGesture::DoubleClick => CreationZone::HighCut,
            CreationGesture::Grab => CreationZone::HighShelf,
            CreationGesture::SpectrumPeak => CreationZone::Bell,
        }
    } else if y <= NOTCH_CREATION_EDGE {
        CreationZone::Notch
    } else {
        CreationZone::Bell
    }
}

pub fn creation_kind(position: [f32; 2], gesture: CreationGesture) -> NodeKind {
    match creation_zone(position, gesture) {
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
    fn creation_zones_split_grab_shelves_double_click_cuts_bottom_notch_and_interior_bell() {
        for x in [0.0, 0.05, SIDE_CREATION_EDGE] {
            for y in [0.0, NOTCH_CREATION_EDGE, 0.5, 1.0] {
                assert_eq!(
                    creation_kind([x, y], CreationGesture::Grab),
                    NodeKind::LowShelf,
                    "grab on left side ({x}, {y}) must always create low shelf"
                );
                assert_eq!(
                    creation_kind([x, y], CreationGesture::DoubleClick),
                    NodeKind::LowCut,
                    "double-click on left side ({x}, {y}) must create low cut"
                );
            }
        }
        for x in [1.0 - SIDE_CREATION_EDGE, 0.95, 1.0] {
            for y in [0.0, NOTCH_CREATION_EDGE, 0.5, 1.0] {
                assert_eq!(
                    creation_kind([x, y], CreationGesture::Grab),
                    NodeKind::HighShelf,
                    "grab on right side ({x}, {y}) must always create high shelf"
                );
                assert_eq!(
                    creation_kind([x, y], CreationGesture::DoubleClick),
                    NodeKind::HighCut,
                    "double-click on right side ({x}, {y}) must create high cut"
                );
            }
        }
        for gesture in [CreationGesture::Grab, CreationGesture::DoubleClick] {
            for x in [
                SIDE_CREATION_EDGE + 0.001,
                0.5,
                1.0 - SIDE_CREATION_EDGE - 0.001,
            ] {
                for y in [0.0, NOTCH_CREATION_EDGE] {
                    assert_eq!(creation_kind([x, y], gesture), NodeKind::Notch);
                }
                for y in [NOTCH_CREATION_EDGE + 0.001, 0.5, 1.0] {
                    assert_eq!(creation_kind([x, y], gesture), NodeKind::Bell);
                }
            }
        }
        for x in [0.0, 0.05, 0.5, 0.95, 1.0] {
            for y in [0.0, 0.02, 0.5, 1.0] {
                assert_eq!(
                    creation_kind([x, y], CreationGesture::SpectrumPeak),
                    NodeKind::Bell,
                    "spectrum peak grab at ({x}, {y}) must always create a bell"
                );
            }
        }
    }
}
