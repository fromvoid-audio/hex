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
