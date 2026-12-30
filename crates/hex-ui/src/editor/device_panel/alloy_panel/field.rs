//! Both axes share one gesture receipt, including automation and Undo.
//! The thin handles to the left and below constrain motion to one axis.
use super::{EditorView, PICKUP, STRIKE, Settings, surface};
use crate::editor::device_panel::finalize_controls;
use gpui::{
    App, Bounds, Context, CursorStyle, EntityId, IntoElement, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, Render, RenderOnce, WeakEntity, Window, canvas,
    div, prelude::*, px,
};
use hex_lattice_contract::ParameterValue::Float;
use hex_project::DeviceId;
use hex_session::device_gesture::{GestureKey, ParameterPairValue};
use std::{cell::Cell, rc::Rc, time::Instant};

#[derive(Clone, IntoElement)]
pub(super) struct Field {
    pub editor: WeakEntity<EditorView>,
    pub generation: u64,
    pub device: DeviceId,
    pub settings: Settings,
    pub rate: u32,
    pub hit: u32,
    pub listen: u32,
}

struct Body {
    field: Field,
    struck: Option<Instant>,
}

impl RenderOnce for Field {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let key = ("alloy-body", self.device.value());
        let body = window.with_id(("alloy-project", self.generation), |window| {
            window.use_keyed_state(key, cx, |_, _| Body {
                field: self.clone(),
                struck: None,
            })
        });
        let previous = &body.read(cx).field;
        let changed = previous.settings != self.settings || previous.rate != self.rate;
        if changed || previous.hit != self.hit || previous.listen != self.listen {
            body.update(cx, |body, cx| {
                if changed {
                    body.struck = Some(Instant::now());
                }
                body.field = self;
                cx.notify();
            });
        }
        body
    }
}

impl Render for Body {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let field = &self.field;
        let id = field.device;
        let editor = field.editor.clone();
        let owner = cx.entity_id();
        let params = field.settings;
        let (hit, listen, rate) = (field.hit, field.listen, field.rate);
        let generation = field.generation;
        let elapsed = self.struck.map(|start| start.elapsed().as_secs_f32());
        let bounds = Rc::new(Cell::new(Bounds::default()));
        let painted = bounds.clone();
        div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .cursor(CursorStyle::Crosshair)
            .debug_selector(move || format!("alloy-field-{}", id.value()))
            .child(
                canvas(
                    move |b, _, _| painted.set(b),
                    move |b, _, window, _| {
                        window.renew_pointer_capture(owner, CursorStyle::Crosshair);
                        if window.content_mask().bounds.intersects(&b) {
                            surface::paint(window, b, &params, rate, elapsed, hit, listen);
                        }
                    },
                )
                .size_full(),
            )
            .on_mouse_down(MouseButton::Left, move |event, window, app| {
                app.stop_propagation();
                let Some(drag) = Drag::new(bounds.get(), params, event) else {
                    return;
                };
                drag.begin(&editor, generation, id, owner, window, app);
            })
    }
}

#[derive(Clone, Copy)]
enum Axes {
    Hit,
    Listen,
    Both,
}

#[derive(Clone, Copy)]
struct Drag {
    limits: Bounds<Pixels>,
    start: Point<Pixels>,
    initial: ParameterPairValue,
    axes: Axes,
    grabbed: bool,
    reset: bool,
}

impl Drag {
    fn new(bounds: Bounds<Pixels>, p: Settings, event: &MouseDownEvent) -> Option<Self> {
        let limits = surface::field_bounds(bounds);
        if limits.size.width <= px(0.) || limits.size.height <= px(0.) {
            return None;
        }
        let axes = if event.position.y > limits.bottom() {
            Axes::Hit
        } else if event.position.x < limits.left() {
            Axes::Listen
        } else {
            Axes::Both
        };
        let on_hit =
            (event.position.x - limits.left() - limits.size.width * p.strike).abs() <= px(5.);
        let on_listen = (event.position.y - limits.top() - limits.size.height * (1. - p.pickup))
            .abs()
            <= px(5.);
        let grabbed = match axes {
            Axes::Hit => on_hit,
            Axes::Listen => on_listen,
            Axes::Both => on_hit && on_listen,
        };
        Some(Self {
            limits,
            start: event.position,
            initial: pair(&p),
            axes,
            grabbed,
            reset: event.click_count == 2,
        })
    }
    fn value(self, at: Point<Pixels>) -> ParameterPairValue {
        let mut value = if self.reset {
            pair(&Settings::default())
        } else if self.grabbed {
            // Moving from the edge of a handle must not cause a jump.
            let delta = at - self.start;
            let (Float(hit), Float(listen)) = (self.initial.first, self.initial.second) else {
                return self.initial;
            };
            ParameterPairValue {
                first: Float((hit + delta.x / self.limits.size.width).clamp(0.01, 0.99)),
                second: Float((listen - delta.y / self.limits.size.height).clamp(0.01, 0.99)),
            }
        } else {
            let at = at - self.limits.origin;
            ParameterPairValue {
                first: Float((at.x / self.limits.size.width).clamp(0.01, 0.99)),
                second: Float((1. - at.y / self.limits.size.height).clamp(0.01, 0.99)),
            }
        };
        match self.axes {
            Axes::Hit => value.second = self.initial.second,
            Axes::Listen => value.first = self.initial.first,
            Axes::Both => {}
        }
        value
    }

    fn begin(
        self,
        editor: &WeakEntity<EditorView>,
        generation: u64,
        device: DeviceId,
        owner: EntityId,
        window: &mut Window,
        app: &mut App,
    ) {
        let key = Rc::new(Cell::new(None));
        let moving = key.clone();
        let cancelled = key.clone();
        let drag_editor = editor.clone();
        let cancel_editor = editor.clone();
        if !window.capture_pointer(
            owner,
            MouseButton::Left,
            CursorStyle::Crosshair,
            move |event, _, app| {
                let Some(key) = moving.get() else { return };
                let (at, release) = if let Some(event) = event.downcast_ref::<MouseMoveEvent>() {
                    (event.position, false)
                } else if let Some(event) = event.downcast_ref::<MouseUpEvent>() {
                    (event.position, true)
                } else {
                    return;
                };
                let _ = drag_editor.update(app, |view, cx| {
                    if !active(view, key) {
                        return;
                    }
                    let value = self.value(at);
                    let result = if release {
                        if value == self.initial && !view.recording_graph_pair(key) {
                            view.cancel_device_gesture()
                        } else {
                            view.finish_device_pair_gesture(value)
                        }
                    } else {
                        view.change_device_pair_gesture(value)
                    };
                    if let Err(reason) = result {
                        view.device_panel.message = Some(reason.into());
                    }
                    cx.notify();
                });
            },
            move |_, app| {
                let _ = cancel_editor.update(app, |view, cx| {
                    if cancelled.get().is_some_and(|key| active(view, key)) {
                        let _ = view.cancel_device_gesture();
                        cx.notify();
                    }
                });
            },
            app,
        ) {
            return;
        }
        let admitted = editor.update(app, |view, cx| {
            if view.project_generation != generation || !finalize_controls(view, cx) {
                return false;
            }
            let result = view
                .begin_device_pair_gesture(device, STRIKE, PICKUP, self.initial)
                .and_then(|_| {
                    key.set(view.device_panel.gesture.snapshot().map(|s| s.key));
                    view.change_device_pair_gesture(self.value(self.start))
                });
            cx.notify();
            if let Err(reason) = result {
                view.device_panel.message = Some(reason.into());
                return false;
            }
            true
        });
        if !matches!(admitted, Ok(true)) {
            window.cancel_pointer_capture_for(owner, app);
        }
    }
}

fn pair(p: &Settings) -> ParameterPairValue {
    ParameterPairValue {
        first: Float(p.strike),
        second: Float(p.pickup),
    }
}

fn active(view: &EditorView, key: GestureKey) -> bool {
    !view.device_panel.gesture.has_pending_terminal()
        && view
            .device_panel
            .gesture
            .snapshot()
            .is_some_and(|s| s.key == key)
}
