//! Disposable native showcase root for automated release screenshots.
//!
//! Preloads the deterministic showcase project and all asset waveforms on an
//! isolated `Service`, opens the GPUI window with the browser closed, renders
//! directly to an offscreen Metal GPU RGBA8 buffer via `Window::capture_frame_rgba`
//! (working even when the macOS screen is locked or headless), writes the raw
//! frame + metadata atomically, and exits cleanly.

use super::{EditorMode, EditorView};
use gpui::{App, AppContext};
use hex_session::{
    service::{Request, Service, ViewState},
    showcase::{gallery_native_reservation, write_gallery_project, write_showcase_project},
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{SyncSender, TryRecvError},
    },
    time::{Duration, Instant},
};

const DEFAULT_WIDTH: f32 = 1500.0;
const DEFAULT_HEIGHT: f32 = 920.0;
const MIN_WIDTH: f32 = 960.0;
const MAX_WIDTH: f32 = 3840.0;
const MIN_HEIGHT: f32 = 600.0;
const MAX_HEIGHT: f32 = 2160.0;
const DEFAULT_TIMEOUT_SECS: u64 = 30;
const MAX_TIMEOUT_SECS: u64 = 300;

/// Editor view presented during a screenshot capture run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScreenshotShowcaseView {
    #[default]
    Arrangement,
    /// Compare the same audio in both editors at the same frames per pixel.
    AudioEvents,
    AudioTime,
    /// Compare the note inspector and velocity lane with the audio editor.
    MidiNotes,
    MidiGroup,
    MidiTime,
    Console,
    ConsoleAudio,
    /// One built-in device or modulator from the gallery project.
    Device,
}

impl ScreenshotShowcaseView {
    fn midi_editor(self) -> bool {
        matches!(self, Self::MidiNotes | Self::MidiTime | Self::MidiGroup)
    }

    fn audio_editor(self) -> bool {
        matches!(self, Self::AudioEvents | Self::AudioTime)
    }

    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "arrangement" => Ok(Self::Arrangement),
            "audio-events" => Ok(Self::AudioEvents),
            "midi-notes" => Ok(Self::MidiNotes),
            "console" => Ok(Self::Console),
            "audio-time" => Ok(Self::AudioTime),
            "midi-time" => Ok(Self::MidiTime),
            "midi-group" => Ok(Self::MidiGroup),
            "console-audio" => Ok(Self::ConsoleAudio),
            "device" => Ok(Self::Device),
            _ => Err(format!(
                "unknown screenshot view '{value}' (expected 'arrangement', 'audio-events', 'audio-time', 'midi-notes', 'midi-group', 'midi-time', 'console', 'console-audio' or 'device')"
            )),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Arrangement => "arrangement",
            Self::AudioEvents => "audio-events",
            Self::MidiNotes => "midi-notes",
            Self::Console => "console",
            Self::AudioTime => "audio-time",
            Self::MidiTime => "midi-time",
            Self::MidiGroup => "midi-group",
            Self::ConsoleAudio => "console-audio",
            Self::Device => "device",
        }
    }
}

/// Validated configuration for an isolated offscreen screenshot showcase capture.
#[derive(Clone, Debug, PartialEq)]
pub struct ScreenshotShowcaseConfig {
    pub work_dir: PathBuf,
    pub output_rgba: PathBuf,
    pub meta_file: PathBuf,
    pub view: ScreenshotShowcaseView,
    /// Gallery type ID pictured by [`ScreenshotShowcaseView::Device`].
    pub device: Option<String>,
    pub width: f32,
    pub height: f32,
    pub timeout_secs: u64,
}

impl ScreenshotShowcaseConfig {
    pub fn new(work_dir: PathBuf, output_rgba: PathBuf, meta_file: PathBuf) -> Self {
        Self {
            work_dir,
            output_rgba,
            meta_file,
            view: ScreenshotShowcaseView::Arrangement,
            device: None,
            width: DEFAULT_WIDTH,
            height: DEFAULT_HEIGHT,
            timeout_secs: DEFAULT_TIMEOUT_SECS,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if !self.work_dir.is_absolute() {
            return Err("screenshot work directory must be an absolute path".into());
        }
        if !self.output_rgba.is_absolute() {
            return Err("screenshot output RGBA path must be an absolute path".into());
        }
        if !self.meta_file.is_absolute() {
            return Err("screenshot metadata path must be an absolute path".into());
        }
        if (self.view == ScreenshotShowcaseView::Device) != self.device.is_some() {
            return Err("screenshot device view requires exactly one device type id".into());
        }
        if !self.width.is_finite() || !(MIN_WIDTH..=MAX_WIDTH).contains(&self.width) {
            return Err(format!(
                "screenshot width must be between {MIN_WIDTH} and {MAX_WIDTH}"
            ));
        }
        if !self.height.is_finite() || !(MIN_HEIGHT..=MAX_HEIGHT).contains(&self.height) {
            return Err(format!(
                "screenshot height must be between {MIN_HEIGHT} and {MAX_HEIGHT}"
            ));
        }
        if self.timeout_secs == 0 || self.timeout_secs > MAX_TIMEOUT_SECS {
            return Err(format!(
                "screenshot timeout must be between 1 and {MAX_TIMEOUT_SECS} seconds"
            ));
        }
        Ok(())
    }
}

/// The generated project and the track selected for the picture.
struct Subject {
    project_path: PathBuf,
    selected_track_name: String,
    total_frames: u64,
}

impl Subject {
    fn write(config: &ScreenshotShowcaseConfig, directory: &Path) -> Result<Self, String> {
        let Some(device) = &config.device else {
            let artifacts = write_showcase_project(directory)?;
            return Ok(Self {
                project_path: artifacts.project_path,
                selected_track_name: artifacts.selected_track_name.to_owned(),
                total_frames: artifacts.total_frames,
            });
        };
        let artifacts = write_gallery_project(directory)?;
        if !artifacts.entries.contains(device) {
            return Err(format!("unknown gallery device '{device}'"));
        }
        Ok(Self {
            project_path: artifacts.project_path,
            selected_track_name: device.clone(),
            total_frames: 1,
        })
    }
}

fn state_has_all_waveforms(state: &ViewState) -> bool {
    state.document_path.is_some()
        && state
            .project
            .assets()
            // Device-owned samples carry their own overview instead of a clip waveform.
            .filter(|asset| asset.original_source().is_none())
            .all(|asset| state.waveforms.contains_key(&asset.id()))
}

/// Preload the showcase project, render it via Metal GPU offscreen capture, and
/// notify `result` once raw RGBA bytes and metadata are written.
pub fn open(
    cx: &mut App,
    config: ScreenshotShowcaseConfig,
    result: SyncSender<Result<(), String>>,
) -> Result<(), String> {
    config.validate()?;
    crate::assets::validate(cx)?;
    super::window_lifecycle::configure_editor_app(cx)?;

    let project_dir = config.work_dir.join("project");
    let settings_dir = config.work_dir.join("settings");
    fs::create_dir_all(&settings_dir)
        .map_err(|error| format!("create isolated screenshot settings: {error}"))?;
    let subject = Subject::write(&config, &project_dir)?;
    let service =
        Service::with_native_reservation(48_000, 8, 8_000_000, gallery_native_reservation())
            .map_err(|error| error.to_string())?;
    service
        .submit(Request::Open(subject.project_path.clone()))
        .map_err(|error| format!("submit showcase project open: {error:?}"))?;

    let started = Instant::now();
    let timeout = Duration::from_secs(config.timeout_secs);
    let result_on_fail = result.clone();
    cx.spawn(async move |cx| {
        let mut loaded_state: Option<Arc<ViewState>> = None;
        loop {
            loop {
                match service.try_event() {
                    Ok(event) => {
                        if let Some(error) = event.error {
                            let _ = result_on_fail
                                .try_send(Err(format!("showcase project open failed: {error}")));
                            return;
                        }
                        if state_has_all_waveforms(&event.state) {
                            loaded_state = Some(event.state);
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        let _ = result_on_fail.try_send(Err(
                            "showcase session worker disconnected before project loaded".into(),
                        ));
                        return;
                    }
                }
            }
            if let Some(state) = loaded_state.take() {
                let outcome = cx.update(|cx| {
                    capture_populated_window(cx, &config, &settings_dir, &subject, service, state)
                });
                let final_outcome = match outcome {
                    Ok(inner) => inner,
                    Err(error) => Err(format!(
                        "could not access app context for showcase capture: {error}"
                    )),
                };
                let _ = result.try_send(final_outcome);
                return;
            }
            if started.elapsed() > timeout {
                let _ = result_on_fail.try_send(Err(format!(
                    "timed out waiting for showcase project and waveforms after {}s",
                    config.timeout_secs
                )));
                return;
            }
            cx.background_executor()
                .timer(Duration::from_millis(15))
                .await;
        }
    })
    .detach();
    Ok(())
}

fn capture_populated_window(
    cx: &mut App,
    config: &ScreenshotShowcaseConfig,
    settings_dir: &Path,
    subject: &Subject,
    service: Service,
    preloaded_state: Arc<ViewState>,
) -> Result<(), String> {
    let options =
        super::window_lifecycle::editor_window_options_with_size(cx, config.width, config.height);
    let view_mode = config.view;
    let settings_dir = settings_dir.to_path_buf();
    let selected_track_name = subject.selected_track_name.clone();
    let total_frames = subject.total_frames;

    if let Some(device) = &config.device {
        cx.set_global(housing_panels(device));
    }
    let handle = cx
        .open_window(options, move |window, cx| {
            cx.new(|cx| {
                let mut view = EditorView::new_with_isolated_preferences(
                    window,
                    cx,
                    service,
                    Err("offline showcase".into()),
                    &settings_dir,
                );
                view.state = Some(preloaded_state);
                view.project_generation = view.project_generation.saturating_add(1);
                view.browser.open = false;
                view.error = None;
                view.status = "ready".into();
                view.mode = match view_mode {
                    ScreenshotShowcaseView::Console | ScreenshotShowcaseView::ConsoleAudio => {
                        EditorMode::Session
                    }
                    _ => EditorMode::Arrangement,
                };
                let track_id = view.state.as_ref().and_then(|state| {
                    state
                        .project
                        .tracks()
                        .iter()
                        .find(|track| track.name() == selected_track_name)
                        .map(|track| track.id())
                });
                if let Some(track_id) = track_id {
                    view.select_track(track_id, window);
                }
                view.focus_track_details(window);
                view.audio_detail.clip_view_open = true;
                view.browser.open = false;
                view.error = None;
                view.status = "ready".into();
                view.viewport = Some(super::viewport::Viewport::fit(total_frames));
                if view_mode == ScreenshotShowcaseView::ConsoleAudio {
                    if let Some((track, scene)) = view.state.as_ref().and_then(|state| {
                        state.project.session_cells().iter().find_map(|cell| {
                            matches!(cell.content(), hex_project::SessionCellContent::Audio(_))
                                .then(|| (cell.track(), cell.scene()))
                        })
                    }) {
                        view.select_session_cell(track, scene);
                        view.device_panel.active = false;
                    }
                } else if (view_mode.midi_editor() || view_mode.audio_editor())
                    && let Some((track, clip)) = view.state.as_ref().and_then(|state| {
                        state.project.tracks().iter().find_map(|track| {
                            let clip = if view_mode.midi_editor() {
                                track.midi_clips().first()?.id()
                            } else {
                                track.clips().first()?.id()
                            };
                            Some((track.id(), clip))
                        })
                    })
                {
                    view.select_track(track, window);
                    view.set_detail_context(Some(clip));
                    view.device_panel.active = false;
                }
                view.focus.focus(window);
                view
            })
        })
        .map_err(|error| format!("could not open screenshot showcase window: {error}"))?;

    // Pass 1 warms layout/bounds caches (timeline lane bounds, device panel geometry);
    // Pass 2 renders the settled GPU scene directly to an offscreen RGBA8 buffer.
    if view_mode.midi_editor() {
        cx.update_window(handle.into(), |_, window, cx| window.capture_frame_rgba(cx))
            .map_err(|error| error.to_string())??;
        handle
            .update(cx, |view, _, cx| {
                let clip = view.detail_midi_clip_data()?;
                if view_mode == ScreenshotShowcaseView::MidiTime {
                    let beat = hex_project::BeatTime::ONE.raw();
                    view.select_midi_time_range(clip, beat, 4 * beat).ok()?;
                } else if view_mode == ScreenshotShowcaseView::MidiGroup {
                    view.select_all_midi_notes();
                } else {
                    let note = view
                        .state
                        .as_ref()?
                        .project
                        .midi_source(clip)?
                        .notes()
                        .first()?
                        .id();
                    view.midi_editor.selection.set_single(note);
                }
                cx.notify();
                Some(())
            })
            .map_err(|error| error.to_string())?
            .ok_or("missing showcase MIDI note")?;
    } else if view_mode.audio_editor() {
        cx.update_window(handle.into(), |_, window, cx| window.capture_frame_rgba(cx))
            .map_err(|error| error.to_string())??;
        handle
            .update(cx, |view, _, cx| {
                let (id, clip, start, ..) = view.detail_audio_clip_data()?;
                let lane_width = view.timeline_caches.drag_lanes.get(&id)?.width;
                let width = f32::from(view.audio_detail.event.bounds?.size.width);
                let root = view.state.as_ref()?.project.clip(clip)?.audio_event_root();
                let span = view.event_frame_window(&root).length;
                if width <= 0. || lane_width <= 0. || span == 0 {
                    return None;
                }
                if view_mode == ScreenshotShowcaseView::AudioTime {
                    view.mirror_audio_range(Some((span / 8, span / 2)));
                }
                view.viewport = Some(super::viewport::Viewport {
                    start,
                    length: (span as f64 * f64::from(lane_width) / f64::from(width)).round() as u64,
                });
                cx.notify();
                Some(())
            })
            .map_err(|error| error.to_string())?
            .ok_or("missing showcase audio lane geometry")?;
    }
    let (width, height, rgba) = cx
        .update_window(handle.into(), |_, window, cx| {
            let _ = window.capture_frame_rgba(cx)?;
            window.refresh();
            window.capture_frame_rgba(cx)
        })
        .map_err(|error| format!("failed updating showcase window for capture: {error}"))??;

    write_atomic(&config.output_rgba, &rgba)?;
    let meta = serde_json::json!({
        "width": width,
        "height": height,
        "view": config.view.as_str(),
    });
    let meta_bytes = serde_json::to_vec_pretty(&meta)
        .map_err(|error| format!("serialize screenshot metadata: {error}"))?;
    write_atomic(&config.meta_file, &meta_bytes)?;
    Ok(())
}

/// Open the side panels that show the pictured modulator. Macros keep their slot
/// in one panel and their controls in the other.
fn housing_panels(device: &str) -> hex_widgets::InitialHousingPanels {
    use hex_devices::modulation::{button, buttons, macro_four, macro_value};
    let macros = [
        macro_value::TYPE_ID,
        macro_four::TYPE_ID,
        button::TYPE_ID,
        buttons::TYPE_ID,
    ]
    .iter()
    .any(|type_id| type_id.as_str() == Ok(device));
    hex_widgets::InitialHousingPanels {
        macros,
        modulators: device.starts_with("hex.modulator."),
    }
}

fn write_atomic(destination: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = destination
        .parent()
        .ok_or_else(|| "screenshot output path has no parent directory".to_owned())?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("create screenshot parent directory: {error}"))?;
    let name = destination
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("output");
    let tmp = parent.join(format!(".{name}.{}.tmp", std::process::id()));
    fs::write(&tmp, bytes).map_err(|error| format!("write temp screenshot output: {error}"))?;
    fs::rename(&tmp, destination).map_err(|error| {
        let _ = fs::remove_file(&tmp);
        format!("publish screenshot output: {error}")
    })
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests {
    use super::*;

    #[test]
    fn view_parser_accepts_known_views_and_rejects_unknown_values() {
        assert_eq!(
            ScreenshotShowcaseView::parse("arrangement"),
            Ok(ScreenshotShowcaseView::Arrangement)
        );
        assert_eq!(
            ScreenshotShowcaseView::parse("console"),
            Ok(ScreenshotShowcaseView::Console)
        );
        assert_eq!(
            ScreenshotShowcaseView::parse("audio-events"),
            Ok(ScreenshotShowcaseView::AudioEvents)
        );
        assert_eq!(
            ScreenshotShowcaseView::parse("midi-notes"),
            Ok(ScreenshotShowcaseView::MidiNotes)
        );
        for name in ["console-audio", "audio-time", "midi-time", "midi-group"] {
            assert_eq!(ScreenshotShowcaseView::parse(name).unwrap().as_str(), name);
        }
        assert!(ScreenshotShowcaseView::parse("mixer").is_err());
    }

    #[test]
    fn only_modulator_pictures_open_side_panels() {
        let panels = |device| {
            let panels = housing_panels(device);
            (panels.macros, panels.modulators)
        };
        assert_eq!(panels("hex.eq"), (false, false));
        assert_eq!(panels("hex.modulator.lfo"), (false, true));
        let macro_id = hex_devices::modulation::macro_value::TYPE_ID;
        assert_eq!(panels(macro_id.as_str().unwrap()), (true, true));
    }

    #[test]
    fn config_validation_guards_paths_dimensions_and_timeout() {
        let base = std::env::temp_dir();
        let valid = ScreenshotShowcaseConfig::new(
            base.join("work"),
            base.join("frame.rgba"),
            base.join("meta.json"),
        );
        assert_eq!(valid.validate(), Ok(()));

        let mut relative_work = valid.clone();
        relative_work.work_dir = PathBuf::from("relative/work");
        assert!(relative_work.validate().is_err());

        let mut bad_width = valid.clone();
        bad_width.width = 400.0;
        assert!(bad_width.validate().is_err());

        let mut nan_height = valid.clone();
        nan_height.height = f32::NAN;
        assert!(nan_height.validate().is_err());

        let mut zero_timeout = valid;
        zero_timeout.timeout_secs = 0;
        assert!(zero_timeout.validate().is_err());
    }
}
