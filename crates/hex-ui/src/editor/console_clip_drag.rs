//! Console clip drag payloads and stamped Arrangement drop previews.
#[path = "console_cell_transfer.rs"]
mod cell_transfer;
use super::{
    EditorMode, EditorView,
    arrangement_sections::ConsoleSceneDragGhost,
    drag::{ClipPosition, DropPreview, browser_start, preview_for},
};
pub(super) use cell_transfer::CellTransfer;
use gpui::{Context, Div, Modifiers, Pixels, Point, Stateful, prelude::*};
use hex_project::{
    BeatTime, ClipCommand, ClipGroupContent, ClipId, Command, ElementColor, SceneId, TrackId,
};
use hex_session::service::Request;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ConsoleClipDrag {
    pub(super) generation: u64,
    pub(super) revision: u64,
    pub(super) source_track: TrackId,
    pub(super) scene: SceneId,
    pub(super) clip: ClipId,
}

pub(super) struct PendingConsoleClipDrop {
    drag: ConsoleClipDrag,
    start: BeatTime,
    pub(super) preview: DropPreview,
}

impl EditorView {
    pub(super) fn console_clip_drag_source(
        &self,
        cell: Stateful<Div>,
        drag: ConsoleClipDrag,
        name: String,
        color: ElementColor,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let entity = cx.entity();
        cell.on_drag(drag, move |drag, _, _, cx| {
            entity.update(cx, |view, cx| {
                let block = view
                    .selected_cell_block()
                    .filter(|b| b.contains(drag.source_track, drag.scene));
                view.session_grid.drag_members = match (block, view.state.as_ref()) {
                    (Some(block), Some(state)) => block.clips(&state.project).into_iter().collect(),
                    _ => std::collections::BTreeSet::from([drag.clip]),
                };
                view.session_grid.active_clip_drag = Some(*drag);
                view.session_grid.clip_drag_preview = None;
                cx.notify();
            });
            cx.new(|_| ConsoleSceneDragGhost {
                name: name.clone(),
                color,
            })
        })
    }

    fn resolve_console_clip_drop(
        &self,
        drag: ConsoleClipDrag,
        pointer: Point<Pixels>,
        modifiers: Modifiers,
    ) -> Option<(BeatTime, DropPreview)> {
        if self.mode != EditorMode::Arrangement
            || self.session_grid.active_clip_drag != Some(drag)
            || drag.generation != self.project_generation
            || self.edit_pending()
            || self.has_blocking_overlay()
            || self.any_recording_blocks_edits()
        {
            return None;
        }
        let state = self
            .state
            .as_ref()
            .filter(|state| state.revision == drag.revision)?;
        let x = f32::from(pointer.x);
        let y = f32::from(pointer.y);
        let (track, lane) = self.hovered_drag_target(x, y)?;
        let viewport = self.visible_viewport(state.timeline_frames);
        let frame = browser_start(
            &state.project,
            viewport.start,
            viewport.length,
            self.timeline_nav
                .snap_grid
                .with_platform_modifier(modifiers.secondary()),
            x,
            lane,
        )?;
        let start = state.project.tempo_map().frame_to_beat(frame).ok()?;
        let placement = state
            .project
            .preview_console_clip_in_arrangement(
                drag.source_track,
                drag.scene,
                drag.clip,
                track,
                start,
            )
            .ok()?;
        let position = match placement.content {
            ClipGroupContent::Audio(clip) => ClipPosition::Audio {
                start: clip.start(),
                duration: clip.duration(),
            },
            ClipGroupContent::Midi(clip) => ClipPosition::Midi {
                start: clip.start(),
                length: clip.length(),
            },
        };
        Some((start, preview_for(&state.project, track, position)?))
    }

    pub(super) fn hover_console_clip(
        &mut self,
        drag: ConsoleClipDrag,
        pointer: Point<Pixels>,
        modifiers: Modifiers,
    ) -> bool {
        let preview = self
            .resolve_console_clip_drop(drag, pointer, modifiers)
            .map(|(_, preview)| preview);
        let changed = self.session_grid.clip_drag_preview != preview;
        self.session_grid.clip_drag_preview = preview;
        changed
    }

    pub(super) fn clear_console_clip_drag(&mut self, drag: ConsoleClipDrag) {
        if self.session_grid.active_clip_drag == Some(drag) {
            self.session_grid.active_clip_drag = None;
            self.session_grid.drag_members.clear();
            self.session_grid.clip_drag_preview = None;
        }
    }

    pub(super) fn drop_console_clip(
        &mut self,
        drag: ConsoleClipDrag,
        pointer: Point<Pixels>,
        modifiers: Modifiers,
    ) {
        let target = self.resolve_console_clip_drop(drag, pointer, modifiers);
        self.clear_console_clip_drag(drag);
        let Some((start, preview)) = target else {
            return;
        };
        let request = Request::MoveExistingClips {
            project_generation: drag.generation,
            revision: drag.revision,
            command: Command::from(ClipCommand::CopyConsoleClipToArrangement {
                source_track: drag.source_track,
                scene: drag.scene,
                clip: drag.clip,
                track: preview.target_track,
                start,
            }),
        };
        self.session_grid.pending_clip_drop = Some(PendingConsoleClipDrop {
            drag,
            start,
            preview,
        });
        if !self.enqueue(request) {
            self.retire_console_clip_drop();
        }
    }

    pub(super) fn console_clip_drop_matches(&self, request: &Request) -> bool {
        if let Some(transfer) = &self.session_grid.pending_cell_transfer {
            return transfer.matches(request);
        }
        let Some(pending) = &self.session_grid.pending_clip_drop else {
            return false;
        };
        let Request::MoveExistingClips {
            project_generation,
            revision,
            command,
        } = request
        else {
            return false;
        };
        *project_generation == pending.drag.generation
            && *revision == pending.drag.revision
            && matches!(command.as_clip(), Some(ClipCommand::CopyConsoleClipToArrangement {
                source_track, scene, clip, track, start,
            }) if *source_track == pending.drag.source_track && *scene == pending.drag.scene
                && *clip == pending.drag.clip && *track == pending.preview.target_track
                && *start == pending.start)
    }

    pub(super) fn cancel_held_console_clip_drag(&mut self) -> bool {
        self.session_grid.drag_members.clear();
        let had_drag = self.session_grid.active_clip_drag.take().is_some();
        self.session_grid.clip_drag_preview = None;
        self.session_grid.cell_marquee.take().is_some() || had_drag
    }

    pub(super) fn displayed_console_clip_drop(&self) -> Option<DropPreview> {
        if let Some(drop) = &self.session_grid.pending_clip_drop {
            return (drop.drag.generation == self.project_generation).then_some(drop.preview);
        }
        let drag = self.session_grid.active_clip_drag?;
        if drag.generation == self.project_generation
            && self.state.as_ref()?.revision == drag.revision
        {
            self.session_grid.clip_drag_preview
        } else {
            None
        }
    }

    pub(super) fn retire_console_clip_drop(&mut self) -> bool {
        self.session_grid.pending_clip_drop.take().is_some()
            | self.session_grid.pending_cell_transfer.take().is_some()
    }
}
