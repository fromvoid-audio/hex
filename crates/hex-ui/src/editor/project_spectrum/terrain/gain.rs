//! A press owns one track and the selection it started with, even as the mesh moves.
use super::*;
use crate::editor::{
    device_panel::NumericGestureLease, selection::TrackSelection, track_gain::apply_track_fader,
};
use hex_project::TrackId;
use hex_widgets::NumericEventPhase::{Begin, Cancel, Change, Commit};

pub(super) struct GainDrag {
    track: TrackId,
    selection: TrackSelection,
    generation: u64,
    origin: Pixels,
    initial: f32,
    value: Option<f32>,
    lease: NumericGestureLease,
    _escape: gpui::Subscription,
    _activation: gpui::Subscription,
}

impl GainDrag {
    pub fn current(&self, editor: &EditorView) -> bool {
        editor.project_generation == self.generation
            && editor.tracks.selection == self.selection
            && editor
                .state
                .as_ref()
                .is_some_and(|state| state.project.track(self.track).is_some())
    }

    pub fn readout(&self, track: TrackId) -> Option<String> {
        let value = self.value.filter(|_| track == self.track)?;
        Some(if value > 0. {
            format!("{:+.1} db", 20. * value.log10())
        } else {
            "−∞ db".into()
        })
    }

    fn finish(self, editor: &mut EditorView, commit: bool, cx: &mut Context<EditorView>) {
        if self.generation != editor.project_generation {
            return;
        }
        if let Some(value) = self.value {
            let phase = if commit && self.current(editor) {
                Commit
            } else {
                Cancel
            };
            if let Err(reason) = apply_track_fader(editor, self.track, &self.lease, phase, value) {
                editor.error = Some(reason.into());
                if phase == Commit {
                    let _ =
                        apply_track_fader(editor, self.track, &self.lease, Cancel, self.initial);
                }
            }
            cx.notify();
        }
    }
}

impl Terrain {
    pub(super) fn can_drag_gain(&self) -> bool {
        !self.frozen && !self.pan_mode
    }

    pub(super) fn press_gain(
        &mut self,
        track: TrackId,
        origin: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.gain_drag.is_some() || !self.can_drag_gain() {
            return;
        }
        let Some(owner) = self.editor.upgrade() else {
            return;
        };
        let editor = owner.read(cx);
        let Some(source) = editor
            .state
            .as_ref()
            .and_then(|state| state.project.track(track))
        else {
            return;
        };
        if !editor.tracks.selection.contains(track)
            || self
                .identity
                .is_none_or(|id| id.0 != editor.project_generation)
        {
            return;
        }
        let initial = editor.live_track_gain_display(track, source.gain());
        let selection = editor.tracks.selection.clone();
        let generation = editor.project_generation;
        let handle = window.window_handle();
        let weak = cx.weak_entity();
        let escape = cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle() == handle
                && event.keystroke.key == "escape"
                && weak
                    .update(cx, |view, cx| view.finish_gain(false, cx))
                    .unwrap_or(false)
            {
                cx.stop_propagation();
            }
        });
        let activation = cx.observe_window_activation(window, |view, window, cx| {
            if !window.is_window_active() {
                view.cancel_gain(cx);
            }
        });
        self.gain_drag = Some(GainDrag {
            track,
            selection,
            generation,
            origin,
            initial,
            value: None,
            lease: Rc::new(Cell::new(None)),
            _escape: escape,
            _activation: activation,
        });
        self.hover = None;
        self.drag = None;
        cx.notify();
    }

    pub(super) fn move_gain(&mut self, y: Pixels, cx: &mut Context<Self>) {
        let Some(drag) = self.gain_drag.as_mut() else {
            return;
        };
        let delta = f32::from(y - drag.origin);
        if drag.value.is_none() && delta.abs() < 3. {
            return;
        }
        let Some(value) = gain_drag::gain_at(drag.initial, delta) else {
            self.cancel_gain(cx);
            return;
        };
        if drag.value == Some(value) {
            return;
        }
        let result = self.editor.update(cx, |editor, cx| {
            if !drag.current(editor) {
                return false;
            }
            let result = (|| {
                if drag.value.is_none() {
                    apply_track_fader(editor, drag.track, &drag.lease, Begin, drag.initial)?;
                    drag.value = Some(drag.initial);
                }
                apply_track_fader(editor, drag.track, &drag.lease, Change, value)
            })();
            cx.notify();
            if let Err(reason) = result {
                editor.error = Some(reason.into());
                return false;
            }
            drag.value = Some(value);
            true
        });
        if !result.unwrap_or(false) {
            self.cancel_gain(cx);
        }
        cx.notify();
    }

    pub(super) fn finish_gain(&mut self, commit: bool, cx: &mut Context<Self>) -> bool {
        let Some(drag) = self.gain_drag.take() else {
            return false;
        };
        let _ = self
            .editor
            .update(cx, |editor, cx| drag.finish(editor, commit, cx));
        cx.notify();
        true
    }

    // Hide, replacement and teardown can be called from within an editor update.
    pub(super) fn cancel_gain(&mut self, cx: &mut Context<Self>) {
        if let Some(drag) = self.gain_drag.take() {
            let owner = self.editor.clone();
            cx.defer(move |cx| {
                let _ = owner.update(cx, |editor, cx| drag.finish(editor, false, cx));
            });
            cx.notify();
        }
    }
}
