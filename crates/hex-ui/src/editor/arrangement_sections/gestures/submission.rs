//! Pending section submission, queue continuation and canonical reconciliation.
use super::super::*;

impl EditorView {
    pub(in crate::editor::arrangement_sections) fn submit_section(
        &mut self,
        command: Command,
        display: Display,
        generation: u64,
        revision: u64,
    ) {
        let layout = self
            .state
            .as_ref()
            .filter(|state| state.revision == revision)
            .and_then(|state| crate::editor::section_layout_preview::build(state, &command));
        let deferred = (self.worker_requests_pending != 0 || !self.pending_requests.is_empty())
            && self.pending_requests.len() < crate::editor::UI_REQUEST_CAPACITY;
        self.timeline_nav.sections.pending = Some(Pending {
            generation,
            revision,
            command: command.clone(),
            display,
            layout,
            copied: None,
            cut_clipboard: None,
            cut_cursor: None,
            receipt: Receipt::new(generation),
            selection_intent_epoch: self.interaction.selection_intent_epoch,
            deferred_submission: deferred,
        });
        if !deferred
            && !self.enqueue(Request::EditArrangementSection {
                project_generation: generation,
                revision,
                command,
            })
        {
            self.timeline_nav.sections.pending = None;
        }
    }
    pub(in crate::editor) fn pending_section_matches(&self, request: &Request) -> bool {
        let Request::EditArrangementSection {
            project_generation,
            revision,
            command,
        } = request
        else {
            return false;
        };
        self.timeline_nav
            .sections
            .pending
            .iter()
            .chain(self.timeline_nav.sections.ahead.iter())
            .any(|pending| {
                !pending.deferred_submission
                    && pending.receipt.is_queued()
                    && *project_generation == pending.generation
                    && *revision == pending.revision
                    && same_command(command, &pending.command)
            })
    }
    pub(in crate::editor) fn section_submitted(&mut self) {
        if let Some(p) = self
            .timeline_nav
            .sections
            .ahead
            .as_mut()
            .filter(|p| !p.deferred_submission && p.receipt.is_queued())
            .or_else(|| {
                self.timeline_nav
                    .sections
                    .pending
                    .as_mut()
                    .filter(|p| !p.deferred_submission && p.receipt.is_queued())
            })
        {
            p.receipt.submitted(self.worker_requests_pending);
        }
    }
    pub(in crate::editor) fn retire_pending_section(&mut self) -> bool {
        let pending = self.timeline_nav.sections.pending.take().is_some();
        self.timeline_nav.sections.ahead.take().is_some() || pending
    }
    pub(in crate::editor) fn refuse_section(&mut self, request: &Request) -> bool {
        if let Some(ahead) = self.timeline_nav.sections.ahead.as_ref()
            && let Request::EditArrangementSection {
                project_generation,
                revision,
                command,
            } = request
            && ahead.receipt.is_queued()
            && *project_generation == ahead.generation
            && *revision == ahead.revision
            && same_command(command, &ahead.command)
        {
            return self.timeline_nav.sections.ahead.take().is_some();
        }
        self.retire_pending_section()
    }
    pub(in crate::editor) fn section_request_complete(&mut self, event: &Event) {
        if self
            .timeline_nav
            .sections
            .ahead
            .as_mut()
            .is_some_and(|ahead| {
                ahead.receipt.observe(
                    self.project_generation,
                    event.project_replaced,
                    event.request_complete,
                ) == Disposition::Invalidated
            })
        {
            self.timeline_nav.sections.ahead = None;
        }
        if self
            .timeline_nav
            .sections
            .pending
            .as_mut()
            .is_some_and(|p| {
                if p.deferred_submission {
                    return event.project_replaced || p.generation != self.project_generation;
                }
                p.receipt.observe(
                    self.project_generation,
                    event.project_replaced,
                    event.request_complete,
                ) != Disposition::Waiting
            })
        {
            if event.error.is_none()
                && !event.project_replaced
                && self.device_panel.main_selected == Some(self.project_generation)
                && let Some(hex_project::SectionCommand::MergeArrangementSections(selected)) = self
                    .timeline_nav
                    .sections
                    .pending
                    .as_ref()
                    .and_then(|p| p.command.as_section())
                && self
                    .timeline_nav
                    .sections
                    .selected
                    .is_some_and(|id| selected.contains(&id))
                && let Some(kept) = event
                    .state
                    .project
                    .arrangement_sections()
                    .iter()
                    .find(|section| selected.contains(&section.id()))
            {
                self.timeline_nav.sections.selected = Some(kept.id());
                self.timeline_nav.sections.selection = vec![kept.id()];
                self.sync_section_focus_cursor_checkpoint();
            }
            let cut_time_start = match self
                .timeline_nav
                .sections
                .pending
                .as_ref()
                .and_then(|p| p.command.as_section())
            {
                Some(hex_project::SectionCommand::DeleteArrangementTime { start, .. }) => {
                    Some(*start)
                }
                _ => None,
            };
            if event.error.is_none()
                && !event.project_replaced
                && let Some(pending) = self.timeline_nav.sections.pending.as_mut()
                && let Some(captured) = pending.cut_clipboard.take()
            {
                self.timeline_nav.sections.clipboard = Some(captured);
                if let Some(beat) = pending.cut_cursor.take() {
                    self.timeline_nav.sections.cursor = Some(SectionCursor {
                        beat,
                        generation: self.project_generation,
                        revision: event.state.revision,
                    });
                    if cut_time_start.is_some()
                        && let Ok(frame) = event.state.project.tempo_map().beat_to_frame(beat)
                    {
                        self.interaction.time_selection = None;
                        self.interaction.time_selection_project_scope = false;
                        self.interaction.edit_cursor =
                            Some(crate::editor::edit_cursor::EditCursor {
                                track: self.interaction.edit_cursor.and_then(|c| c.track).or_else(
                                    || event.state.project.tracks().first().map(|t| t.id()),
                                ),
                                frame,
                                generation: self.project_generation,
                                pulse_color: theme::ActiveTheme::default()
                                    .color(theme::PaletteRole::Text),
                                pulse_started: std::time::Instant::now(),
                            });
                    }
                }
                self.status = if cut_time_start.is_some() {
                    "time cut".into()
                } else {
                    "section cut".into()
                };
            } else if event.error.is_none()
                && !event.project_replaced
                && let Some(beat) = cut_time_start
            {
                self.timeline_nav.sections.cursor = Some(SectionCursor {
                    beat,
                    generation: self.project_generation,
                    revision: event.state.revision,
                });
                if let Ok(frame) = event.state.project.tempo_map().beat_to_frame(beat) {
                    self.interaction.time_selection = None;
                    self.interaction.time_selection_project_scope = false;
                    self.interaction.edit_cursor = Some(crate::editor::edit_cursor::EditCursor {
                        track: self
                            .interaction
                            .edit_cursor
                            .and_then(|c| c.track)
                            .or_else(|| event.state.project.tracks().first().map(|t| t.id())),
                        frame,
                        generation: self.project_generation,
                        pulse_color: theme::ActiveTheme::default().color(theme::PaletteRole::Text),
                        pulse_started: std::time::Instant::now(),
                    });
                }
                self.status = "time deleted".into();
            }
            let time_chunk_kind = self
                .timeline_nav
                .sections
                .pending
                .as_ref()
                .and_then(|pending| {
                    let current_intent = pending.selection_intent_epoch.is_some_and(|epoch| {
                        Some(epoch) == self.interaction.selection_intent_epoch
                    });
                    if !current_intent {
                        return None;
                    }
                    match pending.command.as_section()? {
                        hex_project::SectionCommand::PasteArrangementSection { .. } => {
                            Some("paste")
                        }
                        hex_project::SectionCommand::DuplicateArrangementTime { .. } => {
                            Some("duplicate")
                        }
                        hex_project::SectionCommand::InsertArrangementTime { .. } => Some("insert"),
                        _ => None,
                    }
                });
            if event.error.is_none()
                && !event.project_replaced
                && let Some(kind) = time_chunk_kind
                && let Some(hex_project::Created::ArrangementSection(id)) = event.created.as_ref()
            {
                if self.device_panel.main_selected == Some(self.project_generation) {
                    self.timeline_nav.sections.selected = Some(*id);
                    self.timeline_nav.sections.selection = vec![*id];
                }
                if let Some(created_section) = event.state.project.arrangement_section(*id) {
                    self.timeline_nav.sections.cursor = Some(SectionCursor {
                        beat: created_section.end(),
                        generation: self.project_generation,
                        revision: event.state.revision,
                    });
                    let tempo = event.state.project.tempo_map();
                    if kind == "duplicate"
                        && let Some(selection) = self.interaction.time_selection.as_mut()
                        && let (Ok(start_frame), Ok(end_frame)) = (
                            tempo.beat_to_frame(created_section.start()),
                            tempo.beat_to_frame(created_section.end()),
                        )
                    {
                        selection.anchor_frame = start_frame;
                        selection.end_frame = end_frame;
                    } else if kind == "paste"
                        && let Ok(end_frame) = tempo.beat_to_frame(created_section.end())
                    {
                        self.interaction.time_selection = None;
                        self.interaction.time_selection_project_scope = false;
                        self.interaction.edit_cursor =
                            Some(crate::editor::edit_cursor::EditCursor {
                                track: self.interaction.edit_cursor.and_then(|c| c.track).or_else(
                                    || event.state.project.tracks().first().map(|t| t.id()),
                                ),
                                frame: end_frame,
                                generation: self.project_generation,
                                pulse_color: theme::ActiveTheme::default()
                                    .color(theme::PaletteRole::Text),
                                pulse_started: std::time::Instant::now(),
                            });
                    }
                }
                if self.device_panel.main_selected == Some(self.project_generation) {
                    self.sync_section_focus_cursor_checkpoint();
                }
                self.status = match kind {
                    "duplicate" => "time duplicated",
                    "insert" => "time inserted",
                    _ if self.device_panel.main_selected == Some(self.project_generation) => {
                        "section pasted"
                    }
                    _ => "time pasted",
                }
                .into();
            }
            let copy_source =
                self.timeline_nav
                    .sections
                    .pending
                    .as_ref()
                    .and_then(|pending| {
                        if pending.selection_intent_epoch.is_none_or(|epoch| {
                            Some(epoch) != self.interaction.selection_intent_epoch
                        }) {
                            return None;
                        }
                        copied_section_source(&pending.command)
                    });
            let select_copy = event.error.is_none()
                && !event.project_replaced
                && self.device_panel.main_selected == Some(self.project_generation)
                && copy_source.is_some()
                && copy_source == self.timeline_nav.sections.selected;
            if let Some(hex_project::Created::ArrangementSection(id)) =
                event.created.as_ref().filter(|_| select_copy)
            {
                self.timeline_nav.sections.selected = Some(*id);
                self.timeline_nav.sections.selection = vec![*id];
                self.sync_section_focus_cursor_checkpoint();
            }
            if (event.error.is_some() || event.project_replaced)
                && self.timeline_nav.sections.queued.take().is_some()
            {
                // It was chosen against the refused preview; never apply it
                // to different content. The terminal error stays visible.
                self.status = "queued section edit dropped".into();
            }
            self.timeline_nav.sections.pending = self.timeline_nav.sections.ahead.take();
        }
        if event.project_replaced {
            self.timeline_nav.sections = Sections::default();
        } else if let Some(g) = self.timeline_nav.sections.gesture.as_mut()
            && g.revision != event.state.revision
        {
            let sections_unchanged = self.state.as_ref().is_some_and(|old| {
                old.project.arrangement_sections() == event.state.project.arrangement_sections()
                    && old.project.tempo_map() == event.state.project.tempo_map()
            });
            let target_unchanged = g.original.as_ref().and_then(|m| m.id).is_some_and(|id| {
                let Some(orig) = g.original.as_ref() else {
                    return false;
                };
                event
                    .state
                    .project
                    .arrangement_section(id)
                    .is_some_and(|s| s.start() == orig.start && s.end() == orig.end)
            });
            if sections_unchanged || target_unchanged {
                g.revision = event.state.revision;
            } else {
                self.cancel_section_pointer();
            }
        }
    }
    /// Submit any deferred section release (held while an unrelated worker edit
    /// drained) or queued follow-up once its predecessor is acknowledged.
    pub(in crate::editor) fn submit_queued_section(&mut self) -> bool {
        if self
            .timeline_nav
            .sections
            .pending
            .as_ref()
            .is_some_and(|p| p.deferred_submission)
            && self.worker_requests_pending == 0
            && self.pending_requests.is_empty()
            && !self.edit_blocked_outside_request_queue()
        {
            let Some(state) = self.state.as_ref() else {
                return false;
            };
            let revision = state.revision;
            let layout = self
                .timeline_nav
                .sections
                .pending
                .as_ref()
                .and_then(|p| crate::editor::section_layout_preview::build(state, &p.command));
            if let Some(p) = self.timeline_nav.sections.pending.as_mut() {
                if p.generation != self.project_generation {
                    self.timeline_nav.sections.pending = None;
                    return true;
                }
                p.revision = revision;
                p.layout = layout;
                p.deferred_submission = false;
                let generation = p.generation;
                let command = p.command.clone();
                if !self.enqueue(Request::EditArrangementSection {
                    project_generation: generation,
                    revision,
                    command,
                }) {
                    self.timeline_nav.sections.pending = None;
                }
                return true;
            }
        }
        if self
            .timeline_nav
            .sections
            .queued
            .as_ref()
            .is_some_and(|q| q.generation != self.project_generation)
        {
            self.timeline_nav.sections.queued = None;
            return true;
        }
        if self.timeline_nav.sections.queued.is_none()
            || !self.sections_available()
            || self.worker_requests_pending != 0
            || !self.pending_requests.is_empty()
        {
            return false;
        }
        let Some(Queued {
            command, display, ..
        }) = self.timeline_nav.sections.queued.take()
        else {
            return false;
        };
        self.status = "applying queued section edit".into();
        if let Some(display) = display
            && let Some(revision) = self.state.as_ref().map(|s| s.revision)
        {
            self.submit_section(command, display, self.project_generation, revision);
        } else {
            self.section_metadata(command);
        }
        true
    }
    /// Undo/Redo order behind the in-flight edit; a queued section follow-up
    /// was aimed at the state they replace, so it is dropped visibly.
    pub(in crate::editor) fn cancel_queued_section(&mut self) {
        if self.timeline_nav.sections.queued.take().is_some() {
            self.status = "queued section edit cancelled by undo/redo".into();
        }
    }
    pub(in crate::editor) fn reconcile_sections(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(edit) = &self.timeline_nav.sections.name {
            crate::editor::browser_input::restyle(&edit.input, cx);
        }
        let focuses = self.timeline_nav.sections.launch_focus.get_mut();
        if !focuses.is_empty() || !self.timeline_nav.sections.selection.is_empty() {
            let project = self.state.as_ref().map(|state| &state.project);
            if let Some(project) = project {
                let current = Arc::downgrade(project);
                if !current.ptr_eq(&self.timeline_nav.sections.live_ids_project) {
                    self.timeline_nav.sections.live_ids.clear();
                    self.timeline_nav.sections.live_ids.extend(
                        project
                            .arrangement_sections()
                            .iter()
                            .map(ArrangementSection::id),
                    );
                    self.timeline_nav.sections.live_ids.sort_unstable();
                    self.timeline_nav.sections.live_ids_project = current;
                }
            }
            let live = |id: &SectionId| {
                project.is_some()
                    && self
                        .timeline_nav
                        .sections
                        .live_ids
                        .binary_search(id)
                        .is_ok()
            };
            let mut removed_focus = false;
            focuses.retain(|id, focus| {
                let keep = live(id);
                removed_focus |= !keep && focus.is_focused(window);
                keep
            });
            if removed_focus {
                self.focus.focus(window);
            }
            self.timeline_nav.sections.selection.retain(live);
        }

        if self
            .timeline_nav
            .sections
            .gesture
            .as_ref()
            .is_some_and(|g| !self.section_current(g) || self.section_layout().is_none())
        {
            self.cancel_section_pointer();
        }
        if (self.timeline_nav.sections.selected.is_some()
            || self.timeline_nav.sections.cursor.is_some())
            && (self.mode != EditorMode::Arrangement
                || self.selected_clip.is_some()
                || self.selected_track.is_some()
                || self.session_grid.focused_return.is_some()
                || self.device_panel.main_selected != Some(self.project_generation)
                || (!self.focus.is_focused(window)
                    && !self.section_focus_toggle_focused(window, cx)
                    && !self
                        .timeline_nav
                        .sections
                        .launch_focus
                        .borrow()
                        .values()
                        .any(|focus| focus.is_focused(window))
                    && !self.timeline_nav.sections.naming()
                    && self.interaction.context_menu.is_none()))
        {
            if !self.timeline_nav.arrangement_focus.projection.enabled
                && !self.timeline_nav.arrangement_focus.has_peek()
            {
                self.timeline_nav.sections.selected = None;
                self.timeline_nav.sections.selection.clear();
            }
            self.timeline_nav.sections.cursor = None;
        }
        if self.timeline_nav.sections.selected.is_some_and(|id| {
            self.state
                .as_ref()
                .is_none_or(|s| s.project.arrangement_section(id).is_none())
        }) {
            self.timeline_nav.sections.selected = None;
            self.timeline_nav.sections.selection.clear();
        }
        if self
            .timeline_nav
            .sections
            .name
            .as_ref()
            .is_some_and(|n| !self.section_stamp_current(n.generation, n.revision, n.id))
        {
            let focused = self
                .timeline_nav
                .sections
                .name
                .as_ref()
                .is_some_and(|n| n.input.read(cx).focus_handle().is_focused(window));
            self.timeline_nav.sections.name = None;
            if focused {
                self.focus.focus(window);
            }
        }
    }
    pub(in crate::editor::arrangement_sections) fn section_stamp_current(
        &self,
        generation: u64,
        revision: u64,
        id: SectionId,
    ) -> bool {
        generation == self.project_generation
            && self.state.as_ref().is_some_and(|s| {
                s.revision == revision && s.project.arrangement_section(id).is_some()
            })
    }
}
