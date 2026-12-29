//! A ruler popup keeps the clip-local cursor that was visible when it opened.
use super::*;
use crate::editor::midi_source_controls::SourceValues;

#[derive(Clone, Copy)]
pub(in crate::editor) enum ClipStart {
    Audio(u64),
    Midi(SourceValues),
}

#[derive(Clone, Copy)]
pub(in crate::editor) struct ClipStartAction {
    generation: u64,
    revision: u64,
    clip: ClipId,
    start: ClipStart,
}

impl ClipStartAction {
    pub(super) fn current(self, view: &EditorView) -> bool {
        view.project_generation == self.generation
            && view
                .state
                .as_ref()
                .is_some_and(|s| s.revision == self.revision)
            && view.detail_clip_id() == Some(self.clip)
            && view.audio_detail.clip_view_open
            && !view.edit_pending()
            && !view.audio_detail.clip_loop.has_pending()
            && !view.clip_loop_held()
            && match self.start {
                ClipStart::Audio(position) => view.audio_start_cursor() == Some(position),
                ClipStart::Midi(values) => {
                    view.midi_editor.piano_view_clip == Some((self.generation, self.clip))
                        && view.midi_editor.marker == Some(values.source_start)
                        && !view.midi_editor.ruler.held()
                        && view.midi_editor.time_selection.gesture.is_none()
                }
            }
    }

    pub(super) fn run(self, view: &mut EditorView) {
        if !self.current(view) {
            return;
        }
        match self.start {
            ClipStart::Audio(position) => view.commit_audio_clip_loop(
                self.clip,
                hex_project::AudioViewResizeOperation::PlayStart { position },
            ),
            ClipStart::Midi(values) => view.commit_midi_clip_loop(self.clip, values),
        }
    }
}

impl EditorView {
    pub(in crate::editor) fn open_clip_start_menu(
        &mut self,
        position: Point<Pixels>,
        start: ClipStart,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(clip), Some(state)) = (self.detail_clip_id(), self.state.as_ref()) else {
            return;
        };
        let action = ClipStartAction {
            generation: self.project_generation,
            revision: state.revision,
            clip,
            start,
        };
        if self.has_blocking_overlay() || cx.has_active_drag() || !action.current(self) {
            return;
        }
        self.replace_context_menu(
            position,
            vec![MenuItem {
                label: "set start here",
                swatch: None,
                checked: false,
                action: EditorContextAction::SetClipStart(action),
            }],
            window,
            cx,
        );
        cx.stop_propagation();
        cx.notify();
    }
}

#[derive(Clone, Copy)]
pub(in crate::editor) struct ClipScopeAction {
    generation: u64,
    revision: u64,
    clip: ClipId,
}

impl ClipScopeAction {
    pub(super) fn current(self, view: &EditorView) -> bool {
        view.project_generation == self.generation
            && view.detail_clip_id() == Some(self.clip)
            && view.audio_detail.clip_view_open
            && !view.edit_pending()
            && !view.clip_loop_held()
            && !view.audio_detail.clip_loop.has_pending()
            && !view.midi_editor.ruler.held()
            && view.audio_detail.event.gesture.is_none()
            && view
                .state
                .as_ref()
                .is_some_and(|s| s.revision == self.revision)
    }

    pub(super) fn run(self, view: &mut EditorView) {
        if self.current(view) {
            view.toggle_clip_scope_follow(self.clip);
        }
    }
}

impl EditorView {
    pub(in crate::editor) fn open_clip_scope_menu(
        &mut self,
        clip: ClipId,
        generation: u64,
        revision: u64,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let action = ClipScopeAction {
            clip,
            generation,
            revision,
        };
        if self.has_blocking_overlay() || cx.has_active_drag() || !action.current(self) {
            return;
        }
        self.replace_context_menu(
            position,
            vec![MenuItem {
                label: "follow scope bar",
                swatch: None,
                checked: self.clip_follows_scope(clip),
                action: EditorContextAction::FollowClipScope(action),
            }],
            window,
            cx,
        );
        cx.stop_propagation();
        cx.notify();
    }
}
