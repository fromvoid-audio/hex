//! Section lane element rendering (headers, chamfered fills, drop indicators and rename inputs).
use super::*;
use crate::editor::section_launch::{ACTION_LEFT, ACTION_SIZE, action_bounds};

fn header_edge(part: RectanglePart, width: f32) -> gpui::Div {
    hex_widgets::rectangle_edge(part, width, 0.0)
        .h(px(CLIP_NAME_HEIGHT))
        .max_h(relative(1.0))
}

impl EditorView {
    pub(in crate::editor) fn section_elements(
        &self,
        viewport: Viewport,
        scale: f32,
        window: &Window,
        cx: &mut Context<Self>,
        coverage: Option<&crate::section_surface::SectionCoverage>,
    ) -> Vec<AnyElement> {
        let active_theme = theme::ActiveTheme::get(cx);
        let Some(state) = self.state.as_ref() else {
            return Vec::new();
        };
        let Some(limit) = viewport.end() else {
            return Vec::new();
        };
        if viewport.length == 0 {
            return Vec::new();
        }
        let coverage = coverage.filter(|_| {
            self.timeline_nav.sections.ahead.is_none()
                && self.timeline_nav.sections.pending.is_none()
                && self.timeline_nav.sections.queued.is_none()
                && self.timeline_nav.sections.gesture.is_none()
                && self.timeline_nav.sections.scene_drag.is_none()
                && self.timeline_nav.sections.name.is_none()
        });
        let canonical;
        let mut marker_offset = 0;
        let scene_preview;
        let (display, preview_state, drag_gesture) = if let Some(g) = self
            .timeline_nav
            .sections
            .gesture
            .as_ref()
            .filter(|g| self.section_current(g))
        {
            (&g.display, None, Some(g))
        } else if let Some(queued_display) = self
            .timeline_nav
            .sections
            .queued
            .as_ref()
            .filter(|q| q.generation == self.project_generation)
            .and_then(|q| q.display.as_ref())
        {
            (
                queued_display,
                self.timeline_nav
                    .sections
                    .pending
                    .as_ref()
                    .and_then(|p| p.layout.as_deref()),
                None,
            )
        } else if let Some(p) = self
            .timeline_nav
            .sections
            .ahead
            .as_ref()
            .filter(|p| p.layout.is_some())
            .or(self.timeline_nav.sections.pending.as_ref())
        {
            (&p.display, p.layout.as_deref(), None)
        } else if let Some(preview) = self.console_scene_drag_preview_display() {
            scene_preview = preview;
            (&scene_preview, None, None)
        } else {
            let sections = state.project.arrangement_sections();
            let range = visible_markers(sections, state.project.tempo_map(), viewport.start, limit);
            marker_offset = range.start;
            canonical = Display {
                markers: sections[range].iter().map(Marker::from).collect(),
                tempo: state.project.shared_tempo_map(),
                pointer_hover: None,
                held: [None; 2],
                marker_only: false,
                drop_feedback: None,
            };
            (&canonical, None, None)
        };
        let map_state = preview_state.unwrap_or(state.as_ref());
        let hover_marker = (self.timeline_nav.sections.gesture.is_none()
            && self.timeline_nav.sections.pending.is_none()
            && self.timeline_nav.sections.name.is_none()
            && section_input::EditModifiers::from(window.modifiers()).marker_only)
            .then(|| {
                let position = window.mouse_position();
                // Rendering advances the epoch before layout measurement. Hover
                // uses cached paint geometry; admitted input still requires freshness.
                let geometry = self.section_geometry()?;
                let beat = display.pointer_hover_at(
                    viewport,
                    geometry,
                    (position.x.into(), position.y.into()),
                )?;
                match self.section_edge_hit_in(position.x.into(), position.y.into(), geometry) {
                    Some(SectionEdge::Single(id, _)) | Some(SectionEdge::Shared(id, _)) => Some(id),
                    None => display
                        .markers
                        .iter()
                        .find(|m| m.start <= beat && beat < m.end)
                        .and_then(|m| m.id),
                }
            })
            .flatten();
        let mut elements = Vec::new();
        let mut selected_edges = Vec::new();
        for (local_index, m) in display.markers.iter().enumerate() {
            let index = marker_offset + local_index;
            let (Ok(full_start), Ok(full_end)) = (
                display.tempo.beat_to_frame(m.start),
                display.tempo.beat_to_frame(m.end),
            ) else {
                continue;
            };
            let chamfer = if full_end <= limit {
                crate::section_surface::CHAMFER
            } else {
                0.0
            };
            let (start, end) = (full_start.max(viewport.start), full_end.min(limit));
            if end <= start {
                continue;
            }
            let copy_command = self
                .timeline_nav
                .sections
                .gesture
                .as_ref()
                .and_then(|g| g.command.as_ref())
                .or_else(|| {
                    self.timeline_nav
                        .sections
                        .pending
                        .as_ref()
                        .filter(|p| {
                            p.selection_intent_epoch.is_some_and(|epoch| {
                                Some(epoch) == self.interaction.selection_intent_epoch
                            })
                        })
                        .map(|p| &p.command)
                });
            let copy_preview = copy_command.is_some_and(|command| {
                copied_section_source(command).is_some()
                    || matches!(
                        command.as_section(),
                        Some(
                            hex_project::SectionCommand::PasteArrangementSection { .. }
                                | hex_project::SectionCommand::DuplicateArrangementTime { .. }
                                | hex_project::SectionCommand::InsertArrangementTime { .. }
                        )
                    )
            });
            let new_copy = m.id.is_none()
                && copy_command.is_some_and(|command| match command.as_section() {
                    Some(
                        hex_project::SectionCommand::AppendArrangementSectionCopy { start, .. }
                        | hex_project::SectionCommand::InsertArrangementTime { start, .. },
                    ) => m.start == *start,
                    Some(hex_project::SectionCommand::DuplicateArrangementTime { end, .. }) => {
                        m.start == *end
                    }
                    Some(hex_project::SectionCommand::PasteArrangementSection { at, .. }) => {
                        m.start == *at
                    }
                    Some(
                        hex_project::SectionCommand::DuplicateArrangementSectionAt { .. }
                        | hex_project::SectionCommand::ReplaceArrangementSection {
                            copy: true, ..
                        },
                    ) => true,
                    _ => false,
                });
            let canonical_selected = m.id.is_some_and(|id| {
                self.timeline_nav.sections.selection.contains(&id)
                    || self.timeline_nav.sections.selected == Some(id)
            });
            let cursor_focused = m
                .id
                .is_some_and(|id| self.timeline_nav.arrangement_focus.cursor_section() == Some(id));
            let focus_enabled = self.timeline_nav.arrangement_focus.projection.enabled;
            let focused = focus_enabled && canonical_selected;
            let has_cursor_section = self
                .timeline_nav
                .arrangement_focus
                .cursor_section()
                .is_some();
            let focus_dirty = self.arrangement_focus_sweepable_count() > 0;
            let highlighted = if focus_enabled && has_cursor_section {
                cursor_focused
            } else {
                canonical_selected || cursor_focused
            };
            let selected = (copy_preview && new_copy) || (!copy_preview && highlighted);
            let focus_border = if copy_preview {
                theme::SectionFocusBorder::Default
            } else if cursor_focused {
                theme::SectionFocusBorder::ReadyToFilter
            } else if focused {
                if focus_dirty {
                    theme::SectionFocusBorder::FilteredDirty
                } else {
                    theme::SectionFocusBorder::FilteredClean
                }
            } else {
                theme::SectionFocusBorder::Default
            };
            let owned_hover = crate::section_surface::Hover {
                held: display.held,
                pointer: display.pointer_hover,
            }
            .contains(m.id, m.start, m.end);
            let marker_only = (display.marker_only && owned_hover)
                || m.id.is_some_and(|id| hover_marker == Some(id));
            let colors = theme::section_colors(active_theme, m.color, selected, owned_hover);
            let hover = theme::section_colors(active_theme, m.color, selected, true);
            let focus_border_color = theme::section_focus_border_color(active_theme, focus_border);
            let border = focus_border_color.unwrap_or(colors.2);
            let hover_border = focus_border_color.unwrap_or(hover.2);
            let pixel_width = self
                .timeline_caches
                .main_track_lane_bounds
                .map_or(0.0, |lane| {
                    lane.width * ((end - start) as f32 / viewport.length as f32)
                });
            let stroke = 1.0 / scale.max(1.0);
            let has_border = hex_widgets::rectangle_border_width(pixel_width) > 0.0;
            let mut element = crate::section_surface::surface(
                active_theme,
                crate::section_surface::SectionSurfaceSpec {
                    bounds: (
                        (start - viewport.start) as f32 / viewport.length as f32,
                        (end - start) as f32 / viewport.length as f32,
                    ),
                    pixel_width,
                    chamfer,
                    color: m.color,
                    selected,
                    hovered: owned_hover,
                    focus_border,
                    coverage: coverage.cloned(),
                },
            )
                .id(("arrangement-section", index))
                .debug_selector(move || format!("arrangement-section-{index}"))
                .top_0()
                .bottom_0()
                .left_0()
                .w_full()
                .tooltip(|_, cx| {
                    cx.new(|_| crate::editor::waveform::ClipTooltip { kind: crate::tooltips::Kind::Help,
                        name: "header: select/reorder · shift-option-drag to console · click lane: place cursor · body drag: time selection · header edge: resize one · header seam: resize both · option: copy · option-command: markers only · command: snap · shift-click: select range · cmd-shift-click: toggle · g: merge · cmd-x/c/v: cut/copy/paste · cmd-d: duplicate · e: split"
                            .into(),
                    })
                    .into()
                });
            if marker_only {
                element = element.child(
                    crate::section_surface::marker_only_overlay(m.color, chamfer, selected)
                        .debug_selector(move || {
                            format!("arrangement-section-markers-only-{index}")
                        }),
                );
            }
            let mut header = crate::section_surface::header(
                active_theme,
                m.color,
                selected,
                owned_hover,
                CLIP_NAME_HEIGHT,
            )
            .when(marker_only, |header| {
                header.text_color(rgb(active_theme.color(theme::PaletteRole::Text)))
            })
            .id(("arrangement-section-header", index))
            .debug_selector(move || format!("arrangement-section-header-{index}"));
            if let Some(id) = m.id {
                element = element.on_mouse_down(
                    gpui::MouseButton::Right,
                    cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                        view.section_menu(id, event.position, window, cx);
                        cx.stop_propagation();
                    }),
                );
            }
            let name_edit = m.id.and_then(|id| {
                self.timeline_nav
                    .sections
                    .name
                    .as_ref()
                    .filter(|name| name.id == id)
            });
            let mut leading_width = INNER_EDGE_WIDTH;
            if name_edit.is_none() {
                if let Some(id) =
                    m.id.filter(|_| action_bounds(0.0, 0.0, pixel_width).is_some())
                {
                    // Keep the resize cursor off the launch target.
                    leading_width = ACTION_LEFT;
                    header = header
                        .pl(px(leading_width + ACTION_SIZE))
                        .child(self.section_launch_action(id, m.color, cx));
                }
                header = header.child(theme::text(if marker_only {
                    format!("◇ {}", m.name)
                } else {
                    m.name.clone()
                }));
            }
            if name_edit.is_none()
                && let Some(id) = m.id
                && self.sections_available()
            {
                header =
                    self.arrangement_scene_drag_source(header, id, m.name.clone(), m.color, cx);
            }
            if focused {
                element = element.children([crate::section_surface::focus::overlay(
                    m.color,
                    chamfer,
                    focus_border,
                )
                .debug_selector(move || format!("arrangement-section-focus-hatch-{index}"))]);
            }
            let (section_range, preview_viewport) = section_preview_span(
                map_state,
                display,
                drag_gesture,
                m,
                new_copy,
                (full_start, full_end),
                (start, end),
            );
            element = element
                .child(super::arrangement_map::section(
                    self,
                    map_state,
                    section_range,
                    preview_viewport,
                    chamfer,
                ))
                .child(header);
            if let Some(name) = name_edit {
                // Name editing keeps its existing full-size native field; held
                // pointer/range captures are disabled for its entire lifetime.
                element = element.children([name.input.clone()]);
            }
            element = element
                .child(header_edge(RectanglePart::Leading, leading_width))
                .child(header_edge(RectanglePart::Trailing, INNER_EDGE_WIDTH));
            elements.push(
                crate::editor::clip_boundary::clip_boundary_shell(
                    element,
                    crate::editor::clip_boundary::BoundaryShell {
                        left: (start - viewport.start) as f32 / viewport.length as f32,
                        width: (end - start) as f32 / viewport.length as f32,
                        stroke,
                        color: border,
                        hover: hover_border,
                        visible: true,
                        native_leading: has_border && (selected || owned_hover),
                        bottom_inset: chamfer,
                    },
                    move || format!("arrangement-section-trailing-{index}"),
                )
                .into_any_element(),
            );
            if selected {
                selected_edges.push(
                    div()
                        .debug_selector(move || {
                            format!("arrangement-section-selected-trailing-{index}")
                        })
                        .absolute()
                        .top_0()
                        .bottom(px(chamfer))
                        .left(relative(
                            (end - viewport.start) as f32 / viewport.length as f32,
                        ))
                        .w(px(stroke))
                        .bg(rgb(border))
                        .into_any_element(),
                );
            }
        }
        elements.extend(selected_edges);
        for pair in display.markers.windows(2) {
            if pair[0].end != pair[1].start {
                continue;
            }
            let Ok(frame) = display.tempo.beat_to_frame(pair[0].end) else {
                continue;
            };
            if frame < viewport.start || frame > limit {
                continue;
            }
            elements.push(
                header_edge(RectanglePart::Seam, 2.0 * SHARED_EDGE_RADIUS)
                    .debug_selector(|| "section-shared-edge".into())
                    .left(relative(
                        (frame - viewport.start) as f32 / viewport.length as f32,
                    ))
                    .ml(px(-SHARED_EDGE_RADIUS))
                    .into_any_element(),
            );
        }
        if self.timeline_nav.sections.gesture.is_none()
            && self.timeline_nav.sections.pending.is_none()
            && self.timeline_nav.sections.name.is_none()
            && self.normalized_time_selection().is_none()
            && let Some(cursor) =
                self.timeline_nav.sections.cursor.filter(|c| {
                    c.generation == self.project_generation && c.revision == state.revision
                })
            && let Ok(frame) = state.project.tempo_map().beat_to_frame(cursor.beat)
            && let Some(fraction) = viewport.fraction(frame)
        {
            elements.push(
                div()
                    .debug_selector(|| "section-edit-cursor".into())
                    .absolute()
                    .top(px(1.0))
                    .bottom(px(1.0))
                    .left(relative(fraction))
                    .w(px(1.0))
                    .bg(rgb(active_theme.color(theme::PaletteRole::Text)))
                    .into_any_element(),
            );
        }
        if let Some(drop) = &display.drop_feedback {
            let fraction = |beat| {
                drop.tempo.beat_to_frame(beat).ok().map(|frame| {
                    (frame as f64 - viewport.start as f64) as f32 / viewport.length as f32
                })
            };
            match drop.feedback {
                section_reorder::DropFeedback::Insert(at) => {
                    if let Some(left) = fraction(at) {
                        elements.push(
                            crate::section_surface::insertion_indicator(active_theme, left)
                                .debug_selector(|| "section-drop-insertion".into())
                                .into_any_element(),
                        );
                    }
                }
                section_reorder::DropFeedback::Replace { start, end, .. } => {
                    if let (Some(left), Some(right)) = (fraction(start), fraction(end)) {
                        elements.push(
                            crate::section_surface::replacement_indicator(
                                active_theme,
                                left,
                                right - left,
                            )
                            .debug_selector(|| "section-drop-replace".into())
                            .into_any_element(),
                        );
                    }
                }
            }
        }
        elements
    }
}

// Canonical sections are ordered and disjoint. Include markers touching either
// viewport edge so a seam there still has both of its adjacent sections.
pub(super) fn visible_markers(
    sections: &[ArrangementSection],
    tempo: &TempoMap,
    start: u64,
    end: u64,
) -> std::ops::Range<usize> {
    let first = sections
        .partition_point(|section| tempo.beat_to_frame(section.end()).is_ok_and(|f| f < start));
    let count = sections[first..]
        .partition_point(|section| tempo.beat_to_frame(section.start()).is_ok_and(|f| f <= end));
    first..first + count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_markers_keep_adjacent_seams_at_both_viewport_edges() {
        let mut snapshot = hex_project::Project::new(48_000).unwrap().snapshot();
        for index in 0..1024 {
            snapshot
                .arrangement_sections
                .push(hex_project::ArrangementSectionSnapshot {
                    id: snapshot.next_id,
                    name: "section".into(),
                    color: ElementColor::Cyan,
                    start: BeatTime::from_quarters(index).unwrap(),
                    end: BeatTime::from_quarters(index + 1).unwrap(),
                    linked_scene: None,
                });
            snapshot.next_id += 1;
        }
        let project = hex_project::Project::from_snapshot(snapshot).unwrap();
        let tempo = project.tempo_map();
        let frame = tempo
            .beat_to_frame(BeatTime::from_quarters(512).unwrap())
            .unwrap();
        let next = tempo
            .beat_to_frame(BeatTime::from_quarters(513).unwrap())
            .unwrap();
        let sections = project.arrangement_sections();
        assert_eq!(visible_markers(sections, tempo, frame, next), 511..514);
        assert_eq!(
            visible_markers(sections, tempo, frame + 1, next - 1),
            512..513
        );
        assert_eq!(
            visible_markers(sections, tempo, u64::MAX - 1, u64::MAX),
            1024..1024
        );
    }

    #[test]
    fn display_from_marker_preserves_canonical_section_bounds() {
        let mut editor =
            hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 4).unwrap();
        let hex_project::Created::ArrangementSection(id) = editor
            .execute(Command::from(
                hex_project::SectionCommand::AddArrangementSection {
                    name: "verse".into(),
                    color: ElementColor::Cyan,
                    start: BeatTime::from_quarters(0).unwrap(),
                    end: BeatTime::from_quarters(8).unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("expected section");
        };
        let section = editor.project().arrangement_sections().first().unwrap();
        let marker = Marker::from(section);
        assert_eq!(marker.id, Some(id));
        assert_eq!(marker.name, "verse");
        assert_eq!(marker.start, BeatTime::from_quarters(0).unwrap());
        assert_eq!(marker.end, BeatTime::from_quarters(8).unwrap());
    }
}
