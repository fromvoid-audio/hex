use super::model::*;
use super::*;
use crate::theme;
use gpui::{
    AppContext, Empty, Modifiers, MouseButton, TestAppContext, VisualTestContext, point, px, size,
};
use hex_preferences::ThemePreferences;
use hex_project::Project;
use hex_session::service::{Service, ViewState};
use hex_widgets::RgbColor;
use std::path::PathBuf;
use std::sync::Arc;

struct TestDirectory(crate::test_temp::TestTempDir);

impl TestDirectory {
    fn new() -> Self {
        Self(crate::test_temp::TestTempDir::new("hex-ui-theme-test"))
    }
}

fn editor_fixture(
    cx: &mut TestAppContext,
    directory: &TestDirectory,
) -> (gpui::AnyWindowHandle, gpui::Entity<EditorView>) {
    cx.update(super::super::bind_editor_keys);
    let bootstrap = cx.add_window(|_, _| Empty);
    let handle = *bootstrap;
    let editor = cx
        .update_window(handle, |_, window, cx| {
            let service = Service::new(48_000, 32, 8_000_000).expect("test service");
            let editor = window.replace_root(cx, |window, cx| {
                EditorView::new_for_test_with_theme_preferences_path(
                    window,
                    cx,
                    service,
                    Err("offline test".into()),
                    directory.0.join("browser.json"),
                    directory.0.join("recent.json"),
                    directory.0.join("theme.json"),
                )
            });
            editor.update(cx, |view, _| {
                view.state = Some(Arc::new(ViewState {
                    canonical_audio_source: None,
                    comparison_audio: None,
                    project: Arc::new(Project::new(48_000).expect("project")),
                    waveforms: Default::default(),
                    source_overviews: Default::default(),
                    audio_clip_waveforms: Default::default(),
                    midi_preview: Arc::new(Default::default()),
                    gain_preview: Ok(Arc::new(hex_engine::GainAutomationPreview::default())),
                    timeline_frames: 384_000,
                    can_undo: false,
                    can_redo: false,
                    revision: 0,
                    unsaved: false,
                    document_path: None,
                }));
            });
            editor
        })
        .expect("editor window");
    let deadline = crate::test_wait::hang_deadline();
    loop {
        cx.run_until_parked();
        if editor.read_with(cx, |view, _| {
            !view.settings.theme.loading && !view.settings.audio_import.is_loading()
        }) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "settings did not load"
        );
        std::thread::yield_now();
    }
    (handle, editor)
}

fn click_bounds(visual: &mut VisualTestContext, selector: &'static str) {
    let mut bounds = visual.debug_bounds(selector).expect("control bounds");
    if let Some(viewport) = visual.debug_bounds("settings preferences scroll")
        && (bounds.bottom() > viewport.bottom() || bounds.top() < viewport.top())
    {
        let dy = if bounds.bottom() > viewport.bottom() {
            -(f32::from(bounds.bottom() - viewport.bottom()) + 24.0)
        } else {
            f32::from(viewport.top() - bounds.top()) + 24.0
        };
        visual.simulate_event(gpui::ScrollWheelEvent {
            position: viewport.center(),
            delta: gpui::ScrollDelta::Pixels(point(px(0.0), px(dy))),
            ..Default::default()
        });
        visual.run_until_parked();
        bounds = visual.debug_bounds(selector).expect("control bounds");
    }
    let center = point(
        bounds.origin.x + bounds.size.width / 2.0,
        bounds.origin.y + bounds.size.height / 2.0,
    );
    visual.simulate_mouse_down(center, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(center, MouseButton::Left, Modifiers::default());
}

#[gpui::test]
fn startup_toggle_changes_only_the_next_launch(cx: &mut TestAppContext) {
    cx.update(|cx| theme::apply_preferences_in(cx, ThemePreferences::default()));
    let directory = TestDirectory::new();
    let path = directory.0.join("recent.json");
    let recent = hex_preferences::RecentProjects::new([directory.0.join("song.hex")]).unwrap();
    hex_preferences::save_recent_projects(&path, &recent).unwrap();
    let (handle, editor) = editor_fixture(cx, &directory);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_keystrokes("cmd-,");
    click_tab(&mut visual, "settings-tab-editing");
    for enabled in [true, false] {
        click_bounds(&mut visual, "open most recent project on startup");
        visual.run_until_parked();
        let saved = hex_preferences::load_recent_projects(&path).unwrap();
        assert_eq!(saved.open_most_recent_on_startup, enabled);
        assert_eq!(saved.paths(), recent.paths());
        editor.read_with(&visual, |view, _| {
            assert!(view.persistence.pending_open_path.is_none());
            assert!(!view.persistence.project_open.busy());
            assert!(!view.persistence.opening_project);
        });
    }
}

#[gpui::test]
fn sample_rate_selector_cancel_and_apply_use_the_current_project(cx: &mut TestAppContext) {
    let directory = TestDirectory::new();
    let (handle, editor) = editor_fixture(cx, &directory);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();

    visual.simulate_keystrokes("cmd-,");
    visual.run_until_parked();
    click_bounds(&mut visual, "project rate 96000");
    click_bounds(&mut visual, "cancel theme changes");
    editor.read_with(&visual, |view, _| {
        assert!(
            !view.settings.theme.open,
            "cancel closes the settings panel"
        );
        assert_eq!(view.state.as_ref().unwrap().project.sample_rate(), 48_000);
        assert_eq!(view.worker_requests_pending, 0);
    });

    visual.simulate_keystrokes("cmd-,");
    visual.run_until_parked();
    click_bounds(&mut visual, "apply project rate");
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.worker_requests_pending, 0,
            "cancelled draft was discarded"
        );
    });
    click_bounds(&mut visual, "project rate 96000");
    click_bounds(&mut visual, "apply project rate");
    let deadline = crate::test_wait::hang_deadline();
    loop {
        let done = editor.update(&mut visual, |view, cx| {
            view.tick(cx);
            view.state.as_ref().unwrap().project.sample_rate() == 96_000
        });
        if done {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "sample rate did not apply"
        );
        std::thread::yield_now();
    }
    editor.read_with(&visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        assert!(state.can_undo);
        assert!(!view.settings.project_rate.applying());
    });
}

#[gpui::test]
fn settings_preview_cancel_restores_palette_and_editor_focus(cx: &mut TestAppContext) {
    cx.update(|cx| theme::apply_preferences_in(cx, ThemePreferences::default()));
    let directory = TestDirectory::new();
    let (handle, editor) = editor_fixture(cx, &directory);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    visual.simulate_keystrokes("cmd-,");
    visual.run_until_parked();
    assert!(visual.debug_bounds("theme settings panel").is_some());
    assert!(visual.debug_bounds("settings sample rates").is_some());
    click_tab(&mut visual, "settings-tab-appearance");

    let slider = visual
        .debug_bounds("theme-primary-r-slider")
        .expect("primary red slider");
    let start = point(
        slider.origin.x + slider.size.width / 2.0,
        slider.origin.y + slider.size.height / 2.0,
    );
    let end = point(start.x, start.y + px(12.0));
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(cx, |view, cx| {
        assert_ne!(view.settings.theme.draft.primary.red, 0xf0);
        assert_ne!(theme::preferences_in(cx), ThemePreferences::default());
    });

    let draft = editor.read_with(cx, |view, _| view.settings.theme.draft);
    click_tab(&mut visual, "settings-tab-audio");
    assert!(visual.debug_bounds("save theme settings").is_some());
    visual.simulate_keystrokes("cmd-,");
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert!(view.settings.theme.open);
        assert_eq!(view.settings.theme.draft, draft);
    });

    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(!editor.read_with(cx, |view, _| view.settings.theme.open));
    assert_eq!(theme::preferences_in(&*cx), ThemePreferences::default());
    let focused = cx
        .update_window(handle, |_, window, cx| {
            editor.read_with(cx, |view, _| view.focus.is_focused(window))
        })
        .expect("window focus query");
    assert!(focused, "escape returns keyboard focus to the editor");
}

#[gpui::test]
fn valid_theme_save_persists_and_returns_focus_to_editor(cx: &mut TestAppContext) {
    cx.update(|cx| theme::apply_preferences_in(cx, ThemePreferences::default()));
    let directory = TestDirectory::new();
    let (handle, editor) = editor_fixture(cx, &directory);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    visual.simulate_keystrokes("cmd-,");
    click_tab(&mut visual, "settings-tab-appearance");
    editor.update(cx, |view, cx| {
        view.update_theme_channel(
            ThemeChannel::new(ThemeRole::Primary, RgbChannel::Red),
            235.0,
            cx,
        )
    });
    visual.run_until_parked();
    click_bounds(&mut visual, "save theme settings");
    visual.run_until_parked();

    let saved = hex_preferences::load_theme_preferences(&directory.0.join("theme.json"))
        .expect("saved theme preferences");
    assert_eq!(saved.primary.red, 235);
    assert!(!editor.read_with(cx, |view, _| view.settings.theme.open));
    let focused = cx
        .update_window(handle, |_, window, cx| {
            editor.read_with(cx, |view, _| view.focus.is_focused(window))
        })
        .expect("window focus query");
    assert!(
        focused,
        "successful save returns keyboard focus to the editor"
    );
}

#[gpui::test]
fn settings_modal_blocks_the_underlying_ruler(cx: &mut TestAppContext) {
    let directory = TestDirectory::new();
    let (handle, editor) = editor_fixture(cx, &directory);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    visual.simulate_keystrokes("cmd-,");
    visual.run_until_parked();
    visual.simulate_resize(size(px(880.0), px(540.0)));
    visual.run_until_parked();
    let backdrop = visual.debug_bounds("theme settings backdrop").unwrap();
    let ruler = visual.debug_bounds("timeline-ruler").unwrap();
    // Exercise modal occlusion even when added settings rows move the card
    // away from the ruler; the backdrop still owns all underlying input.
    let left = ruler.left().max(backdrop.left());
    let right = ruler.right().min(backdrop.right());
    let top = ruler.top().max(backdrop.top());
    let bottom = ruler.bottom().min(backdrop.bottom());
    assert!(
        left < right && top < bottom,
        "ruler and backdrop must overlap"
    );
    let overlap = point(left + px(1.0), (top + bottom) / 2.0);
    visual.simulate_mouse_down(overlap, MouseButton::Left, Modifiers::default());
    assert!(
        !editor.read_with(cx, |view, _| view.scrub_active()),
        "the modal surface blocks the underlying ruler"
    );
    visual.simulate_mouse_up(overlap, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert!(editor.read_with(cx, |view, _| view.interaction.loop_rail_gesture.is_none()));
}

#[gpui::test]
fn vst3_stability_changes_the_audio_draft_until_applied(cx: &mut TestAppContext) {
    let directory = TestDirectory::new();
    let (handle, editor) = editor_fixture(cx, &directory);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    visual.simulate_keystrokes("cmd-,");
    click_tab(&mut visual, "settings-tab-audio");
    editor.update(&mut visual, |view, cx| {
        let state = &mut view.settings.audio_device;
        state.loading = false;
        state.writable = true;
        cx.notify();
    });
    visual.run_until_parked();
    for enabled in [true, false] {
        click_bounds(&mut visual, "vst3 stability");
        editor.update(&mut visual, |view, _| {
            let state = &view.settings.audio_device;
            assert_eq!(state.draft.vst3_stability, enabled);
            assert!(!state.preferences.vst3_stability);
            assert_eq!(state.can_apply(), enabled);
        });
    }
}

#[gpui::test]
fn selected_role_picker_drag_updates_hsb_rgb_preview_and_saved_preferences(
    cx: &mut TestAppContext,
) {
    let defaults = ThemePreferences::default();
    cx.update(|cx| theme::apply_preferences_in(cx, defaults));
    let directory = TestDirectory::new();
    let (handle, editor) = editor_fixture(cx, &directory);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    visual.simulate_keystrokes("cmd-,");
    click_tab(&mut visual, "settings-tab-appearance");
    visual.simulate_resize(size(px(880.0), px(540.0)));
    visual.run_until_parked();
    let panel = visual
        .debug_bounds("theme settings panel")
        .expect("settings panel at minimum editor size");
    let backdrop = visual
        .debug_bounds("theme settings backdrop")
        .expect("settings backdrop at minimum editor size");
    assert!(panel.origin.y >= backdrop.origin.y);
    assert!(panel.origin.y + panel.size.height <= backdrop.origin.y + backdrop.size.height);
    for selector in [
        "reset theme colors",
        "cancel theme changes",
        "save theme settings",
        "theme-role-background",
        "theme-role-text",
        "theme-role-primary",
        "theme-role-secondary",
        "theme-role-1",
        "theme-role-2",
        "theme-role-3",
        "theme-role-4",
        "theme-role-5",
        "theme-role-6",
        "theme-role-7",
        "theme-role-8",
        "theme-role-9",
        "theme-role-10",
        "auto balance palette",
        "theme-color-picker-field",
        "theme-color-picker-hue",
        "theme-hsb-h-slider",
        "theme-hsb-s-slider",
        "theme-hsb-b-slider",
        "theme-primary-r-slider",
    ] {
        let control = visual
            .debug_bounds(selector)
            .expect("settings action bounds");
        assert!(control.origin.x >= panel.origin.x);
        assert!(control.origin.x + control.size.width <= panel.origin.x + panel.size.width);
        assert!(control.origin.y >= panel.origin.y);
        assert!(control.origin.y + control.size.height <= panel.origin.y + panel.size.height);
        assert!(control.origin.y + control.size.height <= backdrop.origin.y + backdrop.size.height);
    }

    // Navigation stays in place at minimum window size, with only the active page mounted.
    let tabs = visual.debug_bounds("settings-tab-appearance").unwrap();
    click_tab(&mut visual, "settings-tab-editing");
    assert!(visual.debug_bounds("theme-color-picker-field").is_none());
    let viewport = visual.debug_bounds("settings preferences scroll").unwrap();
    let sensitivity = visual.debug_bounds("silence-removal-settings").unwrap();
    assert!(sensitivity.top() >= viewport.top() && sensitivity.bottom() <= viewport.bottom());
    click_tab(&mut visual, "settings-tab-audio");
    assert!(visual.debug_bounds("silence-removal-settings").is_none());
    assert!(visual.debug_bounds("settings audio output").is_some());
    assert_eq!(
        visual.debug_bounds("settings-tab-appearance").unwrap(),
        tabs
    );
    visual.simulate_keystrokes("left");
    visual.run_until_parked();
    assert!(visual.debug_bounds("theme-color-picker-field").is_some());

    let center = visual
        .debug_bounds("theme-role-secondary")
        .unwrap()
        .center();
    visual.simulate_mouse_down(center, MouseButton::Left, Modifiers::default());
    assert!(
        !editor.read_with(cx, |view, _| view.scrub_active()),
        "modal clicks must not start an underlying seek"
    );
    assert!(
        editor.read_with(cx, |view, _| view.interaction.loop_rail_gesture.is_none()),
        "modal clicks must not capture the underlying loop rail"
    );
    visual.simulate_mouse_up(center, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        editor.read_with(cx, |view, _| view.settings.theme.selected_role),
        ThemeRole::Secondary,
    );
    let field = visual
        .debug_bounds("theme-color-picker-field")
        .expect("saturation and brightness field");
    let start = point(
        field.origin.x + field.size.width / 4.0,
        field.origin.y + field.size.height / 2.0,
    );
    let outside = point(field.origin.x + field.size.width + px(32.0), field.origin.y);
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(outside, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(outside, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();

    editor.read_with(cx, |view, cx| {
        let changed = view.settings.theme.draft.secondary;
        assert_ne!(changed, defaults.secondary);
        assert_eq!(theme::preferences_in(cx).secondary, changed);
        let hsv = view.selected_hsv();
        assert_eq!(hsv.saturation, 100.0);
        assert_eq!(hsv.value, 100.0);
        assert_eq!(
            view.settings.theme.hsb_controls[&HsbChannel::Saturation]
                .entity
                .read_with(cx, |control, _| control.value()),
            100.0
        );
        assert_eq!(
            view.settings.theme.hsb_controls[&HsbChannel::Brightness]
                .entity
                .read_with(cx, |control, _| control.value()),
            100.0
        );
    });

    click_bounds(&mut visual, "reset theme colors");
    visual.run_until_parked();
    editor.read_with(cx, |view, cx| {
        assert_eq!(view.settings.theme.draft, defaults);
        assert_eq!(theme::preferences_in(cx), defaults);
    });

    let hue_value = visual
        .debug_bounds("theme-hsb-h-value")
        .expect("hue direct value field");
    let hue_click = point(
        hue_value.origin.x + hue_value.size.width / 2.0,
        hue_value.origin.y + hue_value.size.height / 2.0,
    );
    visual.simulate_mouse_down(hue_click, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(hue_click, MouseButton::Left, Modifiers::default());
    visual.simulate_input("120");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert_eq!(view.selected_hsv().hue, 120.0);
        let expected = hex_widgets::hsv_to_rgb(view.selected_hsv()).expect("valid selected hsv");
        let actual = view.settings.theme.draft.secondary;
        assert_eq!(
            actual,
            hex_preferences::RgbColor::new(expected.red, expected.green, expected.blue)
        );
        assert_ne!(actual, defaults.secondary);
    });

    click_bounds(&mut visual, "save theme settings");
    visual.run_until_parked();
    let reloaded = hex_preferences::load_theme_preferences(&directory.0.join("theme.json"))
        .expect("saved palette reloads");
    assert_eq!(reloaded.secondary, theme::preferences_in(&*cx).secondary);
}

#[gpui::test]
fn element_color_swatches_preview_save_and_reset_in_settings(cx: &mut TestAppContext) {
    let defaults = ThemePreferences::default();
    cx.update(|cx| theme::apply_preferences_in(cx, defaults));
    let directory = TestDirectory::new();
    let (handle, editor) = editor_fixture(cx, &directory);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    visual.simulate_keystrokes("cmd-,");
    click_tab(&mut visual, "settings-tab-appearance");

    let default_red_accent = theme::element_colors(&visual, hex_project::ElementColor::Red).accent;
    click_bounds(&mut visual, "theme-role-1");
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert_eq!(
            view.settings.theme.selected_role,
            ThemeRole::Element(hex_project::ElementColor::Red)
        );
    });
    assert!(visual.debug_bounds("theme-1-r-slider").is_some());

    editor.update(cx, |view, cx| {
        view.update_theme_channel(
            ThemeChannel::new(
                ThemeRole::Element(hex_project::ElementColor::Red),
                RgbChannel::Red,
            ),
            40.0,
            cx,
        );
        view.update_theme_channel(
            ThemeChannel::new(
                ThemeRole::Element(hex_project::ElementColor::Red),
                RgbChannel::Blue,
            ),
            220.0,
            cx,
        );
    });
    visual.run_until_parked();
    let edited_red_accent = theme::element_colors(&visual, hex_project::ElementColor::Red).accent;
    assert_ne!(edited_red_accent, default_red_accent);

    click_bounds(&mut visual, "save theme settings");
    visual.run_until_parked();
    let saved = hex_preferences::load_theme_preferences(&directory.0.join("theme.json"))
        .expect("saved element theme");
    assert_eq!(saved.elements.red.red, 40);
    assert_eq!(saved.elements.red.blue, 220);

    // Reopen and reset restores shipped element colors too.
    visual.simulate_keystrokes("cmd-,");
    click_tab(&mut visual, "settings-tab-appearance");
    click_bounds(&mut visual, "reset theme colors");
    visual.run_until_parked();
    assert_eq!(theme::preferences_in(&visual), defaults);
    assert_eq!(
        theme::element_colors(&visual, hex_project::ElementColor::Red).accent,
        default_red_accent
    );
}

#[gpui::test]
fn changing_picker_role_with_equal_rgb_retires_the_old_pointer(cx: &mut TestAppContext) {
    cx.update(|cx| theme::apply_preferences_in(cx, ThemePreferences::default()));
    let directory = TestDirectory::new();
    let (handle, editor) = editor_fixture(cx, &directory);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    visual.simulate_keystrokes("cmd-,");
    click_tab(&mut visual, "settings-tab-appearance");
    editor.update(cx, |view, cx| {
        view.select_theme_role(ThemeRole::Primary, cx)
    });
    visual.run_until_parked();
    let field = visual.debug_bounds("theme-color-picker-field").unwrap();
    visual.simulate_mouse_down(field.center(), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let retained = editor.update(cx, |view, cx| {
        let color = view.settings.theme.draft.primary;
        // Source identity changes even when its current value is identical.
        view.settings.theme.draft.secondary = color;
        view.select_theme_role(ThemeRole::Secondary, cx);
        color
    });
    visual.run_until_parked();
    let moved = field.origin + point(field.size.width * 0.8, field.size.height * 0.2);
    visual.simulate_mouse_move(moved, Some(MouseButton::Left), Modifiers::default());
    visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert_eq!(view.settings.theme.selected_role, ThemeRole::Secondary);
        assert_eq!(view.settings.theme.draft.primary, retained);
        assert_eq!(
            view.settings.theme.draft.secondary, retained,
            "an old pointer must not edit the newly selected role"
        );
    });
}

#[gpui::test]
fn picker_contrast_error_keeps_last_legible_preview_until_cancel(cx: &mut TestAppContext) {
    let defaults = ThemePreferences::default();
    cx.update(|cx| theme::apply_preferences_in(cx, defaults));
    let directory = TestDirectory::new();
    let (handle, editor) = editor_fixture(cx, &directory);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    visual.simulate_keystrokes("cmd-,");
    click_tab(&mut visual, "settings-tab-appearance");

    editor.update(cx, |view, cx| {
        view.select_theme_role(ThemeRole::Text, cx);
        let background = view.settings.theme.draft.background;
        let hsv = hex_widgets::rgb_to_hsv(
            RgbColor::new(background.red, background.green, background.blue),
            0.0,
        );
        let picker = view
            .settings
            .theme
            .picker
            .clone()
            .expect("shared color picker");
        picker.update(cx, |picker, cx| {
            assert!(picker.set_hsv(hsv, cx));
        });
    });
    visual.run_until_parked();
    editor.read_with(cx, |view, cx| {
        assert_eq!(view.settings.theme.draft.text, defaults.background);
        assert_eq!(theme::preferences_in(cx), defaults);
        assert!(
            view.settings
                .theme
                .error
                .as_deref()
                .is_some_and(|error| error.contains("4.5:1 contrast"))
        );
    });
    assert!(visual.debug_bounds("theme settings status").is_some());
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert_eq!(theme::preferences_in(&*cx), defaults);
}

#[gpui::test]
fn window_close_is_refused_while_theme_preferences_are_saving(cx: &mut TestAppContext) {
    cx.update(|cx| theme::apply_preferences_in(cx, ThemePreferences::default()));
    let directory = TestDirectory::new();
    let (handle, editor) = editor_fixture(cx, &directory);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    visual.simulate_keystrokes("cmd-,");
    click_tab(&mut visual, "settings-tab-appearance");
    editor.update(cx, |view, cx| {
        view.update_theme_channel(
            ThemeChannel::new(ThemeRole::Secondary, RgbChannel::Blue),
            120.0,
            cx,
        );
        view.settings.theme.saving = true;
    });

    let allowed = cx
        .update_window(handle, |_, window, cx| {
            editor.update(cx, |view, cx| view.prepare_theme_window_close(window, cx))
        })
        .expect("window close guard");
    assert!(!allowed);
    editor.read_with(cx, |view, _| {
        assert!(view.settings.theme.open);
        assert!(view.settings.theme.saving);
        assert_eq!(view.settings.theme.draft.secondary.blue, 120);
        assert_eq!(
            view.settings.theme.error.as_deref(),
            Some("theme save in progress")
        );
    });
}

#[gpui::test]
fn failed_theme_save_keeps_the_editable_preview_and_error_visible(cx: &mut TestAppContext) {
    cx.update(|cx| theme::apply_preferences_in(cx, ThemePreferences::default()));
    let directory = TestDirectory::new();
    let (handle, editor) = editor_fixture(cx, &directory);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    visual.simulate_keystrokes("cmd-,");
    click_tab(&mut visual, "settings-tab-appearance");
    editor.update(cx, |view, cx| {
        // Loading used the valid missing-file path; point the save at a directory so the
        // asynchronous atomic publisher deterministically reports a recoverable I/O error.
        view.settings.theme.path = Some(directory.0.path().to_path_buf());
        view.update_theme_channel(
            ThemeChannel::new(ThemeRole::Primary, RgbChannel::Red),
            220.0,
            cx,
        )
    });
    click_bounds(&mut visual, "save theme settings");
    visual.run_until_parked();

    editor.read_with(cx, |view, _| {
        assert!(view.settings.theme.open);
        assert!(!view.settings.theme.saving);
        assert_eq!(view.settings.theme.draft.primary.red, 220);
        assert!(
            view.settings
                .theme
                .error
                .as_deref()
                .is_some_and(|error| error.starts_with("could not save theme settings"))
        );
    });
    assert!(visual.debug_bounds("theme settings status").is_some());
}

#[gpui::test]
fn contrast_invalid_saved_palette_is_preserved_but_not_applied(cx: &mut TestAppContext) {
    let initial = ThemePreferences::default();
    cx.update(|cx| theme::apply_preferences_in(cx, initial));
    let directory = TestDirectory::new();
    let mut invalid = initial;
    invalid.text = invalid.background;
    let path = directory.0.join("theme.json");
    hex_preferences::save_theme_preferences(&path, &invalid)
        .expect("persist structurally valid low-contrast colors");
    let (handle, editor) = editor_fixture(cx, &directory);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();

    assert_eq!(theme::preferences_in(&visual), initial);
    visual.simulate_keystrokes("cmd-,");
    click_tab(&mut visual, "settings-tab-appearance");
    editor.read_with(cx, |view, _| {
        assert_eq!(view.settings.theme.draft, invalid);
        assert!(
            view.settings
                .theme
                .error
                .as_deref()
                .is_some_and(|error| error.contains("need more contrast"))
        );
    });
    assert!(visual.debug_bounds("theme settings status").is_some());
    assert_eq!(
        hex_preferences::load_theme_preferences(&path).expect("preserved raw palette"),
        invalid
    );
}

#[gpui::test]
fn auto_warp_setting_click_persists_reloads_and_save_refusal_keeps_active_policy(
    cx: &mut TestAppContext,
) {
    fn policy(
        editor: &gpui::Entity<EditorView>,
        cx: &TestAppContext,
    ) -> hex_project::AudioImportWarp {
        editor.read_with(cx, |view, _| {
            let request = view
                .capture_audio_import_policy(hex_session::service::Request::Import(PathBuf::from(
                    "/captured sample.wav",
                )))
                .unwrap();
            match request {
                hex_session::service::Request::Import(_)
                | hex_session::service::Request::ImportToNewTrackWithGain { .. } => {
                    hex_project::AudioImportWarp::Off
                }
                hex_session::service::Request::ImportAudioBatch { options, .. } => options.warp,
                _ => panic!("arrangement import did not retain its policy"),
            }
        })
    }
    cx.update(|cx| theme::apply_preferences_in(cx, ThemePreferences::default()));
    let directory = TestDirectory::new();
    let path = directory.0.join("audio-import.json");
    let (handle, editor) = editor_fixture(cx, &directory);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    assert_eq!(policy(&editor, cx), hex_project::AudioImportWarp::Off);
    assert!(
        !path.exists(),
        "loading defaults must not publish a settings file"
    );
    visual.simulate_keystrokes("cmd-,");
    click_tab(&mut visual, "settings-tab-editing");
    assert!(visual.debug_bounds("theme settings panel").is_some());
    click_bounds(&mut visual, "auto warp imports");
    visual.run_until_parked();
    assert!(
        hex_preferences::load_audio_import_preferences(&path)
            .unwrap()
            .auto_warp_beats
    );
    assert_eq!(policy(&editor, cx), hex_project::AudioImportWarp::Beats);

    let (reopened_handle, reopened_editor) = editor_fixture(cx, &directory);
    let mut reopened = VisualTestContext::from_window(reopened_handle, cx);
    reopened.run_until_parked();
    assert_eq!(
        policy(&reopened_editor, cx),
        hex_project::AudioImportWarp::Beats
    );
    reopened.simulate_keystrokes("cmd-,");
    click_tab(&mut reopened, "settings-tab-editing");
    // A directory at the independent preference-file path deterministically
    // refuses publication without changing the active import policy.
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    click_bounds(&mut reopened, "auto warp imports");
    reopened.run_until_parked();
    assert_eq!(
        policy(&reopened_editor, cx),
        hex_project::AudioImportWarp::Beats
    );
    assert!(path.is_dir());
    assert!(
        reopened
            .debug_bounds("audio import settings status")
            .is_some()
    );
    assert!(reopened.debug_bounds("theme settings panel").is_some());
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[gpui::test]
fn vst3_space_setting_defaults_on_and_reopens_with_the_saved_choice(cx: &mut TestAppContext) {
    fn wait_for_choice(editor: &gpui::Entity<EditorView>, cx: &mut TestAppContext, expected: bool) {
        let deadline = crate::test_wait::hang_deadline();
        loop {
            cx.run_until_parked();
            if editor.read_with(cx, |view, cx| {
                view.settings.theme.vst3_editor.visible_choice(cx) == Some(expected)
            }) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "vst3 space setting did not settle"
            );
            std::thread::yield_now();
        }
    }

    let directory = TestDirectory::new();
    let path = directory.0.join("vst3-editor.json");
    let (handle, editor) = editor_fixture(cx, &directory);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_keystrokes("cmd-,");
    click_tab(&mut visual, "settings-tab-midi");
    wait_for_choice(&editor, cx, true);
    assert!(!path.exists());

    click_bounds(&mut visual, "vst3 space transport");
    wait_for_choice(&editor, cx, false);
    assert!(
        !hex_preferences::load_vst3_editor_preferences(&path)
            .unwrap()
            .spacebar_controls_transport
    );

    let (handle, reopened_editor) = editor_fixture(cx, &directory);
    let mut reopened = VisualTestContext::from_window(handle, cx);
    reopened.simulate_keystrokes("cmd-,");
    click_tab(&mut reopened, "settings-tab-midi");
    wait_for_choice(&reopened_editor, cx, false);
    click_bounds(&mut reopened, "vst3 space transport");
    wait_for_choice(&reopened_editor, cx, true);
    assert!(
        hex_preferences::load_vst3_editor_preferences(&path)
            .unwrap()
            .spacebar_controls_transport
    );
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[gpui::test]
fn window_close_waits_for_vst3_space_setting_save(cx: &mut TestAppContext) {
    let directory = TestDirectory::new();
    let (handle, editor) = editor_fixture(cx, &directory);
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |view, cx| {
            view.open_theme_settings(window, cx);
            view.settings.theme.vst3_editor.saving = true;
            assert!(!view.prepare_theme_window_close(window, cx));
            assert!(view.settings.theme.open);
            view.settings.theme.vst3_editor.saving = false;
            assert!(view.prepare_theme_window_close(window, cx));
        });
    })
    .unwrap();
}

#[gpui::test]
fn escape_inside_settings_numeric_control_cancels_edit_without_closing_settings(
    cx: &mut TestAppContext,
) {
    let directory = TestDirectory::new();
    let (handle, editor) = editor_fixture(cx, &directory);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();

    visual.simulate_keystrokes("cmd-,");
    click_tab(&mut visual, "settings-tab-appearance");

    let (red_control, initial_red) = editor.read_with(&visual, |view, _| {
        assert!(view.settings.theme.open);
        let role = view.settings.theme.selected_role;
        let channel = ThemeChannel::new(role, RgbChannel::Red);
        let control = view
            .settings
            .theme
            .controls
            .get(&channel)
            .expect("red theme control")
            .entity
            .clone();
        (control, channel.get(view.settings.theme.draft))
    });

    // Click the RGB red value readout to enter inline text-editing mode, then type digits.
    click_bounds(&mut visual, "theme-primary-r-value");
    visual.run_until_parked();
    assert!(
        red_control.read_with(&visual, |control, _| control.is_editing()),
        "expected red RGB NumericControl to enter text-editing mode"
    );
    visual.simulate_keystrokes("9 9");
    visual.run_until_parked();

    // First Escape cancels only the active numeric edit; Settings stays open and draft stays unchanged.
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(
        !red_control.read_with(&visual, |control, _| control.is_editing()),
        "Escape must exit numeric text-editing mode"
    );
    editor.read_with(&visual, |view, _| {
        assert!(
            view.settings.theme.open,
            "Escape while editing a Settings NumericControl must not close Settings"
        );
        let role = view.settings.theme.selected_role;
        let channel = ThemeChannel::new(role, RgbChannel::Red);
        assert_eq!(
            channel.get(view.settings.theme.draft),
            initial_red,
            "cancelling numeric edit must not commit the typed draft"
        );
    });

    // Second Escape (now with no active numeric edit) closes Settings cleanly.
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(
            !view.settings.theme.open,
            "Escape with no active numeric edit must close Settings"
        );
    });

    // Reopen, enter text editing again, and cancel Settings via button:
    // the active numeric edit must cancel rather than committing on blur.
    visual.simulate_keystrokes("cmd-,");
    click_tab(&mut visual, "settings-tab-appearance");
    let red_control = editor.read_with(&visual, |view, _| {
        let role = view.settings.theme.selected_role;
        let channel = ThemeChannel::new(role, RgbChannel::Red);
        view.settings
            .theme
            .controls
            .get(&channel)
            .expect("red theme control")
            .entity
            .clone()
    });
    click_bounds(&mut visual, "theme-primary-r-value");
    visual.run_until_parked();
    visual.simulate_keystrokes("4 2");
    visual.run_until_parked();
    assert!(red_control.read_with(&visual, |control, _| control.is_editing()));

    click_bounds(&mut visual, "cancel theme changes");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(!view.settings.theme.open);
        let role = view.settings.theme.selected_role;
        let channel = ThemeChannel::new(role, RgbChannel::Red);
        assert_eq!(channel.get(view.settings.theme.draft), initial_red);
    });
}

#[gpui::test]
fn balance_palette_previews_preserved_hues_and_supports_cancel_and_save(cx: &mut TestAppContext) {
    let directory = TestDirectory::new();
    let (handle, _editor) = editor_fixture(cx, &directory);
    let mut before = ThemePreferences::default();
    before.elements.red = hex_preferences::RgbColor::new(255, 0, 0);
    before.elements.green = hex_preferences::RgbColor::new(80, 100, 80);
    before.elements.blue = hex_preferences::RgbColor::new(10, 10, 11);
    before.elements.gray = hex_preferences::RgbColor::new(120, 120, 120);
    cx.update(|cx| theme::apply_preferences_in(cx, before));
    let mut visual = VisualTestContext::from_window(handle, cx);
    let preview = |visual: &mut VisualTestContext| {
        visual.simulate_keystrokes("cmd-,");
        click_tab(visual, "settings-tab-appearance");
        click_bounds(visual, "auto balance palette");
        visual.run_until_parked();
        theme::preferences_in(visual)
    };
    let balanced = preview(&mut visual);
    assert_eq!(
        ThemePreferences {
            elements: before.elements,
            ..balanced
        },
        before
    );
    assert_eq!(balanced.elements.gray, before.elements.gray);
    assert_eq!(balanced.elements.blue, before.elements.blue);
    let red = balanced.elements.red;
    let green = balanced.elements.green;
    assert_eq!(red.green, red.blue);
    assert_eq!(green.red, green.blue);
    assert!(red.red > red.green && green.green > green.red);
    assert!(red.red.abs_diff(green.green) < 100);
    let saturation = |peak: u8, low: u8| 1.0 - f64::from(low) / f64::from(peak);
    assert!((saturation(red.red, red.green) - saturation(green.green, green.red)).abs() < 0.5);
    click_bounds(&mut visual, "cancel theme changes");
    visual.run_until_parked();
    assert_eq!(theme::preferences_in(&visual), before);
    assert_eq!(preview(&mut visual), balanced);
    click_bounds(&mut visual, "save theme settings");
    visual.run_until_parked();
    assert_eq!(
        hex_preferences::load_theme_preferences(&directory.0.join("theme.json")).unwrap(),
        balanced
    );
}

#[gpui::test]
fn project_bpm_setting_defaults_on_and_persists(cx: &mut TestAppContext) {
    let directory = TestDirectory::new();
    let (handle, editor) = editor_fixture(cx, &directory);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    assert!(editor.read_with(cx, |view, _| view.include_project_bpm()));
    visual.simulate_keystrokes("cmd-,");
    click_tab(&mut visual, "settings-tab-editing");
    click_bounds(&mut visual, "include project bpm");
    visual.run_until_parked();
    assert!(!editor.read_with(cx, |view, _| view.include_project_bpm()));
    let (_, reopened) = editor_fixture(cx, &directory);
    cx.run_until_parked();
    assert!(!reopened.read_with(cx, |view, _| view.include_project_bpm()));
}
