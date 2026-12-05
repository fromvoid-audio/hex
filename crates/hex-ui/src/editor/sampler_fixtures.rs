//! Native sampler UI test-support fixture helpers.

use super::*;

pub(crate) fn sampler_load_fixture(
    cx: &mut gpui::TestAppContext,
    backend: crate::EditorBackend,
    root: std::path::PathBuf,
    directory: std::path::PathBuf,
) -> Result<gpui::AnyWindowHandle, String> {
    if !root.is_absolute()
        || !root.starts_with(std::env::temp_dir())
        || !directory.starts_with(&root)
    {
        return Err("sampler fixture requires an owned temporary root".into());
    }
    let home = root.join("home");
    std::fs::create_dir_all(home.join("Music")).map_err(|e| e.to_string())?;
    // Catalog publication refuses linked ancestors, including macOS's /var
    // temporary alias. Keep library paths as supplied, but use the physical
    // owned root for preference/catalog persistence.
    let preferences = root
        .canonicalize()
        .map_err(|error| error.to_string())?
        .join("browser.json");
    let places =
        hex_preferences::BrowserPlaces::new(vec![directory.clone()]).map_err(|e| e.to_string())?;
    hex_preferences::save(&preferences, &places).map_err(|e| e.to_string())?;
    cx.update(move |cx| {
        // GPUI's headless TestPlatform uses NoopTextSystem, which cannot
        // register fonts. This fixture exercises input/render contracts only;
        // production startup still requires verified bundled fonts.
        bind_editor_keys(cx);
        menus::install(cx, &[]);
        dialogs::install_project_actions(cx);
        let window = cx
            .open_window(editor_window_options(cx), move |window, cx| {
                cx.new(|cx| {
                    let mut view = EditorView::new_with_browser_paths(
                        window,
                        cx,
                        backend.service,
                        Err("preparing audio output".into()),
                        (
                            preferences,
                            root.join("recent.json"),
                            root.join("theme.json"),
                            root.join("project-directory.json"),
                        ),
                        Some(sampler_load::FixturePaths { home, directory }),
                        #[cfg(test)]
                        test_environment::Inputs::default(),
                    );
                    view.audio_pub.audio_events = backend.audio_events;
                    view.audio_pub.source_reservation = Some(backend.source_reservation);
                    view
                })
            })
            .map_err(|e| e.to_string())?;
        Ok(window.into())
    })
}

pub(crate) fn sampler_source_fixture_view(
    window: gpui::AnyWindowHandle,
    track: hex_project::TrackId,
    cx: &gpui::App,
) -> Result<Option<crate::SamplerSourceTestView>, String> {
    window
        .read(cx, |view: gpui::Entity<EditorView>, cx| {
            let view = view.read(cx);
            let state = view.state.as_ref()?;
            let device = state.project.track(track)?.instrument()?;
            let reference = device.state().asset_references().first()?;
            let asset = state
                .project
                .assets()
                .find(|a| a.id().value() == reference.asset.value())?;
            Some(crate::SamplerSourceTestView {
                device: device.id(),
                asset: asset.id(),
                generation: view.project_generation,
                revision: state.revision,
                source_frames: asset.source_frames(),
                playback_frames: asset.playback_frames(),
                original_source: asset.original_source(),
                overviews: state.source_overviews.clone(),
            })
        })
        .map_err(|e| e.to_string())
}

pub(crate) fn sampler_keyboard_fixture_status(
    window: gpui::AnyWindowHandle,
    cx: &gpui::App,
) -> Result<String, String> {
    window.read(cx, |view: gpui::Entity<EditorView>, cx| {
        let view = view.read(cx);
        format!("enabled={} suspended={} target={:?} request={} input={} cancelled={} desired={:?} current={} edit_pending={} error={:?} clip={:?} draw={} stroke={} note_count={:?} selected_notes={} worker_pending={} physical={} callback_refused={}",
            view.recording.computer_keyboard.enabled, view.recording.computer_keyboard.suspended,
            view.recording.computer_keyboard.target,
            view.recording.computer_keyboard.request_id,
            view.recording.computer_keyboard.input.is_some(),
            view.recording.computer_keyboard.input.as_ref().is_some_and(|i| i.is_cancelled()),
            view.recording.computer_keyboard.desired_notes(), view.first_sampler_current(), view.edit_pending(), view.error, view.selected_clip,view.midi_editor.draw_mode,view.midi_editor.stroke.is_some(),view.selected_clip.and_then(|id|view.state.as_ref()?.project.midi_source(id).map(|s|s.notes().len())),view.midi_editor.selection.len(),view.worker_requests_pending,view.recording.computer_keyboard.physical_notes().count(),view.recording.computer_keyboard.input.as_ref().is_some_and(|input|input.rejected()))
    }).map_err(|e| e.to_string())
}

pub(crate) fn sampler_midi_fixture_ready(
    window: gpui::AnyWindowHandle,
    cx: &gpui::App,
) -> Result<bool, String> {
    window
        .read(cx, |view: gpui::Entity<EditorView>, cx| {
            let view = view.read(cx);
            view.first_sampler_current()
                && !view.edit_pending()
                && view.audio_pub.stopped_playback_restore.is_none()
        })
        .map_err(|e| e.to_string())
}
