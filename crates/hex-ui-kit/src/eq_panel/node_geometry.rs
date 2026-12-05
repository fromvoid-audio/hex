//! Widget-facing EQ creation-hint shapes independent of `hex-devices`.

/// Outer five percent of the plot; side cuts take precedence over bottom notches.
pub const CUT_CREATION_EDGE: f32 = 0.05;

/// Caller-owned shapes let the generic widget indicate the exact same action
/// as the canonical EQ creation resolver without depending on device/DSP types.
pub fn creation_hint([x, y]: [f32; 2]) -> hex_widgets::ResponseGraphCreationHint {
    let (id, points): (&'static str, &'static [[f32; 2]]) = if x <= CUT_CREATION_EDGE {
        (
            "low-cut",
            &[
                [0.0, 0.05],
                [0.25, 0.1],
                [0.5, 0.7],
                [0.75, 0.8],
                [1.0, 0.8],
            ],
        )
    } else if x >= 1.0 - CUT_CREATION_EDGE {
        (
            "high-cut",
            &[
                [0.0, 0.8],
                [0.25, 0.8],
                [0.5, 0.7],
                [0.75, 0.1],
                [1.0, 0.05],
            ],
        )
    } else if y <= CUT_CREATION_EDGE {
        (
            "notch",
            &[
                [0.0, 0.8],
                [0.25, 0.8],
                [0.5, 0.05],
                [0.75, 0.8],
                [1.0, 0.8],
            ],
        )
    } else {
        (
            "bell",
            &[
                [0.0, 0.3],
                [0.25, 0.35],
                [0.5, 0.95],
                [0.75, 0.35],
                [1.0, 0.3],
            ],
        )
    };
    hex_widgets::ResponseGraphCreationHint { id, points }
}
