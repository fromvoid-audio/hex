//! View-only key-gutter zoom through the existing shared splitter input. The
//! local snapshot retains the original pitch range; cancellation keeps the last
//! finite viewport. No project command, history or released preview is owned here.
use super::{EditorView, midi_scene::SceneKey};
use gpui::{Context, Pixels, Size, Window};
use hex_widgets::{SplitterEvent, SplitterGesture, SplitterInput};

pub(super) struct Zoom {
    gesture: SplitterGesture,
    scene: SceneKey,
    applied_pitch: super::PitchViewport,
    note_fit: bool,
    viewport: Size<Pixels>,
    grid_height: f32,
}
impl EditorView {
    pub(super) fn reconcile_piano_pitch_zoom(&mut self, window: &Window, cx: &mut Context<Self>) {
        let invalid = self.midi_editor.piano_pitch_zoom.as_ref().is_some_and(|z| {
            self.project_generation != z.scene.generation
                || self
                    .state
                    .as_ref()
                    .is_none_or(|s| s.revision != z.scene.revision)
                || self.detail_midi_clip_data() != Some(z.scene.clip)
                || self.midi_editor.piano_beat_start != z.scene.beat_start
                || self.midi_editor.piano_beat_span.raw() != z.scene.beat_span
                || self.midi_editor.piano_pitch != z.applied_pitch
                || !self.audio_detail.clip_view_open
                || self.device_panel.active
                || self.interaction.context_menu.is_some()
                || !self.midi_editor.focus.is_focused(window)
                || !z.gesture.matches_window(window)
                || window.viewport_size() != z.viewport
                || self.piano_grid_height() != z.grid_height
        });
        if invalid {
            self.midi_editor.piano_pitch_zoom = None;
            cx.notify();
        }
    }
    pub(super) fn piano_pitch_input(&self, cx: &Context<Self>) -> SplitterInput<Self> {
        SplitterInput::new(
            cx.entity(),
            |v| v.midi_editor.piano_pitch_zoom.as_ref().map(|z| z.gesture),
            Self::piano_pitch_event,
        )
    }
    fn piano_pitch_event(
        &mut self,
        event: SplitterEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match event {
            SplitterEvent::Begin(gesture) => {
                if !self.audio_detail.clip_view_open
                    || self.device_panel.active
                    || self.interaction.context_menu.is_some()
                {
                    return false;
                }
                let Some(clip) = self.detail_midi_clip_data() else {
                    return false;
                };
                let Some(revision) = self.state.as_ref().map(|s| s.revision) else {
                    return false;
                };
                let pitch = self.midi_editor.piano_pitch;
                self.cancel_midi_note_gesture();
                self.midi_editor.focus.focus(window);
                self.midi_editor.piano_pitch_zoom = Some(Zoom {
                    gesture,
                    scene: SceneKey {
                        generation: self.project_generation,
                        revision,
                        clip,
                        beat_start: self.midi_editor.piano_beat_start,
                        beat_span: self.midi_editor.piano_beat_span.raw(),
                        pitch,
                    },
                    applied_pitch: pitch,
                    note_fit: self.midi_editor.piano_pitch_note_fit,
                    viewport: window.viewport_size(),
                    grid_height: self.piano_grid_height(),
                });
                cx.notify();
                true
            }
            SplitterEvent::Change(delta) | SplitterEvent::Commit(delta) => {
                self.reconcile_piano_pitch_zoom(window, cx);
                let Some(z) = self.midi_editor.piano_pitch_zoom.as_mut() else {
                    return false;
                };
                if !delta.is_finite() {
                    self.midi_editor.piano_pitch_zoom = None;
                    cx.notify();
                    return true;
                }
                let Some(pitch) = z.scene.pitch.zoom_at(z.grid_height, 0.5, delta) else {
                    return false;
                };
                if matches!(event, SplitterEvent::Change(_))
                    && self.midi_editor.piano_pitch == pitch
                {
                    return false;
                }
                if self.midi_editor.piano_pitch != pitch {
                    self.midi_editor.piano_pitch = pitch;
                    self.midi_editor.piano_pitch_note_fit = z.note_fit && pitch == z.scene.pitch;
                    z.applied_pitch = pitch;
                }
                if matches!(event, SplitterEvent::Commit(_)) {
                    self.midi_editor.piano_pitch_zoom = None;
                }
                cx.notify();
                true
            }
            SplitterEvent::Cancel(_) => {
                let changed = self.midi_editor.piano_pitch_zoom.take().is_some();
                if changed {
                    cx.notify();
                }
                changed
            }
        }
    }
}
