//! Held input only: the Window lease does not own an admitted edit or receipt.
//! Bind callbacks to the displayed clip/generation/revision; edit helpers retain
//! canonical validation and Pending retains frozen geometry across release/ACK.
//! Source loss discards only the still-held gesture, never an admitted preview.
use super::{EditorView, Kind};
use gpui::{Context, CursorStyle, MouseButton, MouseMoveEvent, MouseUpEvent, Window};

impl Kind {
    pub(super) fn pointer_cursor(self) -> CursorStyle {
        match self {
            Self::Select => CursorStyle::Arrow,
            Self::Header { modifiers, .. } if modifiers.shift => CursorStyle::Arrow,
            Self::Header { .. } => CursorStyle::OpenHand,
            Self::PlayStart { .. }
            | Self::ClipEnd { .. }
            | Self::WarpMarker { .. }
            | Self::Slide(_) => CursorStyle::ResizeLeftRight,
            Self::RangeMove { .. }
            | Self::FreeRangeMove { .. }
            | Self::Move {
                duplicate: false, ..
            } => CursorStyle::OpenHand,
            Self::Move {
                duplicate: true, ..
            } => CursorStyle::DragCopy,
            Self::Leading(_) => CursorStyle::ResizeLeftBracket,
            Self::Trailing(_) => CursorStyle::ResizeRightBracket,
            Self::Fade(fade) => fade.pointer_cursor(),
            Self::Gain { .. } => CursorStyle::ResizeUpDown,
        }
    }
}

impl EditorView {
    pub(super) fn audio_event_pointer_cursor(&self, kind: Kind) -> CursorStyle {
        if matches!(kind, Kind::Select) {
            self.time_selection_pointer_cursor(kind.pointer_cursor())
        } else {
            kind.pointer_cursor()
        }
    }

    pub(super) fn capture_audio_event_pointer(
        &self,
        kind: Kind,
        window: &mut Window,
        cx: &Context<Self>,
    ) -> bool {
        let Some(source) = self.audio_detail.event.owner else {
            return false;
        };
        let revision = self.audio_detail.event.revision;
        let owner = cx.entity().downgrade();
        let cancelled = owner.clone();
        window.capture_pointer(
            cx.entity_id(),
            MouseButton::Left,
            self.audio_event_pointer_cursor(kind),
            move |event, window, cx| {
                let moved = event.downcast_ref::<MouseMoveEvent>();
                let released = event
                    .downcast_ref::<MouseUpEvent>()
                    .filter(|event| event.button == MouseButton::Left);
                let Some(position) = moved
                    .map(|event| event.position)
                    .or_else(|| released.map(|event| event.position))
                else {
                    return;
                };
                let _ = owner.update(cx, |view, cx| {
                    if view.audio_detail.event.owner != Some(source)
                        || view.audio_detail.event.revision != revision
                    {
                        return;
                    }
                    // Existing pointer operations validate canonical source/revision.
                    // This boundary guards the captured display owner and focus.
                    let inline = view
                        .audio_detail
                        .event
                        .inline
                        .as_ref()
                        .is_some_and(|v| v.drag.is_some() && v.focus.is_focused(window));
                    if !inline && !view.audio_detail.focus.is_focused(window) {
                        if view.audio_detail.event.gesture.take().is_some() {
                            view.sync_held_play_start_audition();
                            view.reconcile_gain_audition();
                            cx.notify();
                        }
                        view.audio_detail.event.fade_key_held = false;
                        return;
                    }
                    let Some(gesture) = view.audio_detail.event.gesture.as_ref() else {
                        return;
                    };
                    if !f32::from(position.x).is_finite() || !f32::from(position.y).is_finite() {
                        view.audio_detail.event.gesture = None;
                        view.sync_held_play_start_audition();
                        view.reconcile_gain_audition();
                        cx.notify();
                        return;
                    }
                    let fade = matches!(gesture.kind, Kind::Fade(_));
                    let gain = matches!(gesture.kind, Kind::Gain { .. });
                    if let Some(event) = moved {
                        if fade {
                            view.update_audio_event_fade_pointer(
                                event.position,
                                event.modifiers.secondary(),
                                event.modifiers.shift,
                                event.modifiers.alt,
                                window,
                                cx,
                            );
                        } else if gain {
                            let x = f32::from(event.position.x);
                            let y = f32::from(event.position.y);
                            if !view.maybe_promote_gain_to_move(x, y, event.modifiers) {
                                view.event_update_gain(x, y, event.modifiers.shift);
                            }
                            cx.notify();
                        } else {
                            view.event_update_pointer(f32::from(event.position.x), event.modifiers);
                            cx.notify();
                        }
                    } else if let Some(event) = released {
                        if fade {
                            view.finish_audio_event_fade_pointer(
                                event.position,
                                event.modifiers.secondary(),
                                event.modifiers.shift,
                                event.modifiers.alt,
                                window,
                                cx,
                            );
                        } else if gain {
                            let x = f32::from(event.position.x);
                            let y = f32::from(event.position.y);
                            if view.maybe_promote_gain_to_move(x, y, event.modifiers) {
                                view.event_release_pointer(x, event.modifiers);
                            } else {
                                view.event_update_gain(x, y, event.modifiers.shift);
                                if let Some(gesture) = view.audio_detail.event.gesture.take()
                                    && let Some(operation) = gesture.operation
                                {
                                    view.finish_gain_audition();
                                    view.event_commit(operation);
                                    if view.audio_detail.event.pending.is_none() {
                                        view.service.retire_arrangement_gain_audition();
                                    }
                                } else {
                                    view.set_held_gain_audition(None);
                                }
                            }
                            cx.notify();
                        } else {
                            view.event_release_pointer(
                                f32::from(event.position.x),
                                event.modifiers,
                            );
                            if let Some(inline) = &mut view.audio_detail.event.inline {
                                inline.drag = None;
                            }
                            cx.notify();
                        }
                    }
                });
            },
            move |window, cx| {
                let _ = cancelled.update(cx, |view, cx| {
                    if view.audio_detail.event.owner == Some(source)
                        && view.audio_detail.event.revision == revision
                        && view.audio_detail.event.gesture.take().is_some()
                    {
                        if let Some(inline) = &mut view.audio_detail.event.inline {
                            inline.drag = None;
                        }
                        view.sync_held_play_start_audition();
                        view.reconcile_gain_audition();
                        if !view.audio_detail.focus.is_focused(window) {
                            view.audio_detail.event.fade_key_held = false;
                        }
                        cx.notify();
                    }
                });
            },
            cx,
        )
    }
}
