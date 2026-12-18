//! Window only composition, retaining every live control and its subscriptions.
use super::*;
use gpui::{FocusHandle, ScrollHandle, point};
use std::{cell::Cell, rc::Rc};

#[derive(Default)]
pub(super) struct ChainWindow {
    pub(super) scroll: ScrollHandle,
    cards: Vec<(DeviceId, f32, f32)>,
    source_effect_widths: HashMap<DeviceId, Rc<Cell<f32>>>,
    proposed_left: Option<f32>,
    reveal_proposal: bool,
    focus: HashMap<DeviceId, FocusHandle>,
    removed_focus: Vec<FocusHandle>,
    selection_focus: Option<FocusHandle>,
    reveal_after_prepare: Option<DeviceId>,
    focus_after_prepare: Option<DeviceId>,
    pub(super) refused_delete: Option<super::keyboard::RefusedDelete>,
    pub(super) width: Rc<Cell<f32>>,
}

impl ChainWindow {
    pub(super) fn source_effect_width(&self, device: DeviceId) -> f32 {
        self.source_effect_width_or(
            device,
            modulators::SOURCE_EFFECT_CARD_WIDTH + device_meter::WIDTH,
        )
    }

    pub(super) fn source_effect_width_or(&self, device: DeviceId, default: f32) -> f32 {
        self.source_effect_widths
            .get(&device)
            .map_or(default, |width| width.get())
    }

    /// The housing lays out its panels. Keep its measured width for rail geometry and spacers.
    pub(super) fn measure_source_effect(&mut self, device: DeviceId) -> Rc<Cell<f32>> {
        self.measure_source_effect_with_default(
            device,
            modulators::SOURCE_EFFECT_CARD_WIDTH + device_meter::WIDTH,
        )
    }

    pub(super) fn measure_source_effect_with_default(
        &mut self,
        device: DeviceId,
        default: f32,
    ) -> Rc<Cell<f32>> {
        self.source_effect_widths
            .entry(device)
            .or_insert_with(|| Rc::new(Cell::new(default)))
            .clone()
    }

    pub(super) fn prepare(&mut self, devices: &[(DeviceId, f32)], proposed: Option<usize>) {
        let mut left = DEVICE_CHAIN_PADDING;
        let mut proposed_left = None;
        let mut cards = Vec::with_capacity(devices.len());
        for (index, &(id, width)) in devices.iter().enumerate() {
            if proposed == Some(index) {
                proposed_left = Some(left);
                left += PROPOSED_SLOT_WIDTH + DEVICE_CHAIN_PADDING;
            }
            cards.push((id, left, width));
            left += width + DEVICE_CHAIN_PADDING;
        }
        if proposed == Some(devices.len()) {
            proposed_left = Some(left);
        }
        if self.proposed_left != proposed_left {
            self.reveal_proposal = proposed_left.is_some();
            self.proposed_left = proposed_left;
        }
        if self.cards != cards {
            // Keep the leftmost surviving visible card at its prior screen
            // position when scrolled into the rail. At offset 0, keep newly
            // prepended devices visible at the start instead of scrolling them
            // off the left edge. Offsets are clamped by GPUI.
            let offset = f32::from(self.scroll.offset().x);
            if offset < 0.0 {
                let anchor = self.cards.iter().find(|(id, start, width)| {
                    start + width + offset > 0.0 && cards.iter().any(|card| card.0 == *id)
                });
                if let Some((id, old, _)) = anchor
                    && let Some((_, new, _)) = cards.iter().find(|card| card.0 == *id)
                {
                    self.scroll
                        .set_offset(point(px(offset + old - new), px(0.0)));
                }
            }
            self.focus.retain(|id, focus| {
                let keep = devices.iter().any(|device| device.0 == *id);
                if !keep {
                    self.removed_focus.push(focus.clone());
                }
                keep
            });
            self.source_effect_widths
                .retain(|id, _| devices.iter().any(|device| device.0 == *id));
            self.cards = cards;
        }
        if let Some(device) = self.reveal_after_prepare.take() {
            self.reveal(device);
        }
        if self.reveal_proposal
            && let Some(left) = proposed_left
            && self.width.get() > 0.0
        {
            if let Some(offset) = reveal_offset(
                left,
                PROPOSED_SLOT_WIDTH,
                f32::from(self.scroll.offset().x),
                self.width.get(),
            ) {
                self.scroll.set_offset(point(px(offset), px(0.0)));
            }
            self.reveal_proposal = false;
        }
    }

    pub(super) fn reveal_after_prepare(&mut self, device: DeviceId) {
        self.reveal_after_prepare = Some(device);
    }

    pub(super) fn focus_after_prepare(&mut self, device: DeviceId) {
        self.focus_after_prepare = Some(device);
    }

    pub(super) fn apply_focus_after_prepare(&mut self, window: &mut Window, cx: &App) {
        let retired_had_focus = self
            .removed_focus
            .drain(..)
            .any(|focus| focus.contains_focused(window, cx));
        if let Some(device) = self.focus_after_prepare.take() {
            let rail_still_focused = self
                .selection_focus
                .as_ref()
                .is_some_and(|focus| focus.is_focused(window));
            if rail_still_focused && self.cards.iter().any(|card| card.0 == device) {
                self.focus(device, cx).focus(window);
                return;
            }
        }
        if retired_had_focus {
            self.selection_focus(cx).focus(window);
        }
    }

    pub(super) fn focus(&mut self, device: DeviceId, cx: &App) -> FocusHandle {
        self.focus
            .entry(device)
            .or_insert_with(|| cx.focus_handle())
            .clone()
    }

    pub(super) fn selection_focus(&mut self, cx: &App) -> FocusHandle {
        self.selection_focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone()
    }

    pub(super) fn contains(&self, device: DeviceId) -> bool {
        self.cards.iter().any(|card| card.0 == device)
    }

    pub(super) fn device_is_focused(&self, device: DeviceId, window: &Window) -> bool {
        self.focus
            .get(&device)
            .is_some_and(|focus| focus.is_focused(window))
    }

    /// Return the device card that owns direct or descendant keyboard focus.
    pub(in crate::editor) fn focused_device(&self, window: &Window, cx: &App) -> Option<DeviceId> {
        self.focus.iter().find_map(|(&device, focus)| {
            (focus.is_focused(window) || focus.contains_focused(window, cx)).then_some(device)
        })
    }

    /// Scroll the least distance that shows `device` with its gutters, or its
    /// start when wider than the viewport. Unknown geometry leaves it alone.
    pub(super) fn reveal(&self, device: DeviceId) {
        let Some(&(_, left, width)) = self.cards.iter().find(|card| card.0 == device) else {
            return;
        };
        self.reveal_range(left, width);
    }

    pub(super) fn reveal_child(&self, device: DeviceId, relative_left: f32, width: f32) {
        if let Some(&(_, left, _)) = self.cards.iter().find(|card| card.0 == device) {
            self.reveal_range(left + relative_left, width);
        }
    }

    fn reveal_range(&self, left: f32, width: f32) {
        if let Some(offset) = reveal_offset(
            left,
            width,
            f32::from(self.scroll.offset().x),
            self.width.get(),
        ) {
            self.scroll.set_offset(point(px(offset), px(0.0)));
        }
    }

    fn visible(&self, device: DeviceId, initial_width: Option<f32>) -> bool {
        let measured = self.width.get();
        let width = if measured.is_finite() && measured > 0.0 {
            measured
        } else {
            initial_width
                .filter(|width| width.is_finite() && *width > 0.0)
                .unwrap_or(0.0)
        };
        if width <= 0.0 || !width.is_finite() {
            return true;
        }
        let offset = f32::from(self.scroll.offset().x)
            .clamp(-f32::from(self.scroll.max_offset().width), 0.0);
        let overscan = self.cards.iter().map(|card| card.2).fold(0.0_f32, f32::max);
        self.cards
            .iter()
            .find(|card| card.0 == device)
            .is_none_or(|(_, left, card_width)| {
                left + card_width + offset >= -overscan && left + offset <= width + overscan
            })
    }
}

fn reveal_offset(left: f32, width: f32, offset: f32, viewport: f32) -> Option<f32> {
    if ![left, width, offset, viewport]
        .iter()
        .all(|value| value.is_finite())
        || viewport <= 0.0
    {
        return None;
    }
    let start = left - DEVICE_CHAIN_PADDING;
    let end = left + width + DEVICE_CHAIN_PADDING;
    let target = if start + offset < 0.0 {
        -start
    } else if end + offset > viewport {
        (viewport - end).max(-start)
    } else {
        return None;
    };
    Some(target.min(0.0))
}

pub(super) fn must_mount(
    view: &EditorView,
    device: DeviceId,
    window: Option<&Window>,
    cx: &App,
) -> bool {
    must_mount_in(view, &view.device_panel.chain_window, device, window, cx)
}

pub(super) fn must_mount_in(
    view: &EditorView,
    chain_window: &ChainWindow,
    device: DeviceId,
    window: Option<&Window>,
    cx: &App,
) -> bool {
    let panel = &view.device_panel;
    // Callers without a painted window cannot establish focus containment.
    // Preserve the entire chain in that case rather than risk a focused draft.
    let Some(window) = window else {
        return true;
    };
    chain_window.visible(device, Some(f32::from(window.viewport_size().width)))
        // Keep the housing's keyed disclosure state while it is scrolled offscreen.
        || chain_window.source_effect_width(device)
            > modulators::SOURCE_EFFECT_CARD_WIDTH + device_meter::WIDTH
        || chain_window.focus.get(&device).is_some_and(|focus| focus.contains_focused(window, cx))
        || panel.controls.iter().any(|(key, control)| key.device == device && matches!(control,
            ParameterControl::Float { entity, .. } if entity.read_with(cx, |control, _| control.is_interacting() || control.is_editing())))
        || panel.controls.keys().any(|key| key.device == device && super::parameter_rows::pinned(view, *key, window, cx))
        || panel.pending_values.keys().any(|key| key.device == device)
        || panel.vst3_parameters.has_active_control(device, cx)
        || view.device_panel.gesture.snapshot().is_some_and(|snapshot| matches!(snapshot.target,
            GestureTarget::DeviceParameter { device: target, .. }
            | GestureTarget::PadFilter { device: target, .. } | GestureTarget::DeviceParameterPair { device: target, .. }
            | GestureTarget::DeviceParameterSnapshot { device: target }
            | GestureTarget::EqNodeCreation { device: target }
            | GestureTarget::PluginParameter { device: target, .. } if target == device))
        || view.device_panel.active_native_drag.as_ref().is_some_and(|drag| {
            matches!(drag.source, drag::NativeDeviceDragSource::Existing { device: source, .. } if source == device)
                || drag.destination.get().is_some_and(|target| target.before == Some(device) || target.replace == Some(device))
                || drag.return_destination.get().is_some_and(|target| target.anchor() == Some(device))
        })
        || panel.eq8_panels.get(&device).is_some_and(|panel| panel.audition_gesture_active)
}

/// Match the mounted card's trailing gutter. The final append bar is
/// permanently open and adds a button and a second gutter to the rail.
pub(super) fn spacer(device: DeviceId, width: f32, append: bool) -> Stateful<Div> {
    let width = if append {
        width + device_add::ADD_BAR_WIDTH + DEVICE_CHAIN_PADDING
    } else {
        width
    };
    div()
        .id(ElementId::Name(
            format!("device-spacer-{}", device.value()).into(),
        ))
        .debug_selector(move || format!("device-spacer-{}", device.value()))
        .w(px(width))
        .mr(px(DEVICE_CHAIN_PADDING))
        .h(px(DEVICE_FRAME_HEIGHT))
        .flex_shrink_0()
}

pub(super) fn rail(view: &mut EditorView, cx: &Context<EditorView>) -> Div {
    super::navigation::sync_rail_scroll(view);
    let width = view.device_panel.chain_window.width.clone();
    let scroll = view.device_panel.chain_window.scroll.clone();
    rail_for(view, &width, scroll, cx)
}

pub(super) fn rail_for(
    view: &mut EditorView,
    width_cell: &Rc<Cell<f32>>,
    scroll: ScrollHandle,
    cx: &Context<EditorView>,
) -> Div {
    let width = width_cell.clone();
    let entity = cx.entity();
    let expected_offset = scroll.offset();
    // Observe the already-laid-out rail without introducing a child that
    // could change its scroll extent, padding, order or drop geometry.
    // The shared track/Return/Main rail is recessed behind neutral device panels.
    let mut rail = div()
        .bg(rgb(theme::color_in(cx, theme::PaletteRole::Border)))
        .on_children_prepainted(move |_, _, cx| {
            let measured = f32::from(scroll.bounds().size.width);
            let resized =
                measured.is_finite() && measured > 0.0 && width.replace(measured) != measured;
            if resized || scroll.offset() != expected_offset {
                let entity = entity.clone();
                cx.defer(move |cx| entity.update(cx, |_, cx| cx.notify()));
            }
        });
    // Keep horizontal gestures without remapping a vertical wheel to the rail.
    rail.style().restrict_scroll_to_axis = Some(true);
    super::keyboard::rail(view, cx, rail)
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests {
    use super::*;

    #[test]
    fn chain_window_geometry_keeps_variable_width_order_and_surviving_anchor() {
        let mut editor =
            hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 8).unwrap();
        let hex_project::Created::Track(track) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "geometry".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        for _ in 0..4 {
            editor
                .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state: hex_engine::default_native_device_state(
                        hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
                    )
                    .unwrap(),
                }))
                .unwrap();
        }
        let ids: Vec<_> = editor
            .project()
            .track(track)
            .unwrap()
            .devices()
            .iter()
            .map(|device| device.id())
            .collect();
        let mut chain = ChainWindow::default();
        chain.prepare(&[(ids[0], 144.0), (ids[1], 600.0), (ids[2], 286.0)], None);
        assert_eq!(
            chain.cards,
            vec![
                (ids[0], 3.0, 144.0),
                (ids[1], 150.0, 600.0),
                (ids[2], 753.0, 286.0)
            ]
        );
        // Topology anchoring reads the requested offset even before a draw;
        // preparation does not apply native clamping itself.
        chain.scroll.set_offset(point(px(-160.0), px(0.0)));
        chain.prepare(
            &[
                (ids[3], 144.0),
                (ids[0], 144.0),
                (ids[1], 600.0),
                (ids[2], 286.0),
            ],
            None,
        );
        assert_eq!(f32::from(chain.scroll.offset().x), -307.0);
        chain.prepare(&[(ids[3], 144.0), (ids[1], 600.0), (ids[2], 286.0)], None);
        assert_eq!(f32::from(chain.scroll.offset().x), -160.0);
        chain.width.set(100.0);
        assert!(chain.visible(ids[0], None), "unknown IDs are conservative");
        assert!(!chain.visible(ids[2], None));
        chain.width.set(1600.0);
        assert!(
            chain.visible(ids[2], None),
            "resizing expands the composed range"
        );
        chain.width.set(0.0);
        assert!(
            !chain.visible(ids[2], Some(100.0)),
            "finite window bound limits first paint"
        );
        for unknown in [
            None,
            Some(0.0),
            Some(-1.0),
            Some(f32::NAN),
            Some(f32::INFINITY),
        ] {
            assert!(
                chain.visible(ids[2], unknown),
                "unknown bounds preserve conservative composition"
            );
        }
        chain.width.set(f32::NAN);
        assert!(
            chain.visible(ids[2], None),
            "invalid viewport cannot hide a card"
        );

        // A pending card past the viewport reveals itself and reserves its
        // actual width for mount checks on later canonical cards.
        let devices = [(ids[3], 144.0), (ids[1], 600.0), (ids[2], 286.0)];
        chain.width.set(400.0);
        chain.scroll.set_offset(point(px(0.0), px(0.0)));
        chain.prepare(&devices, Some(2));
        assert_eq!(
            chain.cards[2].1,
            753.0 + PROPOSED_SLOT_WIDTH + DEVICE_CHAIN_PADDING
        );
        assert_eq!(f32::from(chain.scroll.offset().x), -556.0);
        chain.prepare(&devices, None);
        assert_eq!(chain.cards[2].1, 753.0);
    }

    #[test]
    fn reveal_scrolls_the_least_distance_to_show_a_card() {
        // Card 150..750 in a 400 px viewport.
        assert_eq!(
            reveal_offset(150.0, 600.0, 0.0, 400.0),
            Some(-147.0),
            "too wide: show start"
        );
        assert_eq!(
            reveal_offset(150.0, 200.0, 0.0, 400.0),
            None,
            "already visible"
        );
        assert_eq!(
            reveal_offset(150.0, 300.0, 0.0, 400.0),
            Some(-53.0),
            "right edge"
        );
        assert_eq!(
            reveal_offset(150.0, 200.0, -300.0, 400.0),
            Some(-147.0),
            "left edge"
        );
        assert_eq!(
            reveal_offset(3.0, 100.0, -50.0, 400.0),
            Some(0.0),
            "first card"
        );
        for viewport in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            assert_eq!(reveal_offset(150.0, 300.0, 0.0, viewport), None);
        }
    }
}
