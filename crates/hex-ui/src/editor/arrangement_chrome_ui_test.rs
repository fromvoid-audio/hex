//! Composition ownership: one bottom map, with no duplicate chrome above time.
use super::clip_drag_ui_test::editor_window;
use gpui::{TestAppContext, VisualTestContext, px, size};
use hex_project::{BeatTime, Command, Created, Editor, Project};
use std::sync::Arc;

#[gpui::test]
fn ruler_respects_workspace_frame_and_only_the_bottom_map_remains(cx: &mut TestAppContext) {
    for populated in [false, true] {
        let mut model = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        if populated {
            let Created::Track(track) = model
                .execute(Command::from(hex_project::TrackCommand::AddTrack {
                    name: "synth".into(),
                }))
                .unwrap()
            else {
                panic!("track")
            };
            model
                .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                    track,
                    start: BeatTime::ONE,
                    length: BeatTime::from_quarters(4).unwrap(),
                }))
                .unwrap();
        }
        if populated {
            for name in ["space", "echo"] {
                model
                    .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                        name: name.into(),
                    }))
                    .unwrap();
            }
        }
        let original = model.project().snapshot();
        let (handle, editor) = editor_window(cx, model.project().clone(), Arc::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|window, _| window.activate_window());
        for dimensions in [(880.0, 540.0), (1440.0, 800.0)] {
            visual.simulate_resize(size(px(dimensions.0), px(dimensions.1)));
            visual.run_until_parked();
            assert!(visual.debug_bounds("arrangement-overview-map").is_none());
            let spectrum = visual.debug_bounds("project-spectrum").unwrap();
            let ruler = visual.debug_bounds("timeline-ruler").unwrap();
            assert_eq!(
                ruler.top(),
                spectrum.bottom()
                    + px(super::workspace_view::PANEL_GUTTER + hex_widgets::PANEL_FRAME_INSET),
                "the workspace gutter and frame inset separate the ruler from the spectrum"
            );
            let map = visual.debug_bounds("main-arrangement-map").unwrap();
            let main = visual.debug_bounds("main-track-lane").unwrap();
            assert_eq!(map, main);
            assert_eq!(map.left(), ruler.left());
            assert_eq!(map.size.width, ruler.size.width);
            assert!(map.top() > ruler.bottom());
            let body = visual.debug_bounds("arrangement-content").unwrap();
            let scale = gpui::ScaledPixels::from(visual.update(|window, _| window.scale_factor()));
            let color: gpui::Background = gpui::rgb(crate::theme::color_in(
                &visual,
                crate::theme::PaletteRole::Text,
            ))
            .into();
            let playhead_lines = |visual: &mut VisualTestContext| -> Vec<_> {
                visual
                    .rendered_filled_quads("arrangement-playback-layer")
                    .into_iter()
                    .filter(|(bounds, fill)| {
                        fill == &color
                            && (bounds.size.width / scale - 1.0).abs() < 0.05
                            && (bounds.top() / scale - f32::from(body.top())).abs() < 0.05
                            && (bounds.bottom() / scale - f32::from(main.top())).abs() < 0.05
                    })
                    .collect()
            };
            assert!(
                playhead_lines(&mut visual).is_empty(),
                "stopped playhead at frame 0 must stay hidden at {dimensions:?}"
            );
            // Moving the cursor off frame 0 reveals the playhead line across Return rows.
            editor.update(&mut visual, |view, cx| {
                view.audio_pub.offline_cursor = 48_000;
                cx.notify();
            });
            visual.run_until_parked();
            assert_eq!(
                playhead_lines(&mut visual).len(),
                1,
                "playback line reaches Main across Return rows at {dimensions:?}"
            );
            editor.update(&mut visual, |view, cx| {
                view.audio_pub.offline_cursor = 0;
                cx.notify();
            });
            visual.run_until_parked();
            assert!(
                playhead_lines(&mut visual).is_empty(),
                "returning to stopped frame 0 hides the playhead line again at {dimensions:?}"
            );
            // Placing an explicit edit cursor at frame 0 remains visible even while stopped.
            visual.simulate_click(
                gpui::point(body.left() + px(1.0), body.top() + px(16.0)),
                gpui::Modifiers::default(),
            );
            visual.run_until_parked();
            assert!(
                visual.debug_bounds("edit-cursor-layer").is_some(),
                "explicit edit cursor at frame 0 must remain visible when stopped playhead is hidden"
            );
            assert!(
                playhead_lines(&mut visual).is_empty(),
                "stopped playhead at frame 0 stays hidden when edit cursor is placed"
            );
            editor.update(&mut visual, |view, cx| {
                view.interaction.edit_cursor = None;
                cx.notify();
            });
            visual.run_until_parked();
            editor.read_with(&visual, |view, _| {
                assert_eq!(view.state.as_ref().unwrap().project.snapshot(), original);
            });
        }
    }
}
