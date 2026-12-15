//! Editor window options, close-guard wiring, backend bootstrap, and home-directory lookup.
use super::*;
use gpui::Pixels;
use std::path::PathBuf;

pub(super) fn configure_editor_app(cx: &mut App) -> Result<(), String> {
    theme::load_fonts(cx)?;
    bind_editor_keys(cx);
    menus::install(cx, &[]);
    dialogs::install_project_actions(cx);
    cx.on_window_closed(|cx| {
        if cx.windows().is_empty() {
            close::quit_confirmed(cx);
        }
    })
    .detach();
    Ok(())
}

use keybindings::bind_editor_keys;

pub(super) fn editor_window_options(cx: &App) -> WindowOptions {
    let saved = if cfg!(test) {
        None
    } else {
        user_home_directory()
            .map(|home| hex_preferences::window_bounds_preferences_path(&home))
            .and_then(|path| {
                hex_preferences::load_window_bounds_preferences(&path)
                    .ok()
                    .flatten()
            })
    };
    let displays: Vec<Bounds<Pixels>> = cx
        .displays()
        .into_iter()
        .map(|display| display.bounds())
        .collect();
    let window_bounds = resolve_window_bounds(saved, &displays, cx);
    editor_window_options_with_bounds(window_bounds)
}

pub(super) fn editor_window_options_with_size(cx: &App, width: f32, height: f32) -> WindowOptions {
    let bounds = Bounds::centered(None, size(px(width), px(height)), cx);
    editor_window_options_with_bounds(WindowBounds::Windowed(bounds))
}

fn editor_window_options_with_bounds(window_bounds: WindowBounds) -> WindowOptions {
    WindowOptions {
        titlebar: Some(gpui::TitlebarOptions {
            title: Some("hex".into()),
            appears_transparent: true,
            hide_native_window_controls: cfg!(target_os = "macos"),
            ..Default::default()
        }),
        // AppKit would otherwise drag the entire transparent titlebar,
        // including controls. Only the toolbar's empty backdrop opts in.
        is_movable: !cfg!(target_os = "macos"),
        window_bounds: Some(window_bounds),
        window_min_size: Some(size(
            px(hex_preferences::MIN_WINDOW_WIDTH),
            px(hex_preferences::MIN_WINDOW_HEIGHT),
        )),
        ..Default::default()
    }
}

const MIN_VISIBLE_OVERLAP_WIDTH: f32 = 120.0;
const MIN_VISIBLE_OVERLAP_HEIGHT: f32 = 80.0;

pub(super) fn bounds_from_gpui(
    bounds: WindowBounds,
) -> Option<hex_preferences::WindowBoundsPreferences> {
    let (rect, mode) = match bounds {
        WindowBounds::Windowed(rect) => (rect, hex_preferences::WindowBoundsMode::Windowed),
        WindowBounds::Maximized(rect) => (rect, hex_preferences::WindowBoundsMode::Maximized),
        WindowBounds::Fullscreen(_) => return None,
    };
    hex_preferences::WindowBoundsPreferences::new(
        f32::from(rect.origin.x).round(),
        f32::from(rect.origin.y).round(),
        f32::from(rect.size.width).round(),
        f32::from(rect.size.height).round(),
        mode,
    )
    .ok()
}

fn bounds_visible_on_any_display(candidate: Bounds<Pixels>, displays: &[Bounds<Pixels>]) -> bool {
    if displays.is_empty() {
        return true;
    }
    let cand_left = f32::from(candidate.origin.x);
    let cand_top = f32::from(candidate.origin.y);
    let cand_right = cand_left + f32::from(candidate.size.width);
    let cand_bottom = cand_top + f32::from(candidate.size.height);
    displays.iter().any(|display| {
        let disp_left = f32::from(display.origin.x);
        let disp_top = f32::from(display.origin.y);
        let disp_right = disp_left + f32::from(display.size.width);
        let disp_bottom = disp_top + f32::from(display.size.height);
        let overlap_w = (cand_right.min(disp_right) - cand_left.max(disp_left)).max(0.0);
        let overlap_h = (cand_bottom.min(disp_bottom) - cand_top.max(disp_top)).max(0.0);
        overlap_w >= MIN_VISIBLE_OVERLAP_WIDTH && overlap_h >= MIN_VISIBLE_OVERLAP_HEIGHT
    })
}

pub(super) fn resolve_window_bounds(
    saved: Option<hex_preferences::WindowBoundsPreferences>,
    displays: &[Bounds<Pixels>],
    cx: &App,
) -> WindowBounds {
    if let Some(prefs) = saved {
        let candidate = Bounds::new(
            gpui::point(px(prefs.x()), px(prefs.y())),
            size(px(prefs.width()), px(prefs.height())),
        );
        if bounds_visible_on_any_display(candidate, displays) {
            return match prefs.mode() {
                hex_preferences::WindowBoundsMode::Windowed => WindowBounds::Windowed(candidate),
                hex_preferences::WindowBoundsMode::Maximized => WindowBounds::Maximized(candidate),
            };
        }
        // Saved monitor is disconnected or out of range: keep the preferred size
        // (clamped to primary display if known) and recenter cleanly.
        let (width, height) = if let Some(primary) = displays.first() {
            (
                prefs
                    .width()
                    .min(f32::from(primary.size.width).max(hex_preferences::MIN_WINDOW_WIDTH)),
                prefs
                    .height()
                    .min(f32::from(primary.size.height).max(hex_preferences::MIN_WINDOW_HEIGHT)),
            )
        } else {
            (prefs.width(), prefs.height())
        };
        let centered = Bounds::centered(None, size(px(width), px(height)), cx);
        return match prefs.mode() {
            hex_preferences::WindowBoundsMode::Windowed => WindowBounds::Windowed(centered),
            hex_preferences::WindowBoundsMode::Maximized => WindowBounds::Maximized(centered),
        };
    }
    WindowBounds::Windowed(Bounds::centered(
        None,
        size(
            px(hex_preferences::DEFAULT_WINDOW_WIDTH),
            px(hex_preferences::DEFAULT_WINDOW_HEIGHT),
        ),
        cx,
    ))
}

pub(in crate::editor) struct WindowBoundsPersistence {
    path: Option<PathBuf>,
    last_saved: Option<hex_preferences::WindowBoundsPreferences>,
    writable: bool,
    save_generation: u64,
}

impl WindowBoundsPersistence {
    pub(super) fn new(path: Option<PathBuf>) -> Self {
        Self {
            writable: path.is_some(),
            path,
            last_saved: None,
            save_generation: 0,
        }
    }
}

impl EditorView {
    pub(super) fn schedule_window_bounds_save(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.settings.window_bounds.writable {
            return;
        }
        let Some(path) = self.settings.window_bounds.path.clone() else {
            return;
        };
        let Some(bounds) = bounds_from_gpui(window.window_bounds()) else {
            return;
        };
        if self.settings.window_bounds.last_saved == Some(bounds) {
            return;
        }
        self.settings.window_bounds.last_saved = Some(bounds);
        self.settings.window_bounds.save_generation =
            self.settings.window_bounds.save_generation.wrapping_add(1);
        let generation = self.settings.window_bounds.save_generation;
        #[cfg(test)]
        let test_environment = std::sync::Arc::clone(&self.test_environment);
        let this = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            #[cfg(not(test))]
            cx.background_executor()
                .timer(std::time::Duration::from_millis(300))
                .await;
            let still_current = this
                .read_with(cx, |view, _| {
                    view.settings.window_bounds.save_generation == generation
                })
                .unwrap_or(false);
            if !still_current {
                return;
            }
            let result = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(test)]
                    let _test_environment = test_environment;
                    hex_preferences::save_window_bounds_preferences(&path, bounds)
                })
                .await;
            if result.is_err() {
                let _ = this.update(cx, |view, _| {
                    view.settings.window_bounds.writable = false;
                });
            }
        })
        .detach();
    }
}

pub(crate) fn window_editor_entity(window: &Window, cx: &App) -> Option<gpui::Entity<EditorView>> {
    window.root::<EditorView>().flatten().or_else(|| {
        window
            .root::<playback_subviews::EditorWindowRoot>()
            .flatten()
            .map(|root| root.read(cx).editor_entity())
    })
}

pub(super) fn install_close_guard(
    window: &mut Window,
    cx: &mut App,
    view: gpui::WeakEntity<EditorView>,
) {
    window.on_window_should_close(cx, move |window, cx| {
        view.update(cx, |view, cx| view.request_window_close(window, cx))
            .unwrap_or(true)
    });
}

pub(crate) fn open_backend(cx: &mut App, backend: crate::EditorBackend) -> Result<(), String> {
    configure_editor_app(cx)?;
    close::install_quit_gate(cx);
    cx.open_window(editor_window_options(cx), move |window, cx| {
        let view = cx.new(|cx| EditorView::new_with_backend(window, cx, backend));
        install_close_guard(window, cx, view.downgrade());
        cx.new(|cx| playback_subviews::EditorWindowRoot::new(view, cx))
    })
    .map_err(|error| format!("could not open hex: {error}"))?;
    Ok(())
}

pub(crate) fn user_home_directory() -> Option<std::path::PathBuf> {
    user_home_directory_from(std::env::var_os("HOME"), std::env::var_os("USERPROFILE"))
}

fn user_home_directory_from(
    home: Option<std::ffi::OsString>,
    user_profile: Option<std::ffi::OsString>,
) -> Option<std::path::PathBuf> {
    home.filter(|value| !value.is_empty())
        .or_else(|| {
            #[cfg(windows)]
            {
                user_profile.filter(|value| !value.is_empty())
            }
            #[cfg(not(windows))]
            {
                let _ = user_profile;
                None
            }
        })
        .map(std::path::PathBuf::from)
}

#[cfg(test)]
mod window_bounds_tests {
    use super::*;
    use hex_preferences::WindowBoundsMode;

    #[test]
    fn bounds_from_gpui_persists_windowed_and_maximized_and_skips_fullscreen() {
        let rect = Bounds::new(
            gpui::point(px(100.4), px(50.6)),
            size(px(1500.2), px(900.8)),
        );
        let windowed = bounds_from_gpui(WindowBounds::Windowed(rect)).unwrap();
        assert_eq!(windowed.x(), 100.0);
        assert_eq!(windowed.y(), 51.0);
        assert_eq!(windowed.width(), 1500.0);
        assert_eq!(windowed.height(), 901.0);
        assert_eq!(windowed.mode(), WindowBoundsMode::Windowed);

        let maximized = bounds_from_gpui(WindowBounds::Maximized(rect)).unwrap();
        assert_eq!(maximized.mode(), WindowBoundsMode::Maximized);

        assert!(bounds_from_gpui(WindowBounds::Fullscreen(rect)).is_none());
    }

    #[test]
    fn display_overlap_detects_visible_and_disconnected_monitors() {
        let primary = Bounds::new(gpui::point(px(0.0), px(0.0)), size(px(1920.0), px(1080.0)));
        let visible = Bounds::new(
            gpui::point(px(100.0), px(60.0)),
            size(px(1440.0), px(820.0)),
        );
        assert!(bounds_visible_on_any_display(visible, &[primary]));

        let offscreen = Bounds::new(
            gpui::point(px(2500.0), px(100.0)),
            size(px(1440.0), px(820.0)),
        );
        assert!(!bounds_visible_on_any_display(offscreen, &[primary]));

        // Barely grazing the screen edge (< 120px visible) counts as offscreen.
        let sliver = Bounds::new(
            gpui::point(px(1880.0), px(100.0)),
            size(px(1440.0), px(820.0)),
        );
        assert!(!bounds_visible_on_any_display(sliver, &[primary]));
    }

    #[cfg(feature = "ui-test-support")]
    #[gpui::test]
    fn resolve_window_bounds_restores_visible_and_recenters_offscreen(
        cx: &mut gpui::TestAppContext,
    ) {
        use hex_preferences::WindowBoundsPreferences;
        let primary = Bounds::new(gpui::point(px(0.0), px(0.0)), size(px(1920.0), px(1080.0)));
        let saved =
            WindowBoundsPreferences::new(160.0, 90.0, 1500.0, 900.0, WindowBoundsMode::Windowed)
                .unwrap();
        let restored = cx.read(|cx| resolve_window_bounds(Some(saved), &[primary], cx));
        assert_eq!(
            restored,
            WindowBounds::Windowed(Bounds::new(
                gpui::point(px(160.0), px(90.0)),
                size(px(1500.0), px(900.0)),
            ))
        );

        let offscreen =
            WindowBoundsPreferences::new(3200.0, 40.0, 2400.0, 1400.0, WindowBoundsMode::Maximized)
                .unwrap();
        let recentered = cx.read(|cx| resolve_window_bounds(Some(offscreen), &[primary], cx));
        match recentered {
            WindowBounds::Maximized(bounds) => {
                assert_eq!(f32::from(bounds.size.width), 1920.0);
                assert_eq!(f32::from(bounds.size.height), 1080.0);
            }
            other => panic!("expected Maximized recentered bounds, got {other:?}"),
        }
    }
}

#[cfg(test)]
mod home_directory_tests {
    use super::*;
    use std::ffi::OsString;
    use std::path::PathBuf;

    #[test]
    fn prefers_nonempty_home_and_uses_userprofile_on_windows() {
        assert_eq!(
            user_home_directory_from(
                Some(OsString::from("/explicit-home")),
                Some(OsString::from("C:\\Users\\profile")),
            ),
            Some(PathBuf::from("/explicit-home"))
        );
        assert_eq!(user_home_directory_from(None, None), None);
        assert_eq!(
            user_home_directory_from(Some(OsString::new()), Some(OsString::new())),
            None
        );
        let fallback = user_home_directory_from(
            Some(OsString::new()),
            Some(OsString::from("C:\\Users\\hex")),
        );
        if cfg!(windows) {
            assert_eq!(fallback, Some(PathBuf::from("C:\\Users\\hex")));
            assert_eq!(
                user_home_directory_from(None, Some(OsString::from("C:\\Users\\hex"))),
                Some(PathBuf::from("C:\\Users\\hex"))
            );
            if std::env::var_os("USERPROFILE").is_some_and(|value| !value.is_empty()) {
                assert!(user_home_directory().is_some());
            }
        } else {
            assert_eq!(fallback, None);
            assert_eq!(
                user_home_directory_from(None, Some(OsString::from("C:\\Users\\hex"))),
                None
            );
        }
    }
}
