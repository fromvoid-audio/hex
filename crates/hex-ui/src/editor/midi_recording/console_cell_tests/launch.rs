//! Recording through the visible Console controls with a delayed editor poll.
use super::*;
use crate::editor::worker_ui_fixture::{WorkerUiFixture, open_with_section_support};
use hex_project::{SceneId, TrackId};

mod count;

struct Console {
    fixture: WorkerUiFixture,
    visual: VisualTestContext,
    track: TrackId,
    scenes: [SceneId; 2],
}

impl Console {
    fn new(cx: &mut TestAppContext) -> Self {
        let instrument = hex_project::TrackCommand::InsertTrackWithDevice {
            name: "keys".into(),
            before_track: None,
            slot: hex_project::TrackDeviceSlot::Instrument,
            state: hex_project::test_instrument_state().unwrap(),
        };
        let fixture = open_with_section_support(cx, vec![Command::from(instrument)], false, true);
        let mut visual = VisualTestContext::from_window(fixture.handle, cx);
        let (track, scenes) = fixture.editor.update(&mut visual, |v, cx| {
            v.mode = EditorMode::Session;
            let project = &v.state.as_ref().unwrap().project;
            let track = project.tracks()[0].id();
            let scenes = [project.scenes()[0].id(), project.scenes()[1].id()];
            v.select_session_cell(track, scenes[0]);
            v.toggle_track_arm(track, v.project_generation, false);
            v.session_grid.quantization = hex_engine::LaunchQuantization::OneBar;
            cx.notify();
            (track, scenes)
        });
        visual.run_until_parked();
        Self {
            fixture,
            visual,
            track,
            scenes,
        }
    }

    fn press(&mut self, slot: usize) {
        let (track, scene) = (self.track.value(), self.scenes[slot].value());
        let name = Box::leak(format!("console-record-cell-{track}-{scene}").into_boxed_str());
        let point = self
            .visual
            .debug_bounds(name)
            .expect("record cell")
            .center();
        self.visual
            .simulate_click(point, gpui::Modifiers::default());
        self.visual.run_until_parked();
    }

    fn render(&mut self, blocks: usize) {
        for _ in 0..blocks {
            self.fixture
                .backend
                .render_direct(&mut [[0.0; 2]; 64], &mut [0.0; 128])
                .unwrap();
        }
        self.fixture.editor.update(&mut self.visual, |v, cx| {
            if v.tick(cx) {
                cx.notify();
            }
        });
    }
}

#[gpui::test]
fn rolling_punch_uses_the_first_bar_after_count_in(cx: &mut TestAppContext) {
    rolling_punch(cx, true, 192_000);
}

#[gpui::test]
fn rolling_punch_without_count_uses_the_next_bar(cx: &mut TestAppContext) {
    rolling_punch(cx, false, 96_000);
}

fn rolling_punch(cx: &mut TestAppContext, count: bool, expected: u64) {
    let mut run = Console::new(cx);
    let editor = run.fixture.editor.clone();
    editor.update(&mut run.visual, |v, _| v.toggle_play());
    for _ in 0..82 {
        run.render(16);
    }
    run.render(1);
    editor.update(&mut run.visual, |v, cx| {
        let status = v.audio_status().unwrap();
        assert_eq!(status.performance_frame.load(Acquire), 84_032);
        assert_eq!(status.position.load(Acquire), 84_032);
        if count {
            v.toggle_pre_roll();
        }
        cx.notify();
    });
    run.visual.run_until_parked();
    run.press(0);
    // Neither the first beat nor the count end needs to land on an editor tick.
    let mut punch = None;
    for _ in 0..205 {
        run.render(16);
        punch = editor.read_with(&run.visual, |v, _| {
            v.audio.as_ref().unwrap().control.console_punch()
        });
        if punch.is_some() {
            break;
        }
    }
    assert_eq!(punch.map(|p| p.0), Some(expected));
}

#[gpui::test]
fn pressing_the_cell_again_during_a_rolling_count_releases_the_punch(cx: &mut TestAppContext) {
    let mut run = Console::new(cx);
    let editor = run.fixture.editor.clone();
    editor.update(&mut run.visual, |v, _| v.toggle_play());
    run.render(16);
    editor.update(&mut run.visual, |v, _| v.toggle_pre_roll());
    run.press(0);
    for _ in 0..24 {
        run.render(16);
    }
    editor.read_with(&run.visual, |v, _| {
        assert!(v.count_remaining().is_some());
        let client = &v.audio.as_ref().unwrap().control;
        assert!(client.pending_console_punch().is_some());
        assert!(client.console_punch().is_none());
    });
    run.visual.run_until_parked();
    run.press(0);
    for _ in 0..180 {
        run.render(16);
    }
    editor.read_with(&run.visual, |v, _| {
        assert!(v.audio_status().unwrap().playing.load(Acquire));
        assert!(v.count_remaining().is_none());
        assert!(v.recording_cell().is_none());
        assert!(v.midi_editor.recorder.take.is_none());
        assert!(v.audio.as_ref().unwrap().control.console_punch().is_none());
    });
}
