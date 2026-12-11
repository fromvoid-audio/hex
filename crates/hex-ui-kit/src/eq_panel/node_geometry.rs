//! Widget-facing EQ creation-hint shapes independent of `hex-devices`.

pub use hex_ui_model::eq_panel::node_geometry::{
    CreationGesture, CreationZone, NOTCH_CREATION_EDGE, SIDE_CREATION_EDGE, creation_zone,
};

/// Map the generic `ResponseGraph` creation trigger into the EQ gesture domain.
pub fn creation_gesture(trigger: hex_widgets::ResponseGraphCreationTrigger) -> CreationGesture {
    match trigger {
        hex_widgets::ResponseGraphCreationTrigger::Click => CreationGesture::DoubleClick,
        hex_widgets::ResponseGraphCreationTrigger::Grab => CreationGesture::Grab,
        hex_widgets::ResponseGraphCreationTrigger::SpectrumPeak => CreationGesture::SpectrumPeak,
    }
}

/// Caller-owned shapes let the generic widget indicate the exact same action
/// as the canonical EQ creation resolver without depending on device/DSP types.
pub fn creation_hint(
    position: [f32; 2],
    trigger: hex_widgets::ResponseGraphCreationTrigger,
) -> hex_widgets::ResponseGraphCreationHint {
    let (id, points): (&'static str, &'static [[f32; 2]]) =
        match creation_zone(position, creation_gesture(trigger)) {
            CreationZone::LowCut => (
                "low-cut",
                &[
                    [0.06, 0.00],
                    [0.14, 0.24],
                    [0.22, 0.48],
                    [0.30, 0.67],
                    [0.39, 0.78],
                    [0.48, 0.84],
                    [0.58, 0.86],
                    [1.00, 0.86],
                ],
            ),
            CreationZone::LowShelf => (
                "low-shelf",
                &[
                    [0.00, 0.20],
                    [0.22, 0.20],
                    [0.32, 0.23],
                    [0.40, 0.32],
                    [0.46, 0.45],
                    [0.50, 0.54],
                    [0.54, 0.63],
                    [0.60, 0.76],
                    [0.68, 0.85],
                    [0.78, 0.88],
                    [1.00, 0.88],
                ],
            ),
            CreationZone::HighShelf => (
                "high-shelf",
                &[
                    [0.00, 0.88],
                    [0.22, 0.88],
                    [0.32, 0.85],
                    [0.40, 0.76],
                    [0.46, 0.63],
                    [0.50, 0.54],
                    [0.54, 0.45],
                    [0.60, 0.32],
                    [0.68, 0.23],
                    [0.78, 0.20],
                    [1.00, 0.20],
                ],
            ),
            CreationZone::HighCut => (
                "high-cut",
                &[
                    [0.00, 0.86],
                    [0.42, 0.86],
                    [0.52, 0.84],
                    [0.61, 0.78],
                    [0.70, 0.67],
                    [0.78, 0.48],
                    [0.86, 0.24],
                    [0.94, 0.00],
                ],
            ),
            CreationZone::Notch => (
                "notch",
                &[
                    [0.00, 0.84],
                    [0.24, 0.84],
                    [0.33, 0.80],
                    [0.40, 0.62],
                    [0.46, 0.26],
                    [0.50, 0.02],
                    [0.54, 0.26],
                    [0.60, 0.62],
                    [0.67, 0.80],
                    [0.76, 0.84],
                    [1.00, 0.84],
                ],
            ),
            CreationZone::Bell => (
                "bell",
                &[
                    [0.00, 0.20],
                    [0.12, 0.21],
                    [0.22, 0.28],
                    [0.30, 0.44],
                    [0.38, 0.68],
                    [0.44, 0.85],
                    [0.50, 0.92],
                    [0.56, 0.85],
                    [0.62, 0.68],
                    [0.70, 0.44],
                    [0.78, 0.28],
                    [0.88, 0.21],
                    [1.00, 0.20],
                ],
            ),
        };
    hex_widgets::ResponseGraphCreationHint { id, points }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_mirrored(left: &[[f32; 2]], right: &[[f32; 2]]) {
        assert_eq!(left.len(), right.len());
        for (&a, &b) in left.iter().zip(right.iter().rev()) {
            assert!((a[0] + b[0] - 1.0).abs() < 1e-5, "{a:?} vs {b:?}");
            assert!((a[1] - b[1]).abs() < 1e-5, "{a:?} vs {b:?}");
        }
    }

    #[test]
    fn creation_hints_match_zones_and_stay_normalized() {
        use hex_widgets::ResponseGraphCreationTrigger::{Click, Grab};
        let samples = [
            ([0.0, 0.5], Click, "low-cut"),
            ([SIDE_CREATION_EDGE, 0.0], Click, "low-cut"),
            ([0.0, 0.5], Grab, "low-shelf"),
            ([SIDE_CREATION_EDGE, 0.5], Grab, "low-shelf"),
            ([SIDE_CREATION_EDGE + 0.001, 0.5], Click, "bell"),
            ([0.5, 0.5], Grab, "bell"),
            ([1.0 - SIDE_CREATION_EDGE, 0.5], Grab, "high-shelf"),
            ([1.0, 0.5], Grab, "high-shelf"),
            ([1.0 - SIDE_CREATION_EDGE, 0.0], Click, "high-cut"),
            ([1.0, 0.5], Click, "high-cut"),
            ([0.5, NOTCH_CREATION_EDGE], Click, "notch"),
            ([0.5, 0.0], Grab, "notch"),
        ];
        for (position, trigger, expected_id) in samples {
            let hint = creation_hint(position, trigger);
            assert_eq!(
                hint.id, expected_id,
                "position={position:?} trigger={trigger:?}"
            );
            assert!((2..=16).contains(&hint.points.len()));
            for [px, py] in hint.points {
                assert!((0.0..=1.0).contains(px) && (0.0..=1.0).contains(py));
            }
            for pair in hint.points.windows(2) {
                assert!(pair[0][0] < pair[1][0], "x must strictly increase");
            }
        }
    }

    #[test]
    fn eq_filter_icons_have_authentic_cut_shelf_bell_and_notch_profiles() {
        use hex_widgets::ResponseGraphCreationTrigger::{Click, Grab};
        let low_cut = creation_hint([0.0, 0.5], Click).points;
        let high_cut = creation_hint([1.0, 0.5], Click).points;
        let low_shelf = creation_hint([0.1, 0.5], Grab).points;
        let high_shelf = creation_hint([0.9, 0.5], Grab).points;
        let bell = creation_hint([0.5, 0.5], Click).points;
        let notch = creation_hint([0.5, 0.0], Click).points;

        assert_mirrored(low_cut, high_cut);
        assert_mirrored(low_shelf, high_shelf);
        assert_mirrored(bell, bell);
        assert_mirrored(notch, notch);

        // Low-cut plunges monotonically from passband to floor without a flat bottom foot.
        assert_eq!(low_cut[0][1], 0.0);
        assert!(low_cut[1][1] >= 0.2);
        assert_eq!(low_cut[low_cut.len() - 2][1], low_cut[low_cut.len() - 1][1]);
        assert!(low_cut.windows(2).all(|w| w[0][1] <= w[1][1]));

        // Low-shelf sits on a flat lower-left shelf plateau above the floor and
        // rises monotonically via an S-transition to the upper-right passband
        // plateau, matching low-cut's left-attenuation orientation.
        assert_eq!(low_shelf[0][1], low_shelf[1][1]);
        assert!(low_shelf[0][1] > 0.1);
        assert_eq!(
            low_shelf[low_shelf.len() - 2][1],
            low_shelf[low_shelf.len() - 1][1]
        );
        assert!(low_shelf[0][1] < low_shelf[low_shelf.len() - 1][1]);
        assert!(low_shelf.windows(2).all(|w| w[0][1] <= w[1][1]));

        // Bell has rounded dome shoulders around its center peak (not a sharp 3-point triangle).
        let mid = bell.len() / 2;
        assert!(bell.len() >= 11);
        assert!(bell[mid][1] > 0.9);
        assert!(bell[mid - 1][1] > 0.8 && bell[mid + 1][1] > 0.8);

        // Notch dips sharply from flat passband shoulders.
        let nmid = notch.len() / 2;
        assert_eq!(notch[0][1], notch[1][1]);
        assert!(notch[nmid][1] < 0.05);
    }
}
