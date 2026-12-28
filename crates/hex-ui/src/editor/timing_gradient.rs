//! Shared timing feedback for free moves in the piano roll and Arrangement.
use crate::theme;
use gpui::{Background, Rgba, linear_color_stop, linear_gradient, rgb};

const LINE_OPACITY: f32 = 0.88;
const START_OPACITY: f32 = 0.22;
/// Fractions of a grid step where the hue is purely green, amber and red.
const HUE_STAGES: [f32; 3] = [0.10, 0.25, 0.45];

/// Keep the strongest end at the nearest line, on either side of the start.
pub(super) fn timing_gradient(fraction: f32, early: bool, theme: theme::ActiveTheme) -> Background {
    let hue = hue(fraction, theme);
    let (left, right) = if early {
        (START_OPACITY, LINE_OPACITY)
    } else {
        (LINE_OPACITY, START_OPACITY)
    };
    linear_gradient(
        90.0,
        linear_color_stop(hue.opacity(left), 0.0),
        linear_color_stop(hue.opacity(right), 1.0),
    )
}

fn hue(fraction: f32, theme: theme::ActiveTheme) -> gpui::Hsla {
    let [green, amber, red] = [
        theme::PaletteRole::Success,
        theme::PaletteRole::Warning,
        theme::PaletteRole::Error,
    ]
    .map(|role| rgb(theme.color(role)));
    let [near, middle, far] = HUE_STAGES;
    let color = if fraction <= middle {
        blend(green, amber, (fraction - near) / (middle - near))
    } else {
        blend(amber, red, (fraction - middle) / (far - middle))
    };
    color.into()
}

fn blend(from: Rgba, to: Rgba, amount: f32) -> Rgba {
    let amount = amount.clamp(0.0, 1.0);
    let mix = |from: f32, to: f32| from + (to - from) * amount;
    Rgba {
        r: mix(from.r, to.r),
        g: mix(from.g, to.g),
        b: mix(from.b, to.b),
        a: 1.0,
    }
}
