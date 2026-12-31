//! Drop a Console selection on an existing cell or a vertical column seam.
use super::{ConsoleClipDrag, EditorMode, EditorView};
use crate::{editor::console_columns::ColumnFrame, theme};
use gpui::{Context, Div, Stateful, prelude::*, rgb};
use hex_project::{ClipCommand, SessionClipPlacement, SessionColumnTarget, SessionSceneTarget};
use hex_session::{import_batch::ConsoleDestination, service::Request};

impl EditorView {
    pub(in crate::editor) fn console_cell_transfer_surface(
        &self,
        surface: Stateful<Div>,
        destination: ConsoleDestination,
        frame: ColumnFrame,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let owner = cx.entity();
        surface
            .drag_over::<ConsoleClipDrag>(move |style, drag, window, cx| {
                let view = owner.read(cx);
                if frame.current(view, window)
                    && view
                        .console_transfer(*drag, destination, window.modifiers().alt)
                        .is_some()
                {
                    style.bg(rgb(theme::color_in(cx, theme::PaletteRole::Secondary)))
                } else {
                    style
                }
            })
            .on_drop(
                cx.listener(move |view, drag: &ConsoleClipDrag, window, cx| {
                    cx.stop_propagation();
                    let command = frame
                        .current(view, window)
                        .then(|| view.console_transfer(*drag, destination, window.modifiers().alt))
                        .flatten();
                    view.clear_console_clip_drag(*drag);
                    if let Some(command) = command {
                        let ClipCommand::TransferSessionClips {
                            placements, copy, ..
                        } = &command
                        else {
                            return;
                        };
                        view.session_grid.pending_cell_transfer = Some(CellTransfer {
                            drag: *drag,
                            epoch: view.interaction.selection_intent_epoch,
                            placements: placements.clone(),
                            copy: *copy,
                            inserted: matches!(destination, ConsoleDestination::NewTrack { .. }),
                        });
                        if view.enqueue(Request::MoveExistingClips {
                            project_generation: drag.generation,
                            revision: drag.revision,
                            command: command.into(),
                        }) {
                            view.error = None;
                        } else {
                            view.session_grid.pending_cell_transfer = None;
                        }
                    } else {
                        view.error = Some("drop on available console cells or a track gap".into());
                    }
                    cx.notify();
                }),
            )
    }

    fn console_transfer(
        &self,
        drag: ConsoleClipDrag,
        destination: ConsoleDestination,
        option: bool,
    ) -> Option<ClipCommand> {
        if self.mode != EditorMode::Session
            || self.session_grid.active_clip_drag != Some(drag)
            || !self.session_callback_current(drag.revision, drag.generation)
            || self.has_blocking_overlay()
            || self.any_recording_blocks_edits()
        {
            return None;
        }
        let project = &self.state.as_ref()?.project;
        let (column, row, target, copy) = match destination {
            ConsoleDestination::Cell { track, scene } => {
                if (track, scene) == (drag.source_track, drag.scene) {
                    return None;
                }
                (track, scene, SessionColumnTarget::Existing, option)
            }
            ConsoleDestination::NewTrack {
                before_track,
                scene: SessionSceneTarget::Existing(scene),
            } => {
                let target = if option {
                    SessionColumnTarget::WithChain {
                        before: before_track,
                        setups: None,
                    }
                } else {
                    SessionColumnTarget::Insert {
                        before: before_track,
                        initial_gain: Some(self.settings.track_defaults.captured_gain().ok()?),
                    }
                };
                (drag.source_track, scene, target, false)
            }
            _ => return None,
        };
        let indices = &self
            .timeline_nav
            .arrangement_focus
            .projection
            .console_indices;
        let tracks: Vec<_> = indices
            .iter()
            .filter_map(|&i| project.tracks().get(i))
            .filter(|track| !track.is_group() && !track.is_drum_pad())
            .collect();
        let col = |id| tracks.iter().position(|t| t.id() == id);
        let scene = |id| project.scenes().iter().position(|s| s.id() == id);
        let from = (col(drag.source_track)?, scene(drag.scene)?);
        let to = (col(column)?, scene(row)?);
        let members = &self.session_grid.drag_members;
        if !members.contains(&drag.clip) {
            return None;
        }
        let mut placements = Vec::with_capacity(members.len());
        for cell in project.session_cells() {
            let Some(clip) = cell.content().clip_id().filter(|id| members.contains(id)) else {
                continue;
            };
            let x = col(cell.track())?;
            let y = scene(cell.scene())?;
            let dest = tracks.get(x.checked_add(to.0)?.checked_sub(from.0)?)?;
            let line = project
                .scenes()
                .get(y.checked_add(to.1)?.checked_sub(from.1)?)?;
            if dest.is_frozen()
                || tracks[x].is_frozen()
                || line.timeline().is_some()
                || project.scenes()[y].timeline().is_some()
            {
                return None;
            }
            if matches!(target, SessionColumnTarget::Existing)
                && let Some(other) = project.session_cell(dest.id(), line.id())
                && (copy || !other.clip_id().is_some_and(|id| members.contains(&id)))
            {
                return None;
            }
            placements.push(SessionClipPlacement {
                clip,
                track: dest.id(),
                scene: line.id(),
            });
        }
        (placements.len() == members.len()).then_some(ClipCommand::TransferSessionClips {
            placements,
            target,
            copy,
        })
    }
}

pub(in crate::editor) struct CellTransfer {
    drag: ConsoleClipDrag,
    epoch: Option<u64>,
    placements: Vec<SessionClipPlacement>,
    copy: bool,
    inserted: bool,
}

impl CellTransfer {
    pub(in crate::editor) fn matches(&self, request: &Request) -> bool {
        let Request::MoveExistingClips {
            project_generation,
            revision,
            command,
        } = request
        else {
            return false;
        };
        let Some(ClipCommand::TransferSessionClips {
            placements, copy, ..
        }) = command.as_clip()
        else {
            return false;
        };
        *project_generation == self.drag.generation
            && *revision == self.drag.revision
            && placements == &self.placements
            && *copy == self.copy
    }
}

impl EditorView {
    pub(in crate::editor) fn select_transferred_cells(&mut self, transfer: CellTransfer) {
        if self.mode != EditorMode::Session
            || self.project_generation != transfer.drag.generation
            || self.interaction.selection_intent_epoch != transfer.epoch
        {
            return;
        }
        let Some(state) = &self.state else {
            return;
        };
        let project = &state.project;
        let positions: std::collections::BTreeMap<_, _> = project
            .session_cells()
            .iter()
            .filter_map(|cell| Some((cell.content().clip_id()?, (cell.track(), cell.scene()))))
            .collect();
        let mut selected = std::collections::BTreeSet::new();
        let mut anchor = None;
        for placement in transfer.placements {
            let at = if transfer.copy {
                (placement.track, placement.scene)
            } else {
                let Some(&at) = positions.get(&placement.clip) else {
                    return;
                };
                at
            };
            if placement.clip == transfer.drag.clip {
                anchor = Some(at);
            }
            selected.insert(at);
        }
        if let Some(at) = anchor {
            if transfer.inserted {
                let tracks: Vec<_> = selected.iter().map(|&(track, _)| track).collect();
                self.timeline_nav
                    .arrangement_focus
                    .reveal_created_tracks(&tracks);
                self.reconcile_arrangement_focus();
            }
            self.select_sparse_cells(selected, at);
        }
    }
}

// A single frame request follows the pointer while it rests at an edge.
// The pinned mixer and scene headers are not scroll targets.
impl EditorView {
    pub(in crate::editor) fn scroll_console_drag(
        &mut self,
        point: gpui::Point<gpui::Pixels>,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let Some(drag) = self.session_grid.active_clip_drag else {
            return;
        };
        if self.session_grid.console_scroll_scheduled
            || self.mode != EditorMode::Session
            || !cx.has_active_drag()
        {
            return;
        }
        let handle = self
            .session_grid
            .scene_scroll
            .0
            .borrow()
            .base_handle
            .clone();
        let mut area = handle.bounds();
        area.size.width = gpui::px(self.console_viewport_width());
        if !area.contains(&point) {
            return;
        }
        let delta = |p: gpui::Pixels, lo: gpui::Pixels, hi: gpui::Pixels| {
            let margin = gpui::px(16.);
            if p < lo + margin {
                -6.0
            } else if p > hi - margin {
                6.0
            } else {
                0.0
            }
        };
        let dx = delta(point.x, area.left(), area.right());
        let dy = delta(point.y, area.top(), area.bottom());
        let horizontal = dx != 0. && self.set_console_scroll_px(self.console_scroll_px() + dx, cx);
        let mut offset = handle.offset();
        let next = (offset.y - gpui::px(dy)).clamp(-handle.max_offset().height, gpui::px(0.));
        if next != offset.y {
            offset.y = next;
            handle.set_offset(offset);
            cx.notify();
        } else if !horizontal {
            return;
        }
        self.session_grid.console_scroll_scheduled = true;
        let entity = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            let _ = entity.update(cx, |v, cx| {
                v.session_grid.console_scroll_scheduled = false;
                if v.session_grid.active_clip_drag == Some(drag) {
                    v.scroll_console_drag(window.mouse_position(), window, cx);
                }
            });
        });
    }
}
