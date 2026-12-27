//! Option-drag on an Arrangement audio clip's top edge adjusts gain. The Window
//! lease owns held input. The ordinary FIFO receipt retains the released value
//! until canonical installation.
//! Release freezes the ordinary clip-property scope: selected audio clips retain
//! their relative gains in one EditClips command; a single audio clip
//! uses its typed gain command.
//! Pointer updates replace the worker's latest audition target.
use super::{
    EditorView, ViewState,
    drag::LaneBounds,
    pending_edit::{Disposition, Receipt},
    viewport::Viewport,
};
use crate::theme;
use gpui::{
    Context, MouseButton, MouseMoveEvent, MouseUpEvent, Pixels, Point, Window, div, prelude::*, px,
    rgb,
};
use hex_project::{Clip, ClipCommand, ClipGain, ClipId, Command, TrackId};
use hex_session::service::{ArrangementGainAudition, Event, GainEdit, Request};
use std::rc::Rc;

pub(super) const STRIP_MIN_WIDTH: f32 = 28.0;
pub(super) const STRIP_INSET: f32 = 9.0;
pub(super) const STRIP_HEIGHT: f32 = 4.0;

#[derive(Default)]
pub(super) struct State {
    held: Option<Drag>,
    pending: Option<Pending>,
    audition_held: bool,
}
struct Drag {
    generation: u64,
    revision: u64,
    clip: GainTarget,
    track: TrackId,
    viewport: Viewport,
    lane: LaneBounds,
    origin_y: f32,
    last_y: f32,
    moved: bool,
    value: f64,
    preview: ClipGain,
}
#[derive(Clone)]
struct GainTarget(Rc<Clip>);
impl GainTarget {
    fn id(&self) -> ClipId {
        self.0.id()
    }
    fn gain(&self) -> ClipGain {
        self.0.gain()
    }
    fn matches(&self, project: &hex_project::Project) -> bool {
        project.clip(self.0.id()) == Some(self.0.as_ref())
    }
}
struct Pending {
    command: Command,
    drag: Drag,
    receipt: Receipt,
}
impl Drag {
    fn source_current(&self, view: &EditorView) -> bool {
        self.generation == view.project_generation
            && view
                .state
                .as_ref()
                .is_some_and(|s| self.clip.matches(&s.project))
    }
    fn current(&self, view: &EditorView) -> bool {
        self.source_current(view)
            && view.mode == super::EditorMode::Arrangement
            && view.drag_available()
            && view.interaction.active_fade_drag.is_none()
            && view.interaction.active_clip_drag.is_none()
            && view.interaction.active_trim_drag.is_none()
            && view.midi_editor.active_trim_drag.is_none()
            && view.interaction.time_selection_gesture.is_none()
            && view.interaction.time_range_move_gesture.is_none()
            && view.interaction.clip_paint_gesture.is_none()
            && !view.persistence.save_dialog_open
            && !view.persistence.export_dialog_open
            && !view.has_blocking_overlay()
            && view.state.as_ref().is_some_and(|s| {
                s.revision == self.revision
                    && view.visible_viewport(s.timeline_frames) == self.viewport
            })
            && view
                .timeline_caches
                .drag_lanes
                .get(&self.track)
                .is_some_and(|lane| {
                    (lane.left, lane.top, lane.width, lane.height)
                        == (
                            self.lane.left,
                            self.lane.top,
                            self.lane.width,
                            self.lane.height,
                        )
                })
    }
    fn command(&self) -> Command {
        Command::from(hex_project::ClipCommand::SetAudioClipGain {
            clip: self.clip.id(),
            millidb: self.preview.millidb(),
        })
    }
}
impl State {
    pub(super) fn held(&self) -> bool {
        self.held.is_some()
    }
    pub(super) fn has_displayed(&self) -> bool {
        self.held.is_some() || self.pending.is_some()
    }
    pub(super) fn affects_track(
        &self,
        track: &hex_project::Track,
        selection: &super::clip_selection::ClipSelection,
    ) -> bool {
        let Some(drag) = self
            .held
            .as_ref()
            .or_else(|| self.pending.as_ref().map(|pending| &pending.drag))
        else {
            return false;
        };
        if drag.track == track.id() {
            return true;
        }
        // Multi-clip selection gain drag adjusts every selected audio clip.
        selection.contains(drag.clip.id())
            && track
                .clips()
                .iter()
                .any(|clip| selection.contains(clip.id()))
    }
}
impl EditorView {
    pub(super) fn set_held_gain_audition(&mut self, edit: Option<GainEdit>) {
        let target = edit.and_then(|edit| {
            let state = self.state.as_ref()?;
            self.audio_status()
                .filter(|status| status.playing.load(std::sync::atomic::Ordering::Acquire))?;
            Some(ArrangementGainAudition {
                context: hex_engine::AudioSourceContext {
                    project_generation: self.project_generation,
                    editor_revision: state.revision,
                },
                edit,
            })
        });
        if self.interaction.clip_gain.audition_held || target.is_some() {
            self.interaction.clip_gain.audition_held = target.is_some();
            self.service.audition_arrangement_gain(target);
        }
    }
    pub(super) fn finish_gain_audition(&mut self) {
        if std::mem::take(&mut self.interaction.clip_gain.audition_held) {
            self.service.finish_arrangement_gain_audition();
        }
    }
    pub(super) fn reconcile_gain_audition(&mut self) {
        if self.interaction.clip_gain.audition_held
            && !self.interaction.clip_gain.held()
            && self.audio_detail.clip_controls.gain_preview(self).is_none()
            && !self.audio_detail.clip_controls.pitch_preview_current(self)
            && self.interaction.active_fade_drag.is_none()
            && !self.event_gain_held()
        {
            self.set_held_gain_audition(None);
        }
    }
    pub(super) fn clip_gain_audition_edit(
        &self,
        clip: ClipId,
        original: ClipGain,
        gain: ClipGain,
    ) -> Option<GainEdit> {
        if original == gain {
            return None;
        }
        let selected = self.selected_clip_ids();
        Some(if selected.len() > 1 && selected.contains(&clip) {
            GainEdit::Selection {
                clips: selected.into(),
                millidb: gain.millidb() - original.millidb(),
            }
        } else {
            GainEdit::Clip { clip, gain }
        })
    }
    pub(super) fn cancel_clip_gain(&mut self, cx: &mut Context<Self>) {
        if self.interaction.clip_gain.held.take().is_some() {
            self.set_held_gain_audition(None);
            cx.notify();
        }
    }
    pub(super) fn reconcile_clip_gain(&mut self) {
        if self
            .interaction
            .clip_gain
            .held
            .as_ref()
            .is_some_and(|g| !g.current(self))
        {
            self.interaction.clip_gain.held = None;
            self.set_held_gain_audition(None);
        }
    }
    pub(super) fn clip_gain_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.keystroke.key == "escape" && self.interaction.clip_gain.held.is_some() {
            self.cancel_clip_gain(cx);
            cx.stop_propagation();
            return true;
        }
        false
    }
    pub(super) fn held_gain_delta(&self) -> Option<i32> {
        let drag = self.interaction.clip_gain.held.as_ref()?;
        drag.moved
            .then(|| drag.preview.millidb() - drag.clip.gain().millidb())
    }

    pub(super) fn displayed_clip_gain(&self, clip: ClipId) -> Option<ClipGain> {
        self.interaction
            .clip_gain
            .held
            .as_ref()
            .filter(|d| d.current(self))
            .or_else(|| {
                self.interaction
                    .clip_gain
                    .pending
                    .as_ref()
                    .filter(|p| p.drag.source_current(self))
                    .map(|p| &p.drag)
            })
            .filter(|d| d.clip.id() == clip)
            .map(|d| d.preview)
    }
    pub(super) fn waveform_clip_gain(&self, clip: &Clip) -> Option<ClipGain> {
        let id = clip.id();
        if let Some(gain) = self.displayed_clip_gain(id) {
            return Some(gain);
        }
        if let Some(drag) = self
            .interaction
            .clip_gain
            .held
            .as_ref()
            .filter(|d| d.current(self))
            && self.clip_is_selected(drag.clip.id())
            && self.clip_is_selected(id)
        {
            return relative_gain(clip.gain(), drag.clip.gain(), drag.preview);
        }
        if let Some(pending) = self.interaction.clip_gain.pending.as_ref()
            && pending.drag.source_current(self)
            && let Some(ClipCommand::EditClips {
                clips,
                edit: hex_project::ClipEdit::GainBy { millidb },
            }) = pending.command.as_clip()
            && clips.contains(&id)
        {
            return ClipGain::new(clip.gain().millidb() + millidb).ok();
        }
        let (anchor, original, gain) = self.audio_detail.clip_controls.gain_preview(self)?;
        if anchor == id {
            Some(gain)
        } else if self.clip_is_selected(id) && self.clip_is_selected(anchor) {
            relative_gain(clip.gain(), original, gain)
        } else {
            None
        }
    }
    fn update_clip_gain(
        &mut self,
        position: Point<Pixels>,
        fine: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let y = f32::from(position.y);
        if !y.is_finite()
            || !f32::from(position.x).is_finite()
            || !self.focus.is_focused(window)
            || self
                .interaction
                .clip_gain
                .held
                .as_ref()
                .is_some_and(|d| !d.current(self))
        {
            self.cancel_clip_gain(cx);
            return;
        }
        if let Some(drag) = &mut self.interaction.clip_gain.held {
            // Integrate each segment so changing Shift does not jump the value.
            drag.value = (drag.value
                + (f64::from(drag.last_y) - f64::from(y)) * if fine { 10.0 } else { 100.0 })
            .clamp(
                f64::from(ClipGain::MIN_MILLIDB),
                f64::from(ClipGain::MAX_MILLIDB),
            );
            drag.last_y = y;
            drag.moved |= (f64::from(y) - f64::from(drag.origin_y)).abs() >= 1.0;
            let value = if !drag.moved {
                drag.clip.gain().millidb()
            } else {
                drag.value.round() as i32
            };
            let audition = if let Ok(gain) = ClipGain::new(value)
                && gain != drag.preview
            {
                drag.preview = gain;
                Some((drag.clip.id(), drag.clip.gain(), gain))
            } else {
                None
            };
            if let Some((clip, original, gain)) = audition {
                self.set_held_gain_audition(self.clip_gain_audition_edit(clip, original, gain));
            }
            cx.notify();
        }
    }
    fn finish_clip_gain(&mut self, cx: &mut Context<Self>) {
        if let Some(drag) = self.interaction.clip_gain.held.take()
            && drag.current(self)
            && drag.preview != drag.clip.gain()
        {
            let selected = self.selected_clip_ids();
            let command = if selected.len() > 1 && selected.contains(&drag.clip.id()) {
                Command::from(hex_project::ClipCommand::EditClips {
                    clips: selected,
                    edit: hex_project::ClipEdit::GainBy {
                        // Both validated values are in -60_000..=24_000.
                        millidb: drag.preview.millidb() - drag.clip.gain().millidb(),
                    },
                })
            } else {
                drag.command()
            };
            self.interaction.clip_gain.pending = Some(Pending {
                command: command.clone(),
                drag,
                receipt: Receipt::new(self.project_generation),
            });
            self.finish_gain_audition();
            if !self.enqueue(Request::Edit(command)) {
                self.retire_clip_gain();
            }
        } else {
            self.set_held_gain_audition(None);
        }
        cx.notify();
    }
    /// Start a clip gain Option-drag directly from an analytic lane hit without
    /// instantiating a per-clip gain handle `Div`.
    pub(super) fn begin_clip_gain_mouse_down(
        &mut self,
        track: TrackId,
        clip_id: ClipId,
        viewport: Viewport,
        event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !event.modifiers.alt {
            return false;
        }
        if self.is_clip_locked_by_bounce(clip_id) {
            self.error = Some(super::bounce_lock::BOUNCE_LOCKED_CLIP_ERROR.into());
            cx.notify();
            return false;
        }
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let Some(clip) = state.project.clip(clip_id).cloned() else {
            return false;
        };
        let Some(&lane) = self.timeline_caches.drag_lanes.get(&track) else {
            return false;
        };
        let generation = self.project_generation;
        let revision = state.revision;
        let original = GainTarget(Rc::new(clip));
        let drag = Drag {
            generation,
            revision,
            clip: original.clone(),
            track,
            viewport,
            lane,
            origin_y: f32::from(event.position.y),
            last_y: f32::from(event.position.y),
            moved: false,
            value: f64::from(original.gain().millidb()),
            preview: original.gain(),
        };
        if !drag.current(self)
            || self.interaction.clip_gain.held.is_some()
            || self.interaction.clip_gain.pending.is_some()
            || self.interaction.fade_key_held
            || self.arrangement_range_override_held()
            || !drag.origin_y.is_finite()
        {
            return false;
        }
        let owner = cx.entity().downgrade();
        let cancelled = owner.clone();
        if window.capture_pointer(
            cx.entity_id(),
            MouseButton::Left,
            gpui::CursorStyle::ResizeUpDown,
            move |event, window, cx| {
                let moved = event.downcast_ref::<MouseMoveEvent>();
                let released = event
                    .downcast_ref::<MouseUpEvent>()
                    .filter(|e| e.button == MouseButton::Left);
                if let Some((position, fine)) = moved
                    .map(|e| (e.position, e.modifiers.shift))
                    .or_else(|| released.map(|e| (e.position, e.modifiers.shift)))
                {
                    let _ = owner.update(cx, |view, cx| {
                        view.update_clip_gain(position, fine, window, cx);
                        if released.is_some() {
                            view.finish_clip_gain(cx);
                        }
                    });
                }
            },
            move |_, cx| {
                let _ = cancelled.update(cx, |view, cx| view.cancel_clip_gain(cx));
            },
            cx,
        ) {
            self.focus.focus(window);
            self.interaction.clip_gain.held = Some(drag);
            cx.notify();
            return true;
        }
        false
    }

    pub(super) fn clip_gain_handle(
        &self,
        state: &ViewState,
        track: TrackId,
        clip: &Clip,
        width: f32,
        viewport: Viewport,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        self.gain_handle(
            state,
            track,
            GainTarget(Rc::new(clip.clone())),
            width,
            viewport,
            cx,
        )
    }
    fn gain_handle(
        &self,
        state: &ViewState,
        track: TrackId,
        clip: GainTarget,
        width: f32,
        viewport: Viewport,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let clip_id = clip.id();
        let held = self
            .interaction
            .clip_gain
            .held
            .as_ref()
            .is_some_and(|d| d.clip.id() == clip_id && d.current(self));
        if !width.is_finite()
            || width < STRIP_MIN_WIDTH
            || self.is_clip_locked_by_bounce(clip_id)
            || (!held && (self.interaction.fade_key_held || self.arrangement_range_override_held()))
            || self.track_height(track) <= super::track_layout::HEADER_ONLY_HEIGHT
        {
            return None;
        }
        let lane = *self.timeline_caches.drag_lanes.get(&track)?;
        let generation = self.project_generation;
        let revision = state.revision;
        let original = clip;
        let owner = cx.entity_id();
        let active_theme = theme::ActiveTheme::get(cx);
        let displayed = self.displayed_clip_gain(clip_id);
        let value = displayed.unwrap_or(original.gain()).millidb();
        Some(
            div()
                .id(("clip-gain-handle", clip_id.value()))
                .debug_selector(move || format!("clip-gain-handle-{}", clip_id.value()))
                .absolute()
                .top_0()
                .left(px(STRIP_INSET))
                .right(px(STRIP_INSET))
                .h(px(STRIP_HEIGHT))
                .when(self.interaction.option_held || held, |s| {
                    s.cursor(gpui::CursorStyle::ResizeUpDown).hover(move |s| {
                        s.bg(rgb(theme::color_in(
                            active_theme,
                            theme::PaletteRole::Secondary,
                        )))
                    })
                })
                .when(held, |s| {
                    s.children([gpui::canvas(
                        |_, _, _| (),
                        move |_, _, window, _| {
                            window.renew_pointer_capture(owner, gpui::CursorStyle::ResizeUpDown);
                        },
                    )
                    .absolute()
                    .inset_0()])
                })
                .when(displayed.is_none(), |s| {
                    s.tooltip(move |_, cx| {
                        cx.new(|_| super::waveform::ClipTooltip {
                            kind: crate::tooltips::Kind::control("clip gain"),
                            name: format!(
                                shortcut!("gain {:+.1} db · ", option, "-drag · shift for fine"),
                                f64::from(value) / 1000.0
                            ),
                        })
                        .into()
                    })
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                        if !event.modifiers.alt {
                            return;
                        }
                        cx.stop_propagation();
                        let drag = Drag {
                            generation,
                            revision,
                            clip: original.clone(),
                            track,
                            viewport,
                            lane,
                            origin_y: f32::from(event.position.y),
                            last_y: f32::from(event.position.y),
                            moved: false,
                            value: f64::from(original.gain().millidb()),
                            preview: original.gain(),
                        };
                        if !drag.current(view)
                            || view.interaction.clip_gain.held.is_some()
                            || view.interaction.clip_gain.pending.is_some()
                            || view.interaction.fade_key_held
                            || view.arrangement_range_override_held()
                            || !drag.origin_y.is_finite()
                        {
                            return;
                        }
                        let owner = cx.entity().downgrade();
                        let cancelled = owner.clone();
                        if window.capture_pointer(
                            cx.entity_id(),
                            MouseButton::Left,
                            gpui::CursorStyle::ResizeUpDown,
                            move |event, window, cx| {
                                let moved = event.downcast_ref::<MouseMoveEvent>();
                                let released = event
                                    .downcast_ref::<MouseUpEvent>()
                                    .filter(|e| e.button == MouseButton::Left);
                                if let Some((position, fine)) = moved
                                    .map(|e| (e.position, e.modifiers.shift))
                                    .or_else(|| released.map(|e| (e.position, e.modifiers.shift)))
                                {
                                    let _ = owner.update(cx, |view, cx| {
                                        view.update_clip_gain(position, fine, window, cx);
                                        if released.is_some() {
                                            view.finish_clip_gain(cx);
                                        }
                                    });
                                }
                            },
                            move |_, cx| {
                                let _ = cancelled.update(cx, |view, cx| view.cancel_clip_gain(cx));
                            },
                            cx,
                        ) {
                            view.focus.focus(window);
                            view.interaction.clip_gain.held = Some(drag);
                            cx.notify();
                        }
                    }),
                )
                .on_click(|event, _, cx| {
                    if matches!(event, gpui::ClickEvent::Mouse(mouse) if mouse.down.modifiers.alt) {
                        cx.stop_propagation();
                    }
                })
                .into_any_element(),
        )
    }
    pub(super) fn clip_gain_matches(&self, request: &Request) -> bool {
        let Request::Edit(Command::Clip(right)) = request else {
            return false;
        };
        self.interaction
            .clip_gain
            .pending
            .as_ref()
            .is_some_and(|p| {
                p.receipt.is_queued()
                    && match (p.command.as_clip(), right.as_ref()) {
                        (
                            Some(ClipCommand::SetAudioClipGain {
                                clip: a,
                                millidb: av,
                            }),
                            ClipCommand::SetAudioClipGain {
                                clip: b,
                                millidb: bv,
                            },
                        ) => (a, av) == (b, bv),
                        (
                            Some(ClipCommand::EditClips { clips: a, edit: av }),
                            ClipCommand::EditClips { clips: b, edit: bv },
                        ) => (a, av) == (b, bv),
                        _ => false,
                    }
            })
    }

    pub(super) fn clip_gain_submitted(&mut self) {
        if let Some(p) = &mut self.interaction.clip_gain.pending {
            p.receipt.submitted(self.worker_requests_pending);
        }
    }
    pub(super) fn clip_gain_complete(&mut self, event: &Event) {
        if self
            .interaction
            .clip_gain
            .pending
            .as_mut()
            .is_some_and(|p| {
                p.receipt.observe(
                    self.project_generation,
                    event.project_replaced,
                    event.request_complete,
                ) != Disposition::Waiting
            })
        {
            self.retire_clip_gain();
        }
    }
    pub(super) fn retire_clip_gain(&mut self) -> bool {
        let retired = self.interaction.clip_gain.pending.take().is_some();
        if retired {
            self.service.retire_arrangement_gain_audition();
        }
        retired
    }
    pub(super) fn retire_abandoned_clip_gain(&mut self) -> bool {
        let abandoned = self
            .interaction
            .clip_gain
            .pending
            .as_ref()
            .is_some_and(|p| {
                !p.drag.source_current(self)
                    || (p.receipt.is_queued()
                        && !self.queued_requests().any(|r| self.clip_gain_matches(r)))
            });
        abandoned && self.retire_clip_gain()
    }
}

fn relative_gain(gain: ClipGain, original: ClipGain, preview: ClipGain) -> Option<ClipGain> {
    ClipGain::new(gain.millidb() + preview.millidb() - original.millidb()).ok()
}
