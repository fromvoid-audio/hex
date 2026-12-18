//! The marker follows the gain curve. Map pointer displacement to resonance
//! independently so that grabbing the marker never changes the sound.
use super::*;
use crate::editor::device_panel::{drum_panel, finalize_controls_except_graph};
use gpui::{
    Bounds, CursorStyle, EntityId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Pixels, Point, WeakEntity, relative,
};
use hex_devices::filter::parameter::{CUTOFF, RESONANCE};
use hex_project::DeviceId;
use hex_session::device_gesture::{GestureKey, GestureTarget, ParameterPairValue};
use std::{cell::Cell, rc::Rc};

pub(super) struct Handle {
    pub editor: WeakEntity<EditorView>,
    pub device: DeviceId,
    pub graph_id: EntityId,
    pub bounds: Rc<Cell<Bounds<Pixels>>>,
    pub rate: u32,
    pub cutoff: f32,
    pub resonance: f32,
}

#[derive(Clone, Copy)]
struct Drag {
    start: Point<Pixels>,
    size: gpui::Size<Pixels>,
    upper: f32,
    cutoff: f32,
    resonance: f32,
}

impl Drag {
    fn pair(self, position: Point<Pixels>) -> ParameterPairValue {
        let delta = position - self.start;
        let x = delta.x / self.size.width;
        let y = delta.y / self.size.height;
        let cutoff = if x == 0. {
            self.cutoff
        } else {
            (self.cutoff.min(self.upper) * (self.upper / 20.).powf(x)).clamp(20., self.upper)
        };
        ParameterPairValue {
            first: ParameterValue::Float(cutoff),
            second: ParameterValue::Float((self.resonance - 200. * y).clamp(0., 100.)),
        }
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

impl Handle {
    fn begin(
        &self,
        view: &mut EditorView,
        cx: &mut Context<EditorView>,
        initial: ParameterPairValue,
    ) -> Option<GestureKey> {
        if view
            .device_panel
            .filter_previews
            .get(&self.device)
            .is_none_or(|p| p.graph.entity_id() != self.graph_id)
        {
            return None;
        }
        // A latched preview still owns the same pair until transport flush.
        if let Some(snapshot) = view.device_panel.gesture.snapshot()
            && matches!(snapshot.target, GestureTarget::DeviceParameterPair {device, ..} if device==self.device)
            && view.recording_filter_handle(snapshot.key)
            && active(view, snapshot.key)
        {
            return Some(snapshot.key);
        }
        if !finalize_controls_except_graph(view, cx, self.graph_id)
            || view.device_panel.gesture.snapshot().is_some()
        {
            return None;
        }
        let target = match drum_panel::voice::address(view, self.device) {
            Some(a) if a.current(view, self.device) => a.filter_target(),
            Some(_) => return None,
            None => GestureTarget::DeviceParameterPair {
                device: self.device,
                first: CUTOFF,
                second: RESONANCE,
            },
        };
        let result = view.check_device_gesture_admission().and_then(|_| {
            view.device_panel
                .gesture
                .begin_pair_target(view.project_generation, target, initial)
        });
        match result {
            Ok(key) => {
                view.pump_device_gesture();
                Some(key)
            }
            Err(reason) => {
                view.device_panel.message = Some(reason.into());
                cx.notify();
                None
            }
        }
    }

    pub fn render(
        self,
        x: f32,
        y: f32,
        accent: u32,
        background: u32,
        cx: &mut Context<graph::Graph>,
    ) -> Div {
        let graph = cx.entity().downgrade();
        let id = self.device.value();
        div()
            .absolute()
            .left(relative(x))
            .top(relative(1. - y))
            .ml(px(-9.))
            .mt(px(-9.))
            .size(px(18.))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .debug_selector(move || format!("filter-point-{id}"))
            .child(
                div()
                    .size(px(10.))
                    .rounded_full()
                    .bg(rgb(accent))
                    .border_2()
                    .border_color(rgb(background)),
            )
            .on_mouse_down(
                MouseButton::Left,
                move |event: &MouseDownEvent, window, app| {
                    app.stop_propagation();
                    let size = self.bounds.get().size;
                    if size.width <= px(0.) || size.height <= px(0.) {
                        return;
                    }
                    let drag = Drag {
                        start: event.position,
                        size,
                        upper: 20_000_f32.min(self.rate as f32 * 0.45),
                        cutoff: self.cutoff,
                        resonance: self.resonance,
                    };
                    let Ok(Some(key)) = self
                        .editor
                        .update(app, |view, cx| self.begin(view, cx, drag.pair(drag.start)))
                    else {
                        return;
                    };
                    let _ = graph.update(app, |graph, cx| {
                        graph.selected = true;
                        cx.notify();
                    });
                    let editor = self.editor.clone();
                    let cancel = move |editor: &WeakEntity<EditorView>, app: &mut gpui::App| {
                        let _ = editor.update(app, |view, cx| {
                            if active(view, key) {
                                let _ = view.cancel_device_gesture();
                                cx.notify();
                            }
                        });
                    };
                    let cancelled = editor.clone();
                    if !window.capture_pointer(
                        self.graph_id,
                        MouseButton::Left,
                        CursorStyle::PointingHand,
                        move |event, _, app| {
                            let (position, release) =
                                if let Some(e) = event.downcast_ref::<MouseMoveEvent>() {
                                    (e.position, false)
                                } else if let Some(e) = event.downcast_ref::<MouseUpEvent>() {
                                    (e.position, true)
                                } else {
                                    return;
                                };
                            let _ = editor.update(app, |view, cx| {
                                if !active(view, key) {
                                    return;
                                }
                                let pair = drag.pair(position);
                                let result = if release {
                                    if pair == drag.pair(drag.start)
                                        && !view.recording_filter_handle(key)
                                    {
                                        view.cancel_device_gesture()
                                    } else {
                                        view.finish_device_pair_gesture(pair)
                                    }
                                } else {
                                    view.change_device_pair_gesture(pair)
                                };
                                if let Err(reason) = result {
                                    view.device_panel.message = Some(reason.into());
                                }
                                cx.notify();
                            });
                        },
                        move |_, app| cancel(&cancelled, app),
                        app,
                    ) {
                        cancel(&self.editor, app);
                    }
                },
            )
    }
}

#[test]
fn filter_drag_preserves_the_other_axis_and_clamps_outside_the_plot() {
    use ParameterValue::Float;
    use gpui::{point, size};
    let drag = Drag {
        start: point(px(100.), px(80.)),
        size: size(px(380.), px(160.)),
        upper: 44_100. * 0.45,
        cutoff: 140.68,
        resonance: 0.,
    };
    let vertical = drag.pair(point(px(100.), px(-20.)));
    assert_eq!(vertical.first, Float(140.68));
    assert_eq!(vertical.second, Float(100.));
    let horizontal = drag.pair(point(px(600.), px(80.)));
    assert_eq!(horizontal.first, Float(drag.upper));
    assert_eq!(horizontal.second, Float(0.));
    let lower = drag.pair(point(px(-400.), px(300.)));
    assert_eq!(lower.first, Float(20.));
    assert_eq!(lower.second, Float(0.));
}
