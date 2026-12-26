//! Section pointer gesture lifecycle (begin, update, finish, cancel, launch).
use super::super::*;

impl EditorView {
    pub(in crate::editor::arrangement_sections) fn section_launch_action(
        &self,
        id: SectionId,
        color: ElementColor,
        queued: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let generation = self.project_generation;
        let focus = self
            .timeline_nav
            .sections
            .launch_focus
            .borrow_mut()
            .entry(id)
            .or_insert_with(|| cx.focus_handle().tab_index(0).tab_stop(true))
            .clone();
        let click_focus = focus.clone();
        let inset = px(crate::editor::section_launch::ACTION_LEFT);
        div()
            .id(("section-launch", id.value()))
            .debug_selector(move || format!("section-launch-{}", id.value()))
            .absolute()
            .left(inset)
            .top(px(crate::editor::section_launch::ACTION_TOP))
            .size(px(crate::editor::section_launch::ACTION_SIZE))
            .flex()
            .items_center()
            .text_size(px(10.0))
            .line_height(px(12.0))
            .cursor(self.arrangement_tool_pointer_cursor(gpui::CursorStyle::PointingHand))
            // Paint up to the seam without covering its resize target.
            .child(
                div()
                    .ml(-inset)
                    .child(crate::editor::arrangement_seek::launch_triangle(
                        queued,
                        "queued-scene-launch",
                        Some((
                            theme::element_colors(active_theme, color).accent,
                            "scene-play-outline",
                        )),
                    )),
            )
            .track_focus(&focus)
            .key_context("hex_section_launch")
            .focus(move |style| {
                style
                    .border_b_1()
                    .border_color(rgb(active_theme.color(theme::PaletteRole::Text)))
            })
            .tooltip(|_, cx| {
                cx.new(|_| crate::editor::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: "play from scene · hold w to loop".into(),
                })
                .into()
            })
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |view, _, window, cx| {
                cx.stop_propagation();
                if generation == view.project_generation
                    && view.sections_available()
                    && !view.timeline_nav.sections.held()
                {
                    click_focus.focus(window);
                    let looped = view.use_section_loop_key();
                    view.launch_section(id, looped);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(
                move |view, _: &crate::editor::section_launch::ActivateSectionLaunch, _, cx| {
                    cx.stop_propagation();
                    if generation == view.project_generation
                        && view.sections_available()
                        && !view.timeline_nav.sections.held()
                    {
                        view.launch_section(id, false);
                        cx.notify();
                    }
                },
            ))
    }

    pub(in crate::editor) fn begin_section_pointer(
        &mut self,
        x: f32,
        y: f32,
        double: bool,
        modifiers: gpui::Modifiers,
        cx: &Context<Self>,
    ) -> bool {
        let intent = RectangleSelectionPolicy::Section.intent(modifiers);
        let extend = intent != RectangleSelection::Replace;
        let edit = section_input::EditModifiers::from(modifiers);
        let free = edit.invert_snap;
        let marker_only = edit.marker_only;
        let launch_eligible = self.timeline_nav.section_autoplay
            && !double
            && !extend
            && !marker_only
            && !free
            && !modifiers.alt;
        // This capture also sees clicks on track headers and the focus toggle.
        // Let their focus owners finish before reconciliation decides whether
        // to clear section selection; an armed filter retains its driving IDs.
        let Some(anchor) = self.section_pointer(x, y, free) else {
            return false;
        };
        if self.timeline_nav.sections.naming()
            || self.gain_numeric_editing(cx)
            || self.clip_numeric_editing(cx)
            || self.project_tempo_editing(cx)
        {
            return false;
        }

        if !self.section_pointer_available() {
            let hit = self.section_hit(x, y).is_some();
            if hit && !self.sections_idle() {
                self.error = Some(SECTION_BUSY.into());
            }
            return hit;
        }
        let edge = self.section_edge_hit(x, y);
        let Some([_, top, _, height]) = self.section_layout() else {
            return false;
        };
        let id = match edge {
            Some(SectionEdge::Single(id, _)) | Some(SectionEdge::Shared(id, _)) => Some(id),
            None => self.section_hit(x, y),
        };
        let Some(time_range) = section_input::routes_to_time_range(
            edge.is_some(),
            double && id.is_none(),
            y,
            top,
            height,
            CLIP_NAME_HEIGHT,
        ) else {
            return false;
        };
        // Section membership takes precedence over the lower-body range owner,
        // edge resizing and autoplay; Shift never creates a time rectangle here.
        if extend && let Some(id) = id {
            let selection = section_selection::extend(
                self.timeline_nav.sections.selected_ids().to_vec(),
                self.timeline_nav.sections.selected,
                self.timeline_nav.sections.anchor,
                id,
                intent == RectangleSelection::Toggle,
                |anchor, clicked| self.section_range(anchor, clicked),
            );
            self.select_section_metadata(Some(id));
            self.timeline_nav.sections.selected = selection.selected;
            self.timeline_nav.sections.selection = selection.members;
            self.timeline_nav.sections.anchor = Some(selection.anchor);
            self.timeline_nav.sections.cursor = None;
            self.cancel_section_pointer();
            self.interaction.suppress_cursor_click = true;
            return true;
        }
        if time_range {
            // Do not start a competing capture. Main's existing range receiver
            // sees this same press next (including in empty projects): drags
            // keep canonical all-track scope, while a stationary release places
            // the section cursor.
            self.retire_section_pointer_context_for_range();
            return false;
        }
        if !double && id.is_none() && self.main_time_range_grab(x, y).is_some() {
            return false;
        }
        // The visible handle of a scene range wins over the headers under it.
        let scene_span = (!double && !extend && edge.is_none())
            .then(|| self.scene_time_grab(x, y))
            .flatten();
        let Some(state) = self.state.as_ref() else {
            return false;
        };

        if scene_span.is_none() {
            self.timeline_nav.sections.cursor = Some(SectionCursor {
                beat: anchor,
                generation: self.project_generation,
                revision: state.revision,
            });
        }
        if id.is_none() && !double && scene_span.is_none() {
            if !extend
                || !(self.interaction.time_selection_project_scope
                    || self.scene_time_range().is_some())
            {
                self.select_section_metadata(None);
            }
            // The Main range receiver also owns empty projects. A stationary
            // point still uses this lane cursor for section shortcuts.
            return false;
        }
        let viewport = self.visible_viewport(state.timeline_frames);
        let Some(layout) = self.section_layout() else {
            return false;
        };
        let mut original = id
            .and_then(|id| state.project.arrangement_section(id))
            .map(Marker::from);
        let mode = if let Some((start, end)) = scene_span {
            Mode::SceneTime { start, end }
        } else if let Some(SectionEdge::Shared(left, right)) = edge {
            if marker_only {
                Mode::End(left)
            } else {
                Mode::Shared {
                    left,
                    right,
                    marker_only: false,
                }
            }
        } else if let (Some(_marker), Some(id)) = (&original, id) {
            if edge == Some(SectionEdge::Single(id, hex_project::TrimEdge::Left)) {
                if marker_only {
                    Mode::Start(id)
                } else {
                    Mode::ContentStart(id)
                }
            } else if edge == Some(SectionEdge::Single(id, hex_project::TrimEdge::Right)) {
                if marker_only {
                    Mode::End(id)
                } else {
                    Mode::ContentEnd(id)
                }
            } else if marker_only {
                Mode::Move(id)
            } else {
                Mode::Reorder(id)
            }
        } else {
            Mode::Paint
        };
        if matches!(mode, Mode::Paint) {
            let (name, color) = section_appearance::new_marker(&state.project);
            original = Some(Marker {
                id: None,
                name,
                color,
                start: anchor,
                end: anchor,
            });
        }
        let display = Display {
            markers: state
                .project
                .arrangement_sections()
                .iter()
                .map(Marker::from)
                .collect(),
            tempo: state.project.shared_tempo_map(),
            pointer_hover: None,
            held: [None; 2],
            marker_only: mode.marker_only(),
            drop_feedback: None,
        };
        let part = match edge {
            Some(SectionEdge::Shared(..)) => RectanglePart::Seam,
            Some(SectionEdge::Single(_, edge)) => crate::editor::drag::rectangle_part(Some(edge)),
            None => RectanglePart::Body,
        };
        let Some(capture) = RectangleCapture::begin((self.project_generation, id), part, x, true)
        else {
            return false;
        };
        self.timeline_nav.sections.gesture = Some(Gesture {
            launch_eligible,
            generation: self.project_generation,
            revision: state.revision,
            viewport,
            snap: self.timeline_nav.snap_grid,
            layout,
            anchor,
            last_pointer: (x, y),
            capture,
            original,
            mode,
            display,
            command: None,
            gap_appearance: None,
        });
        if scene_span.is_none() {
            self.select_section_metadata(id);
        }
        self.status = if scene_span.is_some() {
            shortcut!(
                "scene range drag · clips stay in place · ",
                option,
                " copies · ",
                command,
                " toggles snap"
            )
        } else if matches!(mode, Mode::Reorder(_)) {
            shortcut!(
                "scene drag · insert or replace song content · ",
                option,
                " copies · ",
                option,
                "-",
                command,
                " edits markers only · ",
                command,
                " toggles snap"
            )
        } else if matches!(
            mode,
            Mode::ContentStart(_)
                | Mode::ContentEnd(_)
                | Mode::Shared {
                    marker_only: false,
                    ..
                }
        ) {
            shortcut!(
                "scene resize · crossed time becomes empty · ",
                option,
                "-",
                command,
                " preserves music"
            )
        } else {
            "scene marker edit · musical content stays in place"
        }
        .into();
        self.update_section_pointer(x, y, modifiers);
        true
    }
    pub(in crate::editor) fn update_section_pointer(
        &mut self,
        x: f32,
        y: f32,
        modifiers: gpui::Modifiers,
    ) -> bool {
        let edit = section_input::EditModifiers::from(modifiers);
        let free = edit.invert_snap;
        let Some(mut g) = self.timeline_nav.sections.gesture.take() else {
            return false;
        };
        if !self.section_current(&g) || self.section_layout().is_none() {
            return true;
        }
        if edit.marker_only {
            // One-way marker intent prevents releasing Option-Command from unexpectedly
            // turning a preview into a destructive song-content permutation.
            g.mode = match g.mode {
                Mode::Reorder(id) => Mode::Move(id),
                Mode::ContentStart(id) => Mode::Start(id),
                Mode::ContentEnd(id) => Mode::End(id),
                Mode::Shared { left, .. } => Mode::End(left),
                mode => mode,
            };
            g.launch_eligible = false;
        }
        if edit.copy_content || edit.invert_snap {
            g.launch_eligible = false;
        }
        if g.capture.update(x).is_none() {
            self.timeline_nav.sections.gesture = Some(g);
            return true;
        }
        let beat = if let Some(beat) = self.section_pointer(x, y, free) {
            g.last_pointer = (x, y);
            beat
        } else if let Some(beat) = self.section_pointer(g.last_pointer.0, g.last_pointer.1, free) {
            // Captured input may finish over the browser or another panel. Keep
            // the last admitted geometry, but still apply live modifier intent.
            beat
        } else {
            self.timeline_nav.sections.gesture = Some(g);
            return true;
        };
        g.command = None;
        let Some(state) = self.state.as_ref() else {
            return true;
        };
        let canonical_markers = || {
            state
                .project
                .arrangement_sections()
                .iter()
                .map(Marker::from)
                .collect()
        };
        g.display = Display {
            markers: Vec::new(),
            tempo: state.project.shared_tempo_map(),
            pointer_hover: None,
            held: [None; 2],
            marker_only: g.mode.marker_only(),
            drop_feedback: None,
        };
        match g.mode {
            Mode::Reorder(id) => {
                // Interior destinations retain stable edges. Beyond the end,
                // the absolute pointer uses the grid. A click never moves music.
                let raw_beat = self
                    .section_pointer(g.last_pointer.0, g.last_pointer.1, true)
                    .unwrap_or(beat);
                if g.capture.displaced(4.0) {
                    match crate::section_hit::drop_edge_frames(g.viewport.length, g.layout[2])
                        .and_then(|edge_frames| {
                            section_reorder::drop_preview(
                                &state.project,
                                id,
                                raw_beat,
                                beat,
                                edit.copy_content,
                                edge_frames,
                                &mut g.gap_appearance,
                            )
                        }) {
                        Ok(Some(preview)) => {
                            g.display.markers =
                                preview.sections().iter().map(Marker::from).collect();
                            g.display.tempo = preview.shared_tempo_map();
                            g.display.drop_feedback =
                                preview.feedback().map(|feedback| DropDisplay {
                                    feedback,
                                    tempo: state.project.shared_tempo_map(),
                                });
                            g.command = Some(preview.command);
                        }
                        Ok(None) => {}
                        Err(error) => self.error = Some(error.to_string().into()),
                    }
                }
            }
            Mode::SceneTime { start, end } => {
                if g.capture.displaced(4.0) {
                    match self
                        .scene_time_drag_command((start, end), g.anchor, beat, modifiers.alt)
                        .and_then(|command| {
                            let Some(command) = command else {
                                return Ok(None);
                            };
                            let preview =
                                state.project.preview_arrangement_section_edit(&command)?;
                            Ok(Some((command, preview)))
                        }) {
                        Ok(Some((command, preview))) => {
                            g.display.markers =
                                preview.sections().iter().map(Marker::from).collect();
                            g.command = Some(command);
                        }
                        Ok(None) => {}
                        Err(error) => self.error = Some(error.to_string().into()),
                    }
                }
            }
            Mode::Move(id) => {
                if g.capture.displaced(4.0)
                    && let Some(marker) = &g.original
                {
                    let delta = i128::from(beat.raw()) - i128::from(g.anchor.raw());
                    let Ok(start) = u64::try_from(i128::from(marker.start.raw()) + delta) else {
                        g.display.markers = canonical_markers();
                        self.timeline_nav.sections.gesture = Some(g);
                        return true;
                    };
                    let start = BeatTime::from_raw(start);
                    if start != marker.start {
                        let command = Command::from(
                            hex_project::SectionCommand::MoveArrangementSectionMarker {
                                section: id,
                                start,
                            },
                        );
                        match state.project.preview_arrangement_section_edit(&command) {
                            Ok(preview) => {
                                g.display.markers =
                                    preview.sections().iter().map(Marker::from).collect();
                                g.display.tempo = preview.shared_tempo_map();
                                g.command = Some(command);
                            }
                            Err(error) => self.error = Some(error.to_string().into()),
                        }
                    }
                }
            }
            Mode::Shared {
                left,
                right,
                marker_only,
            } => {
                if g.capture.displaced(4.0) {
                    let edit = section_resize::Edit::Shared {
                        left,
                        right,
                        boundary: beat,
                        marker_only,
                    };
                    match section_resize::preview(&state.project, edit) {
                        Ok(preview) => {
                            g.display.markers =
                                preview.sections().iter().map(Marker::from).collect();
                            g.display.tempo = preview.shared_tempo_map();
                            g.command = Some(preview.command);
                        }
                        Err(error) => self.error = Some(error.to_string().into()),
                    }
                }
            }
            Mode::ContentStart(id) | Mode::ContentEnd(id) => {
                if g.capture.displaced(4.0)
                    && let Some(marker) = &g.original
                {
                    let edge = if matches!(g.mode, Mode::ContentStart(_)) {
                        hex_project::TrimEdge::Left
                    } else {
                        hex_project::TrimEdge::Right
                    };
                    if beat
                        != match edge {
                            hex_project::TrimEdge::Left => marker.start,
                            hex_project::TrimEdge::Right => marker.end,
                        }
                    {
                        let edit = section_resize::Edit::Content {
                            section: id,
                            edge,
                            boundary: beat,
                        };
                        match section_resize::preview(&state.project, edit) {
                            Ok(preview) => {
                                g.display.markers =
                                    preview.sections().iter().map(Marker::from).collect();
                                g.display.tempo = preview.shared_tempo_map();
                                g.command = Some(preview.command);
                            }
                            Err(error) => self.error = Some(error.to_string().into()),
                        }
                    }
                }
            }
            Mode::Start(id) | Mode::End(id) => {
                if g.capture.displaced(4.0)
                    && let Some(marker) = &g.original
                {
                    let edge = if matches!(g.mode, Mode::Start(_)) {
                        hex_project::TrimEdge::Left
                    } else {
                        hex_project::TrimEdge::Right
                    };
                    let original_boundary = if edge == hex_project::TrimEdge::Left {
                        marker.start
                    } else {
                        marker.end
                    };
                    if beat != original_boundary {
                        let edit = section_resize::Edit::Marker {
                            section: id,
                            edge,
                            boundary: beat,
                        };
                        match section_resize::preview(&state.project, edit) {
                            Ok(preview) => {
                                g.display.markers =
                                    preview.sections().iter().map(Marker::from).collect();
                                g.command = Some(preview.command);
                            }
                            Err(error) => self.error = Some(error.to_string().into()),
                        }
                    }
                }
            }
            Mode::Paint => {
                g.display.markers = canonical_markers();
                let minimum = self
                    .timeline_nav
                    .snap_grid
                    .with_platform_modifier(free)
                    .adjacent_beat(&state.project, g.anchor, g.viewport, g.layout[2], true)
                    .or_else(|| {
                        g.anchor
                            .raw()
                            .checked_add(BeatTime::ONE.raw())
                            .map(BeatTime::from_raw)
                    });
                let Some(minimum) = minimum else {
                    return true;
                };
                let start = beat.min(g.anchor);
                let end = if beat == g.anchor {
                    minimum
                } else {
                    beat.max(g.anchor)
                };
                if start < end
                    && state
                        .project
                        .arrangement_sections()
                        .iter()
                        .all(|s| end <= s.start() || start >= s.end())
                {
                    let Some(appearance) = g.original.as_ref() else {
                        return true;
                    };
                    g.display.markers.push(Marker {
                        id: None,
                        name: appearance.name.clone(),
                        color: appearance.color,
                        start,
                        end,
                    });
                    g.command = Some(Command::from(
                        hex_project::SectionCommand::AddArrangementSection {
                            name: appearance.name.clone(),
                            color: appearance.color,
                            start,
                            end,
                        },
                    ));
                }
            }
        }
        if g.command.is_none() && !matches!(g.mode, Mode::Paint) {
            g.display.markers = canonical_markers();
        }
        g.display.pointer_hover = g
            .display
            .pointer_hover_at(g.viewport, g.layout, g.last_pointer);
        g.display.held = g.mode.held();
        self.timeline_nav.sections.gesture = Some(g);
        true
    }
    pub(in crate::editor) fn finish_section_pointer(
        &mut self,
        x: f32,
        y: f32,
        modifiers: gpui::Modifiers,
    ) -> bool {
        if self.timeline_nav.sections.gesture.is_none() {
            return false;
        }
        self.update_section_pointer(x, y, modifiers);
        let Some(g) = self.timeline_nav.sections.gesture.take() else {
            return true;
        };
        let Some(_released) = g.capture.finish(x) else {
            return true;
        };
        self.interaction.suppress_cursor_click = true;
        if self.section_current(&g) {
            if let Some(command) = g.command {
                if self.timeline_nav.sections.pending.is_some() {
                    self.timeline_nav.sections.queued = Some(Queued {
                        generation: g.generation,
                        command,
                        display: Some(g.display),
                    });
                    self.status = "scene edit queued · applies after the current edit".into();
                } else {
                    self.submit_section(command, g.display, g.generation, g.revision);
                }
            } else if !g.capture.displaced(4.0) {
                let scene = match g.mode {
                    Mode::Reorder(id) => Some(id),
                    Mode::SceneTime { .. } => {
                        // A plain click still selects the header under the range.
                        let (_, id) = g.capture.key;
                        self.timeline_nav.sections.cursor = Some(SectionCursor {
                            beat: g.anchor,
                            generation: g.generation,
                            revision: g.revision,
                        });
                        self.select_section_metadata(id);
                        id
                    }
                    _ => None,
                };
                if g.launch_eligible
                    && let Some(id) = scene
                {
                    self.launch_arrangement_section(id);
                }
            }
        }
        true
    }
    pub(in crate::editor) fn cancel_section_pointer(&mut self) -> bool {
        let gesture = self.timeline_nav.sections.gesture.take().is_some();
        let scene_drag = self.timeline_nav.sections.scene_drag.take().is_some();
        gesture || scene_drag
    }
}
