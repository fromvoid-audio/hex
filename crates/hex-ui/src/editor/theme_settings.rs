//! Settings navigation, theme preview and background persistence.
use super::{EditorView, ThemeSettingsEscape};

mod controls;
mod model;
mod persistence;
#[cfg(all(test, feature = "ui-test-support"))]
mod tests;
mod view;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod vst3_editor;

pub(super) use model::ThemeSettingsState;
#[cfg(not(test))]
pub(super) use model::default_preferences_path;
pub(super) use view::{handle_escape_action, overlay};

#[cfg(all(test, feature = "ui-test-support"))]
pub(super) fn click_tab(visual: &mut gpui::VisualTestContext, id: &'static str) {
    visual.run_until_parked();
    let bounds = visual.debug_bounds(id).expect("settings tab");
    visual.simulate_click(bounds.center(), gpui::Modifiers::default());
    visual.run_until_parked();
}

/// Presentation only. The first eight slots follow TRACK_CHOICES. Project and
/// preference keys continue to identify the original palette entries.
pub(super) fn palette_slot(color: hex_project::ElementColor) -> &'static str {
    use hex_project::ElementColor;
    match color {
        ElementColor::Red => "1",
        ElementColor::Orange => "2",
        ElementColor::Amber => "3",
        ElementColor::Olive => "4",
        ElementColor::Green => "5",
        ElementColor::Cyan => "6",
        ElementColor::Violet => "7",
        ElementColor::Rose => "8",
        ElementColor::Blue => "9",
        ElementColor::Gray => "10",
    }
}
