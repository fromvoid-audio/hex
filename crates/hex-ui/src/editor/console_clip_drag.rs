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
    BeatTime, ClipCommand, ClipGroupContent, ClipId, Command, ConsolePlacement, ElementColor,
    SceneId, SessionColumnTarget, TrackId,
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
    placements: Vec<ConsolePlacement>,
    preview: ConsolePreview,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct ConsolePreview {
    pub(super) clip: DropPreview,
    pub(super) insertion: Option<(f32, f32)>,
    pub(super) with_chain: bool,
}

struct ArrangementDrop {
    placements: Vec<ConsolePlacement>,
    target: SessionColumnTarget,
    group: Option<TrackId>,
    preview: ConsolePreview,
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
    ) -> Option<ArrangementDrop> {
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
        let project = &state.project;
        let (track, lane, gap, group) =
            if let Some((before, lane, line)) = self.painted_track_insertion_target(x, y) {
                (drag.source_track, lane, Some((before, line)), None)
            } else {
                let (id, lane) = self.hovered_drag_target(x, y)?;
                (id, lane, None, project.track(id)?.is_group().then_some(id))
            };
        let inserting = gap.is_some() || group.is_some();
        let with_chain = gap.is_some() && modifiers.alt;
        let before = gap.and_then(|(id, _)| id);
        let target = if with_chain {
            SessionColumnTarget::WithChain {
                before,
                setups: None,
            }
        } else if inserting {
            SessionColumnTarget::Insert {
                before,
                initial_gain: Some(self.settings.track_defaults.captured_gain().ok()?),
            }
        } else {
            SessionColumnTarget::Existing
        };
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
        let members = &self.session_grid.drag_members;
        if !members.contains(&drag.clip) {
            return None;
        }
        let mut placements = Vec::with_capacity(members.len());
        let mut picked = None;
        let columns = self
            .timeline_nav
            .arrangement_focus
            .projection
            .console_indices
            .iter()
            .filter_map(|&i| project.tracks().get(i))
            .filter(|t| !t.is_group() && !t.is_drum_pad())
            .map(|t| t.id())
            .collect::<Vec<_>>();
        let lanes = self
            .arrangement_track_indices()
            .iter()
            .filter_map(|&i| project.tracks().get(i))
            .filter(|t| !t.is_group() && !t.is_drum_pad())
            .map(|t| t.id())
            .collect::<Vec<_>>();
        let cells = project
            .session_cells()
            .iter()
            .filter(|c| {
                c.content()
                    .clip_id()
                    .is_some_and(|id| members.contains(&id))
            })
            .collect::<Vec<_>>();
        if cells.len() != members.len() {
            return None;
        }
        let starts = scene_starts(project, drag.scene, start, &cells)?;
        for cell in cells {
            let source = cell.track();
            let clip = cell.content().clip_id()?;
            let start = *starts.get(&cell.scene())?;
            let dest = if inserting || source == drag.source_track {
                if inserting { source } else { track }
            } else {
                let base = lanes.iter().position(|&id| id == track)?;
                let origin = columns.iter().position(|&id| id == drag.source_track)?;
                let col = columns.iter().position(|&id| id == source)?;
                *lanes.get(base.checked_add(col)?.checked_sub(origin)?)?
            };
            if project.track(dest)?.is_frozen() || project.track(source)?.is_frozen() {
                return None;
            }
            let placement = project
                .preview_console_clip_in_arrangement(source, cell.scene(), clip, dest, start)
                .ok()?;
            placements.push(ConsolePlacement {
                source_track: source,
                scene: cell.scene(),
                clip,
                track: dest,
                start,
            });
            if clip == drag.clip {
                picked = Some(placement);
            }
        }
        let position = match picked?.content {
            ClipGroupContent::Audio(clip) => ClipPosition::Audio {
                start: clip.start(),
                duration: clip.duration(),
            },
            ClipGroupContent::Midi(clip) => ClipPosition::Midi {
                start: clip.start(),
                length: clip.length(),
            },
        };
        let clip = preview_for(project, track, position)?;
        let insertion = gap.map(|(_, line)| {
            let fraction =
                (clip.start_frame as f64 - viewport.start as f64) / viewport.length as f64;
            (line, lane.left + lane.width * fraction as f32)
        });
        Some(ArrangementDrop {
            placements,
            target,
            group,
            preview: ConsolePreview {
                clip,
                insertion,
                with_chain,
            },
        })
    }

    pub(super) fn hover_console_clip(
        &mut self,
        drag: ConsoleClipDrag,
        pointer: Point<Pixels>,
        modifiers: Modifiers,
    ) -> bool {
        let preview = self
            .resolve_console_clip_drop(drag, pointer, modifiers)
            .map(|drop| drop.preview);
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
        let Some(ArrangementDrop {
            placements,
            target,
            group,
            preview,
        }) = target
        else {
            return;
        };
        let request = Request::MoveExistingClips {
            project_generation: drag.generation,
            revision: drag.revision,
            command: Command::from(ClipCommand::PlaceConsoleSelection {
                placements: placements.clone(),
                target,
                group,
            }),
        };
        self.session_grid.pending_clip_drop = Some(PendingConsoleClipDrop {
            drag,
            placements,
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
            && matches!(command.as_clip(), Some(ClipCommand::PlaceConsoleSelection {placements,..}) if placements==&pending.placements)
    }

    pub(super) fn cancel_held_console_clip_drag(&mut self) -> bool {
        self.session_grid.drag_members.clear();
        let had_drag = self.session_grid.active_clip_drag.take().is_some();
        self.session_grid.clip_drag_preview = None;
        self.session_grid.cell_marquee.take().is_some() || had_drag
    }

    pub(super) fn displayed_console_clip_drop(&self) -> Option<ConsolePreview> {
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

    // The receipt identifies the first new lane. Compare the two revisions
    // before installing the new state to retain the other inserted lanes too.
    pub(super) fn reveal_console_placement(
        &mut self,
        project: &hex_project::Project,
        first: TrackId,
    ) {
        let Some(previous) = self.state.as_ref() else {
            return;
        };
        let created = project
            .tracks()
            .iter()
            .filter(|t| !t.is_drum_pad() && previous.project.track(t.id()).is_none())
            .collect::<Vec<_>>();
        let focus = &mut self.timeline_nav.arrangement_focus;
        if focus
            .projection
            .tag_filter()
            .is_some_and(|tag| created.iter().any(|t| !t.has_tag(tag)))
        {
            focus.projection.set_tag_filter(None);
        }
        for t in created {
            focus.reveal_created_track(t.id());
        }
        let mut parent = project.track(first).and_then(|t| t.parent_group());
        while let Some(group) = parent {
            if focus.projection.folded(group) {
                focus.projection.toggle_fold(group);
            }
            parent = project.track(group).and_then(|t| t.parent_group());
        }
        self.tracks.layout.pending_reveal_track = Some(first);
    }
    pub(super) fn retire_console_clip_drop(&mut self) -> bool {
        self.session_grid.pending_clip_drop.take().is_some()
            | self.session_grid.pending_cell_transfer.take().is_some()
    }
}

// Stack successive scenes in time. Keep empty rows and the longest playing
// member of each row, and anchor the scene that was actually grabbed.
fn scene_starts(
    project: &hex_project::Project,
    scene: SceneId,
    start: BeatTime,
    cells: &[&hex_project::SessionCell],
) -> Option<std::collections::BTreeMap<SceneId, BeatTime>> {
    let rows = project.scenes();
    let index = |id| rows.iter().position(|s| s.id() == id);
    let anchor = index(scene)?;
    let mut first = anchor;
    let mut last = anchor;
    for cell in cells {
        let i = index(cell.scene())?;
        first = first.min(i);
        last = last.max(i);
    }
    let mut starts = std::collections::BTreeMap::from([(scene, start)]);
    let mut at = start;
    for row in rows[first..anchor].iter().rev() {
        let duration = project
            .console_scene_copy_end(row.id(), BeatTime::ZERO)
            .ok()?;
        at = BeatTime::from_raw(at.raw().checked_sub(duration.raw())?);
        starts.insert(row.id(), at);
    }
    at = start;
    for pair in rows[anchor..=last].windows(2) {
        at = project.console_scene_copy_end(pair[0].id(), at).ok()?;
        starts.insert(pair[1].id(), at);
    }
    Some(starts)
}
