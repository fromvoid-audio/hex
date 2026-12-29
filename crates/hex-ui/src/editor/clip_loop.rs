//! Clip-local loop/source display custody. Canonical timing stays in hex-project;
//! a released preview retires only with its ordinary FIFO terminal and state install.
use super::{
    EditorView,
    midi_source_controls::{self, SourceValues},
    pending_edit::{Disposition, Receipt},
};
use hex_project::{AudioViewResizeOperation, Clip, ClipCommand, ClipId, Command, MidiCommand};
#[path = "audio_clip_loop.rs"]
mod audio;
mod follow;
mod seam;
mod slide;
use hex_session::service::{ArrangementPlayStartAudition, Event, Request};

#[derive(Default)]
pub(super) struct State {
    following: std::collections::HashSet<ClipId>,
    seam: Option<seam::Audition>,
    pending: Option<Pending>,
    slide: Option<slide::Slide>,
    play_start_audition_held: bool,
    audio_gesture: Option<audio::Gesture>,
    audio_bounds: Option<gpui::Bounds<gpui::Pixels>>,
    audio_hovered: [bool; 3],
}
impl State {
    pub(super) fn has_pending(&self) -> bool {
        self.pending.is_some()
    }
    pub(super) fn audio_bounds(&self) -> Option<gpui::Bounds<gpui::Pixels>> {
        self.audio_bounds
    }
    pub(super) fn audio_hovered(&self) -> bool {
        self.audio_hovered.iter().any(|&hovered| hovered)
    }
    pub(super) fn set_audio_hover(&mut self, index: usize, hovered: bool) -> bool {
        if index >= self.audio_hovered.len() {
            return false;
        }
        let was_hovered = self.audio_hovered();
        self.audio_hovered[index] = hovered;
        was_hovered != self.audio_hovered()
    }
    pub(super) fn clear_audio_hover(&mut self) -> bool {
        let was_hovered = self.audio_hovered();
        self.audio_hovered = [false; 3];
        was_hovered
    }
    pub(super) fn retire_deferred_play_start(&mut self) {
        if self.pending.as_ref().is_some_and(|pending| {
            pending.receipt.is_queued()
                && matches!(
                    pending.preview,
                    Preview::Audio {
                        edit: AudioEdit::Resize(
                            AudioViewResizeOperation::PlayStart { .. }
                                | AudioViewResizeOperation::Slide { .. }
                        ),
                        ..
                    }
                )
        }) {
            self.pending = None;
        }
    }
}
struct Pending {
    replayed: bool,
    revision: u64,
    generation: u64,
    clip: ClipId,
    preview: Preview,
    receipt: Receipt,
    start_camera: Option<super::audio_event_editor::PlayStartCamera>,
}
enum Preview {
    Audio {
        clip: Clip,
        edit: AudioEdit,
    },
    Midi {
        values: SourceValues,
        clip: Option<hex_project::MidiClip>,
        edit: MidiEdit,
    },
}
#[derive(Clone, Copy)]
enum MidiEdit {
    Resize(hex_project::MidiViewResizeOperation),
    Source(SourceValues),
    Session(SourceValues),
}
#[derive(Clone, Copy)]
enum AudioEdit {
    Resize(AudioViewResizeOperation),
    Toggle(bool),
}
impl EditorView {
    /// Follow held input and transport changes without sending canonical edits.
    pub(super) fn sync_held_play_start_audition(&mut self) {
        let target = (self.mode == super::EditorMode::Arrangement
            && (self.sliding_clip().is_some()
                || (self.audio_detail.clip_view_open && !self.device_panel.active))
            && self.audio_pub.recovery.generation().is_none()
            && !self.edit_pending()
            && self
                .audio_status()
                .is_some_and(|status| status.playing.load(std::sync::atomic::Ordering::Acquire)))
        .then(|| {
            self.slide_audition()
                .or_else(|| self.held_audio_play_start_audition())
                .or_else(|| self.audio_detail.clip_controls.play_start_audition(self))
                .or_else(|| self.held_midi_play_start_audition())
        })
        .flatten();
        if self.audio_pub.document_audio_mode == hex_session::DocumentAudioMode::Resident
            && let Some(target) = &target
            && let hex_session::service::PlayStartEdit::Audio { clip, .. }
            | hex_session::service::PlayStartEdit::AudioSlide { clip, .. } = target.edit
            && self.has_output_fault_requiring_recovery()
        {
            if self.audio_detail.clip_loop.play_start_audition_held {
                self.set_held_play_start_audition(None);
            }
            if self.audio_pub.pending_restart_request.is_none()
                && self.claim_audio_play_start_recovery()
            {
                self.recover_audio();
                if self.audio_pub.recovery.generation().is_some() {
                    self.audio_pub
                        .recovery
                        .bind_clip_play_start(target.context, clip);
                    self.defer_play_until_audio_recovers();
                }
            }
        } else if target.is_some() || self.audio_detail.clip_loop.play_start_audition_held {
            self.set_held_play_start_audition(target);
        }
    }

    fn set_held_play_start_audition(&mut self, target: Option<ArrangementPlayStartAudition>) {
        self.audio_detail.clip_loop.play_start_audition_held = target.is_some();
        self.service.audition_arrangement_play_start(target);
    }

    pub(super) fn finish_held_play_start_audition(&mut self) {
        if std::mem::take(&mut self.audio_detail.clip_loop.play_start_audition_held) {
            self.service.finish_arrangement_play_start_audition();
        }
    }

    pub(super) fn settle_released_play_start_audition(&self, clip: ClipId) {
        if self
            .audio_detail
            .clip_loop
            .pending
            .as_ref()
            .is_none_or(|p| p.clip != clip)
        {
            self.service.retire_arrangement_play_start_audition();
        }
    }

    pub(super) fn clip_loop_held(&self) -> bool {
        self.audio_detail.clip_loop.audio_gesture.is_some() || self.sliding_clip().is_some()
    }

    /// Keep the Arrangement overlay eligible through held scope/start/end drags
    /// and the exact edit receipt.
    pub(super) fn shows_audio_clip_loop_preview(&self) -> bool {
        self.clip_loop_held()
            || self.pending_audio_clip_loop().is_some()
            || self.held_audio_play_start_position().is_some()
            || self.held_audio_clip_end_position().is_some()
    }

    /// Keep the Arrangement overlay eligible during held and released MIDI
    /// scope/start edits until their exact terminal.
    pub(super) fn shows_midi_clip_loop_preview(&self) -> bool {
        self.midi_editor.ruler.held() || self.pending_midi_clip_loop_clip().is_some()
    }

    pub(super) fn midi_scope_display_clip<'a>(
        &'a self,
        clip: &'a hex_project::MidiClip,
        state: &super::ViewState,
    ) -> std::borrow::Cow<'a, hex_project::MidiClip> {
        if let Some(preview) = self.midi_ruler_held_preview_clip(clip, state.revision) {
            return std::borrow::Cow::Owned(preview);
        }
        std::borrow::Cow::Borrowed(
            self.pending_midi_clip_loop_clip()
                .filter(|preview| preview.id() == clip.id())
                .unwrap_or(clip),
        )
    }

    /// Consume clip-editor context even when no edit is possible; it must never
    /// fall through to the Arrangement transport-loop action.
    pub(super) fn clip_loop_key(&mut self, window: &gpui::Window) -> bool {
        self.reconcile_audio_loop();
        let midi = self.midi_editor.focus.is_focused(window);
        let audio = self.audio_detail.focus.is_focused(window);
        if !midi && !audio {
            return false;
        }
        if self.clip_loop_held() {
            return true;
        }
        if self.edit_pending()
            || self.audio_detail.clip_loop.pending.is_some()
            || self.midi_editor.note_gesture.is_some()
            || self.midi_editor.group_gesture.is_some()
            || self.midi_editor.stroke.is_some()
            || self.midi_editor.ruler.held()
            || self.midi_editor.time_selection.gesture.is_some()
            || self.audio_detail.event.gesture.is_some()
        {
            return true;
        }
        let Some(state) = &self.state else {
            return true;
        };
        let Some(clip) = self.detail_clip_id() else {
            return true;
        };
        if midi {
            let Some(mut values) =
                midi_source_controls::SourceValues::for_clip(&state.project, clip)
            else {
                return true;
            };
            let arrangement = state.project.midi_clip(clip);
            let selected = self
                .midi_time_selection_bounds()
                .filter(|(a, b)| a != b)
                .map(|(a, b)| (a.min(b), a.max(b)));
            if arrangement.is_some() {
                let (first, last, next_looping) = if let Some((first, last)) = selected {
                    let unchanged = (first, last) == (values.loop_start, values.loop_end);
                    (first, last, if unchanged { !values.looping } else { true })
                } else {
                    (values.loop_start, values.loop_end, !values.looping)
                };
                self.commit_midi_clip_scope_range(
                    clip,
                    hex_project::BeatTime::from_raw(first),
                    hex_project::BeatTime::from_raw(last),
                    next_looping,
                );
            } else {
                if let Some((first, last)) = selected {
                    if last > values.source_length {
                        self.error = Some("clip scope selection exceeds its source".into());
                        return true;
                    }
                    values.looping = if (first, last) == (values.loop_start, values.loop_end) {
                        !values.looping
                    } else {
                        true
                    };
                    values.loop_start = first;
                    values.loop_end = last;
                } else {
                    values.looping = !values.looping;
                }
                if values.looping
                    && (self.clip_follows_scope(clip) || values.source_start >= values.loop_end)
                {
                    values.source_start = values.loop_start;
                }
                self.commit_midi_clip_loop(clip, values);
            }
        } else if !self.audio_detail.event.source_view {
            if !self.audio_loop_current() {
                return true;
            }
            let Some(source) = state.project.clip(clip) else {
                return true;
            };
            let root = source.audio_event_root();
            let active = source
                .audio_edit()
                .and_then(|e| e.placement)
                .map_or(source.looping(), |p| {
                    p.mode == hex_project::AudioViewMode::Repeat
                });
            let selected = self
                .audio_loop_time_selection()
                .filter(|(a, b)| a != b)
                .map(|(a, b)| (a.min(b), a.max(b)));
            let edit = match selected {
                Some((start, end))
                    if (root.placement.is_some() || root.loop_range.is_some())
                        && (start, end) == root.loop_bounds() =>
                {
                    AudioEdit::Toggle(!active)
                }
                Some((start, end)) => {
                    AudioEdit::Resize(self.audio_scope_operation(clip, start, end, true))
                }
                None => AudioEdit::Toggle(!active),
            };
            self.commit_audio_loop_edit(clip, edit);
        }
        true
    }
    fn displayed_loop_preview(&self) -> Option<&Preview> {
        self.slide_preview().or_else(|| {
            self.audio_detail
                .clip_loop
                .pending
                .as_ref()
                .filter(|p| p.generation == self.project_generation)
                .map(|p| &p.preview)
        })
    }

    pub(super) fn displayed_loop_clip_id(&self) -> Option<ClipId> {
        self.sliding_clip()
            .or_else(|| self.audio_detail.clip_loop.pending.as_ref().map(|p| p.clip))
    }

    pub(super) fn pending_clip_loop_midi(&self, clip: ClipId) -> Option<SourceValues> {
        if self.displayed_loop_clip_id() != Some(clip) {
            return None;
        }
        match self.displayed_loop_preview()? {
            Preview::Midi { values, .. } => Some(*values),
            _ => None,
        }
    }
    fn pending_midi_clip_loop_clip(&self) -> Option<&hex_project::MidiClip> {
        match self.displayed_loop_preview()? {
            Preview::Midi { clip, .. } => clip.as_ref(),
            _ => None,
        }
    }
    pub(super) fn displaying_audio_slide(&self, id: ClipId) -> bool {
        matches!(
            self.displayed_loop_preview(),
            Some(Preview::Audio {
                clip,
                edit: AudioEdit::Resize(AudioViewResizeOperation::Slide { .. }),
            }) if clip.id() == id
        )
    }

    pub(super) fn pending_clip_loop_audio(&self, clip: ClipId) -> Option<&Clip> {
        self.pending_audio_clip_loop()
            .filter(|preview| preview.id() == clip)
    }

    fn pending_audio_clip_loop(&self) -> Option<&Clip> {
        match self.displayed_loop_preview()? {
            Preview::Audio { clip, .. } => Some(clip),
            _ => None,
        }
    }
    pub(super) fn commit_midi_clip_scope_range(
        &mut self,
        clip: ClipId,
        start: hex_project::BeatTime,
        end: hex_project::BeatTime,
        looping: bool,
    ) {
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let Some(clip_item) = state.project.midi_clip(clip) else {
            return;
        };
        let (operation, result) = if looping && self.clip_follows_scope(clip) {
            (
                hex_project::MidiViewResizeOperation::FollowScope { start, end },
                clip_item.with_followed_scope(start, end),
            )
        } else {
            (
                hex_project::MidiViewResizeOperation::ScopeRange {
                    start,
                    end,
                    looping,
                },
                clip_item.with_scope_range(start, end, looping),
            )
        };
        let preview = match result {
            Ok(preview) => preview,
            Err(error) => {
                self.error = Some(error.to_string().into());
                return;
            }
        };
        let displayed = SourceValues::from_clip(&preview);
        self.commit_midi_clip_command(
            clip,
            displayed,
            Some(preview),
            MidiEdit::Resize(operation),
            Command::from(hex_project::MidiCommand::ResizeMidiClipView { clip, operation }),
        );
    }

    pub(super) fn commit_midi_clip_loop(&mut self, clip: ClipId, mut values: SourceValues) {
        if self.edit_pending() || self.audio_detail.clip_loop.pending.is_some() {
            return;
        }
        if values.looping
            && self.clip_follows_scope(clip)
            && let Some(state) = self.state.as_ref()
            && let Some(current) = SourceValues::for_clip(&state.project, clip)
            && (values.loop_start, values.loop_end, values.looping)
                != (current.loop_start, current.loop_end, current.looping)
        {
            if state.project.midi_clip(clip).is_some() {
                self.commit_midi_clip_scope_range(
                    clip,
                    hex_project::BeatTime::from_raw(values.loop_start),
                    hex_project::BeatTime::from_raw(values.loop_end),
                    true,
                );
                return;
            }
            values.source_start = values.loop_start;
        }
        let Some((command, edit, preview_clip)) = self.state.as_ref().and_then(|s| {
            let command = midi_source_controls::edit_command(&s.project, clip, values)?;
            let edit = match &command {
                Command::Midi(cmd) => match cmd.as_ref() {
                    MidiCommand::ResizeMidiClipView { operation, .. } => {
                        MidiEdit::Resize(*operation)
                    }
                    MidiCommand::SetMidiClipSource { .. } => MidiEdit::Source(values),
                    _ => return None,
                },
                Command::Clip(cmd) => match cmd.as_ref() {
                    ClipCommand::SetSessionMidiClipSource { .. } => MidiEdit::Session(values),
                    _ => return None,
                },
                _ => return None,
            };
            let preview_clip =
                s.project
                    .midi_clip(clip)
                    .and_then(|arrangement| match command.as_midi() {
                        Some(MidiCommand::ResizeMidiClipView {
                            operation:
                                hex_project::MidiViewResizeOperation::PlayStart { source_start },
                            ..
                        }) => arrangement.with_play_start(*source_start).ok(),
                        Some(MidiCommand::ResizeMidiClipView {
                            operation: hex_project::MidiViewResizeOperation::ClipEnd { end },
                            ..
                        }) => arrangement.with_clip_end(*end).ok(),
                        Some(MidiCommand::ResizeMidiClipView {
                            operation:
                                hex_project::MidiViewResizeOperation::ScopeRange {
                                    start,
                                    end,
                                    looping,
                                },
                            ..
                        }) => arrangement.with_scope_range(*start, *end, *looping).ok(),
                        _ => None,
                    });
            Some((command, edit, preview_clip))
        }) else {
            return;
        };
        self.commit_midi_clip_command(clip, values, preview_clip, edit, command);
    }
    fn commit_midi_clip_command(
        &mut self,
        clip: ClipId,
        values: SourceValues,
        preview_clip: Option<hex_project::MidiClip>,
        edit: MidiEdit,
        command: Command,
    ) {
        if self.edit_pending() || self.audio_detail.clip_loop.pending.is_some() {
            return;
        }
        self.audio_detail.clip_loop.pending = Some(Pending {
            replayed: false,
            revision: self.state.as_ref().map_or(0, |state| state.revision),
            generation: self.project_generation,
            clip,
            preview: Preview::Midi {
                values,
                clip: preview_clip,
                edit,
            },
            start_camera: None,
            receipt: Receipt::new(self.project_generation),
        });
        if !self.enqueue(Request::Edit(command)) {
            self.retire_pending_clip_loop();
        }
    }
    pub(super) fn commit_audio_clip_loop(
        &mut self,
        clip: ClipId,
        operation: AudioViewResizeOperation,
    ) {
        let operation = match operation {
            AudioViewResizeOperation::ScopeRange {
                start,
                end,
                looping,
            } => self.audio_scope_operation(clip, start, end, looping),
            operation => operation,
        };
        self.commit_audio_loop_edit(clip, AudioEdit::Resize(operation));
    }
    fn commit_audio_loop_edit(&mut self, clip: ClipId, edit: AudioEdit) {
        let play_start = matches!(
            edit,
            AudioEdit::Resize(
                AudioViewResizeOperation::PlayStart { .. } | AudioViewResizeOperation::Slide { .. }
            )
        );
        let recovering = play_start && self.recovering_clip_play_start(clip);
        if (play_start && self.audio_pub.recovery.generation().is_some() && !recovering)
            || (self.edit_pending() && !recovering)
            || self.audio_detail.clip_loop.pending.is_some()
        {
            return;
        }
        let preview = self.state.as_ref().and_then(|s| match edit {
            AudioEdit::Toggle(looping) => Some(s.project.preview_audio_clip_looping(clip, looping)),
            AudioEdit::Resize(operation) => {
                let source = s.project.clip(clip)?;
                let asset = s.project.asset(source.asset())?;
                Some(hex_project::preview_audio_view_resize(
                    source,
                    s.project.tempo_map(),
                    asset.playback_frames(),
                    operation,
                ))
            }
        });
        let preview = match preview {
            Some(Ok(preview)) => preview,
            Some(Err(error)) => {
                self.error = Some(error.to_string().into());
                return;
            }
            None => return,
        };
        let start_camera = match edit {
            AudioEdit::Resize(AudioViewResizeOperation::PlayStart { position }) => {
                self.audio_play_start_camera(clip, position)
            }
            _ => None,
        };
        self.audio_detail.clip_loop.pending = Some(Pending {
            replayed: false,
            revision: self.state.as_ref().map_or(0, |state| state.revision),
            generation: self.project_generation,
            clip,
            start_camera,
            preview: Preview::Audio {
                clip: preview,
                edit,
            },
            receipt: Receipt::new(self.project_generation),
        });
        let command = match edit {
            AudioEdit::Resize(operation) => {
                Command::from(hex_project::ClipCommand::ResizeAudioClipView { clip, operation })
            }
            AudioEdit::Toggle(looping) => {
                Command::from(hex_project::ClipCommand::SetClipLooping { clip, looping })
            }
        };
        if !self.enqueue(Request::Edit(command)) {
            self.retire_pending_clip_loop();
        }
    }
    pub(super) fn pending_clip_loop_matches(&self, request: &Request) -> bool {
        let Some(p) = self
            .audio_detail
            .clip_loop
            .pending
            .as_ref()
            .filter(|p| p.receipt.is_queued())
        else {
            return false;
        };
        let Request::Edit(command) = request else {
            return false;
        };
        match (&p.preview, command) {
            (
                Preview::Audio {
                    edit: AudioEdit::Resize(operation),
                    ..
                },
                Command::Clip(cmd),
            ) => matches!(
                cmd.as_ref(),
                ClipCommand::ResizeAudioClipView {
                    clip,
                    operation: actual,
                } if *clip == p.clip && operation == actual
            ),
            (
                Preview::Audio {
                    edit: AudioEdit::Toggle(looping),
                    ..
                },
                Command::Clip(cmd),
            ) => matches!(
                cmd.as_ref(),
                ClipCommand::SetClipLooping {
                    clip,
                    looping: actual,
                } if *clip == p.clip && looping == actual
            ),
            (
                Preview::Midi {
                    edit: MidiEdit::Resize(operation),
                    ..
                },
                Command::Midi(cmd),
            ) => matches!(
                cmd.as_ref(),
                MidiCommand::ResizeMidiClipView {
                    clip,
                    operation: actual,
                } if *clip == p.clip && operation == actual
            ),
            (
                Preview::Midi {
                    edit: MidiEdit::Source(v),
                    ..
                },
                Command::Midi(cmd),
            ) => matches!(
                cmd.as_ref(),
                MidiCommand::SetMidiClipSource {
                    clip,
                    source_length,
                    source_start,
                    looping,
                    length,
                    ..
                } if *clip == p.clip
                    && source_length.raw() == v.source_length
                    && source_start.raw() == v.source_start
                    && *looping == v.looping
                    && length.raw() == v.arrangement_length
            ),
            (
                Preview::Midi {
                    edit: MidiEdit::Session(v),
                    ..
                },
                Command::Clip(cmd),
            ) => matches!(
                cmd.as_ref(),
                ClipCommand::SetSessionMidiClipSource {
                    clip,
                    source_length,
                    source_start,
                    loop_start,
                    loop_end,
                    looping,
                } if *clip == p.clip
                    && source_length.raw() == v.source_length
                    && source_start.raw() == v.source_start
                    && loop_start.raw() == v.loop_start
                    && loop_end.raw() == v.loop_end
                    && *looping == v.looping
            ),
            _ => false,
        }
    }
    pub(super) fn clip_loop_submitted(&mut self) {
        if let Some(p) = &mut self.audio_detail.clip_loop.pending {
            p.receipt.submitted(self.worker_requests_pending);
        }
    }
    pub(super) fn retire_pending_clip_loop(&mut self) -> bool {
        let retired = self.audio_detail.clip_loop.pending.take().is_some();
        if retired {
            if let Some(state) = &self.state {
                self.audio_detail
                    .clip_loop
                    .reconcile_follow(&state.project, false);
            }
            self.service.retire_arrangement_play_start_audition();
        }
        retired
    }
    pub(super) fn clip_loop_request_complete(&mut self, event: &Event) -> Option<Request> {
        if event.project_replaced {
            self.cancel_audio_loop_gesture();
        }
        let disposition =
            self.audio_detail
                .clip_loop
                .pending
                .as_mut()
                .map_or(Disposition::Waiting, |p| {
                    p.receipt.observe(
                        self.project_generation,
                        event.project_replaced,
                        event.request_complete,
                    )
                });
        if disposition == Disposition::Terminal
            && let Some(pending) = self.audio_detail.clip_loop.pending.as_mut()
            && !pending.replayed
            && let Preview::Audio {
                edit: AudioEdit::Resize(operation),
                ..
            } = pending.preview
            && event.resident_edit_source_unavailable
                == Some(hex_engine::AudioSourceContext {
                    project_generation: pending.generation,
                    editor_revision: pending.revision,
                })
            && event.state.revision == pending.revision
        {
            pending.receipt = Receipt::new(pending.generation);
            return Some(Request::Edit(Command::from(
                hex_project::ClipCommand::ResizeAudioClipView {
                    clip: pending.clip,
                    operation,
                },
            )));
        }
        if disposition != Disposition::Waiting
            && let Some(pending) = self.audio_detail.clip_loop.pending.take()
        {
            if event.error.is_some() {
                self.audio_detail
                    .clip_loop
                    .reconcile_follow(&event.state.project, event.project_replaced);
            }
            self.service.retire_arrangement_play_start_audition();
            if disposition == Disposition::Terminal
                && let Some(camera) = pending.start_camera
            {
                self.install_audio_play_start_camera(
                    pending.clip,
                    pending.generation,
                    camera,
                    &event.state.project,
                );
            }
        }
        None
    }

    pub(super) fn mark_replayed_clip_loop(&mut self, request: &Request) {
        if self.pending_clip_loop_matches(request)
            && let Some(pending) = &mut self.audio_detail.clip_loop.pending
        {
            pending.replayed = true;
        }
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
pub(super) fn click_follow_scope(
    editor: &gpui::Entity<EditorView>,
    visual: &mut gpui::VisualTestContext,
    surface: &'static str,
    checked: bool,
) {
    let at = visual.debug_bounds(surface).unwrap().center();
    visual.simulate_mouse_down(at, gpui::MouseButton::Right, gpui::Modifiers::default());
    visual.simulate_mouse_up(at, gpui::MouseButton::Right, gpui::Modifiers::default());
    visual.run_until_parked();
    let item = visual
        .debug_bounds("context-menu-item")
        .expect("clip scope menu");
    editor.read_with(visual, |v, _| {
        let item = &v.interaction.context_menu.as_ref().unwrap().items[0];
        assert_eq!(item.label, "follow scope bar");
        assert_eq!(item.checked, checked);
        assert!(!v.interaction.scope_follow.enabled());
    });
    visual.simulate_click(item.center(), gpui::Modifiers::default());
}
