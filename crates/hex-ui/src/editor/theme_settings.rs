//! Application-wide four-color theme preview and background persistence.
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
