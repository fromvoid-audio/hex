//! Clip editor source-window and cycle controls for the selected Console audio cell.
#[path = "session_audio_panel/playhead.rs"]
pub(super) mod playhead;

use super::{EditorView, clip_chrome};
use crate::theme;
use gpui::{Context, Div, ElementId, Stateful, div, prelude::*, px, rgb};
use hex_project::{AssetId, ClipId, Command, SessionAudioClip, SessionCellContent};

impl EditorView {
    pub(super) fn detail_session_audio(&self) -> Option<&SessionAudioClip> {
        if self.mode != super::EditorMode::Session {
            return None;
        }
        let (track, scene) = self.session_grid.selected_cell?;
        match self.state.as_ref()?.project.session_cell(track, scene)? {
            SessionCellContent::Audio(clip) => Some(clip),
            _ => None,
        }
    }
}

pub(super) fn source_controls(
    view: &EditorView,
    cx: &mut Context<EditorView>,
) -> Option<(Div, Div)> {
    let clip = view.detail_session_audio()?;
    let edit_pending = view.edit_pending();
    let (track, scene) = view.session_grid.selected_cell?;
    let state = view.state.as_ref()?;
    let id = clip.id();
    let asset_id = clip.asset();
    let start = clip.source_start();
    let end = clip.source_end();
    let asset_frames = state.project.asset(asset_id)?.playback_frames();
    let revision = state.revision;
    let project_generation = view.project_generation;
    let loop_range = clip.loop_range();
    let captured = SourceWindow {
        clip: id,
        asset: asset_id,
        track,
        scene,
        start,
        end,
        asset_frames,
        revision,
        project_generation,
    };
    let palette = theme::ActiveTheme::get(cx);
    let line = |label| {
        div()
            .flex()
            .flex_shrink_0()
            .h(px(21.))
            .items_center()
            .gap(px(4.))
            .child(clip_chrome::label(palette, label))
    };
    let value = |value: String| {
        div()
            .min_w_0()
            .flex_1()
            .text_xs()
            .text_right()
            .truncate()
            .child(theme::text(value))
    };
    let source = |label,
                  frames: u64,
                  earlier,
                  later,
                  tips: [&'static str; 2],
                  cx: &mut Context<EditorView>| {
        line(label)
            .child(value(frames.to_string()))
            .child(source_adjust_button(
                cx,
                "−",
                tips[0],
                captured,
                earlier,
                edit_pending,
            ))
            .child(source_adjust_button(
                cx,
                "+",
                tips[1],
                captured,
                later,
                edit_pending,
            ))
    };
    use SourceEdge::{EndEarlier, EndLater, StartEarlier, StartLater};
    let mut fields = div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .child(source(
            "source in",
            start,
            StartEarlier,
            StartLater,
            ["move source start earlier", "move source start later"],
            cx,
        ))
        .child(source(
            "source out",
            end,
            EndEarlier,
            EndLater,
            ["move source end earlier", "move source end later"],
            cx,
        ));
    let toggle = div().child(session_audio_loop_button(
        cx,
        captured,
        loop_range,
        None,
        edit_pending,
    ));
    if let Some(range) = loop_range {
        let mut edges = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .debug_selector(|| "session-audio-loop-readout".into());
        for (label, frame, earlier, later) in [
            ("loop start", range.start(), StartEarlier, StartLater),
            ("loop end", range.end(), EndEarlier, EndLater),
        ] {
            edges = edges.child(
                line(label)
                    .child(value(frame.to_string()))
                    .child(session_audio_loop_button(
                        cx,
                        captured,
                        loop_range,
                        Some((earlier, "−")),
                        edit_pending,
                    ))
                    .child(session_audio_loop_button(
                        cx,
                        captured,
                        loop_range,
                        Some((later, "+")),
                        edit_pending,
                    )),
            );
        }
        fields = fields.child(edges);
    }
    Some((fields, toggle))
}

fn session_audio_loop_button(
    cx: &mut Context<EditorView>,
    window: SourceWindow,
    range: Option<hex_project::SessionAudioLoop>,
    edge: Option<(SourceEdge, &'static str)>,
    pending: bool,
) -> Stateful<Div> {
    let selector = match edge.map(|(edge, _)| edge) {
        None => "session-audio-loop-toggle",
        Some(SourceEdge::StartEarlier) => "session-audio-loop-start-earlier",
        Some(SourceEdge::StartLater) => "session-audio-loop-start-later",
        Some(SourceEdge::EndEarlier) => "session-audio-loop-end-earlier",
        Some(SourceEdge::EndLater) => "session-audio-loop-end-later",
    };
    let edit = move |view: &mut EditorView, alt: bool, cx: &mut Context<EditorView>| {
        let Some(state) = view.state.as_ref() else {
            return;
        };
        if pending
            || view.edit_pending()
            || view.mode != super::EditorMode::Session
            || !source_window_is_current(
                window,
                view.project_generation,
                view.session_grid.selected_cell,
                state.revision,
                &state.project,
            )
        {
            return;
        }
        let next = if let Some((edge, _)) = edge {
            let Some(range) = range else {
                return;
            };
            let (start, mut end) = adjusted_source_range(
                range.start(),
                range.end(),
                window.end,
                edge,
                source_step(state.project.sample_rate(), alt),
            );
            end = end.max(window.start.saturating_add(1));
            let Ok(next) = hex_project::SessionAudioLoop::new(start, end) else {
                return;
            };
            Some(next)
        } else if range.is_some() {
            None
        } else {
            hex_project::SessionAudioLoop::new(window.start, window.end).ok()
        };
        if next != range {
            view.enqueue(hex_session::service::Request::Edit(Command::from(
                hex_project::ClipCommand::SetSessionAudioClipLoop {
                    clip: window.clip,
                    loop_range: next,
                },
            )));
        }
        cx.notify();
    };
    let button = if let Some((_, label)) = edge {
        let active_theme = theme::ActiveTheme::get(cx);
        hex_widgets::action(theme::text(label), theme::action_style(active_theme))
            .id((selector, window.clip.value()))
            .size(px(18.0))
            .debug_selector(move || selector.into())
            .text_color(rgb(active_theme.color(theme::PaletteRole::Primary)))
            .on_click(cx.listener(move |view, event: &gpui::ClickEvent, _, cx| {
                edit(view, event.modifiers().alt, cx);
            }))
    } else {
        clip_chrome::loop_toggle(
            selector,
            range.is_some(),
            pending,
            cx.listener(move |view, _, window, cx| {
                edit(view, false, cx);
                view.audio_detail.focus.focus(window);
            }),
        )
    };
    button.tooltip(move |_, cx| {
        let description = match edge.map(|(edge, _)| edge) {
            None => "toggle audio loop; enabling repeats the source window",
            Some(SourceEdge::StartEarlier) => "move loop start earlier · alt: 1 frame",
            Some(SourceEdge::StartLater) => "move loop start later · alt: 1 frame",
            Some(SourceEdge::EndEarlier) => "move loop end earlier · alt: 1 frame",
            Some(SourceEdge::EndLater) => "move loop end later · alt: 1 frame",
        };
        cx.new(|_| super::transport::MiniTooltip {
            kind: crate::tooltips::Kind::control("audio loop"),
            description: description.into(),
        })
        .into()
    })
}

#[derive(Clone, Copy)]
enum SourceEdge {
    StartEarlier,
    StartLater,
    EndEarlier,
    EndLater,
}

#[derive(Clone, Copy)]
struct SourceWindow {
    clip: ClipId,
    asset: AssetId,
    track: hex_project::TrackId,
    scene: hex_project::SceneId,
    start: u64,
    end: u64,
    asset_frames: u64,
    revision: u64,
    project_generation: u64,
}

fn source_adjust_button(
    cx: &mut Context<EditorView>,
    glyph: &'static str,
    tooltip: &'static str,
    window: SourceWindow,
    edge: SourceEdge,
    edit_pending: bool,
) -> Stateful<Div> {
    let SourceWindow {
        clip,
        asset,
        start,
        end,
        ..
    } = window;
    let tooltip = if edit_pending {
        "audio edit pending".to_owned()
    } else {
        format!("{tooltip} by about 1 ms · alt: 1 frame")
    };
    let control_id = match edge {
        SourceEdge::StartEarlier => "start-earlier",
        SourceEdge::StartLater => "start-later",
        SourceEdge::EndEarlier => "end-earlier",
        SourceEdge::EndLater => "end-later",
    };
    let active_theme = theme::ActiveTheme::get(cx);
    hex_widgets::action(theme::text(glyph), theme::action_style(active_theme))
        .id(ElementId::Name(
            format!("session-audio-source-control-{}-{control_id}", clip.value()).into(),
        ))
        .size(px(18.0))
        .text_color(rgb(if edit_pending {
            theme::color_in(active_theme, theme::PaletteRole::Muted)
        } else {
            theme::color_in(active_theme, theme::PaletteRole::Secondary)
        }))
        .tooltip(move |_, cx| {
            let description = tooltip.clone();
            cx.new(|_| super::transport::MiniTooltip {
                kind: crate::tooltips::Kind::Identification,
                description: description.into(),
            })
            .into()
        })
        .on_click(cx.listener(move |view, event: &gpui::ClickEvent, _, cx| {
            let still_current = view.state.as_ref().is_some_and(|state| {
                source_window_is_current(
                    window,
                    view.project_generation,
                    view.session_grid.selected_cell,
                    state.revision,
                    &state.project,
                )
            });
            let sample_rate = view
                .state
                .as_ref()
                .map_or(0, |state| state.project.sample_rate());
            let step = source_step(sample_rate, event.modifiers().alt);
            let (next_start, next_end) = adjusted_window(window, edge, step);
            if still_current
                && view.mode == super::EditorMode::Session
                && !edit_pending
                && !view.edit_pending()
                && (next_start, next_end) != (start, end)
            {
                view.enqueue(hex_session::service::Request::Edit(Command::from(
                    hex_project::ClipCommand::SetSessionAudioClipSource {
                        clip,
                        asset,
                        source_start: next_start,
                        source_end: next_end,
                    },
                )));
            }
            cx.notify();
        }))
}

fn source_window_is_current(
    window: SourceWindow,
    project_generation: u64,
    selected_cell: Option<(hex_project::TrackId, hex_project::SceneId)>,
    revision: u64,
    project: &hex_project::Project,
) -> bool {
    project_generation == window.project_generation
        && selected_cell == Some((window.track, window.scene))
        && revision == window.revision
        && matches!(
            project.session_cell(window.track, window.scene),
            Some(SessionCellContent::Audio(current))
                if current.id() == window.clip
                    && current.asset() == window.asset
                    && current.source_start() == window.start
                    && current.source_end() == window.end
        )
}

fn source_step(sample_rate: u32, fine: bool) -> u64 {
    if fine {
        1
    } else {
        u64::from(sample_rate / 1_000).max(1)
    }
}

fn adjusted_window(window: SourceWindow, edge: SourceEdge, step: u64) -> (u64, u64) {
    let SourceWindow { start, end, .. } = window;
    adjusted_source_range(start, end, window.asset_frames, edge, step)
}

fn adjusted_source_range(
    start: u64,
    end: u64,
    asset_frames: u64,
    edge: SourceEdge,
    step: u64,
) -> (u64, u64) {
    match edge {
        SourceEdge::StartEarlier => (start.saturating_sub(step), end),
        SourceEdge::StartLater => (start.saturating_add(step).min(end - 1), end),
        SourceEdge::EndEarlier => (start, end.saturating_sub(step).max(start + 1)),
        SourceEdge::EndLater => (start, end.saturating_add(step).min(asset_frames)),
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use gpui::{AnyWindowHandle, AppContext, Empty, TestAppContext, VisualTestContext, px};
    use hex_project::{Command, Editor, Project, SessionCellContent};
    use std::sync::Arc;

    #[gpui::test]
    fn source_panel_keeps_its_compact_row_while_an_edit_is_pending(cx: &mut TestAppContext) {
        use super::super::{EditorMode, EditorView, install_close_guard};
        use hex_project::Created;
        use hex_session::service::{Service, ViewState};

        let mut project =
            Editor::new(Project::new(48_000).expect("project"), 8).expect("project editor");
        let Created::Track(track) = project
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "audio".into(),
            }))
            .expect("audio track")
        else {
            panic!("audio track expected")
        };
        let Created::Scene(scene) = project
            .execute(Command::from(hex_project::ClipCommand::AddScene {
                name: "scene".into(),
            }))
            .expect("scene")
        else {
            panic!("scene expected")
        };
        let Created::Asset(asset) = project
            .execute(Command::from(hex_project::ClipCommand::AddAsset {
                path: "source.wav".into(),
                sample_rate: 48_000,
                frames: 32,
            }))
            .expect("asset")
        else {
            panic!("asset expected")
        };
        project
            .execute(Command::from(
                hex_project::ClipCommand::CreateSessionAudioClip {
                    track,
                    scene,
                    name: "source".into(),
                    asset,
                    source_start: 4,
                    source_end: 20,
                },
            ))
            .expect("session audio clip");

        let bootstrap = cx.add_window(|_, _| Empty);
        let handle: AnyWindowHandle = *bootstrap;
        cx.update_window(handle, |_, window, window_cx| {
            let service = Service::new(48_000, 32, 8_000_000).expect("test service");
            let editor = window.replace_root(window_cx, |window, window_cx| {
                EditorView::new(
                    window,
                    window_cx,
                    service,
                    Err("test offline output".into()),
                )
            });
            install_close_guard(window, window_cx, editor.downgrade());
            editor.update(window_cx, |view, window_cx| {
                view.state = Some(Arc::new(ViewState {
                    canonical_audio_source: None,
                    comparison_audio: None,
                    project: Arc::new(project.project().clone()),
                    waveforms: Default::default(),
                    source_overviews: Default::default(),
                    audio_clip_waveforms: Default::default(),
                    midi_preview: Arc::new(Default::default()),
                    gain_preview: Ok(Arc::new(hex_engine::GainAutomationPreview::default())),
                    timeline_frames: 384_000,
                    can_undo: false,
                    can_redo: false,
                    revision: 1,
                    unsaved: false,
                    document_path: None,
                }));
                view.mode = EditorMode::Session;
                view.session_grid.selected_cell = Some((track, scene));
                view.worker_requests_pending = 1;
                view.focus.focus(window);
                window_cx.notify();
            });
        })
        .expect("audio editor window");

        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let row = visual
            .debug_bounds("session-audio-source-panel")
            .expect("source panel should remain visible while editing");
        assert!(row.size.height > px(0.0));
        assert!(row.size.height <= px(38.0));
        let readout = visual
            .debug_bounds("session-audio-source-readout")
            .expect("source bounds remain visible while editing");
        assert!(readout.size.width > px(0.0));
    }
    #[gpui::test]
    fn console_audio_loop_controls_edit_real_cell_history_and_saved_state(cx: &mut TestAppContext) {
        use super::super::{EditorMode, clip_drag_ui_test, midi_ruler};
        use gpui::{Modifiers, MouseButton};
        use hex_session::service::Request;
        let (files, handle, editor) = clip_drag_ui_test::upper_rail_owned_fixture(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::ClipCommand::AddScene {
                    name: "loop scene".into()
                }
            ))));
        });
        clip_drag_ui_test::pump_move(&editor, &mut visual);
        let (track, scene, source) = editor.read_with(&visual, |v, _| {
            let p = &v.state.as_ref().unwrap().project;
            (
                p.tracks()[0].id(),
                p.scenes()[0].id(),
                p.tracks()[0].clips()[0].id(),
            )
        });
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::ClipCommand::CopyArrangementAudioClipToSession { source, scene }
            ))));
        });
        clip_drag_ui_test::pump_move(&editor, &mut visual);
        let clip = editor.update(&mut visual, |v, cx| {
            let SessionCellContent::Audio(c) = v
                .state
                .as_ref()
                .unwrap()
                .project
                .session_cell(track, scene)
                .unwrap()
            else {
                panic!("audio")
            };
            let id = c.id();
            v.mode = EditorMode::Session;
            v.session_grid.selected_cell = Some((track, scene));
            v.selected_clip = Some(id);
            v.audio_detail.clip_view_open = true;
            v.device_panel.active = false;
            cx.notify();
            id
        });
        visual.run_until_parked();
        let original = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.clone());
        for selector in [
            "session-audio-loop-toggle",
            "session-audio-loop-start-later",
            "session-audio-loop-end-earlier",
        ] {
            let b = visual.debug_bounds(selector).unwrap();
            visual.simulate_mouse_down(
                b.center(),
                MouseButton::Left,
                Modifiers {
                    alt: true,
                    ..Modifiers::default()
                },
            );
            visual.simulate_mouse_up(
                b.center(),
                MouseButton::Left,
                Modifiers {
                    alt: true,
                    ..Modifiers::default()
                },
            );
            clip_drag_ui_test::pump_move(&editor, &mut visual);
            editor.read_with(&visual, |v, _| assert!(v.error.is_none(), "{:?}", v.error));
        }
        let changed = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.clone());
        let c = changed.session_audio_clip(clip).unwrap();
        assert_eq!(
            c.loop_range(),
            Some(
                hex_project::SessionAudioLoop::new(c.source_start() + 1, c.source_end() - 1)
                    .unwrap()
            )
        );
        assert_eq!(changed.tracks(), original.tracks());
        let reopened = midi_ruler::roundtrip(&editor, &mut visual, &files);
        assert_eq!(*reopened, *changed);
        for _ in 0..3 {
            editor.update(&mut visual, |v, _| {
                assert!(v.enqueue(Request::Undo));
            });
            clip_drag_ui_test::pump_move(&editor, &mut visual);
        }
        editor.read_with(&visual, |v, _| {
            assert_eq!(*v.state.as_ref().unwrap().project, *original)
        });
        for _ in 0..3 {
            editor.update(&mut visual, |v, _| {
                assert!(v.enqueue(Request::Redo));
            });
            clip_drag_ui_test::pump_move(&editor, &mut visual);
        }
        editor.read_with(&visual, |v, _| {
            assert_eq!(*v.state.as_ref().unwrap().project, *changed)
        });
    }
}
#[cfg(all(test, not(feature = "ui-test-support")))]
#[path = "session_audio_panel/unit_tests.rs"]
mod unit_tests;
