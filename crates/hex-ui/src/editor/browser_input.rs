//! Application styling and domain limits for the shared native text input.
//! Search filtering and canonical name edits remain with their current owners.
use crate::theme;
use gpui::{App, Context, Entity};
use hex_widgets::{TextInput, TextInputConfig, TextInputKind};
fn clear_action_style(active_theme: theme::ActiveTheme) -> hex_widgets::ActionStyle {
    let style = theme::control_style(active_theme);
    hex_widgets::ActionStyle {
        background: style.muted,
        text: style.raised,
        hover_background: style.text,
        hover_text: Some(style.raised),
    }
}
fn config(active_theme: theme::ActiveTheme, kind: TextInputKind) -> TextInputConfig {
    TextInputConfig {
        id: if kind == TextInputKind::Search {
            "browser-search"
        } else {
            "clip-name-input"
        }
        .into(),
        kind,
        style: theme::control_style(active_theme),
        action_style: clear_action_style(active_theme),
        font_family: theme::FONT_FAMILY.into(),
        placeholder: theme::text(shortcut!("search · ", cmd, "+f")),
        clear_name: theme::text("clear search"),
        clear_glyph: theme::text("×"),
        max_bytes: if kind == TextInputKind::Value {
            hex_project::MAX_NAME_BYTES
        } else {
            65_536
        },
    }
}
pub(super) fn search(cx: &mut Context<TextInput>) -> TextInput {
    let settings = config(theme::ActiveTheme::get(cx), TextInputKind::Search);
    TextInput::new(cx, settings)
}
pub(super) fn plugin_parameter_search(cx: &mut Context<TextInput>) -> TextInput {
    let mut settings = config(theme::ActiveTheme::get(cx), TextInputKind::Search);
    settings.id = "vst3-parameter-search".into();
    settings.placeholder = theme::text("search parameters");
    settings.max_bytes = 256;
    TextInput::new(cx, settings)
}
pub(super) fn track_tag_name(cx: &mut Context<TextInput>) -> TextInput {
    let mut settings = config(theme::ActiveTheme::get(cx), TextInputKind::Value);
    settings.id = "track-tag-name".into();
    settings.placeholder = theme::text("new tag…");
    settings.max_bytes = hex_project::MAX_TRACK_TAG_BYTES;
    TextInput::new(cx, settings)
}
pub(super) fn tag_input(cx: &mut Context<TextInput>) -> TextInput {
    let mut settings = config(theme::ActiveTheme::get(cx), TextInputKind::Value);
    settings.id = "browser-mini-tag-text".into();
    settings.placeholder = theme::text("tag");
    settings.max_bytes = hex_library::catalog::MAX_TAG_BYTES;
    TextInput::new(cx, settings)
}
pub(super) fn taxonomy_tag_input(
    initial: Option<&str>,
    placeholder: &'static str,
    cx: &mut Context<TextInput>,
) -> TextInput {
    let mut settings = config(theme::ActiveTheme::get(cx), TextInputKind::Value);
    settings.id = "browser-taxonomy-tag-text".into();
    settings.placeholder = theme::text(placeholder);
    settings.max_bytes = hex_library::catalog::MAX_TAG_BYTES * 2 + 1;
    let mut input = TextInput::new(cx, settings);
    if let Some(text) = initial {
        input.set_text(text, cx);
        input.select_all_text(cx);
    }
    input
}
pub(super) fn metronome_pattern_name(cx: &mut Context<TextInput>) -> TextInput {
    let mut settings = config(theme::ActiveTheme::get(cx), TextInputKind::Value);
    settings.id = "metro-pattern-name".into();
    settings.placeholder = theme::text("pattern name");
    settings.max_bytes = hex_preferences::metronome_patterns::MAX_NAME_BYTES;
    TextInput::new(cx, settings)
}
pub(super) fn groove_name_input(name: &str, cx: &mut Context<TextInput>) -> TextInput {
    let mut settings = config(theme::ActiveTheme::get(cx), TextInputKind::Value);
    settings.id = "groove-name".into();
    settings.placeholder = theme::text("groove name");
    settings.max_bytes = 128;
    let mut input = TextInput::new(cx, settings);
    input.set_text(name, cx);
    input
}
pub(super) fn file_name_input(initial: &str, cx: &mut Context<TextInput>) -> TextInput {
    let mut settings = config(theme::ActiveTheme::get(cx), TextInputKind::Value);
    settings.id = "browser-file-name".into();
    settings.placeholder = theme::text("file name");
    settings.max_bytes = 255;
    let mut input = TextInput::new(cx, settings);
    input.set_text(initial, cx);
    input.select_all_text(cx);
    input
}
pub(super) fn collection_name_input(
    initial: Option<&str>,
    cx: &mut Context<TextInput>,
) -> TextInput {
    let mut settings = config(theme::ActiveTheme::get(cx), TextInputKind::Value);
    settings.id = "browser-collection-name-text".into();
    settings.placeholder = theme::text("collection");
    settings.max_bytes = hex_preferences::MAX_COLLECTION_NAME_BYTES;
    let mut input = TextInput::new(cx, settings);
    if let Some(text) = initial {
        input.set_text(text, cx);
        input.select_all_text(cx);
    }
    input
}
pub(super) fn device_search(cx: &mut Context<TextInput>) -> TextInput {
    let mut settings = config(theme::ActiveTheme::get(cx), TextInputKind::Search);
    settings.id = "device-picker-search".into();
    settings.placeholder = theme::text("search devices");
    settings.clear_name = theme::text("clear device search");
    settings.max_bytes = 256;
    TextInput::new(cx, settings)
}
pub(super) fn mark_type_name(initial: Option<&str>, cx: &mut Context<TextInput>) -> TextInput {
    let mut settings = config(theme::ActiveTheme::get(cx), TextInputKind::Value);
    settings.id = "mark-type-name-input".into();
    settings.placeholder = theme::text("mark name");
    settings.max_bytes = hex_project::MAX_MARK_TYPE_BYTES;
    let mut input = TextInput::new(cx, settings);
    if let Some(text) = initial {
        input.set_text(text, cx);
        input.select_all_text(cx);
    }
    input
}
pub(super) fn review(text: &str, cx: &mut Context<TextInput>) -> TextInput {
    let mut settings = config(theme::ActiveTheme::get(cx), TextInputKind::Value);
    settings.id = "locator-review".into();
    settings.max_bytes = hex_project::LocatorReview::MAX_BYTES;
    settings.placeholder = theme::text("add a review note…");
    let mut input = TextInput::new(cx, settings);
    input.set_text(text, cx);
    input.select_all_text(cx);
    input
}
pub(super) fn name(content: String, cx: &mut Context<TextInput>) -> TextInput {
    let settings = config(theme::ActiveTheme::get(cx), TextInputKind::Value);
    let mut input = TextInput::new(cx, settings);
    input.set_text(&content, cx);
    input.select_all_text(cx);
    input
}
/// Compact 3-digit (`1..=999`) visual group track-count warning limit input.
pub(super) fn group_track_limit(content: String, cx: &mut Context<TextInput>) -> TextInput {
    let mut settings = config(theme::ActiveTheme::get(cx), TextInputKind::Value);
    settings.id = "group-track-limit-input".into();
    settings.placeholder = theme::text("max");
    settings.max_bytes = 3;
    let mut input = TextInput::new(cx, settings);
    input.set_text(&content, cx);
    input.select_all_text(cx);
    input
}
pub(super) fn restyle(input: &Entity<TextInput>, cx: &mut App) {
    let active_theme = theme::ActiveTheme::get(cx);
    input.update(cx, |input, cx| {
        let _ = input.set_external_style(
            theme::control_style(active_theme),
            clear_action_style(active_theme),
            cx,
        );
    });
}

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "browser_input_caret_ui_test.rs"]
mod caret_idle_tests;

pub(super) fn automation_value(initial: &str, cx: &mut Context<TextInput>) -> TextInput {
    let mut settings = config(theme::ActiveTheme::get(cx), TextInputKind::Value);
    settings.id = "automation-value-input".into();
    settings.placeholder = theme::text("value");
    settings.clear_name = theme::text("clear value");
    let mut input = TextInput::new(cx, settings);
    input.set_text(initial, cx);
    input.select_all_text(cx);
    input
}
