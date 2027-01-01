use super::*;
use crate::editor::clip_drag_ui_test::editor_window;
use gpui::{Modifiers, TestAppContext, VisualTestContext};
use hex_audio::spectrum::{SPECTRUM_BANDS, SpectrumFrame};
use hex_audio::spectrum_worker::{MAX_PROJECT_LAYERS, ProjectSelection, PublishedProjectSpectrum};
use hex_project::Project;
use std::time::Instant;

struct TestDir(PathBuf);

impl TestDir {
    fn new(prefix: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "{prefix}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn wav_mono_samples(rate: u32, samples: &[i16]) -> Vec<u8> {
    let data_bytes = u32::try_from(samples.len() * 2).unwrap();
    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&rate.to_le_bytes());
    wav.extend_from_slice(&(rate * 2).to_le_bytes());
    wav.extend_from_slice(&2_u16.to_le_bytes());
    wav.extend_from_slice(&16_u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for sample in samples {
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    wav
}

fn wav_mono(rate: u32, frames: usize) -> Vec<u8> {
    let samples: Vec<i16> = (0..frames)
        .map(|i| ((i as f32 * 0.08).sin() * 16_000.0) as i16)
        .collect();
    wav_mono_samples(rate, &samples)
}

fn pump(editor: &gpui::Entity<EditorView>, visual: &mut VisualTestContext) {
    for _ in 0..40 {
        visual.run_until_parked();
        let done = visual.update(|window, cx| {
            editor.update(cx, |view, cx| {
                let _ = view.poll_tick(window, cx);
                !view.edit_pending()
            })
        });
        if done {
            visual.run_until_parked();
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[gpui::test]
fn reference_replaces_only_waveform_and_preserves_resized_split(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let project = Project::new(48_000).unwrap();
    let (window, editor) = editor_window(cx, project, Default::default());
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.run_until_parked();

    // Default mode is spectrum; both recorder and reference mode buttons exist.
    assert!(visual.debug_bounds("project-spectrum").is_some());
    let recorder = visual.debug_bounds("sample-recorder-mode").unwrap();
    let plot = visual.debug_bounds("project-spectrum-plot").unwrap();
    let waveform = visual.debug_bounds("project-insight-waveform").unwrap();
    let stereo = visual.debug_bounds("project-insight-stereo").unwrap();
    let ref_btn = visual
        .debug_bounds("reference-player-mode")
        .expect("reference mode button in waveform");

    // Click reference mode -> renders reference player panel.
    visual.simulate_click(ref_btn.center(), Modifiers::default());
    visual.run_until_parked();
    assert_eq!(visual.debug_bounds("reference-player"), Some(waveform));
    assert_eq!(visual.debug_bounds("project-spectrum-plot"), Some(plot));

    assert_eq!(
        visual.debug_bounds("project-insight-waveform"),
        Some(waveform)
    );
    assert_eq!(visual.debug_bounds("project-insight-stereo"), Some(stereo));
    assert_eq!(visual.debug_bounds("sample-recorder-mode"), Some(recorder));
    assert_eq!(visual.debug_bounds("reference-player-mode"), Some(ref_btn));
    assert!(visual.debug_bounds("reference-player-empty").is_some());

    // Switch to the recorder without losing the selected waveform mode.
    visual.simulate_click(recorder.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("sample-recorder").is_some());

    // Returning from the recorder restores the selected waveform mode.
    visual.simulate_click(recorder.center(), Modifiers::default());
    visual.run_until_parked();
    assert_eq!(visual.debug_bounds("reference-player"), Some(waveform));
    let grip = visual
        .debug_bounds("project-waveform-resize")
        .unwrap()
        .center();
    let end = gpui::point(grip.x + px(60.0), grip.y);
    visual.simulate_mouse_down(grip, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let resized = visual.debug_bounds("reference-player").unwrap();
    assert_eq!(resized.size.width, waveform.size.width + px(60.0));
    let switch = visual.debug_bounds("reference-player-mode").unwrap();
    assert!(resized.contains(&switch.center()));
    visual.simulate_click(switch.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("reference-player").is_none());
    assert_eq!(
        visual.debug_bounds("project-insight-waveform"),
        Some(resized)
    );
    assert_eq!(
        visual
            .debug_bounds("project-spectrum-plot")
            .unwrap()
            .right(),
        plot.right()
    );
    // The live waveform shares the divider and restores the committed width on Escape.
    let grip = visual
        .debug_bounds("project-waveform-resize")
        .unwrap()
        .center();
    visual.simulate_mouse_down(grip, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(
        gpui::point(grip.x - px(100.0), grip.y),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.run_until_parked();
    assert!(
        visual
            .debug_bounds("project-insight-waveform")
            .unwrap()
            .size
            .width
            < resized.size.width
    );
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert_eq!(
        visual.debug_bounds("project-insight-waveform"),
        Some(resized)
    );
    editor.read_with(&visual, |view, _| {
        assert!(!view.device_panel.reference_player.visible);
        assert!(!view.device_panel.sample_recorder.visible);
    });
}

#[gpui::test]
fn reference_slots_gain_ab_hotkey_and_dual_color_spectrum_compare(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let dir = TestDir::new("hex-ref-player-ui");
    let wav_path = dir.path().join("Reference_Mix.wav");
    std::fs::write(&wav_path, wav_mono(48_000, 48_000)).unwrap();

    let project = Project::new(48_000).unwrap();
    let (window, editor) = editor_window(cx, project, Default::default());
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.run_until_parked();

    let plot = visual.debug_bounds("project-spectrum-plot").unwrap();
    let waveform = visual.debug_bounds("project-insight-waveform").unwrap();
    let switch = visual.debug_bounds("reference-player-mode").unwrap();
    // Open reference player and import the WAV file.
    editor.update(&mut visual, |view, cx| {
        view.open_reference_player(cx);
        view.import_reference_track_path(wav_path.clone(), cx);
    });
    pump(&editor, &mut visual);

    // Wait for background peak/PCM decode to populate total_frames.
    for _ in 0..40 {
        visual.run_until_parked();
        let ready = editor.update(&mut visual, |view, cx| {
            let _ = view.tick_reference_player(cx);
            view.device_panel.reference_player.total_frames == 48_000
        });
        if ready {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    visual.run_until_parked();
    assert_eq!(visual.debug_bounds("reference-player"), Some(waveform));
    assert_eq!(visual.debug_bounds("project-spectrum-plot"), Some(plot));
    assert_eq!(visual.debug_bounds("reference-player-mode"), Some(switch));
    assert!(visual.debug_bounds("reference-waveform").is_some());
    assert!(visual.debug_bounds("transport-reference-ab").is_some());
    for slot_id in [
        "reference-slot-0",
        "reference-slot-1",
        "reference-slot-2",
        "reference-slot-3",
    ] {
        assert!(visual.debug_bounds(slot_id).is_some(), "missing {slot_id}");
    }

    let before = editor.read_with(&visual, |view, _| view.state.as_ref().unwrap().revision);
    // Store loop region into slot 1 (index 0) and distinct cue into slot 2 (index 1).
    editor.update(&mut visual, |view, cx| {
        view.apply_reference_loop(true, 4_800, 14_400, cx);
        view.reference_store_slot(0, cx);
    });
    pump(&editor, &mut visual);

    editor.update(&mut visual, |view, cx| {
        view.apply_reference_loop(false, 24_000, 32_000, cx);
        view.reference_store_slot(1, cx);
    });
    pump(&editor, &mut visual);

    editor.read_with(&visual, |view, _| {
        let track = view.reference_track().expect("reference track loaded");
        assert_eq!(track.name, "Reference_Mix");
        let s0 = track.slots[0].as_ref().expect("slot 1 stored");
        assert_eq!(s0.start_frame, 4_800);
        assert_eq!(s0.end_frame, Some(14_400));
        assert!(s0.loop_enabled);
        let s1 = track.slots[1].as_ref().expect("slot 2 stored");
        assert_eq!(s1.start_frame, 24_000);
        assert_eq!(s1.end_frame, Some(32_000));
        assert!(!s1.loop_enabled);
        assert_eq!(track.active_slot, Some(1));
        assert_eq!(
            view.state.as_ref().unwrap().revision,
            before + 2,
            "one edit per cue"
        );
    });

    // Recall slot 1 -> restores loop enabled & [4_800, 14_400).
    editor.update(&mut visual, |view, cx| {
        view.reference_recall_slot(0, cx);
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let rp = &view.device_panel.reference_player;
        assert!(rp.loop_enabled);
        assert_eq!(rp.loop_start, 4_800);
        assert_eq!(rp.loop_end, 14_400);
        assert_eq!(view.reference_track().unwrap().active_slot, Some(0));
    });

    // A refused recall cannot change the audible loop or the selected slot.
    editor.update(&mut visual, |view, cx| {
        assert!(view.pending_requests.is_empty());
        view.pending_requests
            .resize_with(crate::editor::UI_REQUEST_CAPACITY, || Request::Undo);
        view.reference_recall_slot(1, cx);
        assert!(
            view.error
                .as_ref()
                .is_some_and(|e| e.contains("queue full"))
        );
        assert_eq!(view.device_panel.reference_player.loop_start, 4_800);
        assert_eq!(view.reference_track().unwrap().active_slot, Some(0));
        view.pending_requests.clear();
        view.error = None;
    });

    // Hold service feedback until a burst of gain and slot edits has finished.
    editor.update(&mut visual, |view, cx| {
        view.reference_adjust_gain_millidb(-1_000, cx);
        view.reference_adjust_gain_millidb(-500, cx);
        view.reference_adjust_gain_millidb(-500, cx);
        view.reference_recall_slot(1, cx);
        view.reference_set_gain_millidb(0, cx);
        assert_eq!(view.worker_requests_pending, 1);
        assert_eq!(view.pending_requests.len(), 3);
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, _| {
        assert!(view.device_panel.reference_player.pending_track.is_none());
        let track = view
            .state
            .as_ref()
            .unwrap()
            .project
            .reference_track()
            .unwrap();
        assert_eq!(track.gain_millidb, 0);
        assert_eq!(track.active_slot, Some(1));
        assert_eq!(view.device_panel.reference_player.loop_start, 24_000);
        assert!(view.enqueue(Request::Undo));
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, _| {
        assert_eq!(view.reference_track().unwrap().gain_millidb, -2_000);
        assert!(view.enqueue(Request::Undo));
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, cx| {
        assert_eq!(view.reference_track().unwrap().active_slot, Some(0));
        assert_eq!(view.device_panel.reference_player.loop_start, 4_800);
        assert!(view.device_panel.reference_player.loop_enabled);
        view.reference_set_gain_millidb(0, cx);
    });
    pump(&editor, &mut visual);

    // Edits are temporary until Shift-click overwrites the numbered slot.
    let wave = visual.debug_bounds("reference-waveform").unwrap();
    let at = |fraction: f32| gpui::point(wave.left() + wave.size.width * fraction, wave.center().y);
    for (id, fraction) in [("reference-loop-start", 0.1), ("reference-loop-end", 0.3)] {
        let handle = visual.debug_bounds(id).expect("loop handle");
        assert!(f32::from(handle.center().x - at(fraction).x).abs() <= 1.0);
    }
    for (edge, intermediate, release) in [(0.1, 0.125, 0.15), (0.3, 0.4, 0.5)] {
        visual.simulate_mouse_down(at(edge), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(at(intermediate), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(at(release), MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
    }
    editor.read_with(&visual, |view, _| {
        let rp = &view.device_panel.reference_player;
        assert!(view.reference_loop_modified());
        assert_eq!((rp.loop_start, rp.loop_end), (7_200, 24_000));
        let stored = view.reference_track().unwrap().slots[0].as_ref().unwrap();
        assert_eq!(
            (stored.start_frame, stored.end_frame),
            (4_800, Some(14_400))
        );
    });
    let slot = visual.debug_bounds("reference-slot-0").unwrap().center();
    visual.simulate_click(
        slot,
        Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let stored = view.reference_track().unwrap().slots[0].as_ref().unwrap();
        assert_eq!(
            (stored.start_frame, stored.end_frame),
            (7_200, Some(24_000))
        );
    });

    editor.update(&mut visual, |view, cx| {
        view.apply_reference_loop(true, 8_000, 24_000, cx);
    });
    let toggle = visual
        .debug_bounds("reference-loop-toggle")
        .unwrap()
        .center();
    visual.simulate_click(
        toggle,
        Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(view.device_panel.reference_player.loop_enabled);
        assert!(!view.reference_loop_modified());
        assert_eq!(
            view.reference_track().unwrap().slots[0]
                .as_ref()
                .unwrap()
                .start_frame,
            8_000
        );
    });

    // Zoom around the end. The clipped start must not become a false edge.
    editor.update(&mut visual, |view, cx| {
        for _ in 0..8 {
            view.reference_zoom(true, Some(24_000), cx);
        }
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("reference-loop-start").is_none());
    for (from, to, expected) in [(0.75, 0.25, 24_000), (0.25, 0.75, 23_872)] {
        visual.simulate_mouse_down(at(from), MouseButton::Middle, Modifiers::default());
        visual.simulate_mouse_move(at(to), MouseButton::Middle, Modifiers::default());
        visual.simulate_mouse_up(at(to), MouseButton::Middle, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            let rp = &view.device_panel.reference_player;
            assert_eq!(rp.view_end - rp.view_start, 256);
            assert_eq!(rp.view_start, expected);
            assert!(rp.gestures.pan_anchor.is_none());
            assert_eq!((rp.loop_start, rp.loop_end), (8_000, 24_000));
        });
    }
    let right = visual.debug_bounds("reference-loop-end").unwrap().center();
    visual.simulate_mouse_down(right, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(at(1.1), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        let rp = &view.device_panel.reference_player;
        assert!(rp.gestures.drag.is_none());
        assert_eq!(rp.loop_start, 8_000);
        assert!(rp.loop_end.abs_diff(rp.view_end) <= 1);
    });
    visual.simulate_click(slot, Modifiers::default());
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let rp = &view.device_panel.reference_player;
        assert_eq!((rp.loop_start, rp.loop_end), (8_000, 24_000));
    });

    for (outside, expected) in [(200.0, 0), (-200.0, 47_744)] {
        visual.simulate_mouse_down(at(0.5), MouseButton::Middle, Modifiers::default());
        visual.simulate_mouse_up(at(outside), MouseButton::Middle, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            let rp = &view.device_panel.reference_player;
            assert_eq!(rp.view_start, expected);
            assert!(rp.gestures.pan_anchor.is_none());
        });
    }

    // Toggle slot 1 loop option and adjust trim gain.
    editor.update(&mut visual, |view, cx| {
        view.reference_toggle_slot_loop(0, cx);
        view.reference_adjust_gain_millidb(-3_000, cx);
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let track = view.reference_track().unwrap();
        assert!(!track.slots[0].as_ref().unwrap().loop_enabled);
        assert_eq!(track.gain_millidb, -3_000);
    });

    // Clear slot 2 cleanly.
    editor.update(&mut visual, |view, cx| {
        view.reference_clear_slot(1, cx);
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(view.reference_track().unwrap().slots[1].is_none());
    });

    // Test quick A/B toggle via shift-r hotkey!
    visual.update(|window, cx| {
        editor.read_with(cx, |view, _| view.focus.focus(window));
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("shift-r");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(
            view.device_panel.reference_player.monitor_reference,
            "shift-r must toggle A/B monitoring to reference"
        );
    });
    visual.simulate_keystrokes("shift-r");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(
            !view.device_panel.reference_player.monitor_reference,
            "second shift-r must toggle A/B monitoring back to mix"
        );
    });

    // Compare both spectra without leaving the player.
    editor.update(&mut visual, |view, cx| {
        view.toggle_reference_spectrum_compare(cx);
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("project-spectrum-compare").is_some());
    assert!(visual.debug_bounds("project-spectrum-ab").is_some());
    for mode in ["harmonics", "sub", "spectrum"] {
        let button = visual.debug_bounds("project-spectrum-view").unwrap();
        visual.simulate_click(button.center(), gpui::Modifiers::default());
        visual.run_until_parked();
        if mode != "spectrum" {
            assert!(visual.debug_bounds(mode).is_some());
            let mix = visual.debug_bounds("bass-mix").unwrap();
            let reference = visual.debug_bounds("bass-ref").unwrap();
            assert!(mix.size.height > px(12.) && mix.bottom() <= reference.top());
        }
    }

    let now = Instant::now();
    editor.update(&mut visual, |view, cx| {
        let ids = view.project_spectrum_ids();
        let mut selection =
            ProjectSelection::new(&ids, view.project_generation, 1, 48_000).unwrap();
        selection.token = 2;
        let master = SpectrumFrame {
            sample_rate_hz: 48_000,
            bins_dbfs: [-18.0; SPECTRUM_BANDS],
            peak_dbfs: [-16.0; SPECTRUM_BANDS],
        };
        let reference = SpectrumFrame {
            sample_rate_hz: 48_000,
            bins_dbfs: [-10.0; SPECTRUM_BANDS],
            peak_dbfs: [-8.0; SPECTRUM_BANDS],
        };
        let published = PublishedProjectSpectrum {
            selection,
            applied_revision: 1,
            captured_at: now,
            processed_at: now,
            frames: (0..MAX_PROJECT_LAYERS).map(|_| master.clone()).collect(),
            main_insight: Arc::default(),
            reference_frame: Some(Arc::new(reference)),
            reference_insight: None,
            reference_lufs: None,
        };
        view.push_project_spectrum_for_test(published, now, cx);
        let active_theme = theme::ActiveTheme::get(cx);
        let (layers, legend) = view.project_spectrum_layers_and_legend(now, active_theme);
        assert_eq!(
            layers.len(),
            2,
            "compare mode must overlay reference + master"
        );
        assert_ne!(
            layers[0].color, layers[1].color,
            "reference and master spectra must render in distinct colors"
        );
        let labels: Vec<&str> = legend.iter().map(|item| item.label.as_ref()).collect();
        assert_eq!(labels, vec!["master", "reference"]);
    });

    // Clear reference track removes it from canonical project and hides transport pill.
    editor.update(&mut visual, |view, cx| {
        view.reference_clear_track(cx);
    });
    pump(&editor, &mut visual);
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(view.reference_track().is_none());
        assert!(!view.device_panel.reference_player.compare_spectrum);
        assert!(!view.device_panel.reference_player.monitor_reference);
    });
    assert!(visual.debug_bounds("transport-reference-ab").is_none());
}

#[gpui::test]
fn reference_lufs_volume_match_pending_slot_rematch_and_manual_disarm(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let rate = 48_000_u32;
    let (window, editor) = editor_window(cx, Project::new(rate).unwrap(), Default::default());
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.run_until_parked();

    // Two-section 48 kHz WAV: first 1 s quiet (~0.05 amp), second 1 s loud (~0.5 amp, +20 dB).
    let dir = TestDir::new("hex-ref-lufs-test");
    let wav_path = dir.path().join("two_section_ref.wav");
    let mut pcm = Vec::with_capacity(rate as usize * 2);
    for i in 0..rate as usize {
        let s = (std::f64::consts::TAU * 1_000.0 * i as f64 / f64::from(rate)).sin() * 0.05;
        pcm.push((s * f64::from(i16::MAX)).round() as i16);
    }
    for i in 0..rate as usize {
        let s = (std::f64::consts::TAU * 1_000.0 * i as f64 / f64::from(rate)).sin() * 0.5;
        pcm.push((s * f64::from(i16::MAX)).round() as i16);
    }
    std::fs::write(&wav_path, wav_mono_samples(rate, &pcm)).unwrap();

    editor.update(&mut visual, |view, cx| {
        view.open_reference_player(cx);
        view.import_reference_track_path(wav_path.clone(), cx);
    });
    pump(&editor, &mut visual);

    for _ in 0..60 {
        visual.run_until_parked();
        let ready = editor.update(&mut visual, |view, cx| {
            let _ = view.tick_reference_player(cx);
            view.device_panel.reference_player.total_frames == u64::from(rate) * 2
                && view.device_panel.reference_player.integrated_lufs.is_some()
        });
        if ready {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    visual.run_until_parked();
    assert!(visual.debug_bounds("reference-lufs-match").is_some());
    assert!(visual.debug_bounds("reference-lufs-readout").is_some());

    // Clicking match before any project mix LUFS arrives arms pending match.
    editor.update(&mut visual, |view, cx| {
        view.reference_toggle_lufs_match(cx);
    });
    editor.read_with(&visual, |view, _| {
        assert!(view.device_panel.reference_player.volume_match_pending);
        assert!(!view.device_panel.reference_player.volume_match_active);
        assert_eq!(view.reference_track().unwrap().gain_millidb, 0);
    });

    // Helper to push a simulated live Main mix LUFS reading from ProjectWorker.
    let push_mix_lufs = |visual: &mut VisualTestContext, mix_lufs: f32| {
        let now = Instant::now();
        editor.update(visual, |view, cx| {
            let mut selection =
                ProjectSelection::new(&[], view.project_generation, 1, rate).unwrap();
            selection.token = 2;
            let insight = hex_audio::spectrum_worker::MainInsight {
                short_term_lufs: Some(mix_lufs),
                ..Default::default()
            };
            let frame = SpectrumFrame {
                sample_rate_hz: rate,
                bins_dbfs: [-20.0; SPECTRUM_BANDS],
                peak_dbfs: [-18.0; SPECTRUM_BANDS],
            };
            let published = PublishedProjectSpectrum {
                selection,
                applied_revision: 1,
                captured_at: now,
                processed_at: now,
                frames: (0..MAX_PROJECT_LAYERS).map(|_| frame.clone()).collect(),
                main_insight: Arc::new(insight),
                reference_frame: None,
                reference_insight: None,
                reference_lufs: None,
            };
            view.push_project_spectrum_for_test(published, now, cx);
            let _ = view.tick_reference_player(cx);
        });
    };

    // Once project mix LUFS arrives (-16.0 LUFS), pending match auto-applies cleanly.
    push_mix_lufs(&mut visual, -16.0);
    pump(&editor, &mut visual);
    let full_track_gain = editor.read_with(&visual, |view, _| {
        let rp = &view.device_panel.reference_player;
        assert!(!rp.volume_match_pending);
        assert!(rp.volume_match_active);
        let expected = hex_session::service::reference_audio::compute_lufs_match_gain_millidb(
            -16.0,
            rp.integrated_lufs.unwrap(),
        )
        .unwrap();
        let actual = view.reference_track().unwrap().gain_millidb;
        assert_eq!(actual, expected);
        actual
    });

    // Store two loop slots: slot 0 = quiet first second, slot 1 = loud second second.
    editor.update(&mut visual, |view, cx| {
        view.apply_reference_loop(true, 0, u64::from(rate), cx);
        view.reference_store_slot(0, cx);
    });
    pump(&editor, &mut visual);
    let quiet_gain = editor.read_with(&visual, |view, _| {
        assert!(view.device_panel.reference_player.volume_match_active);
        view.reference_track().unwrap().gain_millidb
    });
    assert!(
        quiet_gain > full_track_gain + 5_000,
        "matching quiet section should boost gain (quiet={quiet_gain}, full={full_track_gain})"
    );

    editor.update(&mut visual, |view, cx| {
        view.apply_reference_loop(true, u64::from(rate), u64::from(rate) * 2, cx);
        view.reference_store_slot(1, cx);
    });
    pump(&editor, &mut visual);
    let loud_gain = editor.read_with(&visual, |view, _| {
        assert!(view.device_panel.reference_player.volume_match_active);
        view.reference_track().unwrap().gain_millidb
    });
    assert!(
        quiet_gain - loud_gain > 15_000,
        "switching to +20 dB louder loop section while matched must reduce trim (quiet={quiet_gain}, loud={loud_gain})"
    );

    // Recalling slot 0 while matched automatically re-matches back to quiet section's gain.
    editor.update(&mut visual, |view, cx| {
        view.reference_recall_slot(0, cx);
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.reference_track().unwrap().gain_millidb, quiet_gain);
        assert!(view.device_panel.reference_player.volume_match_active);
    });

    // Manual gain trim disarms volume match cleanly.
    editor.update(&mut visual, |view, cx| {
        view.reference_adjust_gain_millidb(-GAIN_STEP_MILLIDB, cx);
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(!view.device_panel.reference_player.volume_match_active);
        assert!(!view.device_panel.reference_player.volume_match_pending);
        assert_eq!(
            view.reference_track().unwrap().gain_millidb,
            (quiet_gain - GAIN_STEP_MILLIDB)
                .clamp(REFERENCE_GAIN_MIN_MILLIDB, REFERENCE_GAIN_MAX_MILLIDB)
        );
    });
}

#[gpui::test]
fn shift_r_reference_audition_is_global_across_focus_surfaces_and_yields_to_text_input(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let rate = 48_000_u32;
    let (project, track, _, _) = crate::editor::clip_drag_ui_test::audio_project();
    let (window, editor) = editor_window(cx, project, Default::default());
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();

    let dir = TestDir::new("hex-ref-global-hotkey");
    let wav_path = dir.path().join("ref_tone.wav");
    std::fs::write(&wav_path, wav_mono(rate, 24_000)).unwrap();
    editor.update(&mut visual, |view, cx| {
        view.import_reference_track_path(wav_path.clone(), cx);
    });
    pump(&editor, &mut visual);
    visual.run_until_parked();

    let assert_toggle = |visual: &mut VisualTestContext, label: &str| {
        let before = editor.read_with(&*visual, |v, _| {
            v.device_panel.reference_player.monitor_reference
        });
        visual.simulate_keystrokes("shift-r");
        visual.run_until_parked();
        let after = editor.read_with(&*visual, |v, _| {
            v.device_panel.reference_player.monitor_reference
        });
        assert_ne!(before, after, "shift-r must toggle ref/mix from {label}");
    };

    // 1. Arrangement focus
    visual.update(|window, cx| editor.read_with(cx, |v, _| v.focus.focus(window)));
    visual.run_until_parked();
    assert_toggle(&mut visual, "arrangement");

    // 2. Track header focus (keeps track header focused)
    visual.update(|window, cx| {
        editor.update(cx, |v, cx| v.track_header_focus(track, cx).focus(window))
    });
    visual.run_until_parked();
    assert_toggle(&mut visual, "track header");

    // 3. Automation view enabled
    editor.update(&mut visual, |v, cx| {
        v.tracks.automation_view.enabled = true;
        cx.notify();
    });
    visual.run_until_parked();
    assert_toggle(&mut visual, "automation view");

    // 4. Session mode
    editor.update(&mut visual, |v, cx| {
        v.tracks.automation_view.enabled = false;
        v.set_mode(super::super::EditorMode::Session);
        cx.notify();
    });
    visual.run_until_parked();
    assert_toggle(&mut visual, "session view");

    // 5. Blurred / unmounted focus (recovered via intercept_keystrokes)
    visual.update(|window, _| window.blur());
    visual.run_until_parked();
    assert_toggle(&mut visual, "blurred/unmounted focus");

    // 6. Key repeat (`is_held == true`) must NOT flicker monitoring state
    visual.update(|window, cx| editor.read_with(cx, |v, _| v.focus.focus(window)));
    visual.run_until_parked();
    let before_repeat = editor.read_with(&visual, |v, _| {
        v.device_panel.reference_player.monitor_reference
    });
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("shift-r").unwrap(),
        is_held: true,
    });
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert_eq!(
            v.device_panel.reference_player.monitor_reference, before_repeat,
            "held shift-r repeat must not flicker ref/mix"
        );
    });

    // 7. Browser search free-text input yields so typing Shift+R inserts 'R'
    editor.update(&mut visual, |v, cx| {
        v.browser.open = true;
        cx.notify();
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        editor.read_with(cx, |v, _| {
            v.browser.search.read(cx).focus_handle().focus(window)
        })
    });
    visual.run_until_parked();
    let before_text = editor.read_with(&visual, |v, _| {
        v.device_panel.reference_player.monitor_reference
    });
    visual.simulate_keystrokes("shift-r");
    visual.run_until_parked();
    editor.read_with(&visual, |v, cx| {
        assert_eq!(
            v.device_panel.reference_player.monitor_reference, before_text,
            "typing shift-r in browser search must not toggle ref/mix"
        );
        assert_eq!(v.browser.search.read(cx).text(), "r");
    });
}

#[gpui::test]
fn reference_audition_switches_waveform_stereo_insight_and_spectrum_to_ref_data(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let rate = 48_000_u32;
    let (window, editor) = editor_window(cx, Project::new(rate).unwrap(), Default::default());
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();

    // Even when enabled on Main, the selection must never tint a reference.
    let highlight = visual.debug_bounds("waveform-highlight-selected").unwrap();
    visual.simulate_click(highlight.center(), gpui::Modifiers::default());
    visual.run_until_parked();

    let dir = TestDir::new("hex-ref-insight-switch");
    let wav_path = dir.path().join("ref_insight.wav");
    std::fs::write(&wav_path, wav_mono(rate, 24_000)).unwrap();
    editor.update(&mut visual, |view, cx| {
        view.import_reference_track_path(wav_path.clone(), cx);
    });
    pump(&editor, &mut visual);
    visual.run_until_parked();

    let now = Instant::now();
    let make_published = |view: &EditorView, with_reference: bool| {
        let ids = view.project_spectrum_ids();
        let mut selection = ProjectSelection::new(&ids, view.project_generation, 1, rate).unwrap();
        selection.token = 3;
        let master = SpectrumFrame {
            sample_rate_hz: rate,
            bins_dbfs: [-24.0; SPECTRUM_BANDS],
            peak_dbfs: [-22.0; SPECTRUM_BANDS],
        };
        let reference = SpectrumFrame {
            sample_rate_hz: rate,
            bins_dbfs: [-6.0; SPECTRUM_BANDS],
            peak_dbfs: [-4.0; SPECTRUM_BANDS],
        };
        let mut main_insight = hex_audio::spectrum_worker::MainInsight::default();
        main_insight.waveform[0] = hex_audio::spectrum_worker::MainWaveformColumn {
            peak_l: 0.30,
            peak_r: 0.25,
            rms: 0.18,
            low: 0.12,
            mid: 0.08,
            high: 0.04,
            selected_peak_l: 0.22,
            selected_peak_r: 0.19,
            selected_rms: 0.14,
        };
        main_insight.rms_dbfs = [-16.0; SPECTRUM_BANDS];
        main_insight.waveform_len = 1;
        main_insight.column_cursor = 12;
        main_insight.scope_points[0] = [0.2, 0.2];
        main_insight.scope_len = 1;
        main_insight.correlation = 0.85;
        main_insight.balance = -0.15;
        main_insight.peak_l = 0.30;
        main_insight.peak_r = 0.25;
        main_insight.rms_l = 0.18;
        main_insight.rms_r = 0.16;
        main_insight.short_term_lufs = Some(-18.0);

        let reference_insight = with_reference.then(|| {
            let mut ref_insight = hex_audio::spectrum_worker::MainInsight::default();
            ref_insight.waveform[0] = hex_audio::spectrum_worker::MainWaveformColumn {
                peak_l: 0.88,
                peak_r: 0.72,
                rms: 0.55,
                low: 0.40,
                mid: 0.30,
                high: 0.20,
                selected_peak_l: 0.50,
                selected_peak_r: 0.50,
                selected_rms: 0.50,
            };
            ref_insight.waveform_len = 1;
            ref_insight.column_cursor = 48;
            ref_insight.scope_points[0] = [0.8, -0.4];
            ref_insight.scope_points[1] = [-0.7, 0.6];
            ref_insight.scope_len = 2;
            ref_insight.correlation = -0.35;
            ref_insight.balance = 0.42;
            ref_insight.rms_dbfs = [-32.0; SPECTRUM_BANDS];
            ref_insight.peak_l = 0.88;
            ref_insight.peak_r = 0.72;
            ref_insight.rms_l = 0.55;
            ref_insight.rms_r = 0.48;
            ref_insight.short_term_lufs = Some(-9.5);
            Arc::new(ref_insight)
        });

        PublishedProjectSpectrum {
            selection,
            applied_revision: 1,
            captured_at: now,
            processed_at: now,
            frames: (0..MAX_PROJECT_LAYERS).map(|_| master.clone()).collect(),
            main_insight: Arc::new(main_insight),
            reference_frame: with_reference.then(|| Arc::new(reference)),
            reference_insight,
            reference_lufs: with_reference.then_some(-9.5),
        }
    };

    // 1. In `mix` mode, waveform, stereo insight, and spectrum show project Main data.
    editor.update(&mut visual, |view, cx| {
        let published = make_published(view, true);
        view.push_project_spectrum_for_test(published, now, cx);
        let active_theme = theme::ActiveTheme::get(cx);
        let master_color = theme::device_analyzer_style(active_theme).output;
        let (wf, st) = view.project_insight_data(now);
        assert_eq!(wf.label.as_ref().map(AsRef::as_ref), Some("main"));
        assert_eq!(wf.column_cursor, 12);
        assert_eq!(wf.columns.len(), 1);
        assert!((wf.columns[0].peak_l - 0.30).abs() < 1e-6);
        assert!((wf.columns[0].selected_peak_l - 0.22).abs() < 1e-6);
        assert_eq!(st.scope_points.len(), 1);
        assert!((st.correlation - 0.85).abs() < 1e-6);
        assert!((st.balance - (-0.15)).abs() < 1e-6);
        assert!((st.peak_l - 0.30).abs() < 1e-6);

        let (layers, legend) = view.project_spectrum_layers_and_legend(now, active_theme);
        assert_eq!(layers.len(), 1);
        assert_eq!(layers[0].color, master_color);
        assert!(layers[0].trace.is_some());
        assert!(legend.is_empty());
    });

    // 2. Toggle to `ref`: waveform, stereo insight, and spectrum switch to live reference data.
    visual.simulate_keystrokes("shift-r");
    visual.run_until_parked();
    editor.update(&mut visual, |view, cx| {
        assert!(view.device_panel.reference_player.monitor_reference);
        let active_theme = theme::ActiveTheme::get(cx);
        let reference_color =
            theme::element_colors(active_theme, hex_project::ElementColor::Amber).accent;
        let (wf, st) = view.project_insight_data(now);
        assert_eq!(wf.label.as_ref().map(AsRef::as_ref), Some("reference"));
        assert_eq!(wf.column_cursor, 48);
        assert_eq!(wf.columns.len(), 1);
        assert!((wf.columns[0].peak_l - 0.88).abs() < 1e-6);
        assert!((wf.columns[0].peak_r - 0.72).abs() < 1e-6);
        assert_eq!(
            wf.columns[0].selected_peak_l, 0.0,
            "reference waveform must not overlay selected mix track"
        );
        assert_eq!(wf.columns[0].selected_peak_r, 0.0);
        assert_eq!(wf.columns[0].selected_rms, 0.0);
        assert_eq!(st.scope_points.len(), 2);
        assert!((st.correlation - (-0.35)).abs() < 1e-6);
        assert!((st.balance - 0.42).abs() < 1e-6);
        assert!((st.peak_l - 0.88).abs() < 1e-6);
        assert!((st.peak_r - 0.72).abs() < 1e-6);
        assert!((st.rms_l - 0.55).abs() < 1e-6);
        assert!((st.rms_r - 0.48).abs() < 1e-6);

        let (layers, legend) = view.project_spectrum_layers_and_legend(now, active_theme);
        assert_eq!(layers.len(), 1);
        assert_eq!(layers[0].color, reference_color);
        assert!(layers[0].trace.is_some());
        let labels: Vec<&str> = legend.iter().map(|item| item.label.as_ref()).collect();
        assert_eq!(labels, vec!["reference"]);

        // LUFS telemetry still reads uncontaminated project mix vs reference loudness.
        let _ = view.tick_reference_player(cx);
        assert_eq!(view.device_panel.reference_player.mix_lufs, Some(-18.0));
        assert_eq!(
            view.device_panel.reference_player.reference_lufs,
            Some(-9.5)
        );
    });

    // 3. Enabling `cmp` while monitoring `ref` overlays Master + Reference in spectrum,
    // while waveform and stereo insight continue displaying the monitored reference track.
    editor.update(&mut visual, |view, cx| {
        view.toggle_reference_spectrum_compare(cx);
        let active_theme = theme::ActiveTheme::get(cx);
        let (layers, legend) = view.project_spectrum_layers_and_legend(now, active_theme);
        assert_eq!(layers.len(), 2);
        // Loud reference transient over a quieter average, opposite to Main.
        let reference = &layers[0];
        let main = &layers[1];
        assert!(reference.points[96][1] > main.points[96][1]);
        assert!(reference.trace.as_ref().unwrap()[96][1] < main.trace.as_ref().unwrap()[96][1]);
        assert!(layers.iter().all(|layer| layer.peak.is_none()));
        let labels: Vec<&str> = legend.iter().map(|item| item.label.as_ref()).collect();
        assert_eq!(labels, vec!["master", "reference"]);
        let (wf, st) = view.project_insight_data(now);
        assert_eq!(wf.label.as_ref().map(AsRef::as_ref), Some("reference"));
        assert!((st.peak_l - 0.88).abs() < 1e-6);
        view.toggle_reference_spectrum_compare(cx);
    });

    // 4. When reference track is paused (`reference_insight`/`reference_frame` = None) while
    // monitoring `ref`, insight views show silent `"reference"` without leaking Main mix.
    editor.update(&mut visual, |view, cx| {
        let paused = make_published(view, false);
        view.push_project_spectrum_for_test(paused, now, cx);
        let active_theme = theme::ActiveTheme::get(cx);
        let (wf, st) = view.project_insight_data(now);
        assert_eq!(wf.label.as_ref().map(AsRef::as_ref), Some("reference"));
        assert!(wf.columns.is_empty());
        assert!(st.scope_points.is_empty());
        assert_eq!(st.peak_l, 0.0);
        assert_eq!(st.correlation, 0.0);

        let (layers, legend) = view.project_spectrum_layers_and_legend(now, active_theme);
        assert!(layers.is_empty());
        let labels: Vec<&str> = legend.iter().map(|item| item.label.as_ref()).collect();
        assert_eq!(labels, vec!["reference"]);
    });

    // 5. Toggle back to `mix`: waveform, stereo insight, and spectrum immediately return to Main.
    visual.simulate_keystrokes("shift-r");
    visual.run_until_parked();
    editor.update(&mut visual, |view, cx| {
        assert!(!view.device_panel.reference_player.monitor_reference);
        let active_theme = theme::ActiveTheme::get(cx);
        let master_color = theme::device_analyzer_style(active_theme).output;
        let (wf, st) = view.project_insight_data(now);
        assert_eq!(wf.label.as_ref().map(AsRef::as_ref), Some("main"));
        assert_eq!(wf.columns.len(), 1);
        assert!((wf.columns[0].peak_l - 0.30).abs() < 1e-6);
        assert!((st.correlation - 0.85).abs() < 1e-6);
        let (layers, _) = view.project_spectrum_layers_and_legend(now, active_theme);
        assert_eq!(layers.len(), 1);
        assert_eq!(layers[0].color, master_color);
    });
}

fn loaded_reference(
    cx: &mut TestAppContext,
    fixture: &mut crate::editor::worker_ui_fixture::WorkerUiFixture,
    path: PathBuf,
) -> VisualTestContext {
    let mut visual = VisualTestContext::from_window(fixture.handle, cx);
    visual.simulate_resize(gpui::size(px(1440.0), px(900.0)));
    let editor = &fixture.editor;
    editor.update(&mut visual, |view, cx| {
        view.open_reference_player(cx);
        assert!(view.import_reference_track_path(path, cx));
    });
    let deadline = crate::test_wait::hang_deadline();
    loop {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        visual.run_until_parked();
        if editor.update(&mut visual, |view, cx| {
            view.tick(cx);
            view.device_panel
                .reference_player
                .snapshot
                .is_some_and(|s| s.loaded)
        }) {
            break;
        }
        assert!(Instant::now() < deadline, "reference did not load");
        std::thread::yield_now();
    }
    visual.run_until_parked();
    visual
}

#[gpui::test]
fn explicit_play_and_space_return_to_mix_without_interrupting_a_running_transport(
    cx: &mut TestAppContext,
) {
    let dir = TestDir::new("reference-main-play");
    let path = dir.path().join("cue.wav");
    std::fs::write(&path, wav_mono(48_000, 48000)).unwrap();
    // Bind the worker's resident transport so the callback can actually start the mix.
    let mut fixture = crate::editor::worker_ui_fixture::open_feedback(cx, true, false);
    let mut visual = loaded_reference(cx, &mut fixture, path);
    let editor = &fixture.editor;
    let click = |visual: &mut VisualTestContext, id: &'static str| {
        let at = visual.debug_bounds(id).unwrap().center();
        visual.simulate_click(at, Modifiers::default());
        visual.run_until_parked();
    };
    click(&mut visual, "reference-play-toggle");
    click(&mut visual, "transport-play-icon");
    editor.read_with(&visual, |view, _| {
        assert!(!view.device_panel.reference_player.monitor_reference)
    });
    let deadline = Instant::now() + std::time::Duration::from_secs(2);
    loop {
        fixture.backend.render(&mut [[0.; 2]; 64]).unwrap();
        visual.run_until_parked();
        if editor.update(&mut visual, |view, cx| {
            view.tick(cx);
            view.audio_status().unwrap().playing.load(Ordering::Acquire)
        }) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "mix playback never started: {:?}",
            editor.read_with(&visual, |v, _| (
                v.status.clone(),
                v.error.clone(),
                v.normal_start_source().is_some(),
                v.settings.playback.loading,
                v.test_probes.last_transport_command
            ))
        );
        std::thread::yield_now();
    }
    click(&mut visual, "reference-compare-toggle");
    click(&mut visual, "reference-waveform");
    editor.read_with(&visual, |view, _| {
        assert!(view.device_panel.reference_player.monitor_reference)
    });
    visual.simulate_keystrokes("space");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        let rp = &view.device_panel.reference_player;
        assert!(!rp.monitor_reference);
        assert!(rp.compare_spectrum && rp.is_playing());
        assert!(view.desired_playing(true));
    });
    click(&mut visual, "reference-waveform");
    editor.update(&mut visual, |view, cx| {
        let (tx, rx) = std::sync::mpsc::channel();
        view.audio_pub.audio_events = rx;
        tx.send(crate::EditorAudioEvent::PluginEditorShortcut {
            project_generation: view.project_generation,
            shortcut: crate::EditorShortcut::TransportToggle,
        })
        .unwrap();
        assert!(view.poll_editor_audio_events(cx));
        assert!(!view.device_panel.reference_player.monitor_reference);
        assert!(view.desired_playing(true));
    });
    visual.simulate_keystrokes("space");
    editor.read_with(&visual, |view, _| assert!(!view.desired_playing(true)));
    fixture.finish(cx);
}

#[gpui::test]
fn clicking_the_reference_waveform_or_play_switches_the_audible_source(cx: &mut TestAppContext) {
    let dir = TestDir::new("reference-click");
    let path = dir.path().join("cue.wav");
    let mut samples = [0; 4800];
    samples[2400..].fill(16_384);
    std::fs::write(&path, wav_mono_samples(48_000, &samples)).unwrap();
    let mut fixture = crate::editor::worker_ui_fixture::open(cx, vec![]);
    let mut visual = loaded_reference(cx, &mut fixture, path);
    let editor = &fixture.editor;
    let waveform_has_ink = |visual: &mut VisualTestContext, audible: bool| {
        let color = if audible {
            theme::element_colors(&*visual, ElementColor::Amber).accent
        } else {
            theme::color_in(&*visual, theme::PaletteRole::Muted)
        };
        let ink: gpui::Background = Hsla::from(rgb(color)).opacity(0.8).into();
        visual
            .rendered_filled_quads("reference-waveform")
            .iter()
            .filter(|(_, color)| *color == ink)
            .count()
            > 10
    };
    let status = |visual: &VisualTestContext| {
        editor.read_with(visual, |view, _| {
            let snapshot = view
                .audio
                .as_ref()
                .unwrap()
                .control
                .reference_snapshot()
                .unwrap();
            assert_eq!(
                view.device_panel.reference_player.monitor_reference,
                snapshot.monitor_reference
            );
            (
                snapshot.playing,
                snapshot.monitor_reference,
                snapshot.position,
            )
        })
    };
    let click = |visual: &mut VisualTestContext, id: &'static str| {
        let target = visual.debug_bounds(id).unwrap().center();
        visual.simulate_click(target, Modifiers::default());
        visual.run_until_parked();
    };
    assert_eq!(status(&visual), (false, false, 0));
    assert!(
        waveform_has_ink(&mut visual, false),
        "inactive waveform should be grey"
    );
    // The test executor cannot run a background job until this update returns.
    // Even with the Arrangement idle, one job should hold the decoded reference
    // ahead of the callback. Repeated ticks must not queue additional PCM owners.
    let (pcm, owners) = editor.update(&mut visual, |view, cx| {
        let pcm = view.device_panel.reference_player.audio.clone().unwrap();
        let owners = Arc::strong_count(&pcm);
        let control = &mut view.audio.as_mut().unwrap().control;
        control.reference_set_playing(true).unwrap();
        view.tick_reference_player(cx);
        view.tick_reference_player(cx);
        assert_eq!(
            Arc::strong_count(&pcm),
            owners + 1,
            "one background read-ahead"
        );
        let control = &mut view.audio.as_mut().unwrap().control;
        control.reference_set_playing(false).unwrap();
        view.tick_reference_player(cx);
        (pcm, owners)
    });
    visual.run_until_parked();
    assert_eq!(Arc::strong_count(&pcm), owners);
    click(&mut visual, "reference-waveform");
    assert_eq!(status(&visual), (true, true, 2400));
    assert!(waveform_has_ink(&mut visual, true));
    // Let the A/B crossfade reach the non-silent half of the source.
    let mut output = [[0.0; 2]; 128];
    for _ in 0..3 {
        fixture.backend.render(&mut output).unwrap();
    }
    assert!(output.iter().all(|frame| frame[0] > 0.1 && frame[1] > 0.1));
    click(&mut visual, "reference-waveform");
    assert_eq!(status(&visual), (true, true, 2400));
    click(&mut visual, "reference-ab-toggle");
    assert_eq!(status(&visual), (false, false, 2400));
    click(&mut visual, "reference-play-toggle");
    assert_eq!(status(&visual), (true, true, 2400));
    click(&mut visual, "reference-play-toggle");
    assert_eq!(status(&visual), (false, true, 2400));
    assert!(waveform_has_ink(&mut visual, false));
    click(&mut visual, "reference-ab-toggle");
    click(&mut visual, "reference-compare-toggle");
    assert_eq!(status(&visual), (true, false, 2400));
    assert!(waveform_has_ink(&mut visual, false));
    let wave = visual.debug_bounds("reference-waveform").unwrap();
    let at = |fraction: f32| gpui::point(wave.left() + wave.size.width * fraction, wave.center().y);
    visual.simulate_mouse_down(at(0.25), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(at(0.75), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(at(0.75), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(status(&visual), (true, false, 1200));
    click(&mut visual, "reference-waveform");
    assert_eq!(status(&visual), (true, true, 2400));
    // The lower grip moves the entire loop without modifiers or a seek.
    click(&mut visual, "reference-play-toggle");
    let bottom = |x: f32| gpui::point(at(x).x, wave.bottom() - px(2.));
    visual.simulate_mouse_down(bottom(0.5), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(bottom(0.75), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(bottom(0.75), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        let rp = &view.device_panel.reference_player;
        assert_eq!((rp.loop_start, rp.loop_end), (2400, 4800));
        assert!(rp.gestures.drag.is_none());
    });
    assert!(!status(&visual).0);
    fixture.finish(cx);
}

#[gpui::test]
fn reference_gain_and_slots_wait_for_callback_publication(cx: &mut TestAppContext) {
    use crate::editor_backend::EditorAudio;
    use hex_engine::playback::Playback;
    let _serial = hex_audio::worker_fixture::serial_output();
    let (mut output, mut backend) =
        hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
    let (window, editor) = editor_window(cx, Project::new(48_000).unwrap(), Default::default());
    let mut visual = VisualTestContext::from_window(window, cx);
    let dir = TestDir::new("reference-delay");
    let path = dir.path().join("delay.wav");
    std::fs::write(&path, wav_mono(48_000, 4800)).unwrap();
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, cx| {
        view.import_reference_track_path(path, cx);
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, cx| {
        view.audio = Some(EditorAudio {
            control: output.take_client().unwrap(),
            sample_rate: 48_000,
            label: "reference publication".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        output
            .publication
            .control()
            .unwrap()
            .publish(Playback::new(
                hex_engine::Project::new(48_000, Vec::new()).unwrap(),
            ))
            .unwrap();
        assert!(view.audio_publication_pending());
        view.reference_set_gain_millidb(-3000, cx);
        view.reference_store_slot(0, cx);
        assert_eq!(view.worker_requests_pending, 0);
        assert_eq!(view.pending_requests.len(), 2);
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.poll_tick(window, cx);
            assert_eq!(view.pending_requests.len(), 2);
        })
    });
    backend.render(&mut [[0.0; 2]; 64]).unwrap();
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let track = view
            .state
            .as_ref()
            .unwrap()
            .project
            .reference_track()
            .unwrap();
        assert_eq!(track.gain_millidb, -3000);
        assert_eq!(track.active_slot, Some(0));
        view.audio = None;
    });
}

#[gpui::test]
fn replacing_reference_retires_the_previous_loop_drag_and_monitor(cx: &mut TestAppContext) {
    let dir = TestDir::new("reference-replace");
    let (window, editor) = editor_window(cx, Project::new(48_000).unwrap(), Default::default());
    let mut visual = VisualTestContext::from_window(window, cx);
    for frames in [48_000, 4_800] {
        let path = dir.path().join(format!("{frames}.wav"));
        std::fs::write(&path, wav_mono(48_000, frames)).unwrap();
        editor.update(&mut visual, |view, cx| {
            assert!(view.import_reference_track_path(path, cx));
        });
        pump(&editor, &mut visual);
        visual.run_until_parked();
        editor.update(&mut visual, |view, cx| {
            assert_eq!(
                view.device_panel.reference_player.total_frames,
                frames as u64
            );
            if frames == 48_000 {
                view.toggle_reference_audition(cx);
                view.apply_reference_loop(true, 12_000, 36_000, cx);
                let rp = &mut view.device_panel.reference_player;
                assert!(rp.monitor_reference);
                rp.gestures.drag = Some(crate::editor::waveform_player::Drag::Slide {
                    anchor: 24_000,
                    range: crate::editor::waveform_player::Range {
                        start: 12_000,
                        end: 36_000,
                    },
                });
            } else {
                let rp = &view.device_panel.reference_player;
                assert!(rp.gestures.drag.is_none());
                assert!(!rp.monitor_reference);
                assert!(!rp.loop_enabled);
                view.toggle_reference_audition(cx);
                assert!(view.device_panel.reference_player.monitor_reference);
            }
        });
    }
}

#[gpui::test]
fn failed_reference_load_does_not_restart_on_every_tick(cx: &mut TestAppContext) {
    let dir = TestDir::new("reference-retry");
    let path = dir.path().join("reference.wav");
    let moved = dir.path().join("moved.wav");
    std::fs::write(&path, wav_mono(48_000, 4_800)).unwrap();
    let (window, editor) = editor_window(cx, Project::new(48_000).unwrap(), Default::default());
    let mut visual = VisualTestContext::from_window(window, cx);
    editor.update(&mut visual, |view, cx| {
        assert!(view.import_reference_track_path(path.clone(), cx));
    });
    pump(&editor, &mut visual);
    std::fs::rename(&path, &moved).unwrap();
    editor.update(&mut visual, |view, cx| {
        assert_eq!(view.device_panel.reference_player.total_frames, 4_800);
        view.retire_reference_media(cx);
        assert!(view.tick_reference_player(cx));
    });
    visual.run_until_parked();
    editor.update(&mut visual, |view, cx| {
        let error = view.device_panel.reference_player.error.clone().unwrap();
        for _ in 0..3 {
            view.tick_reference_player(cx);
            let rp = &view.device_panel.reference_player;
            assert!(rp.loading_key.is_none());
            assert_eq!(rp.error.as_ref(), Some(&error));
        }
        std::fs::rename(&moved, &path).unwrap();
        let (_, failed_at) = view
            .device_panel
            .reference_player
            .failed_load
            .as_mut()
            .unwrap();
        *failed_at -= LOAD_RETRY_DELAY;
        assert!(view.tick_reference_player(cx));
    });
    visual.run_until_parked();
    editor.update(&mut visual, |view, cx| {
        let rp = &view.device_panel.reference_player;
        assert_eq!(rp.total_frames, 4_800);
        assert!(rp.error.is_none());

        std::fs::rename(&path, &moved).unwrap();
        view.retire_reference_media(cx);
        view.tick_reference_player(cx);
    });
    visual.run_until_parked();
    editor.update(&mut visual, |view, cx| {
        assert!(view.device_panel.reference_player.error.is_some());
        view.reference_clear_track(cx);
        assert!(view.device_panel.reference_player.error.is_none());
    });
}
