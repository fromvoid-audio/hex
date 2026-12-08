//! Input resolution, fixture construction, observation, and interleave sync
//! helpers for headless navigation profiling.
use super::selection::Selection;
use super::*;
use std::io::{Read, Write};

// A project override must point at a disposable copy with media references
// already resolved. Opening is read-only; this probe never submits Save/Edit.
pub(super) struct ProfileInput {
    pub(super) path: PathBuf,
    pub(super) tracks: usize,
    pub(super) content: &'static str,
    pub(super) sample_rate: u32,
    pub(super) memory_bytes: u64,
    pub(super) original_bytes: Option<Vec<u8>>,
}

pub(super) fn profile_inputs(selection: Selection) -> Vec<(ProfileInput, Vec<bool>)> {
    if selection != Selection::Audio100Dense
        && let Some(path) = std::env::var_os("HEX_NAVIGATION_PROJECT_PATH")
    {
        let path = PathBuf::from(path);
        assert!(
            path.is_absolute(),
            "absolute disposable project copy required"
        );
        let bytes = std::fs::read(&path).expect("read disposable project copy");
        // Use the saved-format codec so nested schema envelopes and migrations
        // yield the same rate and track count as the subsequent Service Open.
        let project = hex_storage::decode(&bytes).expect("decode disposable project copy");
        let sample_rate = project.sample_rate();
        let tracks = project.tracks().len();
        assert!(tracks > 0, "navigation probe needs an ordinary track");
        return vec![(
            ProfileInput {
                path,
                tracks,
                content: "project",
                sample_rate,
                // Control-side diagnostic budget, not production admission.
                memory_bytes: 1024 * 1024 * 1024,
                original_bytes: Some(bytes),
            },
            vec![false, true],
        )];
    }
    if selection == Selection::Audio100Dense {
        let directory = PathBuf::from(
            std::env::var_os("HEX_NAVIGATION_AUDIO_FIXTURE_DIR").expect("audio fixture directory"),
        );
        assert!(directory.is_absolute());
        return vec![(
            ProfileInput {
                path: directory.join("100.hex"),
                tracks: 100,
                content: "audio",
                sample_rate: 48_000,
                memory_bytes: 8_000_000,
                original_bytes: None,
            },
            vec![false],
        )];
    }
    let directory = PathBuf::from(
        std::env::var_os("HEX_NAVIGATION_FIXTURE_DIR").expect("absolute fixture directory"),
    );
    assert!(directory.is_absolute());
    let mut directories = vec![(directory, "mixed")];
    if let Some(path) = std::env::var_os("HEX_NAVIGATION_AUDIO_FIXTURE_DIR") {
        let path = PathBuf::from(path);
        assert!(path.is_absolute());
        directories.push((path, "audio"));
    }
    directories
        .into_iter()
        .flat_map(|(directory, content)| {
            [1, 100].into_iter().map(move |tracks| {
                (
                    ProfileInput {
                        path: directory.join(format!("{tracks}.hex")),
                        tracks,
                        content,
                        sample_rate: 48_000,
                        memory_bytes: 8_000_000,
                        original_bytes: None,
                    },
                    if tracks == 1 {
                        vec![false]
                    } else {
                        vec![false, true]
                    },
                )
            })
        })
        .collect()
}

pub(super) fn fixture(
    cx: &mut TestAppContext,
    input: &ProfileInput,
    profile_phases: bool,
    window_size: gpui::Size<gpui::Pixels>,
) -> (VisualTestContext, Entity<EditorView>, Scratch) {
    let path = input.path.clone();
    let tracks = input.tracks;
    assert!(path.is_file(), "existing profile fixture required");
    let mut scratch = Scratch {
        path: crate::test_temp::unique_path("hex-navigation-framework"),
        created: false,
    };
    std::fs::create_dir(&scratch.path).unwrap();
    scratch.created = true;
    cx.update(|cx| theme::apply_preferences_in(cx, hex_preferences::ThemePreferences::default()));
    cx.update(crate::editor::bind_editor_keys);
    let service = if input.content == "project" {
        // Saved projects may contain device-original sources, which need an
        // explicit resident admission budget even without an audio output.
        Service::with_native_reservation(
            input.sample_rate,
            8,
            input.memory_bytes,
            hex_session::ResidentNativeReservation {
                storage: hex_engine::AudioStorageLedgerReservation {
                    data_rows: 4096,
                    handle_rows: 4096,
                    root_rows: 4096,
                    max_retained_bytes: 1024 * 1024 * 1024,
                    max_construction_peak_bytes: 2 * 1024 * 1024 * 1024,
                },
                max_scan_frames: 64_000_000,
            },
        )
    } else {
        Service::new(input.sample_rate, 8, input.memory_bytes)
    }
    .expect("start offline navigation service");
    let handle = cx.add_window(|window, cx| ProfileRoot {
        profile_phases,
        editor: cx.new(|cx| {
            EditorView::new_with_browser_preferences_path(
                window,
                cx,
                service,
                Err("offline headless navigation profile".into()),
                scratch.path.join("browser.json"),
                scratch.path.join("recent.json"),
                scratch.path.join("theme.json"),
            )
        }),
    });
    let root = handle.root(cx).unwrap();
    let editor = root.read_with(cx, |root, _| root.editor.clone());
    let mut visual = VisualTestContext::from_window(*handle, cx);
    visual.simulate_resize(window_size);
    editor.update(cx, |view, cx| {
        view.begin_open_request(Request::Open(path));
        cx.notify();
    });
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        editor.update(cx, |view, cx| {
            view.tick(cx);
            cx.notify();
        });
        visual.run_until_parked();
        if editor.read_with(cx, |view, _| {
            !view.persistence.opening_project
                && !view.edit_pending()
                && view
                    .state
                    .as_ref()
                    .is_some_and(|state| state.project.tracks().len() == tracks)
        }) {
            break;
        }
        editor.read_with(cx, |view, _| {
            assert!(
                view.persistence.opening_project || view.error.is_none(),
                "profile open refused: {:?}",
                view.error
            );
        });
        assert!(
            Instant::now() < deadline,
            "bounded profile open: {:?}",
            editor.read_with(cx, |v, _| v.error.clone())
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    editor.read_with(cx, |view, _| {
        let state = view.state.as_ref().unwrap();
        assert_eq!(state.project.sample_rate(), input.sample_rate);
        println!(
            "NAV_PROJECT,tracks={},assets={},audio_clips={},midi_clips={},sample_rate={}",
            state.project.tracks().len(),
            state.project.assets().count(),
            state
                .project
                .tracks()
                .iter()
                .map(|track| track.clips().len())
                .sum::<usize>(),
            state
                .project
                .tracks()
                .iter()
                .map(|track| track.midi_clips().len())
                .sum::<usize>(),
            state.project.sample_rate()
        );
        if input.content != "project" {
            assert!(state.project.tracks().iter().all(|track| {
                track.clips().len() == 50
                    && track.midi_clips().len() == if input.content == "audio" { 0 } else { 50 }
                    && track
                        .midi_clips()
                        .iter()
                        .all(|clip| clip.notes().len() == 8)
            }));
        }
    });
    visual.update(|window, cx| {
        assert_eq!(window.scale_factor(), 2.0);
        editor.update(cx, |view, cx| {
            view.audio_detail.clip_view_open = false;
            view.device_panel.active = false;
            view.interaction.edit_cursor = None;
            view.focus.focus(window);
            cx.notify();
        });
        window.draw(cx).clear();
        window.draw(cx).clear();
    });
    (visual, editor, scratch)
}

#[derive(Default)]
pub(super) struct Observation {
    pub(super) builds: usize,
    pub(super) visible_tracks: usize,
    pub(super) audio_clips: usize,
    pub(super) midi_clips: usize,
    pub(super) waveform_paints: usize,
    pub(super) geometry_entries: usize,
    pub(super) envelope_points: usize,
}

pub(super) fn observe(editor: &Entity<EditorView>, visual: &VisualTestContext) -> Observation {
    editor.read_with(visual, |view, app| {
        let mut result = Observation {
            builds: view
                .timeline_caches
                .clip_content_cache
                .entries
                .values()
                .map(|child| child.read(app).builds)
                .sum(),
            ..Default::default()
        };
        let state = view.state.as_ref().unwrap();
        let viewport = view.visible_viewport(state.timeline_frames);
        let end = viewport.end().unwrap();
        let body = view.timeline_caches.arrangement_bounds.unwrap();
        for track in state.project.tracks() {
            if view.timeline_caches.drag_lane_epochs.get(&track.id())
                != Some(&view.timeline_caches.drag_layout_generation)
            {
                continue;
            }
            let Some(lane) = view.timeline_caches.drag_lanes.get(&track.id()) else {
                continue;
            };
            if lane.top >= body.top + body.height || lane.top + lane.height <= body.top {
                continue;
            }
            result.visible_tracks += 1;
            result.audio_clips += track
                .clips()
                .iter()
                .filter(|clip| {
                    clip.start() < end
                        && clip.start().saturating_add(clip.duration()) > viewport.start
                })
                .count();
            result.midi_clips += track
                .midi_clips()
                .iter()
                .filter(|clip| {
                    state.midi_preview.get(clip.id()).is_some_and(|preview| {
                        preview.frame_start < end && preview.frame_end > viewport.start
                    })
                })
                .count();
        }
        let cache = view.timeline_caches.waveform_geometry_cache.borrow();
        result.waveform_paints = cache.painted_waveforms().len();
        result.geometry_entries = cache.entry_count();
        result.envelope_points = cache
            .painted_waveforms()
            .iter()
            .map(|sample| sample.envelope_points)
            .sum();
        result
    })
}

pub(super) fn await_navigation_interleave(action: &str, iteration: usize) {
    println!("NAV_READY,{action},{iteration}");
    std::io::stdout()
        .flush()
        .expect("flush navigation interleave readiness");
    let mut response = [0; 3];
    std::io::stdin()
        .lock()
        .read_exact(&mut response)
        .expect("read navigation interleave command");
    assert_eq!(&response, b"GO\n", "invalid navigation interleave command");
}
