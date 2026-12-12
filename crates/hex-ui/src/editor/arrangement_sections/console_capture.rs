//! Dragging an arranger scene into the Console scene list.

use super::*;
use gpui::{Div, Modifiers, Stateful};
use hex_project::{ClipCommand, SessionSceneTarget};
use std::cell::Cell;

pub(in crate::editor) struct ArrangementSceneDrag {
    generation: u64,
    revision: u64,
    section: SectionId,
    eligible: Cell<bool>,
}

pub(super) fn capture_drag_modifiers(modifiers: Modifiers) -> bool {
    modifiers
        == Modifiers {
            alt: true,
            shift: true,
            ..Modifiers::default()
        }
}

impl EditorView {
    pub(in crate::editor) fn pointer_hits_arrangement_scene_drag(
        &self,
        x: f32,
        y: f32,
        modifiers: Modifiers,
    ) -> bool {
        capture_drag_modifiers(modifiers)
            && self.sections_available()
            && self.section_hit(x, y).is_some()
            && self.section_edge_hit(x, y).is_none()
            && self
                .section_layout()
                .is_some_and(|[_, top, _, _]| y >= top && y < top + CLIP_NAME_HEIGHT)
    }

    pub(super) fn arrangement_scene_drag_source(
        &self,
        header: Stateful<Div>,
        section: SectionId,
        name: String,
        color: ElementColor,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let Some(state) = self.state.as_ref() else {
            return header;
        };
        let entity = cx.entity();
        header.on_drag(
            ArrangementSceneDrag {
                generation: self.project_generation,
                revision: state.revision,
                section,
                eligible: Cell::new(false),
            },
            move |drag, _, window, cx| {
                let eligible = entity.update(cx, |view, _| {
                    let eligible =
                        capture_drag_modifiers(window.modifiers()) && view.sections_available();
                    if eligible {
                        view.focus.focus(window);
                    }
                    eligible
                });
                drag.eligible.set(eligible);
                cx.new(|_| super::ConsoleSceneDragGhost {
                    name: name.clone(),
                    color,
                })
            },
        )
    }

    pub(in crate::editor) fn console_scene_drop_surface(
        &self,
        row: Stateful<Div>,
        before: Option<hex_project::SceneId>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        row.drag_over::<ArrangementSceneDrag>(move |style, drag, _, _| {
            if drag.eligible.get() {
                style
                    .border_t_1()
                    .border_color(rgb(active_theme.color(theme::PaletteRole::Secondary)))
            } else {
                style
            }
        })
        .on_drop(
            cx.listener(move |view, drag: &ArrangementSceneDrag, _, cx| {
                let current = drag.eligible.get()
                    && view.mode == EditorMode::Session
                    && drag.generation == view.project_generation
                    && !view.edit_pending()
                    && !view.has_blocking_overlay()
                    && !view.any_recording_blocks_edits()
                    && view.state.as_ref().is_some_and(|state| {
                        state.revision == drag.revision
                            && (SessionSceneTarget::Insert { before })
                                .validate(&state.project)
                                .is_ok()
                            && state.project.arrangement_section(drag.section).is_some()
                    });
                if current {
                    view.enqueue(Request::MoveExistingClips {
                        project_generation: drag.generation,
                        revision: drag.revision,
                        command: Command::from(ClipCommand::CopyArrangementSceneToConsole {
                            section: drag.section,
                            before,
                            alias: false,
                        }),
                    });
                }
                cx.notify();
            }),
        )
    }
}
