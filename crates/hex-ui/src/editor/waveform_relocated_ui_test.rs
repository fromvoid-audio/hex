use crate::editor::{
    clip_drag_ui_test::editor_window, device_panel::tests::receive_service_event,
    external_audio_drop_ui_test::BatchFiles, viewport::Viewport,
};
use gpui::{TestAppContext, VisualTestContext};
use hex_project::{
    AudioClipTiming, AudioDomainClock, AudioEventFade, AudioEvents, AudioProcessingProjection,
    AudioViewMode, AudioViewPlacement, BeatTime, BeatsPreserve, BeatsTail, ClipCommand, ClipFade,
    ClipGain, Tempo, TrackCommand,
};
use hex_project::{Created, Editor, Project, WarpMode, default_audio_warp};
use hex_session::service::{Request, Service};
use std::sync::Arc;

// Fractional beat boundaries put the final frame on different sides of a
// repeat seam. The section copies keep their original processing clock.
fn repeated_events(wav: std::path::PathBuf) -> Project {
    let mut model = Editor::new(Project::new(44_100).unwrap(), 8).unwrap();
    model
        .execute(
            TrackCommand::SetTempoPoint {
                beat: BeatTime::ZERO,
                tempo: Tempo::new(143_000_000).unwrap(),
            }
            .into(),
        )
        .unwrap();
    let Created::Imported { clip, .. } = model
        .execute(
            ClipCommand::ImportAudioTrack {
                name: "pulses".into(),
                path: wav,
                sample_rate: 44_100,
                frames: 19_440,
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("import")
    };
    let mut warp = default_audio_warp(
        model.project().clip(clip).unwrap(),
        model.project().tempo_map(),
        WarpMode::Beats {
            preserve: BeatsPreserve::Transients,
            tail: BeatsTail::Forward,
            decay: 100,
        },
    )
    .unwrap();
    let length = 4_294_852_049;
    warp.markers[1].beat = BeatTime::from_raw(length);
    model
        .execute(
            ClipCommand::SetAudioClipWarp {
                clip,
                settings: Some(warp),
            }
            .into(),
        )
        .unwrap();
    let mut snapshot = model.project().snapshot();
    let rows = snapshot.tracks[0].audio_clips_mut().unwrap();
    let mut base = rows.pop().unwrap();
    let edit = base.edit.as_mut().unwrap();
    let split = 2_147_542_083;
    let mut events = AudioEvents::identity(length);
    let mut second = events.events[0];
    second.id = 2;
    second.start = split;
    second.source_start = split;
    second.fade = Some(
        AudioEventFade::new(
            split,
            ClipFade::new(length - split, 0, 128_592_554, 358_852_146).unwrap(),
        )
        .unwrap(),
    );
    events.events[0].end = split;
    events.events[0].gain = ClipGain::new(-15_314).unwrap();
    events.events[0].fade = Some(
        AudioEventFade::new(
            0,
            ClipFade::new(split, 0, 1_238_109_541, 378_582_051).unwrap(),
        )
        .unwrap(),
    );
    events.events.push(second);
    events.next_id = 3;
    Arc::make_mut(&mut edit.domain).events = Some(Arc::new(events));
    for (beat, frames, outer, phase, origin) in [
        (16, 592_112, 137_438_979_443, 1_856_938, 68_717_632_784),
        (48, 592_112, 137_438_979_443, 1_856_938, 68_717_632_784),
        (112, 592_111, 137_438_747_326, 1_856_938, 68_717_632_784),
        (144, 1_480_280, 343_597_448_607, 5_570_813, 206_152_898_352),
    ] {
        let start = BeatTime::from_quarters(beat).unwrap();
        let mut row = base.clone();
        row.id = snapshot.next_id;
        snapshot.next_id += 1;
        row.start = model.project().tempo_map().beat_to_frame(start).unwrap();
        row.duration = frames;
        row.fade = ClipFade::neutral(frames).unwrap();
        let edit = row.edit.as_mut().unwrap();
        edit.timing = AudioClipTiming::Musical(start);
        edit.processing_projection = Some(Arc::new(AudioProcessingProjection {
            tempo: model.project().shared_tempo_map(),
            origin_beat_raw: origin,
        }));
        edit.placement = Some(AudioViewPlacement {
            mode: AudioViewMode::Repeat,
            outer_length: AudioDomainClock::Beats(BeatTime::from_raw(outer)),
            cycle_phase: phase,
        });
        rows.push(row);
    }
    Project::from_snapshot(snapshot).unwrap()
}

#[gpui::test]
fn repeated_event_peaks_survive_section_copies_at_different_zooms(cx: &mut TestAppContext) {
    let files = BatchFiles::new();
    let wav = files.wav("pulses.wav", 44_100, 19_440);
    let mut data = std::fs::read(&wav).unwrap();
    for (frame, sample) in data[44..].chunks_exact_mut(2).enumerate() {
        let value: i16 = match frame % 9_720 {
            4000..=7000 if frame % 2 == 0 => 26_000,
            4000..=7000 => -26_000,
            _ => 0,
        };
        sample.copy_from_slice(&value.to_le_bytes());
    }
    std::fs::write(&wav, data).unwrap();
    let path = wav.with_extension("hex");
    std::fs::write(&path, hex_storage::encode(&repeated_events(wav)).unwrap()).unwrap();
    let service = Service::new(44_100, 32, 8_000_000).unwrap();
    receive_service_event(&service);
    service.submit(Request::Open(path)).unwrap();
    let event = receive_service_event(&service);
    assert!(event.error.is_none(), "{:?}", event.error);
    let state = event.state;
    let track = &state.project.tracks()[0];
    assert_eq!(track.clips().len(), 4);
    let (window, editor) = editor_window(cx, (*state.project).clone(), Arc::default());
    let mut visual = VisualTestContext::from_window(window, cx);
    for length in [550_000, 17_000] {
        let mut reference = None;
        for (i, clip) in track.clips().iter().enumerate() {
            editor.update(&mut visual, |view, cx| {
                view.state = Some(Arc::clone(&state));
                view.viewport = Some(Viewport {
                    start: clip.start() + 1000,
                    length,
                });
                if i == 1 {
                    view.select_arrangement_clip(track.id(), clip.id());
                }
                view.timeline_caches
                    .waveform_geometry_cache
                    .borrow_mut()
                    .clear_paint_samples();
                cx.notify();
            });
            visual.run_until_parked();
            let lane = visual
                .debug_bounds(Box::leak(
                    format!("clip-visual-{}", clip.id().value()).into_boxed_str(),
                ))
                .expect("visible arrangement clip");
            editor.read_with(&visual, |view, _| {
                let cache = view.timeline_caches.waveform_geometry_cache.borrow();
                let paint = cache
                    .painted_waveforms()
                    .iter()
                    .find(|p| {
                        p.bounds.top() >= lane.top()
                            && p.bounds.top() < lane.bottom()
                            && p.audible.is_some()
                    })
                    .unwrap_or_else(|| panic!("no visible peaks on copy {i} at span {length}"));
                if i == 0 {
                    reference = Some(paint.ordinates[0].1 - paint.ordinates[0].0);
                }
                if i == 1 {
                    assert_eq!(Some(paint.ordinates[0].1 - paint.ordinates[0].0), reference);
                }
            });
        }
    }
    visual.update(|window, _| window.remove_window());
    visual.run_until_parked();
}
