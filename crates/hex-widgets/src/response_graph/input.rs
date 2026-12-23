//! Pointer capture, drag/marquee state machine, and keyboard interaction for `ResponseGraph`.
use super::*;

impl ResponseGraph {
    pub(super) fn mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let had_curve_hover = self.curve_hover.is_some();
        self.clear_creation_hint(cx);
        self.clear_curve_hover(cx);
        if event.button != MouseButton::Left
            || self.drag.is_some()
            || self.press.is_some()
            || self.marquee.is_some()
        {
            return;
        }
        self.finish_scroll(false, cx);
        let Some((position, hit)) = self.pointer_hit(event.position) else {
            return;
        };
        let creation_hint::Hit::Node(node_id) = hit else {
            // Visible boundary markers retain their full bounded hit radius.
            // Only blank axis margins are excluded from node creation.
            if self.axes.is_some()
                && !matches!(hit, creation_hint::Hit::Blank { inside_plot: true })
            {
                return;
            }
            let command_grab = self.marquee_start == MarqueeStart::Blank
                && event.click_count == 1
                && self.creation_drag_enabled
                && event.modifiers == Modifiers::secondary_key();
            let create = self.creation_enabled
                && match self.marquee_start {
                    MarqueeStart::Blank => event.click_count == 2 || command_grab,
                    MarqueeStart::Disabled | MarqueeStart::Shift => event.click_count == 1,
                };
            if !create
                && self.marquee_start == MarqueeStart::Blank
                && event.click_count == 1
                && event.modifiers == Modifiers::default()
                && self.can_spectrum_grab()
                && let Some((peak_index, peak_position)) = self.hit_spectrum_peak(event.position)
            {
                if !self.capture_pointer(window, cx) {
                    return;
                }
                self.press = Some(Press {
                    double_click: false,
                    node_id: 0,
                    pointer_origin: self.unclamped_position(event.position).unwrap_or(position),
                    node_origin: [peak_position[0], 0.5],
                    modifiers: event.modifiers,
                    relative_command_y: false,
                    unclamped_pointer: true,
                    policy: None,
                    deferred_create: model::DeferredCreate::SpectrumPeak(peak_index),
                });
                self.focus.focus(window);
                cx.stop_propagation();
                cx.notify();
                return;
            }
            self.reset_spectrum_grab(cx);
            if !create
                && had_curve_hover
                && self.marquee_start == MarqueeStart::Blank
                && event.click_count == 1
                && event.modifiers == Modifiers::default()
                && let Some(curve_position) = self.resolve_curve_hover(event.position)
            {
                if !self.capture_pointer(window, cx) {
                    return;
                }
                self.press = Some(Press {
                    double_click: false,
                    node_id: 0,
                    pointer_origin: position,
                    node_origin: curve_position,
                    modifiers: event.modifiers,
                    relative_command_y: false,
                    unclamped_pointer: false,
                    policy: None,
                    deferred_create: model::DeferredCreate::Curve,
                });
                self.focus.focus(window);
                cx.stop_propagation();
                cx.notify();
                return;
            }
            let marquee = match self.marquee_start {
                MarqueeStart::Disabled => false,
                MarqueeStart::Shift => {
                    MarqueeMode::starts(event.modifiers)
                        && !(self.creation_drag_enabled && event.modifiers.alt)
                }
                MarqueeStart::Blank => !create,
            };
            if marquee {
                self.begin_marquee(event, create.then_some(position), window, cx);
                return;
            }
            if create {
                if self.creation_drag_enabled {
                    if !self.capture_pointer(window, cx) {
                        return;
                    }
                    self.press = Some(Press {
                        double_click: false,
                        node_id: 0,
                        pointer_origin: position,
                        node_origin: position,
                        modifiers: event.modifiers,
                        relative_command_y: false,
                        unclamped_pointer: false,
                        policy: None,
                        deferred_create: model::DeferredCreate::None,
                    });
                    self.focus.focus(window);
                }
                let trigger = if command_grab {
                    ResponseGraphCreationTrigger::Grab
                } else {
                    ResponseGraphCreationTrigger::Click
                };
                cx.emit(ResponseGraphEvent {
                    phase: ResponseGraphPhase::Create(trigger),
                    node_id: 0,
                    position,
                    modifiers: event.modifiers,
                });
                cx.stop_propagation();
                cx.notify();
            }
            return;
        };
        self.reset_spectrum_grab(cx);
        let policy = self.node_policy(node_id);
        if policy.is_some_and(|policy| !policy.selectable) {
            return;
        }
        let node_origin = self
            .model
            .nodes
            .iter()
            .find(|node| node.id == node_id)
            .map_or(position, |node| node.position);
        if !self.capture_pointer(window, cx) {
            return;
        }
        let relative_command_y = event.modifiers.secondary()
            && !event.modifiers.alt
            && (!cfg!(target_os = "macos") || !event.modifiers.control)
            && self.relative_command_y_nodes.contains(&node_id);
        self.press = Some(Press {
            double_click: event.click_count == 2,
            node_id,
            pointer_origin: if relative_command_y {
                self.unclamped_position(event.position).unwrap_or(position)
            } else {
                position
            },
            node_origin,
            modifiers: event.modifiers,
            relative_command_y,
            unclamped_pointer: false,
            policy,
            deferred_create: model::DeferredCreate::None,
        });
        self.focus.focus(window);
        cx.emit(ResponseGraphEvent {
            phase: ResponseGraphPhase::Select,
            node_id,
            position: node_origin,
            modifiers: event.modifiers,
        });
        cx.emit(ResponseGraphEvent {
            phase: ResponseGraphPhase::Press,
            node_id,
            position: node_origin,
            modifiers: event.modifiers,
        });
        cx.stop_propagation();
        cx.notify();
    }

    fn begin_marquee(
        &mut self,
        event: &MouseDownEvent,
        create_on_click: Option<[f32; 2]>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(band) = Marquee::new([f32::from(event.position.x), f32::from(event.position.y)])
        else {
            return;
        };
        if !self.capture_pointer(window, cx) {
            return;
        }
        let base: Vec<u32> = self
            .model
            .nodes
            .iter()
            .filter(|node| node.selected)
            .map(|node| node.id)
            .collect();
        self.marquee = Some(MarqueePress {
            band,
            last: base.clone(),
            base,
            mode: if event.modifiers.shift {
                MarqueeMode::from_modifiers(event.modifiers)
            } else {
                MarqueeMode::Replace
            },
            modifiers: event.modifiers,
            create_on_click,
            active: false,
        });
        self.focus.focus(window);
        cx.stop_propagation();
        cx.notify();
    }

    /// Nodes whose painted centers lie inside `band`, in model order.
    fn marquee_hits(&self, band: &Marquee) -> Vec<u32> {
        let Some(plot) = self.plot_bounds() else {
            return Vec::new();
        };
        let (left, top) = (f32::from(plot.left()), f32::from(plot.top()));
        let (width, height) = (f32::from(plot.size.width), f32::from(plot.size.height));
        band.hits(
            self.model
                .nodes
                .iter()
                .filter(|node| self.node_policy(node.id).is_none_or(|p| p.selectable))
                .map(|node| {
                    (
                        node.id,
                        [
                            left + node.position[0] * width,
                            top + (1.0 - node.position[1]) * height,
                        ],
                    )
                }),
        )
    }

    fn marquee_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) -> bool {
        if event.pressed_button != Some(MouseButton::Left) {
            self.cancel(cx);
            return true;
        }
        let Some(mut press) = self.marquee.take() else {
            return false;
        };
        press
            .band
            .update([f32::from(event.position.x), f32::from(event.position.y)]);
        press.active |= press.band.crossed_threshold();
        if press.active {
            let selected = press
                .mode
                .combine(&press.base, &self.marquee_hits(&press.band));
            if selected != press.last {
                press.last = selected.clone();
                cx.emit(ResponseGraphMarqueeEvent {
                    phase: ResponseGraphMarqueePhase::Change,
                    selected,
                    modifiers: press.modifiers,
                });
            }
            cx.notify();
        }
        self.marquee = Some(press);
        true
    }

    fn marquee_up(
        &mut self,
        mut press: MarqueePress,
        event: &MouseUpEvent,
        cx: &mut Context<Self>,
    ) {
        press
            .band
            .update([f32::from(event.position.x), f32::from(event.position.y)]);
        press.active |= press.band.crossed_threshold();
        if press.active {
            cx.emit(ResponseGraphMarqueeEvent {
                phase: ResponseGraphMarqueePhase::Commit,
                selected: press
                    .mode
                    .combine(&press.base, &self.marquee_hits(&press.band)),
                modifiers: press.modifiers,
            });
        } else if self.creation_enabled
            && let Some(position) = press.create_on_click
        {
            cx.emit(ResponseGraphEvent {
                phase: ResponseGraphPhase::Create(ResponseGraphCreationTrigger::Click),
                node_id: 0,
                position,
                modifiers: press.modifiers,
            });
            if self.creation_drag_enabled {
                // Close the node-zero stream that creation-drag owners expect.
                cx.emit(ResponseGraphEvent {
                    phase: ResponseGraphPhase::Release,
                    node_id: 0,
                    position,
                    modifiers: press.modifiers,
                });
            }
        } else if press.mode == MarqueeMode::Replace && !press.base.is_empty() {
            cx.emit(ResponseGraphMarqueeEvent {
                phase: ResponseGraphMarqueePhase::Commit,
                selected: Vec::new(),
                modifiers: press.modifiers,
            });
        }
        cx.notify();
    }

    fn capture_pointer(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let owner = cx.entity().downgrade();
        let cancelled = owner.clone();
        window.capture_pointer(
            cx.entity_id(),
            MouseButton::Left,
            CursorStyle::PointingHand,
            move |event, window, cx| {
                let _ = owner.update(cx, |graph, cx| {
                    if let Some(event) = event.downcast_ref::<MouseMoveEvent>() {
                        graph.pointer_move(event, window, cx);
                    } else if let Some(event) = event.downcast_ref::<MouseUpEvent>() {
                        graph.pointer_up(event, window, cx);
                    }
                    // Pointer presses already refuse parameter wheel input.
                    // Independent wheel streams keep their normal event path.
                });
            },
            move |_, cx| {
                let _ = cancelled.update(cx, |graph, cx| graph.cancel(cx));
            },
            cx,
        )
    }

    pub(super) fn cancel_unfocused_creation(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let creating = self.creation_drag_enabled
            && (self.press.is_some_and(|press| press.node_id == 0)
                || self.drag.is_some_and(|drag| drag.node_id == 0));
        if creating && !self.focus.is_focused(window) {
            // Focus callbacks compare painted focus paths. A press followed by
            // blur before the next focused paint can coalesce that callback.
            self.cancel(cx);
            return true;
        }
        false
    }

    pub(super) fn pointer_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // Capture sees leave/button events even when another surface owns hover.
        // Only ordinary hit-tested bubbling below may create a fresh hint.
        if event.pressed_button.is_some()
            || self
                .plot_bounds()
                .is_none_or(|plot| !plot.contains(&event.position))
        {
            self.clear_creation_hint(cx);
            self.clear_curve_hover(cx);
            if event.pressed_button.is_none() {
                self.clear_spectrum_grab_pointer(cx);
            }
        }
        if self.cancel_unfocused_creation(window, cx) {
            return true;
        }
        if self.marquee.is_some() {
            return self.marquee_move(event, cx);
        }
        let use_unclamped = self.drag.map_or_else(
            || {
                self.press
                    .is_some_and(|press| press.relative_command_y || press.unclamped_pointer)
            },
            |drag| drag.relative_command_y || drag.unclamped_pointer,
        );
        let position = if use_unclamped {
            self.unclamped_position(event.position)
        } else {
            self.normalized_position(event.position)
        };
        let Some(position) = position else {
            return false;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            if self.press.is_some() {
                self.cancel(cx);
                return true;
            }
            let was_dragging = self.drag.is_some();
            if was_dragging {
                self.cancel(cx);
            }
            return was_dragging;
        }
        if self.drag.is_none() {
            let Some(press) = self.press else {
                return false;
            };
            let Some(bounds) = self.plot_bounds() else {
                return false;
            };
            let width = f32::from(bounds.size.width);
            let height = f32::from(bounds.size.height);
            let dx = (position[0] - press.pointer_origin[0]) * width;
            let dy = (position[1] - press.pointer_origin[1]) * height;
            if !drag_threshold_crossed(dx, dy) {
                return false;
            }
            if press.policy.is_some_and(|policy| !policy.editable) {
                return false;
            }
            let deferred_trigger = match press.deferred_create {
                model::DeferredCreate::None => None,
                model::DeferredCreate::Curve => {
                    if !self.editable
                        || !self.creation_enabled
                        || !self.creation_drag_enabled
                        || !self.curve_creation_enabled
                    {
                        self.press = None;
                        cx.notify();
                        return true;
                    }
                    Some(ResponseGraphCreationTrigger::Grab)
                }
                model::DeferredCreate::SpectrumPeak(_) => {
                    if !self.editable
                        || !self.creation_enabled
                        || !self.creation_drag_enabled
                        || !self.spectrum_grab.enabled
                    {
                        self.press = None;
                        self.reset_spectrum_grab(cx);
                        cx.notify();
                        return true;
                    }
                    Some(ResponseGraphCreationTrigger::SpectrumPeak)
                }
            };
            self.press = None;
            self.drag = Some(Drag {
                node_id: press.node_id,
                pointer_origin: press.pointer_origin,
                node_origin: press.node_origin,
                modifiers: press.modifiers,
                relative_command_y: press.relative_command_y,
                unclamped_pointer: press.unclamped_pointer,
                policy: press.policy,
            });
            if let Some(trigger) = deferred_trigger {
                if trigger == ResponseGraphCreationTrigger::SpectrumPeak {
                    // Return the analyzer to live immediately so the user sees
                    // the bell cut pulling down the peak in real time.
                    self.reset_spectrum_grab(cx);
                }
                cx.emit(ResponseGraphEvent {
                    phase: ResponseGraphPhase::Create(trigger),
                    node_id: 0,
                    position: press.node_origin,
                    modifiers: press.modifiers,
                });
            }
            cx.emit(ResponseGraphEvent {
                phase: ResponseGraphPhase::Begin,
                node_id: press.node_id,
                position: press.node_origin,
                modifiers: press.modifiers,
            });
        }
        let Some(drag) = self.drag else {
            return false;
        };
        cx.emit(ResponseGraphEvent {
            phase: ResponseGraphPhase::Change,
            node_id: drag.node_id,
            position: drag_position(position, drag, self.editable),
            modifiers: drag.modifiers,
        });
        cx.notify();
        true
    }

    pub(super) fn pointer_up(
        &mut self,
        event: &MouseUpEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.button != MouseButton::Left {
            return false;
        }
        if self.cancel_unfocused_creation(window, cx) {
            return true;
        }
        if let Some(press) = self.marquee.take() {
            self.marquee_up(press, event, cx);
            return true;
        }
        let Some(drag) = self.drag.take() else {
            let Some(press) = self.press.take() else {
                return false;
            };
            match press.deferred_create {
                model::DeferredCreate::Curve => {
                    if self.marquee_start == MarqueeStart::Blank
                        && self.model.nodes.iter().any(|node| node.selected)
                    {
                        cx.emit(ResponseGraphMarqueeEvent {
                            phase: ResponseGraphMarqueePhase::Commit,
                            selected: Vec::new(),
                            modifiers: press.modifiers,
                        });
                    }
                    self.refresh_curve_hover_at(event.position, cx);
                    cx.notify();
                    return true;
                }
                model::DeferredCreate::SpectrumPeak(_) => {
                    self.spectrum_grab.pointer = Some(event.position);
                    self.refresh_spectrum_grab_hover(cx);
                    cx.notify();
                    return true;
                }
                model::DeferredCreate::None => {}
            }
            let inside = point_inside_graph(self.bounds, event.position);
            let (phase, _) = pointer_end_phases(false, inside);
            cx.emit(ResponseGraphEvent {
                phase,
                node_id: press.node_id,
                position: press.node_origin,
                modifiers: press.modifiers,
            });
            cx.notify();
            return true;
        };
        let normalized = if drag.relative_command_y || drag.unclamped_pointer {
            self.unclamped_position(event.position)
        } else {
            self.normalized_position(event.position)
        };
        let inside = point_inside_graph(self.bounds, event.position);
        if let Some(position) = normalized {
            let (first, second) = pointer_end_phases(true, inside);
            cx.emit(ResponseGraphEvent {
                phase: first,
                node_id: drag.node_id,
                position: drag_position(position, drag, self.editable),
                modifiers: drag.modifiers,
            });
            if let Some(phase) = second {
                cx.emit(ResponseGraphEvent {
                    phase,
                    node_id: drag.node_id,
                    position: drag_position(position, drag, self.editable),
                    modifiers: drag.modifiers,
                });
            }
        } else {
            cx.emit(ResponseGraphEvent {
                phase: ResponseGraphPhase::Cancel,
                node_id: drag.node_id,
                position: [0.5, 0.5],
                modifiers: drag.modifiers,
            });
        }
        cx.notify();
        true
    }

    pub(super) fn cancel_pointer(
        &mut self,
        _: &CancelPointer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.focus.is_focused(window)
            && (self.drag.is_some()
                || self.press.is_some()
                || self.marquee.is_some()
                || self.scroll.active()
                || self.spectrum_grab.is_active())
        {
            cx.stop_propagation();
            self.cancel(cx);
        } else {
            cx.propagate();
        }
    }

    pub(super) fn remove_selected(
        &mut self,
        _: &RemoveNode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.backspace_removal || !self.focus.is_focused(window) {
            return;
        }
        cx.stop_propagation();
        if self.editable
            && self.drag.is_none()
            && self.press.is_none()
            && self.marquee.is_none()
            && !self.scroll.active()
            && let Some(node) = self.model.nodes.iter().find(|node| node.selected)
            && self
                .node_policy(node.id)
                .is_none_or(|policy| policy.editable)
        {
            cx.emit(ResponseGraphEvent {
                phase: ResponseGraphPhase::Remove,
                node_id: node.id,
                position: node.position,
                modifiers: Modifiers::default(),
            });
            cx.notify();
        }
    }

    pub(super) fn key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.backspace_removal
            && self.focus.is_focused(window)
            && (event.keystroke.key == "backspace"
                || (event.keystroke.key == "x"
                    && event.keystroke.modifiers == Modifiers::default()))
        {
            // A focused empty/pending graph must not forward deletion to its
            // editor's track/clip action. Numeric/text siblings own their keys.
            cx.stop_propagation();
            let modifiers = event.keystroke.modifiers;
            if !modifiers.platform && !modifiers.control && !modifiers.alt && !modifiers.shift {
                self.remove_selected(&RemoveNode, window, cx);
            }
            return;
        }
        if event.keystroke.key == "escape"
            && (self.creation_hover.is_some() || self.curve_hover.is_some())
        {
            self.clear_creation_hint(cx);
            self.clear_curve_hover(cx);
        }
        if event.keystroke.key == "escape"
            && (self.drag.is_some()
                || self.press.is_some()
                || self.marquee.is_some()
                || self.scroll.active()
                || self.spectrum_grab.is_active())
        {
            cx.stop_propagation();
            self.cancel(cx);
            return;
        }
        let modifiers = event.keystroke.modifiers;
        let node_cycle = event.keystroke.key == "tab"
            && (if self.focus.tab_stop {
                modifiers.control
            } else {
                !modifiers.control
            });
        if !self.editable
            || self.drag.is_some()
            || self.press.is_some()
            || self.marquee.is_some()
            || self.scroll.active()
            || modifiers.platform
            || modifiers.alt
            || (modifiers.control && !node_cycle)
        {
            return;
        }
        // Owners opting into Tab traversal use Ctrl-Tab to cycle graph nodes.
        // Plain Tab/Shift-Tab bubble to the owner; other graphs retain their keys.
        if event.keystroke.key == "tab" && !node_cycle {
            return;
        }
        if node_cycle {
            let selectable: Vec<ResponseGraphNode> = self
                .model
                .nodes
                .iter()
                .copied()
                .filter(|node| self.node_policy(node.id).is_none_or(|p| p.selectable))
                .collect();
            let selected = selectable.iter().position(|node| node.selected);
            let Some(next) =
                cycle_node(selected, selectable.len(), event.keystroke.modifiers.shift)
                    .and_then(|index| selectable.get(index))
                    .copied()
            else {
                return;
            };
            cx.stop_propagation();
            cx.emit(ResponseGraphEvent {
                phase: ResponseGraphPhase::Select,
                node_id: next.id,
                position: next.position,
                modifiers: event.keystroke.modifiers,
            });
            cx.notify();
            return;
        }
        let delta = match event.keystroke.key.as_str() {
            "left" => [-1.0, 0.0],
            "right" => [1.0, 0.0],
            "up" => [0.0, 1.0],
            "down" => [0.0, -1.0],
            _ => return,
        };
        let Some(node) = self.model.nodes.iter().find(|node| node.selected).copied() else {
            return;
        };
        let policy = self.node_policy(node.id);
        if policy.is_some_and(|policy| !policy.editable) {
            return;
        }
        let step = if event.keystroke.modifiers.shift {
            0.001
        } else {
            0.01
        };
        let raw_position = [
            (node.position[0] + delta[0] * step).clamp(0.0, 1.0),
            (node.position[1] + delta[1] * step).clamp(0.0, 1.0),
        ];
        let position = policy.map_or(raw_position, |policy| {
            policy.apply(raw_position, node.position, false)
        });
        if position == node.position {
            return;
        }
        cx.stop_propagation();
        for phase in [
            ResponseGraphPhase::Begin,
            ResponseGraphPhase::Change,
            ResponseGraphPhase::Commit,
        ] {
            cx.emit(ResponseGraphEvent {
                phase,
                node_id: node.id,
                position: if phase == ResponseGraphPhase::Begin {
                    node.position
                } else {
                    position
                },
                modifiers: event.keystroke.modifiers,
            });
        }
        cx.notify();
    }
}

pub(super) fn pointer_end_phases(
    dragging: bool,
    inside: bool,
) -> (ResponseGraphPhase, Option<ResponseGraphPhase>) {
    match (dragging, inside) {
        (false, true) => (ResponseGraphPhase::Release, None),
        (false, false) => (ResponseGraphPhase::ReleaseOutside, None),
        (true, false) => (
            ResponseGraphPhase::Commit,
            Some(ResponseGraphPhase::ReleaseOutside),
        ),
        (true, true) => (
            ResponseGraphPhase::Commit,
            Some(ResponseGraphPhase::Release),
        ),
    }
}

pub(super) fn point_inside_graph(bounds: Option<Bounds<Pixels>>, position: Point<Pixels>) -> bool {
    bounds.is_some_and(|bounds| bounds.contains(&position))
}

pub(super) fn drag_threshold_crossed(dx: f32, dy: f32) -> bool {
    dx.mul_add(dx, dy * dy) >= 9.0
}

pub(super) fn drag_position(pointer: [f32; 2], drag: Drag, editable: bool) -> [f32; 2] {
    let precision = if editable && drag.modifiers.shift {
        0.1
    } else {
        1.0
    };
    let raw = [
        (drag.node_origin[0] + (pointer[0] - drag.pointer_origin[0]) * precision).clamp(0.0, 1.0),
        {
            let y = drag.node_origin[1] + (pointer[1] - drag.pointer_origin[1]) * precision;
            if drag.relative_command_y {
                y.clamp(-8.0, 8.0)
            } else {
                y.clamp(0.0, 1.0)
            }
        },
    ];
    drag.policy.map_or(raw, |policy| {
        policy.apply(raw, drag.node_origin, drag.relative_command_y)
    })
}

pub(super) fn cycle_node(selected: Option<usize>, count: usize, reverse: bool) -> Option<usize> {
    if count == 0 {
        return None;
    }
    Some(match (selected, reverse) {
        (Some(index), false) => (index + 1) % count,
        (Some(0), true) | (None, true) => count - 1,
        (Some(index), true) => index - 1,
        (None, false) => 0,
    })
}
