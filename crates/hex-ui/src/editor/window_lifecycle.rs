//! Editor window options, close-guard wiring, backend bootstrap, and home-directory lookup.
use super::*;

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
    editor_window_options_with_size(cx, 1240.0, 760.0)
}

pub(super) fn editor_window_options_with_size(cx: &App, width: f32, height: f32) -> WindowOptions {
    let bounds = Bounds::centered(None, size(px(width), px(height)), cx);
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
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(880.0), px(540.0))),
        ..Default::default()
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
