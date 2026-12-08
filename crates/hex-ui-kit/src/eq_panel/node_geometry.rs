//! Widget-facing EQ creation-hint shapes independent of `hex-devices`.

pub use hex_ui_model::eq_panel::node_geometry::{
    CUT_CREATION_EDGE, CreationZone, SHELF_CREATION_EDGE, creation_zone,
};

/// Caller-owned shapes let the generic widget indicate the exact same action
/// as the canonical EQ creation resolver without depending on device/DSP types.
pub fn creation_hint(position: [f32; 2]) -> hex_widgets::ResponseGraphCreationHint {
    let (id, points): (&'static str, &'static [[f32; 2]]) = match creation_zone(position) {
        CreationZone::LowCut => (
            "low-cut",
            &[
                [0.0, 0.05],
                [0.25, 0.1],
                [0.5, 0.7],
                [0.75, 0.8],
                [1.0, 0.8],
            ],
        ),
        CreationZone::LowShelf => (
            "low-shelf",
            &[
                [0.0, 0.85],
                [0.3, 0.85],
                [0.5, 0.55],
                [0.7, 0.25],
                [1.0, 0.25],
            ],
        ),
        CreationZone::HighShelf => (
            "high-shelf",
            &[
                [0.0, 0.25],
                [0.3, 0.25],
                [0.5, 0.55],
                [0.7, 0.85],
                [1.0, 0.85],
            ],
        ),
        CreationZone::HighCut => (
            "high-cut",
            &[
                [0.0, 0.8],
                [0.25, 0.8],
                [0.5, 0.7],
                [0.75, 0.1],
                [1.0, 0.05],
            ],
        ),
        CreationZone::Notch => (
            "notch",
            &[
                [0.0, 0.8],
                [0.25, 0.8],
                [0.5, 0.05],
                [0.75, 0.8],
                [1.0, 0.8],
            ],
        ),
        CreationZone::Bell => (
            "bell",
            &[
                [0.0, 0.3],
                [0.25, 0.35],
                [0.5, 0.95],
                [0.75, 0.35],
                [1.0, 0.3],
            ],
        ),
    };
    hex_widgets::ResponseGraphCreationHint { id, points }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creation_hints_match_zones_and_stay_normalized() {
        let samples = [
            ([0.0, 0.5], "low-cut"),
            ([CUT_CREATION_EDGE, 0.0], "low-cut"),
            ([CUT_CREATION_EDGE + 0.001, 0.5], "low-shelf"),
            ([SHELF_CREATION_EDGE, 0.5], "low-shelf"),
            ([SHELF_CREATION_EDGE + 0.001, 0.5], "bell"),
            ([0.5, 0.5], "bell"),
            ([1.0 - SHELF_CREATION_EDGE, 0.5], "high-shelf"),
            ([1.0 - CUT_CREATION_EDGE - 0.001, 0.5], "high-shelf"),
            ([1.0 - CUT_CREATION_EDGE, 0.0], "high-cut"),
            ([1.0, 0.5], "high-cut"),
            ([SHELF_CREATION_EDGE, CUT_CREATION_EDGE], "notch"),
            ([0.5, 0.0], "notch"),
        ];
        for (position, expected_id) in samples {
            let hint = creation_hint(position);
            assert_eq!(hint.id, expected_id, "position={position:?}");
            assert!(hint.points.len() >= 2);
            for [px, py] in hint.points {
                assert!((0.0..=1.0).contains(px) && (0.0..=1.0).contains(py));
            }
        }
    }
}
