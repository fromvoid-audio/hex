//! `EditorView` constructors and test-fixture builder entry points.

use super::*;

#[cfg(test)]
pub(super) struct ResolvedTestPaths {
    environment: std::sync::Arc<test_environment::Environment>,
    home: Option<std::path::PathBuf>,
    directory: Option<std::path::PathBuf>,
}

impl EditorView {
    pub(super) fn new_with_backend(
        window: &mut Window,
        cx: &mut Context<Self>,
        backend: crate::EditorBackend,
    ) -> Self {
        let mut view = Self::new(
            window,
            cx,
            backend.service,
            Err("preparing audio output".into()),
        );
        view.attach_service_wake();
        view.audio_pub.audio_events = backend.audio_events;
        view.audio_pub.source_reservation = Some(backend.source_reservation);
        view.status = "preparing audio output".into();
        // A session that ended unexpectedly may have left untitled work.
        view.check_leftover_recovery(None);
        view
    }

    /// Wire the session service worker to wake this editor's poll loop immediately.
    pub(super) fn attach_service_wake(&self) {
        self.service
            .set_wake_callback(Some(self.diagnostics.poll_cadence.wake_callback()));
    }

    pub(super) fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        service: Service,
        output: Result<crate::EditorAudio, String>,
    ) -> Self {
        #[cfg(not(test))]
        {
            Self::new_with_optional_browser_paths(
                window,
                cx,
                service,
                output,
                (
                    browser::default_preferences_path(),
                    recent_projects::default_preferences_path(),
                    theme_settings::default_preferences_path(),
                    project_directory::default_preferences_path(),
                ),
                #[cfg(feature = "ui-test-support")]
                None,
            )
        }
        #[cfg(test)]
        {
            Self::new_with_browser_paths(
                window,
                cx,
                service,
                output,
                (
                    std::path::PathBuf::new(),
                    std::path::PathBuf::new(),
                    std::path::PathBuf::new(),
                    std::path::PathBuf::new(),
                ),
                #[cfg(feature = "ui-test-support")]
                None,
                test_environment::Inputs {
                    defaults: [true; 4],
                    ..Default::default()
                },
            )
        }
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn new_for_test(
        window: &mut Window,
        cx: &mut Context<Self>,
        service: Service,
        output: Result<crate::EditorAudio, String>,
        preferences_path: std::path::PathBuf,
        recent_projects_path: std::path::PathBuf,
    ) -> Self {
        Self::new_with_browser_paths(
            window,
            cx,
            service,
            output,
            (
                preferences_path,
                recent_projects_path,
                std::path::PathBuf::new(),
                std::path::PathBuf::new(),
            ),
            #[cfg(feature = "ui-test-support")]
            None,
            test_environment::Inputs {
                defaults: [false, false, true, true],
                ..Default::default()
            },
        )
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn new_for_test_with_theme_preferences_path(
        window: &mut Window,
        cx: &mut Context<Self>,
        service: Service,
        output: Result<crate::EditorAudio, String>,
        preferences_path: std::path::PathBuf,
        recent_projects_path: std::path::PathBuf,
        theme_preferences_path: std::path::PathBuf,
    ) -> Self {
        Self::new_with_browser_preferences_path(
            window,
            cx,
            service,
            output,
            preferences_path,
            recent_projects_path,
            theme_preferences_path,
        )
    }

    /// Bound all filesystem discovery before any worker starts.
    #[cfg(feature = "ui-test-support")]
    pub(super) fn new_for_test_with_browser_directory(
        window: &mut Window,
        cx: &mut Context<Self>,
        service: Service,
        directory: &std::path::Path,
    ) -> Self {
        Self::new_for_test_with_project_preferences(
            window,
            cx,
            service,
            directory,
            directory.join("project-directory.json"),
        )
    }

    #[cfg(feature = "ui-test-support")]
    pub(super) fn new_for_test_with_project_preferences(
        window: &mut Window,
        cx: &mut Context<Self>,
        service: Service,
        directory: &std::path::Path,
        project_preferences: std::path::PathBuf,
    ) -> Self {
        Self::new_with_browser_paths(
            window,
            cx,
            service,
            Err("offline ui test".into()),
            (
                directory.join("browser.json"),
                directory.join("recent-projects.json"),
                directory.join("theme.json"),
                project_preferences,
            ),
            #[cfg(test)]
            None,
            #[cfg(not(test))]
            Some(sampler_load::FixturePaths {
                home: directory.to_path_buf(),
                directory: directory.join("samples"),
            }),
            #[cfg(test)]
            test_environment::Inputs {
                directory: Some(directory.join("samples")),
                ..Default::default()
            },
        )
    }

    /// Reuse the fixture's actual path owner before any startup work escapes.
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn new_for_test_with_environment(
        window: &mut Window,
        cx: &mut Context<Self>,
        service: Service,
        environment: Arc<test_environment::Environment>,
    ) -> Self {
        let directory = environment.root().join("samples");
        Self::new_with_browser_paths(
            window,
            cx,
            service,
            Err("offline ui test".into()),
            (
                std::path::PathBuf::new(),
                std::path::PathBuf::new(),
                std::path::PathBuf::new(),
                std::path::PathBuf::new(),
            ),
            #[cfg(feature = "ui-test-support")]
            None,
            test_environment::Inputs {
                existing_environment: Some(environment),
                directory: Some(directory),
                defaults: [true; 4],
                ..Default::default()
            },
        )
    }

    /// Construct an editor whose browser, recent-project, theme, and project
    /// directory preferences are strictly isolated under `settings_dir`.
    pub(super) fn new_with_isolated_preferences(
        window: &mut Window,
        cx: &mut Context<Self>,
        service: Service,
        output: Result<crate::EditorAudio, String>,
        settings_dir: &std::path::Path,
    ) -> Self {
        let browser = settings_dir.join("browser.json");
        let recent = settings_dir.join("recent.json");
        let theme = settings_dir.join("theme.json");
        let project_dir = settings_dir.join("project-directory.json");
        #[cfg(test)]
        {
            Self::new_with_browser_paths(
                window,
                cx,
                service,
                output,
                (browser, recent, theme, project_dir),
                #[cfg(feature = "ui-test-support")]
                None,
                test_environment::Inputs {
                    defaults: [false; 4],
                    ..Default::default()
                },
            )
        }
        #[cfg(not(test))]
        {
            Self::new_with_optional_browser_paths(
                window,
                cx,
                service,
                output,
                (Some(browser), Some(recent), Some(theme), Some(project_dir)),
                #[cfg(feature = "ui-test-support")]
                None,
            )
        }
    }

    #[cfg(any(all(test, feature = "ui-test-support"), feature = "profiling-tools"))]
    pub(super) fn new_with_browser_preferences_path(
        window: &mut Window,
        cx: &mut Context<Self>,
        service: Service,
        output: Result<crate::EditorAudio, String>,
        preferences_path: std::path::PathBuf,
        recent_projects_path: std::path::PathBuf,
        theme_preferences_path: std::path::PathBuf,
    ) -> Self {
        #[cfg(test)]
        {
            Self::new_with_browser_paths(
                window,
                cx,
                service,
                output,
                (
                    preferences_path,
                    recent_projects_path,
                    theme_preferences_path,
                    std::path::PathBuf::new(),
                ),
                #[cfg(feature = "ui-test-support")]
                None,
                test_environment::Inputs {
                    defaults: [false, false, false, true],
                    ..Default::default()
                },
            )
        }
        #[cfg(not(test))]
        {
            Self::new_with_optional_browser_paths(
                window,
                cx,
                service,
                output,
                (
                    Some(preferences_path),
                    Some(recent_projects_path),
                    Some(theme_preferences_path),
                    project_directory::default_preferences_path(),
                ),
                #[cfg(feature = "ui-test-support")]
                None,
            )
        }
    }

    #[cfg(any(test, feature = "ui-test-support"))]
    pub(super) fn new_with_browser_paths(
        window: &mut Window,
        cx: &mut Context<Self>,
        service: Service,
        output: Result<crate::EditorAudio, String>,
        paths: (
            std::path::PathBuf,
            std::path::PathBuf,
            std::path::PathBuf,
            std::path::PathBuf,
        ),
        #[cfg(feature = "ui-test-support")] fixture_paths: Option<sampler_load::FixturePaths>,
        #[cfg(test)] test_paths: test_environment::Inputs,
    ) -> Self {
        #[cfg(test)]
        let test_environment = test_paths.existing_environment.unwrap_or_else(|| {
            test_environment::Environment::new()
                .expect("could not create private editor test environment; no ambient fallback")
        });
        #[cfg(test)]
        let paths = test_environment.resolve_paths(paths, test_paths.defaults);
        #[cfg(test)]
        let test_launch = ResolvedTestPaths {
            environment: test_environment,
            home: test_paths.home,
            directory: test_paths.directory,
        };
        Self::new_with_optional_browser_paths(
            window,
            cx,
            service,
            output,
            (Some(paths.0), Some(paths.1), Some(paths.2), Some(paths.3)),
            #[cfg(feature = "ui-test-support")]
            fixture_paths,
            #[cfg(test)]
            test_launch,
        )
    }

    pub(super) fn new_with_optional_browser_paths(
        window: &mut Window,
        cx: &mut Context<Self>,
        mut service: Service,
        output: Result<crate::EditorAudio, String>,
        paths: (
            Option<std::path::PathBuf>,
            Option<std::path::PathBuf>,
            Option<std::path::PathBuf>,
            Option<std::path::PathBuf>,
        ),
        #[cfg(feature = "ui-test-support")] fixture_paths: Option<sampler_load::FixturePaths>,
        #[cfg(test)] test_launch: ResolvedTestPaths,
    ) -> Self {
        #[cfg(test)]
        let ResolvedTestPaths {
            environment: test_environment,
            home: test_home,
            directory: test_directory,
        } = test_launch;
        #[cfg(all(test, feature = "ui-test-support"))]
        cx.use_test_assets(crate::assets::HexAssets);
        crate::diagnostics::attach_service(cx, &service);

        let (
            preferences_path,
            recent_projects_path,
            theme_preferences_path,
            project_directory_path,
        ) = paths;
        let device_defaults_error = preferences_path
            .as_deref()
            .and_then(|path| path.parent())
            .filter(|path| !path.as_os_str().is_empty())
            .ok_or_else(|| "device default data folder is unavailable".to_owned())
            .and_then(|root| service.set_device_defaults_directory(root.to_path_buf()))
            .err();
        let (audio, status) = match output {
            Ok(audio) => (Some(audio), "loading project · audio ready".into()),
            Err(error) => (
                None,
                format!(
                    "audio unavailable · offline editing · {}",
                    error.to_lowercase()
                ),
            ),
        };
        let poll_cadence = Self::spawn_poll(window, cx);
        // Production attaches the worker wake callback unconditionally so solicited
        // edits wake the UI without waiting for the 16 ms timer. Under `#[cfg(test)]`,
        // GPUI's virtual-clock `TestDispatcher` runs delayed-ACK and disposable-service
        // fixtures that expect `run_until_parked()` not to race the OS worker thread;
        // `new_with_backend` (the production entrypoint) and wake-focused UI tests
        // attach the callback directly.
        #[cfg(not(test))]
        service.set_wake_callback(Some(poll_cadence.wake_callback()));
        let keyboard_window_id = window.window_handle().window_id();
        let keyboard_entity = cx.entity().downgrade();
        let computer_keyboard_keys = cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle().window_id() != keyboard_window_id {
                return;
            }
            crate::diagnostics::record_key(cx, event);
            if let Some(entity) = keyboard_entity.upgrade() {
                if entity.read(cx).project_loading() {
                    if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
                        entity.update(cx, |view, cx| {
                            if view.cancel_project_open() {
                                cx.notify();
                            }
                        });
                    }
                    cx.stop_propagation();
                    return;
                }
                entity.update(cx, |view, _| view.wake_poll());
            }
            // Record belongs to the window even when a text field or overlay
            // owns focus. Consume the key before bindings and text insertion.
            if event.keystroke.key == "`"
                && event.keystroke.modifiers == gpui::Modifiers::default()
                && let Some(entity) = keyboard_entity.upgrade()
            {
                entity.update(cx, |view, cx| {
                    let _scope = crate::diagnostics::action_scope(cx, "hex_editor::ToggleRecord");
                    view.toggle_normal_record();
                    cx.notify();
                });
                cx.stop_propagation();
                return;
            }
            // Global `shift-r` reference/mix A/B audition recovery when focus is
            // unmounted/blurred or outside the main editor/device-overlay surfaces.
            if super::render::is_reference_audition_keystroke(&event.keystroke)
                && let Some(entity) = keyboard_entity.upgrade()
                && !entity.read(cx).contains_focused_surface(window, cx)
                && entity.read(cx).has_reference_track()
                && !entity.read(cx).settings.issue_report.is_open()
                && !entity.read(cx).is_free_text_naming()
                && !super::render::reference_audition_key_blocked_by_context(&event.context_stack)
            {
                entity.update(cx, |view, cx| {
                    let _scope =
                        crate::diagnostics::action_scope(cx, "hex_editor::ToggleReferenceAudition");
                    view.toggle_reference_audition(cx);
                });
                cx.stop_propagation();
                return;
            }
            // A completed drag can leave this window with no mounted editor
            // focus. Restore it and deliver the first Space press here;
            // subsequent keys, including repeats, take the normal raw-key path.
            if event.keystroke.key == "space"
                && (event.keystroke.modifiers == gpui::Modifiers::default()
                    || event.keystroke.modifiers == gpui::Modifiers::shift())
                && let Some(entity) = keyboard_entity.upgrade()
                && !entity.read(cx).contains_focused_surface(window, cx)
                && !entity.read(cx).has_blocking_overlay()
                && !entity.read(cx).persistence.close_prompt_open
                && !event.context_stack.iter().any(|context| {
                    context.contains("hex_text_editing")
                        || context.contains("hex_text_input")
                        || context.contains("hex_browser_search")
                        || context.contains("hex_update_preparing")
                        || context.contains("hex_device_confirmation")
                        || context.contains("hex_missing_media")
                        || context.contains("hex_issue_report")
                })
            {
                entity.update(cx, |view, cx| {
                    let cursor = view.focused_clip_editor_play_start(window);
                    view.focus.focus(window);
                    if event.keystroke.modifiers.shift {
                        view.lock_play_start_and_play(cursor, cx);
                        return;
                    }
                    let _scope = crate::diagnostics::action_scope(cx, "hex_editor::TogglePlay");
                    view.toggle_mix_playback(cursor, cx);
                    cx.notify();
                });
                cx.stop_propagation();
                return;
            }
            // Same unmounted-focus recovery for the primary `\` track-mute
            // hotkey so muting the selected track(s) always works even after a
            // drag or transient popup leaves no mounted editor surface focused.
            if event.keystroke.key == "\\"
                && event.keystroke.modifiers == gpui::Modifiers::default()
                && let Some(entity) = keyboard_entity.upgrade()
                && !entity.read(cx).contains_focused_surface(window, cx)
                && !entity.read(cx).has_blocking_overlay()
                && !entity.read(cx).persistence.close_prompt_open
                && !entity.read(cx).is_free_text_naming()
                && !super::render::mute_key_blocked_by_context(&event.context_stack)
            {
                entity.update(cx, |view, cx| {
                    view.focus.focus(window);
                    let _scope = crate::diagnostics::action_scope(cx, "hex_editor::ToggleMute");
                    view.toggle_selected_tracks_mute();
                    cx.notify();
                });
                cx.stop_propagation();
                return;
            }
            // Same unmounted-focus recovery for the primary `s` / `shift-s` /
            // `alt-s` track-solo hotkeys so soloing or clearing solo always
            // works even after a drag or transient popup leaves no mounted
            // editor surface focused, while still yielding to automation
            // snapping, active text editing, and blocking modals.
            if let Some(shortcut) = super::render::classify_solo_keystroke(&event.keystroke)
                && let Some(entity) = keyboard_entity.upgrade()
                && !entity.read(cx).contains_focused_surface(window, cx)
                && !entity.read(cx).tuning_audition_accepts(
                    &event.keystroke.key,
                    event.keystroke.modifiers,
                    window,
                )
                && entity.read(cx).solo_key_available(&event.context_stack)
            {
                entity.update(cx, |view, cx| {
                    if matches!(
                        shortcut,
                        super::render::SoloShortcut::Isolate | super::render::SoloShortcut::Toggle
                    ) && view.enter_automation_snap_from_window(window)
                    {
                        cx.notify();
                        return;
                    }
                    if window.focused(cx).is_none() {
                        view.focus.focus(window);
                    }
                    let _scope = crate::diagnostics::action_scope(cx, shortcut.action_name());
                    view.apply_solo_shortcut(shortcut);
                    cx.notify();
                });
                cx.stop_propagation();
                return;
            }
            if window.window_handle().window_id() == keyboard_window_id
                && let Some(entity) = keyboard_entity.upgrade()
                && (entity.read(cx).tuning_audition_accepts(
                    &event.keystroke.key,
                    event.keystroke.modifiers,
                    window,
                ) || entity.read(cx).computer_keyboard_accepts(
                    &event.keystroke.key,
                    event.keystroke.modifiers,
                    window,
                    cx,
                ))
            {
                cx.stop_propagation();
                return;
            }
            if window.window_handle().window_id() == keyboard_window_id
                && let Some(entity) = keyboard_entity.upgrade()
            {
                let cut_key = event.keystroke.key == "e" && !event.keystroke.modifiers.modified();
                entity.update(cx, |view, _| view.note_cut_key(cut_key, window));
            }
        });
        let focus = cx.focus_handle();
        let scrub_focus_blur = cx.on_blur(&focus, window, |view, window, cx| {
            view.reset_loop_run();
            if view.interaction.momentary_zoom.take().is_some() {
                cx.defer_in(window, |_, _, cx| cx.notify());
            }
            view.clear_time_selection_key_on_blur(window, cx);
            if !view.focus.is_focused(window) {
                view.cancel_fade_gesture(cx);
                view.cancel_clip_gain(cx);
                view.cancel_project_spectrum_resize(cx);
                view.cancel_clip_detail_resize(cx);
                view.cancel_console_mixer_resize(cx);
                if view.device_panel.out_section.cancel_resize() {
                    cx.notify();
                }
                if view.cancel_trim_gesture(cx) {
                    cx.stop_active_drag(window);
                    // Blur runs after paint in GPUI's focus phase. Notify again
                    // through the normal effect queue so the canceled overlay
                    // is removed in the next frame, without another input.
                    cx.defer_in(window, |_, _, cx| cx.notify());
                }
                view.cancel_track_resize(cx);
            }
            view.blur_computer_keyboard(window);
            view.midi_editor.step.cancel_pending();
            view.invalidate_hardware_step();
            if view.cancel_loop_rail_gesture()
                | view.clear_scope_selection()
                | view.cancel_locked_play_start_drag()
                | view.cancel_focal_transient()
                | view.cancel_merge_bounce_hold(true)
            {
                cx.defer_in(window, |_, _, cx| cx.notify());
            }
            if view.cancel_scrub() | view.cancel_clip_paint() | view.cancel_section_pointer() {
                cx.notify();
            }
        });
        let audio_event_focus = cx.focus_handle();
        let audio_event_blur = cx.on_blur(&audio_event_focus, window, |view, window, cx| {
            view.clear_time_selection_key_on_blur(window, cx);
            view.audio_detail.event.gesture = None;
            view.cancel_audio_loop_gesture();
            view.audio_detail.event.fade_key_held = false;
            cx.notify();
        });
        let midi_focus = cx.focus_handle();
        let focus_blur = cx.on_blur(&midi_focus, window, |view, window, cx| {
            view.clear_time_selection_key_on_blur(window, cx);
            view.blur_computer_keyboard(window);
            view.midi_editor.step.cancel_pending();
            view.invalidate_hardware_step();
            let midi_cancelled = view.cancel_midi_note_gesture();
            if midi_cancelled {
                // Focus listeners run after frame swap; invalidate once the
                // normal effect queue resumes so stationary previews disappear.
                cx.defer_in(window, |_, _, cx| cx.notify());
            }
        });
        let window_activation = cx.observe_window_activation(window, |view, window, cx| {
            view.settings.tuning.window_active = window.is_window_active();
            if !window.is_window_active() {
                view.cancel_midi_nudge();
                view.reset_loop_run();
                if view.interaction.momentary_zoom.take().is_some() {
                    cx.notify();
                }
                view.reset_momentary_tools();
                view.timeline_nav.section_loop_key = Default::default();
                if view.timeline_nav.locators.clear_review_key() {
                    cx.notify();
                }
                let focal_delete_cancelled = view.cancel_focal_transient();
                let boundary_cancelled = device_panel::cancel_sampler_boundary(view);
                let browser_cancelled = view.cancel_active_browser_audio_drag();
                if view.cancel_held_console_clip_drag() {
                    cx.stop_active_drag(window);
                    cx.notify();
                }
                view.cancel_tuning_audition();
                view.cancel_fade_gesture(cx);
                view.cancel_clip_gain(cx);
                view.cancel_project_spectrum_resize(cx);
                view.cancel_clip_detail_resize(cx);
                view.cancel_console_mixer_resize(cx);
                if view.device_panel.out_section.cancel_resize() {
                    cx.notify();
                }
                if view.cancel_trim_gesture(cx) {
                    cx.stop_active_drag(window);
                }
                view.cancel_track_resize(cx);
                view.release_computer_keyboard_on_deactivate();
                view.midi_editor.step.cancel_pending();
                view.invalidate_hardware_step();
                view.audio_detail.event.gesture = None;
                view.audio_detail.event.fade_key_held = false;
                let midi_cancelled = view.cancel_midi_note_gesture();
                let scrub_cancelled = view.cancel_scrub();
                let hover_cleared = view.clear_timeline_cursor_hover(None)
                    | view.clear_loop_rail_hover()
                    | view.midi_editor.ruler.clear_loop_hover()
                    | view.audio_detail.clip_loop.clear_audio_hover();
                let paint_cancelled = view.cancel_audio_loop_gesture()
                    | view.cancel_clip_paint()
                    | view.cancel_section_pointer()
                    | view.cancel_track_reorder()
                    | view.timeline_nav.locators.cancel_drag()
                    | view.cancel_locked_play_start_drag();
                if let Some(audio) = view.audio.as_mut() {
                    let _ = audio.control.audition_cancel();
                }
                if boundary_cancelled
                    || browser_cancelled
                    || focal_delete_cancelled
                    || midi_cancelled
                    || scrub_cancelled
                    || hover_cleared
                    || paint_cancelled
                {
                    cx.notify();
                }
            }
        });
        let window_bounds = cx.observe_window_bounds(window, |view, window, cx| {
            device_panel::cancel_sampler_boundary(view);
            view.timeline_nav.locators.cancel_drag();
            view.cancel_fade_gesture(cx);
            view.cancel_clip_gain(cx);
            view.cancel_project_spectrum_resize(cx);
            view.cancel_clip_detail_resize(cx);
            view.cancel_console_mixer_resize(cx);
            if view.device_panel.out_section.cancel_resize() {
                cx.notify();
            }
            if view.cancel_trim_gesture(cx) {
                cx.stop_active_drag(window);
            }
            view.cancel_track_resize(cx);
            view.audio_detail.event.gesture = None;
            view.audio_detail.event.fade_key_held = false;
            if view.cancel_midi_note_gesture()
                | view.cancel_audio_loop_gesture()
                | view.cancel_track_reorder()
                | view.cancel_scrub()
                | view.clear_timeline_cursor_hover(None)
                | view.clear_loop_rail_hover()
                | view.midi_editor.ruler.clear_loop_hover()
                | view.audio_detail.clip_loop.clear_audio_hover()
                | view.cancel_locked_play_start_drag()
                | view.cancel_clip_paint()
                | view.cancel_section_pointer()
                | view.cancel_focal_transient()
            {
                cx.notify();
            }
            view.schedule_window_bounds_save(window, cx);
        });
        focus.focus(window);
        let browser = browser::BrowserState::new(
            cx,
            preferences_path,
            #[cfg(test)]
            Some(test_home.unwrap_or_else(|| test_environment.home.clone())),
        );
        let recent_projects = RecentProjectsState::new(recent_projects_path);
        let recent_devices = recent_devices::RecentDevicesState::new(
            theme_preferences_path
                .as_ref()
                .map(|path| path.with_file_name("recent-devices.json")),
        );
        let project_directory = project_directory::State::new(project_directory_path);
        let playback_settings = playback_settings::State::new(
            theme_preferences_path
                .as_ref()
                .map(|path| path.with_file_name("playback.json")),
        );
        let audio_device_settings = audio_device_settings::State::new(
            theme_preferences_path
                .as_ref()
                .map(|path| path.with_file_name("audio-device.json")),
        );
        let audio_import_settings = audio_import_settings::State::new(
            theme_preferences_path
                .as_ref()
                .map(|path| path.with_file_name("audio-import.json")),
        );
        let track_defaults = track_defaults::State::new(
            theme_preferences_path
                .as_ref()
                .map(|path| path.with_file_name("track-defaults.json")),
        );
        let terrain_path = theme_preferences_path
            .as_ref()
            .map(|path| path.with_file_name("spectrum-terrain.json"));
        let waveform_threshold = waveform_threshold_settings::State::new(
            theme_preferences_path
                .as_ref()
                .map(|path| path.with_file_name("waveform-threshold.json")),
        );
        let ui_scale = ui_scale_settings::State::new(
            theme_preferences_path
                .as_ref()
                .map(|path| path.with_file_name("ui-scale.json")),
        );
        let window_bounds_persistence = window_lifecycle::WindowBoundsPersistence::new(
            theme_preferences_path
                .as_ref()
                .map(|path| path.with_file_name("window-bounds.json")),
        );
        let silence_removal = silence_removal_settings::State::new(
            theme_preferences_path
                .as_ref()
                .map(|path| path.with_file_name("silence-removal.json")),
        );
        let controller_input = controller_input::ControllerInput::new(
            theme_preferences_path
                .as_ref()
                .map(|path| path.with_file_name("midi-input.json")),
        );
        let theme_settings =
            theme_settings::ThemeSettingsState::new(theme_preferences_path, window, cx);
        let waveform_geometry = Rc::new(std::cell::RefCell::new(
            waveform_geometry::WaveformGeometryCache::default(),
        ));
        let mut view = Self {
            service,
            audio,
            state: None,
            selected_track: None,
            selected_clip: None,
            mode: EditorMode::Arrangement,
            browser,
            device_panel: device_panel::DevicePanelState::default(),
            midi_editor: domains::MidiEditorState::new(
                midi_focus,
                [focus_blur, window_activation, window_bounds],
            ),
            audio_detail: domains::AudioEventEditorState::new(
                audio_event_focus,
                audio_event_blur,
                Rc::new(waveform_geometry::WaveformViewCache::new(Rc::clone(
                    &waveform_geometry,
                ))),
            ),
            session_grid: domains::SessionGridState::default(),
            settings: domains::SettingsState {
                recent_projects,
                recent_devices,
                project_directory,
                changelog: changelog::State::new(cx),
                issue_report: issue_report::State::new(cx),
                missing_media: None,
                theme: theme_settings,
                audio_device: audio_device_settings,
                project_rate: project_rate_settings::State::default(),
                project_target_gain: project_target_gain_settings::State::default(),
                audio_import: audio_import_settings,
                playback: playback_settings,
                track_defaults,
                waveform_threshold,
                ui_scale,
                window_bounds: window_bounds_persistence,
                silence_removal,
                tuning: tuning::TuningState::new(cx),
            },
            persistence: domains::PersistenceState::default(),
            audio_pub: domains::AudioPublicationState::new(cx.entity().downgrade(), cx),
            timeline_caches: domains::TimelineCacheState::new(Rc::new(
                waveform_geometry::WaveformViewCache::new(waveform_geometry),
            )),
            interaction: domains::ArrangementInteractionState::new(scrub_focus_blur),
            diagnostics: domains::EditorDiagnosticsState::new(poll_cadence, cx),
            timeline_nav: domains::TimelineNavigationState::new(cx),
            tracks: domains::TrackWorkspaceState::default(),
            recording: domains::RecordingState::new(controller_input, computer_keyboard_keys),
            pending_edits: pending_edit_custody::PendingEditCustody::default(),
            surfaces: surface_views::EditorSurfaces::new(cx.entity().downgrade(), cx),
            pending_requests: VecDeque::new(),
            worker_requests_pending: 0,
            transition: None,
            matched: None,
            variation: None,
            project_search: None,
            command_palette: None,
            export_modal: None,
            viewport: None,
            status,
            history_feedback: None,
            history_summary: Arc::default(),
            undo_history: None,
            error: device_defaults_error.map(Into::into),
            focus,
            project_generation: 0,
            #[cfg(all(test, feature = "ui-test-support"))]
            track_row_builds: 0,
            #[cfg(all(test, feature = "ui-test-support"))]
            render_count: 0,
            #[cfg(test)]
            test_probes: domains::EditorTestProbes::default(),
            #[cfg(test)]
            test_environment,
        };
        let view_entity = cx.entity().downgrade();
        issue_report::register_opener(cx, view_entity, window.window_handle());
        #[cfg(test)]
        if let Some(directory) = test_directory {
            view.browser.directory = directory.clone();
            view.browser.places = vec![directory];
        }
        #[cfg(feature = "ui-test-support")]
        if let Some(paths) = fixture_paths {
            view.browser
                .set_native_sampler_fixture_paths(paths.home, paths.directory);
        }
        view.browser_scan_initial(cx);
        view.start_recent_projects_load(cx);
        view.start_recent_devices_load(cx);
        view.start_project_directory_load(cx);
        view.start_theme_preferences_load(cx);
        view.start_audio_device_preferences_load(cx);
        view.start_audio_import_preferences_load(cx);
        view.start_playback_preferences_load(cx);
        view.start_track_defaults_load(cx);
        view.start_waveform_threshold_load(cx);
        view.prepare_terrain(terrain_path, cx);
        view.start_ui_scale_load(cx);
        view.start_silence_removal_load(cx);
        view.start_controller_preferences_load(cx);
        view
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
#[gpui::test]
fn focusless_space_returns_to_mix_and_restores_editor_focus(cx: &mut gpui::TestAppContext) {
    use super::rendered_test_fixture::{audio_project, editor_window};
    use hex_project::{Command, Editor, TrackCommand};

    cx.update(super::bind_editor_keys);
    let (project, _, _, _) = audio_project();
    let asset = project.assets().next().unwrap().id();
    let mut project = Editor::new(project, 8).unwrap();
    project
        .execute(Command::from(TrackCommand::SetReferenceTrack {
            asset,
            name: "reference".into(),
        }))
        .unwrap();
    let (handle, editor) = editor_window(cx, project.project().clone(), Default::default());
    let mut visual = gpui::VisualTestContext::from_window(handle, cx);
    visual.update(|window, cx| {
        window.activate_window();
        editor.update(cx, |view, cx| view.toggle_reference_audition(cx));
        window.blur();
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        let view = editor.read(cx);
        assert!(view.device_panel.reference_player.monitor_reference);
        assert!(!view.contains_focused_surface(window, cx));
    });
    visual.simulate_keystrokes("space");
    visual.update(|window, cx| {
        let view = editor.read(cx);
        assert!(view.contains_focused_surface(window, cx));
        assert!(!view.device_panel.reference_player.monitor_reference);
        assert!(matches!(
            view.test_probes.last_transport_command,
            Some(hex_engine::PlaybackCommand::PlayFrom(_))
        ));
    });
}
