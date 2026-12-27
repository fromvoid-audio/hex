//! Compact velocity-lane view. The pure model owns geometry/preview validation;
//! this adapter captures GPUI input and submits one canonical batch on release.
//! Accepted velocity values remain with midi_pending_drag until its exact reply.
#[path = "midi_velocity_pointer.rs"]
mod pointer;
#[path = "midi_velocity_size.rs"]
mod sizing;

use super::{
    EditorView,
    midi_group_drag::{GroupNote, capture_selected_notes},
    midi_stroke::CanvasBounds,
    midi_velocity::{self, Context, Gesture, Scene, SceneKey},
};
use crate::theme;
use gpui::{
    Bounds, Context as ViewContext, Div, MouseButton, MouseDownEvent, MouseMoveEvent,
    ScrollWheelEvent, canvas, div, fill, point, prelude::*, px, rgb, size,
};
use hex_project::NoteId;
use std::sync::Arc;

pub(super) struct State {
    open: bool,
    height: f32,
    pub(super) mode: super::midi_expression_ui::ExpressionLaneMode,
    scene: Option<Arc<Scene>>,
    pub(super) gesture: Option<Gesture>,
    marquee: Option<super::midi_selection::Marquee>,
    resize: Option<sizing::Resize>,
    hover: Option<NoteId>,
    cycle: Option<(SceneKey, [f32; 2], NoteId)>,
}
impl Default for State {
    fn default() -> Self {
        Self {
            open: true,
            height: 64.0,
            mode: super::midi_expression_ui::ExpressionLaneMode::Velocity,
            scene: None,
            gesture: None,
            marquee: None,
            resize: None,
            hover: None,
            cycle: None,
        }
    }
}
impl State {
    pub(super) fn is_open(&self) -> bool {
        self.open
    }
    pub(super) fn marquee(&self) -> Option<&super::midi_selection::Marquee> {
        self.marquee.as_ref()
    }
    pub(super) fn install_marquee(&mut self, marquee: super::midi_selection::Marquee) {
        self.marquee = Some(marquee);
    }

    pub(super) fn take_marquee(&mut self) -> Option<super::midi_selection::Marquee> {
        self.marquee.take()
    }
    pub(super) fn visible_height(&self) -> f32 {
        if self.open { self.height + 3.0 } else { 18.0 }
    }
    /// The editor coordinator owns marquee rollback; this retires value/resize state.
    pub(super) fn cancel_value_state(&mut self) -> bool {
        let changed = self.gesture.take().is_some()
            | self.resize.take().is_some()
            | self.hover.take().is_some();
        self.cycle = None;
        changed
    }
}
fn bounds_of(bounds: Bounds<gpui::Pixels>) -> CanvasBounds {
    CanvasBounds {
        x: f32::from(bounds.origin.x),
        y: f32::from(bounds.origin.y),
        width: f32::from(bounds.size.width),
        height: f32::from(bounds.size.height),
    }
}
impl EditorView {
    fn velocity_context(&self, bounds: CanvasBounds) -> Option<Context> {
        let state = self.state.as_ref()?;
        let clip = self.detail_midi_clip_data()?;
        Some(Context {
            scene: SceneKey {
                generation: self.project_generation,
                revision: state.revision,
                clip,
                start: self.midi_editor.piano_beat_start,
                span: self.midi_editor.piano_beat_span.raw(),
            },
            bounds,
            source_length: state.project.midi_source(clip)?.source_length().raw(),
            selection_epoch: self.midi_editor.selection.epoch(),
        })
    }
    pub(super) fn velocity_marquee_context(
        &self,
        bounds: CanvasBounds,
    ) -> Option<super::midi_selection::MarqueeContext> {
        let context = self.velocity_context(bounds)?;
        Some(super::midi_selection::MarqueeContext {
            scene: super::midi_scene::SceneKey {
                generation: context.scene.generation,
                revision: context.scene.revision,
                clip: context.scene.clip,
                beat_start: context.scene.start,
                beat_span: context.scene.span,
                pitch: self.midi_editor.piano_pitch,
            },
            bounds,
            selection_epoch: context.selection_epoch,
        })
    }
    pub(super) fn velocity_marquee_active(&self) -> bool {
        self.midi_editor.velocity.marquee.is_some()
    }
    pub(super) fn velocity_marquee_highlight(&self) -> Option<Arc<[NoteId]>> {
        let marquee = self.midi_editor.velocity.marquee.as_ref()?;
        let captured = marquee.context();
        (self.midi_editor.velocity.open
            && self.velocity_marquee_context(captured.bounds) == Some(captured))
        .then(|| marquee.highlighted())
    }
    pub(super) fn velocity_lane(
        &mut self,
        key_width: f32,
        cx: &mut ViewContext<Self>,
    ) -> Option<Div> {
        let state = Arc::clone(self.state.as_ref()?);
        let clip = self.detail_midi_clip_data()?;
        let source = state.project.midi_source(clip)?;
        let key = SceneKey {
            generation: self.project_generation,
            revision: state.revision,
            clip,
            start: self.midi_editor.piano_beat_start,
            span: self.midi_editor.piano_beat_span.raw(),
        };
        if self
            .midi_editor
            .velocity
            .scene
            .as_ref()
            .is_none_or(|scene| scene.key != key)
        {
            self.cancel_all_midi_marquees();
            self.midi_editor.velocity.cancel_value_state();
            self.midi_editor.velocity.cycle = None;
            match Scene::build(key, source.notes()) {
                Ok(scene) => self.midi_editor.velocity.scene = Some(Arc::new(scene)),
                Err(error) => {
                    self.error = Some(error.into());
                    return None;
                }
            }
        }
        let active_theme = theme::ActiveTheme::get(cx);
        let scene = Arc::clone(self.midi_editor.velocity.scene.as_ref()?);
        let mode = self.midi_editor.velocity.mode;
        let is_velocity = mode == super::midi_expression_ui::ExpressionLaneMode::Velocity;
        let label = if !is_velocity {
            mode.label().to_string()
        } else {
            self.midi_editor
                .velocity
                .hover
                .and_then(|id| scene.points().iter().find(|p| p.note.id == id))
                .map_or_else(
                    || "velocity".to_string(),
                    |point| {
                        format!(
                            "p{} · v{} · ch{}",
                            point.note.pitch,
                            self.midi_editor
                                .velocity
                                .gesture
                                .as_ref()
                                .and_then(|g| g.preview(point.note.id))
                                .unwrap_or(point.note.velocity),
                            point.note.channel + 1
                        )
                    },
                )
        };
        let mode_tabs = self
            .midi_editor
            .velocity
            .open
            .then(|| self.expression_mode_tabs(cx));
        let expression_controls = (self.midi_editor.velocity.open && !is_velocity)
            .then(|| self.expression_mode_controls(clip, cx));
        let header = div()
            .h(px(18.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .id("midi-velocity-toggle")
                    .debug_selector(|| "midi-velocity-toggle".into())
                    .h(px(18.0))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .cursor_pointer()
                    .child(theme::text(if self.midi_editor.velocity.open {
                        format!("▾ {label}")
                    } else {
                        format!("▸ {}", mode.label())
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|view, _, _, cx| {
                            view.midi_editor.velocity.open = !view.midi_editor.velocity.open;
                            view.cancel_midi_note_gesture();
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    ),
            )
            .when(self.midi_editor.velocity.open && is_velocity, |header| {
                let captured = self.velocity_random_context();
                let enabled = !self.edit_pending() && !self.midi_editor.selection.is_empty();
                header.child(
                    div()
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .text_xs()
                        .line_height(px(18.0))
                        .child(
                            div()
                                .id("midi-velocity-randomize")
                                .debug_selector(|| "midi-velocity-randomize".into())
                                .cursor_pointer()
                                .px_1()
                                .text_color(rgb(active_theme.color(if enabled {
                                    theme::PaletteRole::Text
                                } else {
                                    theme::PaletteRole::Muted
                                })))
                                .hover(move |style| {
                                    style.bg(rgb(active_theme.color(theme::PaletteRole::Hover)))
                                })
                                .tooltip(|_, cx| {
                                    cx.new(|_| super::transport::MiniTooltip {
                                        kind: crate::tooltips::Kind::control(
                                            "randomize velocities",
                                        ),
                                        description:
                                            "randomize selected velocities only · one undo".into(),
                                    })
                                    .into()
                                })
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    if let Some(captured) = captured {
                                        view.randomize_selected_velocities(captured);
                                    }
                                    cx.notify();
                                }))
                                .child(theme::text("rnd")),
                        )
                        .child(
                            div()
                                .id("midi-velocity-random-less")
                                .debug_selector(|| "midi-velocity-random-less".into())
                                .cursor_pointer()
                                .px_1()
                                .child(theme::text("−"))
                                .tooltip(|_, cx| {
                                    cx.new(|_| super::transport::MiniTooltip {
                                        kind: crate::tooltips::Kind::control(
                                            "reduce velocity variation",
                                        ),
                                        description:
                                            "reduce velocity randomization amount · minimum 0"
                                                .into(),
                                    })
                                    .into()
                                })
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.midi_editor.velocity_randomize.amount = view
                                        .midi_editor
                                        .velocity_randomize
                                        .amount
                                        .saturating_sub(8);
                                    cx.notify();
                                })),
                        )
                        .child(theme::text(format!(
                            "±{}",
                            self.midi_editor.velocity_randomize.amount
                        )))
                        .child(
                            div()
                                .id("midi-velocity-random-more")
                                .debug_selector(|| "midi-velocity-random-more".into())
                                .cursor_pointer()
                                .px_1()
                                .child(theme::text("+"))
                                .tooltip(|_, cx| {
                                    cx.new(|_| super::transport::MiniTooltip {
                                        kind: crate::tooltips::Kind::control(
                                            "increase velocity variation",
                                        ),
                                        description:
                                            "increase velocity randomization amount · maximum 126"
                                                .into(),
                                    })
                                    .into()
                                })
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.midi_editor.velocity_randomize.amount = view
                                        .midi_editor
                                        .velocity_randomize
                                        .amount
                                        .saturating_add(8)
                                        .min(126);
                                    cx.notify();
                                })),
                        ),
                )
            });
        let left = div()
            .w(px(super::midi_canvas::MIDI_SOURCE_COLUMN_WIDTH + key_width))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .px_1()
            .text_xs()
            .child(header)
            .children(mode_tabs)
            .children(expression_controls);
        let mut row = div()
            .flex()
            .flex_row()
            .flex_shrink_0()
            .h(px(if self.midi_editor.velocity.open {
                self.midi_editor.velocity.height
            } else {
                18.0
            }))
            .bg(rgb(active_theme.color(theme::PaletteRole::Surface)))
            .child(left);
        if !self.midi_editor.velocity.open {
            return Some(row);
        }
        if !is_velocity {
            row = row.children(self.expression_lane_canvas(clip, cx));
            let splitter = self.velocity_size_input(cx);
            let pointer_layer = splitter.pointer_layer();
            let handle = hex_widgets::SplitterHandleConfig::new(
                hex_widgets::SplitterAxis::Vertical,
                3.0,
                active_theme.color(theme::PaletteRole::Border),
            )
            .map(|config| splitter.handle("midi-velocity-resize".into(), config));
            return Some(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_shrink_0()
                    .children([pointer_layer])
                    .children(handle)
                    .child(row),
            );
        }
        let gesture = self.midi_editor.velocity.gesture.clone();
        let pending = self.pending_midi_velocity(clip).cloned();
        let marquee = self.midi_editor.velocity.marquee.clone();
        let time_selection = self.midi_time_selection_bounds();
        let selection = self
            .velocity_marquee_highlight()
            .unwrap_or_else(|| self.midi_editor.selection.shared_ids());
        let selection_epoch = self.midi_editor.selection.epoch();
        let source_length = source.source_length().raw();
        let entity = cx.entity();
        let paint_scene = Arc::clone(&scene);
        let event_scene = Arc::clone(&scene);
        let content = div()
            .id("midi-velocity-lane")
            .debug_selector(|| "midi-velocity-lane".into())
            .relative()
            .flex_1()
            .h_full()
            .min_w_0()
            .overflow_hidden()
            .bg(rgb(active_theme.color(theme::PaletteRole::Background)))
            .track_focus(&self.midi_editor.focus)
            .key_context("hex_midi")
            .child(
                canvas(
                    |bounds, window, _| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
                    move |bounds, hitbox, window, cx| {
                        let captured = Context {
                            scene: key,
                            bounds: bounds_of(bounds),
                            source_length,
                            selection_epoch,
                        };
                        if !captured.bounds.is_valid() {
                            return;
                        }
                        entity.read(cx).renew_midi_marquee_pointer(
                            true,
                            captured.bounds,
                            key.clip,
                            entity.entity_id(),
                            window,
                        );
                        entity.read(cx).renew_velocity_pointer(
                            captured,
                            entity.entity_id(),
                            window,
                        );
                        entity.read(cx).renew_midi_time_selection_capture(
                            captured.bounds,
                            key.clip,
                            entity.entity_id(),
                            window,
                        );
                        let width = captured.bounds.width;
                        let height = captured.bounds.height;
                        let gesture = gesture
                            .as_ref()
                            .filter(|gesture| gesture.is_current(captured));
                        let preview = gesture.or(pending.as_ref());
                        let marquee = marquee.as_ref().filter(|m| {
                            let context = m.context();
                            context.bounds == captured.bounds
                                && context.selection_epoch == selection_epoch
                                && context.scene.generation == key.generation
                                && context.scene.revision == key.revision
                                && context.scene.clip == key.clip
                                && context.scene.beat_start == key.start
                                && context.scene.beat_span == key.span
                        });
                        let pointer = window.mouse_position();
                        let hovered = hitbox
                            .is_hovered(window)
                            .then(|| {
                                paint_scene.hit(
                                    [
                                        f32::from(pointer.x - bounds.origin.x),
                                        f32::from(pointer.y - bounds.origin.y),
                                    ],
                                    [width, height],
                                    None,
                                )
                            })
                            .flatten();
                        window.set_cursor_style(
                            if gesture.is_some() || hovered.is_some() {
                                gpui::CursorStyle::ResizeUpDown
                            } else if marquee.is_some() || window.modifiers().secondary() {
                                gpui::CursorStyle::Crosshair
                            } else {
                                gpui::CursorStyle::IBeam
                            },
                            &hitbox,
                        );
                        let paint_theme = theme::ActiveTheme::get(cx);
                        if let Some((first, last)) = time_selection {
                            let first = i128::from(first).max(key.start);
                            let last = i128::from(last)
                                .min(key.start.saturating_add(i128::from(key.span)));
                            if first < last {
                                let left =
                                    ((first - key.start) as f64 / key.span as f64) as f32 * width;
                                let right =
                                    ((last - key.start) as f64 / key.span as f64) as f32 * width;
                                window.paint_quad(fill(
                                    Bounds::new(
                                        point(bounds.origin.x + px(left), bounds.origin.y),
                                        size(px(right - left), bounds.size.height),
                                    ),
                                    gpui::Hsla::from(rgb(theme::time_selection_fill(paint_theme)))
                                        .opacity(theme::TIME_SELECTION_OPACITY),
                                ));
                            }
                        }
                        let mut quad = |x: f32, y: f32, w: f32, h: f32, color: u32| {
                            if w > 0.0 && h > 0.0 {
                                window.paint_quad(fill(
                                    Bounds::new(
                                        point(bounds.origin.x + px(x), bounds.origin.y + px(y)),
                                        size(px(w), px(h)),
                                    ),
                                    rgb(color),
                                ));
                            }
                        };
                        for velocity in [1, 64, 127] {
                            if let Some(y) = midi_velocity::handle_y(velocity, height) {
                                quad(
                                    0.0,
                                    y,
                                    width,
                                    1.0,
                                    paint_theme.color(theme::PaletteRole::Border),
                                );
                            }
                        }
                        for point in
                            paint_scene
                                .points()
                                .iter()
                                .filter(|point| selection.binary_search(&point.note.id).is_err())
                                .chain(paint_scene.points().iter().filter(|point| {
                                    selection.binary_search(&point.note.id).is_ok()
                                }))
                        {
                            let selected = selection.binary_search(&point.note.id).is_ok();
                            let velocity = preview
                                .and_then(|gesture| gesture.preview(point.note.id))
                                .unwrap_or(point.note.velocity);
                            let Some(y) = midi_velocity::handle_y(velocity, height) else {
                                continue;
                            };
                            let x = point.x * width;
                            let color = paint_theme.color(if selected {
                                theme::PaletteRole::Primary
                            } else {
                                theme::PaletteRole::Muted
                            });
                            quad(x, y, 1.0, (height - 4.0 - y).max(1.0), color);
                            quad(
                                (x - 3.0).max(0.0),
                                y - 2.0,
                                6.0_f32.min(width - x + 3.0),
                                4.0,
                                color,
                            );
                            if hovered == Some(point.note.id) {
                                quad(
                                    (x - 4.0).max(0.0),
                                    y - 3.0,
                                    8.0_f32.min(width - x + 4.0),
                                    1.0,
                                    paint_theme.color(theme::PaletteRole::Text),
                                );
                            }
                        }
                        if let Some(marquee) = marquee {
                            let (first, last) = marquee.rectangle();
                            let left = first[0].min(last[0]).clamp(0.0, width);
                            let top = first[1].min(last[1]).clamp(0.0, height);
                            let right = first[0].max(last[0]).clamp(0.0, width);
                            let bottom = first[1].max(last[1]).clamp(0.0, height);
                            let color = paint_theme.color(theme::PaletteRole::Primary);
                            quad(left, top, (right - left).max(1.0), 1.0, color);
                            quad(left, bottom - 1.0, (right - left).max(1.0), 1.0, color);
                            quad(left, top, 1.0, (bottom - top).max(1.0), color);
                            quad(right - 1.0, top, 1.0, (bottom - top).max(1.0), color);
                        }
                        let wheel = entity.clone();
                        window.on_mouse_event(move |event: &ScrollWheelEvent, phase, _, cx| {
                            if !phase.capture() || !bounds.contains(&event.position) {
                                return;
                            }
                            let delta = -f32::from(event.physical_delta().pixel_delta(px(80.0)).y);
                            if !delta.is_finite() || delta == 0.0 {
                                return;
                            }
                            cx.stop_propagation();
                            wheel.update(cx, |view, cx| {
                                if view.zoom_piano_wheel_at(
                                    [captured.bounds.x, captured.bounds.y, width, height],
                                    f32::from(event.position.x),
                                    delta,
                                ) {
                                    cx.notify();
                                }
                            });
                        });
                        let down = entity.clone();
                        let down_scene = Arc::clone(&event_scene);
                        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                            if !phase.bubble()
                                || event.button != MouseButton::Left
                                || !bounds.contains(&event.position)
                            {
                                return;
                            }
                            down.update(cx, |view, cx| {
                                if view.edit_pending()
                                    || view.has_blocking_overlay()
                                    || view
                                        .velocity_context(captured.bounds)
                                        .is_none_or(|current| current != captured)
                                {
                                    return;
                                }
                                let position = [
                                    f32::from(event.position.x - bounds.origin.x),
                                    f32::from(event.position.y - bounds.origin.y),
                                ];
                                let after = view
                                    .midi_editor
                                    .velocity
                                    .cycle
                                    .filter(|(previous, at, _)| {
                                        *previous == key
                                            && (at[0] - position[0]).abs() <= 3.0
                                            && (at[1] - position[1]).abs() <= 3.0
                                    })
                                    .map(|(_, _, id)| id);
                                let hit = down_scene.hit(position, [width, height], after);
                                if view.interaction.time_selection_key_held
                                    || (hit.is_none() && !event.modifiers.secondary())
                                {
                                    view.cancel_midi_audition();
                                    view.cancel_all_midi_marquees();
                                    view.midi_editor.focus.focus(window);
                                    if view.begin_midi_velocity_time_selection(
                                        captured.bounds,
                                        f32::from(event.position.x),
                                        event.modifiers.secondary(),
                                        window,
                                        cx,
                                    ) {
                                        cx.stop_propagation();
                                        cx.notify();
                                    }
                                    return;
                                }
                                let Some(id) = hit else {
                                    view.cancel_midi_note_gesture();
                                    view.midi_editor.focus.focus(window);
                                    view.cancel_midi_audition();
                                    view.clear_midi_time_selection();
                                    if let Some(marquee) = view
                                        .velocity_marquee_context(captured.bounds)
                                        .and_then(|context| {
                                            super::midi_selection::Marquee::begin(
                                                context,
                                                position,
                                                event.modifiers.shift,
                                                &view.midi_editor.selection,
                                            )
                                        })
                                        && view.capture_midi_marquee_pointer(
                                            &marquee,
                                            super::midi_marquee::Surface::Velocity(Arc::clone(
                                                &down_scene,
                                            )),
                                            window,
                                            cx,
                                        )
                                    {
                                        view.midi_editor.velocity.install_marquee(marquee);
                                    }
                                    cx.stop_propagation();
                                    cx.notify();
                                    return;
                                };
                                view.cancel_midi_note_gesture();
                                view.midi_editor.focus.focus(window);
                                view.midi_editor.velocity.cycle = Some((key, position, id));
                                view.midi_editor.velocity.hover = Some(id);
                                if event.modifiers.shift {
                                    if let Err(error) = view.midi_editor.selection.toggle(id) {
                                        view.error = Some(error.into());
                                        return;
                                    }
                                } else if !view.midi_editor.selection.contains(id) {
                                    view.midi_editor.selection.set_single(id);
                                }
                                view.clear_midi_time_selection();
                                view.audition_midi_selection();
                                if view.midi_editor.selection.contains(id) {
                                    let Some(context) = view.velocity_context(captured.bounds)
                                    else {
                                        return;
                                    };
                                    let selected = view.midi_editor.selection.shared_ids();
                                    let originals = view
                                        .state
                                        .as_ref()
                                        .and_then(|state| state.project.midi_source(clip))
                                        .map(|source| {
                                            capture_selected_notes(
                                                source.notes().iter().map(|note| GroupNote {
                                                    id: note.id(),
                                                    active: note.active(),
                                                    start: note.start().raw(),
                                                    duration: note.duration().raw(),
                                                    pitch: note.pitch(),
                                                    channel: note.channel(),
                                                    velocity: note.velocity(),
                                                }),
                                                &selected,
                                            )
                                        });
                                    if let Some(originals) = originals {
                                        match originals.and_then(|notes| {
                                            Gesture::begin(
                                                context,
                                                notes,
                                                f32::from(event.position.y),
                                            )
                                        }) {
                                            Ok(gesture) => {
                                                if view.capture_velocity_pointer(
                                                    context,
                                                    f32::from(event.position.y),
                                                    window,
                                                    cx,
                                                ) {
                                                    view.midi_editor.velocity.gesture =
                                                        Some(gesture);
                                                }
                                            }
                                            Err(error) => view.error = Some(error.into()),
                                        }
                                    }
                                }
                                cx.stop_propagation();
                                cx.notify();
                            });
                        });
                        let movement = entity.clone();
                        let hover_scene = Arc::clone(&event_scene);
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                            if event.dragging() || !phase.capture() {
                                return;
                            }
                            movement.update(cx, |view, cx| {
                                let hover =
                                    if bounds.contains(&event.position) && !view.edit_pending() {
                                        hover_scene.hit(
                                            [
                                                f32::from(event.position.x - bounds.origin.x),
                                                f32::from(event.position.y - bounds.origin.y),
                                            ],
                                            [width, height],
                                            None,
                                        )
                                    } else {
                                        None
                                    };
                                if view.midi_editor.velocity.hover != hover {
                                    view.midi_editor.velocity.hover = hover;
                                    cx.notify();
                                }
                            });
                        });
                    },
                )
                .absolute()
                .inset_0(),
            );
        let content = content.children(self.time_selection_cursor_layer());
        row = row.child(content);
        let splitter = self.velocity_size_input(cx);
        let pointer_layer = splitter.pointer_layer();
        let handle = hex_widgets::SplitterHandleConfig::new(
            hex_widgets::SplitterAxis::Vertical,
            3.0,
            active_theme.color(theme::PaletteRole::Border),
        )
        .map(|config| splitter.handle("midi-velocity-resize".into(), config));
        Some(
            div()
                .relative()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .children([pointer_layer])
                .children(handle)
                .child(row),
        )
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "midi_velocity_ui_tests.rs"]
mod tests;
