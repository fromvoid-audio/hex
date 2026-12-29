//! Pad-local device identities never escape into the parent track selection.
use super::*;
use gpui::{FocusHandle, MouseButton, Render, Window};
use rack::EffectEdit;

type Key = (DeviceId, NonZeroU64, u8);

#[derive(Default)]
pub(in crate::editor::device_panel) struct ChainState {
    pub(super) gesture: Option<(hex_session::device_gesture::GestureKey, voice::Address)>,
    pub(in crate::editor::device_panel) selected: Option<Key>,
    pub(super) collapsed: std::collections::HashSet<Key>,
    focus: HashMap<Key, FocusHandle>,
    clipboard: Option<NativeDeviceState>,
}

#[derive(Clone)]
struct Drag {
    target: Target,
    slot: u8,
    name: String,
}

impl Render for Drag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        hex_widgets::action_surface(theme::device_segment_style(
            theme::ActiveTheme::get(cx),
            true,
        ))
        .px(px(6.))
        .py(px(3.))
        .child(theme::text(self.name.clone()))
    }
}

fn effect(slot: u8, change: EffectEdit) -> Edit {
    Edit::Voice(rack::PadEdit::Effect(slot, change))
}

pub(super) fn destination(
    tile: Stateful<Div>,
    target: Target,
    index: usize,
    cx: &mut Context<EditorView>,
) -> Stateful<Div> {
    tile.drag_over::<Drag>(|s, _, _, _| s.opacity(0.65))
        .on_drop(cx.listener(move |view, drag: &Drag, _, cx| {
            cx.stop_propagation();
            if drag.target == target {
                target.apply(view, Ok(effect(drag.slot, EffectEdit::Move(index))), cx);
            }
        }))
}

#[derive(Clone, Copy)]
pub(super) struct Card {
    pub target: Target,
    pub slot: u8,
    pub index: usize,
    pub width: f32,
}

impl Card {
    fn key(self) -> Key {
        (self.target.device, self.target.pad, self.slot)
    }

    fn fold(self, view: &mut EditorView, collapsed: bool, cx: &mut Context<EditorView>) {
        let set = &mut view.device_panel.drum_chain.collapsed;
        if collapsed {
            set.insert(self.key());
        } else {
            set.remove(&self.key());
        }
        cx.notify();
    }

    fn remove(self, view: &mut EditorView, cx: &mut Context<EditorView>) {
        let edit = if self.slot == 0 {
            Edit::Clear
        } else {
            effect(self.slot, EffectEdit::Remove)
        };
        self.target.apply(view, Ok(edit), cx);
    }

    fn select(self, view: &mut EditorView, window: &mut Window, cx: &mut Context<EditorView>) {
        view.device_panel.select_only(None);
        let state = &mut view.device_panel.drum_chain;
        state.selected = Some(self.key());
        state
            .focus
            .entry(self.key())
            .or_insert_with(|| cx.focus_handle())
            .focus(window);
        cx.notify();
    }

    pub(super) fn render(
        self,
        view: &mut EditorView,
        cx: &mut Context<EditorView>,
        pad: &rack::DrumRackPadSummary,
        voice: &std::rc::Rc<rack::PadEditor>,
    ) -> Stateful<Div> {
        let Self {
            target,
            slot,
            index,
            width,
        } = self;
        let id = target.device.value();
        let pitch = pad.receive_note;
        let active = theme::ActiveTheme::get(cx);
        let state = &mut view.device_panel.drum_chain;
        let selected = state.selected == Some(self.key());
        let collapsed = state.collapsed.contains(&self.key());
        let focus = state
            .focus
            .entry(self.key())
            .or_insert_with(|| cx.focus_handle())
            .clone();
        let (device, bypassed, bypass) = if slot == 0 {
            (
                &voice.instrument,
                pad.muted,
                Edit::Playback(pad.play_note, !pad.muted),
            )
        } else {
            let fx = &voice.effects[index];
            (&fx.device, fx.bypassed, effect(slot, EffectEdit::Bypass))
        };
        let title = div()
            .id(ElementId::Name(format!("drum-title-{id}-{slot}").into()))
            .debug_selector(move || format!("drum-title-{id}-{slot}"))
            .size_full()
            .flex()
            .items_center()
            .truncate()
            .cursor_pointer()
            .child(hex_widgets::vertical_device_name(theme::text(
                device.name.clone(),
            )))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                    window.prevent_default();
                    self.select(view, window, cx);
                    if event.click_count == 2 {
                        self.fold(view, !collapsed, cx);
                    }
                }),
            );
        let title = if slot == 0 {
            organize::transfer(title, target, pad, cx)
        } else {
            title.on_drag(
                Drag {
                    target,
                    slot,
                    name: device.name.clone(),
                },
                |drag, _, _, cx| cx.new(|_| drag.clone()),
            )
        };
        let toggle = bypass.clone();
        let power = actions::action_button(
            active,
            format!("drum-power-{id}-{slot}"),
            if bypassed { "○" } else { "●" },
            if slot == 0 {
                "mute pad"
            } else {
                "bypass effect"
            },
            theme::DeviceActionRole::Normal,
            selected,
        )
        .on_click(cx.listener(move |v, _, _, cx| {
            cx.stop_propagation();
            target.apply(v, Ok(toggle.clone()), cx);
        }));
        let remove = actions::action_button(
            active,
            format!("drum-remove-{id}-{slot}"),
            "×",
            if slot == 0 {
                "clear pad"
            } else {
                "remove effect"
            },
            theme::DeviceActionRole::Destructive,
            selected,
        )
        .on_click(cx.listener(move |v, _, _, cx| {
            cx.stop_propagation();
            self.remove(v, cx);
        }));
        let style = theme::device_frame_style(active, selected);
        let frame = if collapsed {
            hex_widgets::device_frame_header_only(title, style, power, remove)
        } else {
            let body =
                if slot == 0 && voice.child.type_id().as_str() == Ok("hex.instrument.sampler") {
                    sample::render(view, cx, target, voice)
                } else {
                    voice::body(view, cx, slot, device)
                };
            device_frame(title, style, power, remove, body)
        };
        let tile = div()
            .id(ElementId::Name(format!("drum-card-{id}-{slot}").into()))
            .debug_selector(move || {
                if slot == 0 {
                    format!("drum-child-{id}-{pitch}")
                } else {
                    format!("drum-effect-{id}-{slot}")
                }
            })
            .w(px(width))
            .h_full()
            .flex_shrink_0()
            .relative()
            .child(frame.size_full())
            .child(
                nested::colored_marker(organize::accent(active, pad.color))
                    .debug_selector(move || format!("drum-nested-{id}-{slot}")),
            )
            .capture_any_mouse_down(cx.listener(
                move |view, event: &gpui::MouseDownEvent, window, cx| {
                    if event.button == MouseButton::Left {
                        self.select(view, window, cx);
                    }
                },
            ))
            .on_drop(
                cx.listener(move |view, payload: &drag::NativeDeviceDrag, window, cx| {
                    cx.stop_propagation();
                    cx.set_active_drag_cursor_style(gpui::CursorStyle::Arrow, window);
                    target.drop_embedded_device(
                        view,
                        payload,
                        if slot == 0 { usize::MAX } else { index },
                        cx,
                    );
                }),
            );
        let tile = destination(tile, target, index, cx).track_focus(&focus);
        if !selected {
            return tile;
        }
        let prev = if slot == 0 {
            None
        } else {
            Some(index.checked_sub(1).map_or(0, |i| pad.effect_ids[i]))
        };
        let next = pad
            .effect_ids
            .get(if slot == 0 { 0 } else { index + 1 })
            .copied();
        let after = if slot == 0 { 0 } else { index + 1 };
        macro_rules! action {
            ($kind:ident,$handler:expr) => {
                cx.listener(
                    move |v: &mut EditorView,
                          _: &keyboard::$kind,
                          w: &mut Window,
                          cx: &mut Context<EditorView>| {
                        let state = &v.device_panel.drum_chain;
                        if state.selected == Some(self.key())
                            && state
                                .focus
                                .get(&self.key())
                                .is_some_and(|f| f.is_focused(w))
                        {
                            cx.stop_propagation();
                            ($handler)(v, w, cx);
                        } else {
                            cx.propagate();
                        }
                    },
                )
            };
        }
        tile.key_context("hex_device_selection")
            .on_action(action!(RemoveSelectedDevice, |v, _, cx| self.remove(v, cx)))
            .on_action(action!(RemoveSelectedDeviceX, |v, _, cx| self.remove(v, cx)))
            .on_action(action!(CollapseSelectedDevices, |v, _, cx| self.fold(v, true, cx)))
            .on_action(action!(ExpandSelectedDevices, |v, _, cx| self.fold(v, false, cx)))
            .on_action(action!(
                SelectNextDevice,
                |v: &mut EditorView, w, cx| if let Some(slot) = next {
                    Self { slot, ..self }.select(v, w, cx);
                    chain::reveal(v, target, slot);
                }
            ))
            .on_action(action!(
                SelectPreviousDevice,
                |v: &mut EditorView, w, cx| if let Some(slot) = prev {
                    Self { slot, ..self }.select(v, w, cx);
                    chain::reveal(v, target, slot);
                }
            ))
            .on_action(action!(DuplicateDevices, |v, _, cx| if slot != 0 {
                target.apply(v, Ok(effect(slot, EffectEdit::Duplicate)), cx)
            }))
            .on_action(action!(CopyDevices, |v, _, cx| self.copy(v, false, cx)))
            .on_action(action!(CutDevices, |v, _, cx| self.copy(v, true, cx)))
            .on_action(action!(
                PasteDevices,
                |v: &mut EditorView, _, cx| if let Some(state) =
                    v.device_panel.drum_chain.clipboard.clone()
                {
                    target.apply(v, Ok(Edit::Insert(state, after)), cx)
                }
            ))
            .on_key_down(cx.listener(move |v, e: &gpui::KeyDownEvent, w, cx| {
                if focus.is_focused(w)
                    && e.keystroke.key == "/"
                    && e.keystroke.modifiers == gpui::Modifiers::default()
                {
                    cx.stop_propagation();
                    target.apply(v, Ok(bypass.clone()), cx);
                }
            }))
    }

    fn copy(self, view: &mut EditorView, cut: bool, cx: &mut Context<EditorView>) {
        if self.slot == 0 {
            return;
        }
        if let Some(state) = view
            .state
            .as_ref()
            .and_then(|s| s.project.device(self.target.device))
            .and_then(|d| rack::effect_state(d.state(), self.target.pad, self.slot))
        {
            view.device_panel.drum_chain.clipboard = Some(state);
            if cut {
                self.remove(view, cx);
            }
        }
    }
}
