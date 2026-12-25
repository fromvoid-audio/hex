//! Every arrangement resize must keep drawing the clip's audio while its edge
//! is held, whatever edits shaped the clip before.
use crate::editor::{
    EditorView,
    clip_drag_ui_test::{pump_move, tone_owned_fixture, trim_grab_point},
    musical_time::SnapGrid,
};
use gpui::{
    Bounds, Entity, Modifiers, MouseButton, Pixels, TestAppContext, VisualTestContext, point, px,
};
use hex_project::{ClipCommand, ClipId, Command, SplitTarget, TrimEdge};
use hex_session::service::Request;

const START: u64 = 48_000;
const SPLIT: u64 = 96_000;
/// Peaks are drawn on a fixed lattice, so an edge can be a few pixels off.
const EDGE: f32 = 3.0;

fn edit(editor: &Entity<EditorView>, visual: &mut VisualTestContext, command: ClipCommand) {
    editor.update(visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(command))));
    });
    pump_move(editor, visual);
}

fn trim(clip: ClipId, edge: TrimEdge, frame: u64) -> ClipCommand {
    ClipCommand::TrimClipEdge { clip, edge, frame }
}

fn commands(step: &str, clip: ClipId) -> Vec<ClipCommand> {
    match step {
        "inset" => vec![
            trim(clip, TrimEdge::Left, START + 18_000),
            trim(clip, TrimEdge::Right, START + 40_000),
        ],
        "reverse" => vec![ClipCommand::ReverseClips(vec![clip])],
        // Splitting tapers the cut edges with outer fades.
        "split" => vec![ClipCommand::SplitWithAutoFade {
            target: SplitTarget::Clip { clip, frame: SPLIT },
            milliseconds: 5,
        }],
        "warp" => vec![ClipCommand::SetAudioClipMusical {
            clip,
            enabled: true,
        }],
        "loop" => vec![ClipCommand::ResizeAudioClipView {
            clip,
            operation: hex_project::AudioViewResizeOperation::CycleRange {
                start: 0,
                end: 24_000,
                looping: true,
            },
        }],
        "source loop" => vec![ClipCommand::SetClipLooping {
            clip,
            looping: true,
        }],
        "fade" => vec![ClipCommand::SetClipFades {
            clip,
            fade_in: 4_000,
            fade_out: 4_000,
        }],
        _ => panic!("unknown step {step}"),
    }
}

/// The horizontal range of visible audio painted inside `clip`.
fn painted(
    editor: &Entity<EditorView>,
    visual: &VisualTestContext,
    clip: Bounds<Pixels>,
) -> Option<(f32, f32)> {
    editor.read_with(visual, |view, _| {
        view.timeline_caches
            .waveform_geometry_cache
            .borrow()
            .painted_waveforms()
            .iter()
            .filter(|paint| {
                paint.bounds.left() >= clip.left() - px(1.0)
                    && paint.bounds.right() <= clip.right() + px(1.0)
                    && paint.bounds.top() >= clip.top() - px(1.0)
                    && paint.bounds.bottom() <= clip.bottom() + px(1.0)
            })
            .filter_map(|paint| paint.audible)
            .reduce(|(left, right), (start, end)| (left.min(start), right.max(end)))
    })
}

/// What must be drawn while an edge is dragged outward.
#[derive(Clone, Copy, PartialEq)]
enum Outward {
    /// The revealed audio as well.
    Revealed,
    /// At least everything the clip already showed.
    Kept,
}

fn check_resizes(cx: &mut TestAppContext, outward: Outward, shapes: &[&[&str]]) {
    let mut missing = Vec::new();
    for steps in shapes {
        let (_files, handle, editor) = tone_owned_fixture(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let (track, clip) = editor.read_with(&visual, |view, _| {
            let track = &view.state.as_ref().unwrap().project.tracks()[0];
            (track.id(), track.clips()[0].id())
        });
        let start = START;
        edit(
            &editor,
            &mut visual,
            ClipCommand::MoveClip { clip, track, start },
        );
        for command in steps.iter().flat_map(|step| commands(step, clip)) {
            edit(&editor, &mut visual, command);
        }
        editor.update(&mut visual, |view, cx| {
            view.viewport = Some(crate::editor::viewport::Viewport {
                start: 0,
                length: 192_000,
            });
            view.timeline_nav.snap_grid = SnapGrid::Off;
            cx.notify();
        });
        visual.run_until_parked();
        for side in ["left", "right"] {
            let named = |part: &str| -> &'static str {
                Box::leak(format!("clip-{part}-{}", clip.value()).into_boxed_str())
            };
            for distance in [-30.0, 30.0] {
                let before = visual.debug_bounds(named("visual")).unwrap();
                let handle = visual.debug_bounds(named(&format!("trim-{side}"))).unwrap();
                let down = trim_grab_point(handle);
                let end = down + point(px(distance), px(0.0));
                visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
                visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
                visual.run_until_parked();
                editor.update(&mut visual, |view, cx| {
                    view.timeline_caches
                        .waveform_geometry_cache
                        .borrow_mut()
                        .clear();
                    cx.notify();
                });
                visual.run_until_parked();
                let held = visual.debug_bounds("trim-live-preview").expect("held edge");
                let expected = match outward {
                    Outward::Revealed => held,
                    Outward::Kept => held.intersect(&before),
                };
                let drawn = painted(&editor, &visual, held);
                if !drawn.is_some_and(|(left, right)| {
                    left <= f32::from(expected.left()) + EDGE
                        && right >= f32::from(expected.right()) - EDGE
                }) {
                    missing.push(format!(
                        "{steps:?}, {side} edge by {distance}: drew {drawn:?} of {expected:?}"
                    ));
                }
                visual.simulate_keystrokes("escape");
                visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
                visual.run_until_parked();
            }
        }
    }
    assert!(missing.is_empty(), "missing audio:\n{}", missing.join("\n"));
}

#[gpui::test]
fn dragging_a_trimmed_reversed_clip_outward_draws_the_revealed_audio(cx: &mut TestAppContext) {
    check_resizes(
        cx,
        Outward::Revealed,
        &[
            &["inset"],
            &["reverse", "inset"],
            &["split", "reverse", "inset"],
            &["warp", "reverse", "inset"],
        ],
    );
}

#[gpui::test]
fn split_and_reversed_loops_keep_their_waveform_while_resized(cx: &mut TestAppContext) {
    check_resizes(
        cx,
        Outward::Revealed,
        &[
            &["loop", "reverse", "inset"],
            &["loop", "split", "reverse", "inset"],
        ],
    );
}

#[gpui::test]
fn clips_without_a_projected_preview_keep_their_accepted_waveform(cx: &mut TestAppContext) {
    check_resizes(
        cx,
        Outward::Kept,
        &[
            &["warp", "split", "inset"],
            &["warp", "source loop", "split", "inset"],
            &["source loop", "split", "reverse", "inset"],
            &["loop", "fade", "reverse", "inset"],
        ],
    );
}
