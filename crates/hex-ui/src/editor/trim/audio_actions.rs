//! Pending trim custody, audio clip trim/loop handles, and gesture lifecycle.
use super::*;

#[derive(Clone, Copy)]
pub(in crate::editor) struct TrimHandleLayout {
    pub track: TrackId,
    pub visible_start: u64,
    pub visible_end: u64,
    pub clip_width: f32,
    pub viewport: Viewport,
    pub scale: f32,
}

#[derive(Clone, Copy)]
pub(super) struct MidiTrimHandleLayout {
    pub edge: TrimEdge,
    pub clip_width: f32,
    pub lane: LaneBounds,
    pub viewport: Viewport,
    pub control: Option<loop_handles::LoopControl>,
    pub scale: f32,
}

impl EditorView {
    pub(super) fn pending_trim_current(&self) -> Option<&PendingTrim> {
        let pending = self.interaction.pending_trim.as_ref()?;
        let state = self.state.as_ref()?;
        if pending.generation != self.project_generation || pending.revision > state.revision {
            return None;
        }
        // Independent revisions may complete ahead of this queued request.
        // Its exact stable source owner, not revision equality alone, decides
        // whether the accepted prospective geometry still belongs here.
        let track = state.project.track(pending.track)?;
        let current = match &pending.display {
            PendingTrimDisplay::Group(_) => pending.revision == state.revision,
            PendingTrimDisplay::Audio {
                original,
                asset_frames,
                ..
            } => {
                track.clips().iter().any(|clip| clip == original)
                    && state.project.asset(original.asset())?.playback_frames() == *asset_frames
            }
            PendingTrimDisplay::Midi { original, .. } => track
                .midi_clips()
                .iter()
                .any(|clip| clip == original.as_ref()),
        };
        current.then_some(pending)
    }

    pub(in crate::editor) fn audio_trim_display(
        &self,
        track: TrackId,
        only: Option<hex_project::ClipId>,
    ) -> Option<(Clip, Clip)> {
        if let Some(id) = only
            && let Some(display) = self.repeat_audio_display(track, id)
        {
            return Some(display);
        }
        if let Some(drag) = self.interaction.active_trim_drag.as_ref()
            && drag.source_track == track
            && only.is_none_or(|id| id == drag.clip.id())
            && self.trim_drag_current(drag)
            && let Some(preview) = drag.preview.borrow().as_ref()
        {
            return Some((drag.clip.clone(), preview.clip.clone()));
        }
        let pending = self.interaction.pending_trim.as_ref()?;
        if pending.track != track {
            return None;
        }
        let PendingTrimDisplay::Audio {
            original,
            prospective,
            ..
        } = &pending.display
        else {
            return None;
        };
        if only.is_some_and(|id| id != original.id()) {
            return None;
        }
        self.pending_trim_current()?;
        Some((original.clone(), prospective.as_ref().clone()))
    }

    pub(in crate::editor) fn midi_trim_display(
        &self,
        track: TrackId,
        only: Option<hex_project::ClipId>,
    ) -> Option<(Rc<MidiClip>, MidiEdgePreview)> {
        if let Some(id) = only
            && let Some(display) = self.repeat_midi_display(track, id)
        {
            return Some(display);
        }
        if let Some(drag) = self.midi_editor.active_trim_drag.as_ref()
            && drag.source_track == track
            && only.is_none_or(|id| id == drag.clip.id())
            && self.midi_trim_drag_current(drag)
            && let Some(preview) = *drag.preview.borrow()
        {
            return Some((Rc::clone(&drag.clip), preview));
        }
        let pending = self.interaction.pending_trim.as_ref()?;
        if pending.track != track {
            return None;
        }
        let PendingTrimDisplay::Midi {
            original,
            prospective,
        } = &pending.display
        else {
            return None;
        };
        if only.is_some_and(|id| id != original.id()) {
            return None;
        }
        self.pending_trim_current()?;
        Some((Rc::clone(original), *prospective))
    }

    pub(in crate::editor) fn pending_trim_matches(&self, request: &Request) -> bool {
        self.interaction
            .pending_trim
            .as_ref()
            .is_some_and(|pending| {
                pending.generation == self.project_generation
                    && pending.remaining.is_none()
                    && ResizeCommand::from_request(request).as_ref() == Some(&pending.command)
            })
    }
    pub(in crate::editor) fn trim_request_submitted(&mut self) {
        if let Some(pending) = self.interaction.pending_trim.as_mut() {
            pending.remaining = Some(self.worker_requests_pending);
            if let Some(state) = &self.state {
                pending.revision = state.revision;
            }
        }
    }
    /// Take only our own FIFO terminal before receive installs its canonical
    /// state. Earlier completions, including typed gestures, count but do not
    /// normalize. Replacement discards the old document's owner entirely.
    pub(in crate::editor) fn trim_request_complete(
        &mut self,
        event: &hex_session::service::Event,
        retry: &mut Option<Request>,
    ) -> Option<RetiredTrimViewport> {
        let pending = self.interaction.pending_trim.as_mut()?;
        if event.project_replaced || pending.generation != self.project_generation {
            self.interaction.pending_trim = None;
            self.service.audition_arrangement_stretch(None);
            return None;
        }
        if event.request_complete
            && let Some(remaining) = pending.remaining.as_mut()
        {
            *remaining = remaining.saturating_sub(1);
            if *remaining == 0 {
                if !pending.replayed
                    && let ResizeCommand::AudioLoop { clip, operation } = pending.command
                    && event.resident_edit_source_unavailable
                        == Some(hex_engine::AudioSourceContext {
                            project_generation: pending.generation,
                            editor_revision: pending.revision,
                        })
                    && event.state.revision == pending.revision
                {
                    pending.remaining = None;
                    *retry = Some(Request::Edit(Command::from(
                        hex_project::ClipCommand::ResizeAudioClipView { clip, operation },
                    )));
                    return None;
                }
                self.service.audition_arrangement_stretch(None);
                return self
                    .interaction
                    .pending_trim
                    .take()
                    .map(PendingTrim::into_viewport);
            }
        }
        None
    }
    pub(in crate::editor) fn normalize_completed_trim_viewport(
        &mut self,
        terminal: Option<RetiredTrimViewport>,
    ) {
        if let Some(terminal) = terminal {
            self.normalize_canceled_trim_viewport(terminal.generation, terminal.viewport);
        }
    }
    pub(in crate::editor) fn mark_replayed_trim(&mut self, request: &Request) {
        if self.pending_trim_matches(request)
            && let Some(pending) = &mut self.interaction.pending_trim
        {
            pending.replayed = true;
        }
    }

    pub(in crate::editor) fn retire_pending_trim(&mut self) -> bool {
        let terminal = self
            .interaction
            .pending_trim
            .take()
            .map(PendingTrim::into_viewport);
        let retired = terminal.is_some();
        if retired {
            self.service.audition_arrangement_stretch(None);
        }
        self.normalize_completed_trim_viewport(terminal);
        retired
    }

    /// Record press state for an analytic audio trim/loop hit on a lane canvas.
    pub(in crate::editor) fn press_audio_trim_from_lane(
        &mut self,
        target: LaneTrimTarget,
        viewport: Viewport,
        pointer_x: f32,
        window: &mut Window,
    ) {
        let LaneTrimTarget {
            track,
            clip_id,
            edge,
            loop_kind,
        } = target;
        let generation = self.project_generation;
        let Some(source) = self.audio_trim_source_for(track, clip_id, edge, loop_kind, viewport)
        else {
            self.clear_pointer_down(generation, clip_id, Some(edge));
            return;
        };
        if self.trim_drag_current(&source.payload()) {
            self.focus.focus(window);
            self.remember_pointer_down(generation, clip_id, Some(edge), pointer_x);
        } else {
            self.clear_pointer_down(generation, clip_id, Some(edge));
        }
    }

    /// Record press state for an analytic MIDI trim/loop hit on a lane canvas.
    pub(in crate::editor) fn press_midi_trim_from_lane(
        &mut self,
        target: LaneTrimTarget,
        viewport: Viewport,
        pointer_x: f32,
        window: &mut Window,
    ) {
        let LaneTrimTarget {
            track,
            clip_id,
            edge,
            loop_kind,
        } = target;
        let generation = self.project_generation;
        let Some(payload) = self.midi_trim_drag_for(track, clip_id, edge, loop_kind, viewport)
        else {
            self.clear_pointer_down(generation, clip_id, Some(edge));
            return;
        };
        if self.midi_trim_drag_current(&payload) {
            self.focus.focus(window);
            self.remember_pointer_down(generation, clip_id, Some(edge), pointer_x);
        } else {
            self.clear_pointer_down(generation, clip_id, Some(edge));
        }
    }

    pub(super) fn audio_trim_source_for(
        &self,
        track: TrackId,
        clip_id: hex_project::ClipId,
        edge: TrimEdge,
        loop_kind: Option<LoopHandleKind>,
        viewport: Viewport,
    ) -> Option<AudioTrimSource> {
        let state = self.state.as_ref()?;
        let lane = *self.timeline_caches.drag_lanes.get(&track)?;
        let clip = state
            .project
            .track(track)?
            .clips()
            .iter()
            .find(|c| c.id() == clip_id)?;
        let asset = state.project.asset(clip.asset())?;
        let repeat_available =
            loop_kind.is_none() && loop_handles::audio_repeat_available(clip, &state.project);
        Some(AudioTrimSource {
            loop_kind,
            repeat_available,
            generation: self.project_generation,
            revision: state.revision,
            track,
            clip: Rc::new(clip.clone()),
            asset_playback_frames: asset.playback_frames(),
            edge,
            lane,
            viewport,
            snap_grid: self.timeline_nav.snap_grid,
        })
    }

    pub(super) fn midi_trim_drag_for(
        &self,
        track: TrackId,
        clip_id: hex_project::ClipId,
        edge: TrimEdge,
        loop_kind: Option<LoopHandleKind>,
        viewport: Viewport,
    ) -> Option<MidiTrimDrag> {
        let state = self.state.as_ref()?;
        let lane = *self.timeline_caches.drag_lanes.get(&track)?;
        let clip = state
            .project
            .track(track)?
            .midi_clips()
            .iter()
            .find(|c| c.id() == clip_id)?;
        let repeat_available = loop_kind.is_none() && loop_handles::midi_repeat_available(clip);
        Some(MidiTrimDrag {
            loop_kind,
            repeat_available,
            repeat: Rc::new(Cell::new(false)),
            group: Default::default(),
            canceled: Rc::new(Cell::new(false)),
            capture: Rc::new(Cell::new(None)),
            project_generation: self.project_generation,
            revision: state.revision,
            source_track: track,
            clip: Rc::new(clip.clone()),
            edge,
            source_lane: lane,
            viewport_start: viewport.start,
            viewport_length: viewport.length,
            scroll: Default::default(),
            snap_grid: self.timeline_nav.snap_grid,
            stretch_modifier: Rc::new(Cell::new(false)),
            snap_modifier: Rc::new(Cell::new(false)),
            last_pointer_x: Rc::new(Cell::new(None)),
            valid_pointer_x: Rc::new(Cell::new(None)),
            grab_delta: Rc::new(RefCell::new(None)),
            preview: Rc::new(RefCell::new(None)),
        })
    }

    /// Construct and activate an audio `TrimDrag` from an analytic lane press.
    pub(in crate::editor) fn start_audio_trim_drag_from_lane(
        &mut self,
        target: LaneTrimTarget,
        viewport: Viewport,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(TrimDrag, gpui::Entity<TrimPreview>)> {
        let LaneTrimTarget {
            track,
            clip_id,
            edge,
            loop_kind,
        } = target;
        if self.is_clip_locked_by_bounce(clip_id) {
            self.error = Some(crate::editor::bounce_lock::BOUNCE_LOCKED_CLIP_ERROR.into());
            cx.notify();
            return None;
        }
        let project = self.state.as_ref()?.project.clone();
        let source = self.audio_trim_source_for(track, clip_id, edge, loop_kind, viewport)?;
        let lane = source.lane;
        let payload = source.payload();
        let capture = if self.trim_drag_current(&payload) {
            self.take_pointer_down(
                payload.project_generation,
                payload.clip.id(),
                Some(payload.edge),
            )
        } else {
            self.clear_pointer_down(
                payload.project_generation,
                payload.clip.id(),
                Some(payload.edge),
            );
            None
        };
        payload.capture.set(capture);
        let original_down_x = capture.map(|capture| capture.origin_x());
        let pointer_frame = original_down_x.and_then(|x| frame_at_x(x, lane, viewport));
        let delta = pointer_frame
            .zip(audio_grab_frame(&payload, &project))
            .map(|(pointer, edge_frame)| i128::from(pointer) - i128::from(edge_frame));
        *payload.grab_delta.borrow_mut() = delta;
        let pointer_x = f32::from(window.mouse_position().x);
        payload.last_pointer_x.set(Some(pointer_x));
        payload.snap_modifier.set(window.modifiers().secondary());
        payload.stretch_modifier.set(window.modifiers().shift);
        payload
            .repeat
            .set(payload.repeat_available && window.modifiers().alt);
        let cursor = if payload.repeat.get() {
            gpui::CursorStyle::Loop
        } else if let Some(kind) = loop_kind {
            match kind {
                LoopHandleKind::FirstBoundary => gpui::CursorStyle::ResizeLeftRight,
                LoopHandleKind::Outer => gpui::CursorStyle::Loop,
            }
        } else {
            super::super::drag::rectangle_part(Some(edge)).cursor()
        };
        window.defer(cx, move |window, cx| {
            cx.set_active_drag_cursor_style(cursor, window);
        });
        self.begin_trim_drag(&payload);
        self.update_trim_preview(&payload, pointer_x, cx);
        let ghost = cx.new(|_| TrimPreview {
            data: payload.preview.clone(),
        });
        Some((payload, ghost))
    }

    /// Construct and activate a `MidiTrimDrag` from an analytic lane press.
    pub(in crate::editor) fn start_midi_trim_drag_from_lane(
        &mut self,
        target: LaneTrimTarget,
        viewport: Viewport,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(MidiTrimDrag, gpui::Entity<TrimPreview>)> {
        let LaneTrimTarget {
            track,
            clip_id,
            edge,
            loop_kind,
        } = target;
        if self.is_clip_locked_by_bounce(clip_id) {
            self.error = Some(crate::editor::bounce_lock::BOUNCE_LOCKED_CLIP_ERROR.into());
            cx.notify();
            return None;
        }
        let project = self.state.as_ref()?.project.clone();
        let payload = self.midi_trim_drag_for(track, clip_id, edge, loop_kind, viewport)?;
        let lane = payload.source_lane;
        let capture = if self.midi_trim_drag_current(&payload) {
            self.take_pointer_down(payload.project_generation, clip_id, Some(edge))
        } else {
            self.clear_pointer_down(payload.project_generation, clip_id, Some(edge));
            None
        };
        payload.capture.set(capture);
        let original_down_x = capture.map(|capture| capture.origin_x());
        let pointer_beat =
            original_down_x.and_then(|x| midi_pointer_beat(&project, x, lane, viewport));
        let delta = pointer_beat
            .zip(midi_grab_beat(&payload))
            .map(|(pointer, edge_beat)| i128::from(pointer.raw()) - i128::from(edge_beat.raw()));
        *payload.grab_delta.borrow_mut() = delta;
        let pointer_x = f32::from(window.mouse_position().x);
        payload.last_pointer_x.set(Some(pointer_x));
        payload.snap_modifier.set(window.modifiers().secondary());
        payload.stretch_modifier.set(window.modifiers().shift);
        payload
            .repeat
            .set(payload.repeat_available && window.modifiers().alt);
        let cursor = if payload.repeat.get() {
            gpui::CursorStyle::Loop
        } else if let Some(kind) = loop_kind {
            match kind {
                LoopHandleKind::FirstBoundary => gpui::CursorStyle::ResizeLeftRight,
                LoopHandleKind::Outer => gpui::CursorStyle::Loop,
            }
        } else {
            super::super::drag::rectangle_part(Some(edge)).cursor()
        };
        window.defer(cx, move |window, cx| {
            cx.set_active_drag_cursor_style(cursor, window);
        });
        self.begin_midi_trim_drag(&payload);
        self.update_midi_trim_preview(&payload, pointer_x, cx);
        let ghost = cx.new(|_| TrimPreview {
            data: Rc::new(RefCell::new(None)),
        });
        Some((payload, ghost))
    }
}
