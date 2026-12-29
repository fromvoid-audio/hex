//! The visible note window is local to each rack. Only the model owns pads.
use super::*;
use std::rc::Rc;

type Pads = Rc<Vec<rack::DrumRackPadSummary>>;

pub(in crate::editor::device_panel) struct Grid {
    projected: Option<(u64, Pads)>,
    pub(super) channels: u128,
    pub(super) cache: Option<(NativeDeviceState, Pads)>,
    pub(super) selection: u128,
    pub(super) start: usize,
    pub(super) expanded: bool,
    /// An explicit toggle follows pad selection within this rack.
    pub(super) chain_expanded: Option<bool>,
    follow: bool,
    wheel: f32,
    pub(super) velocity: [u8; 128],
}
impl Default for Grid {
    fn default() -> Self {
        Self {
            projected: None,
            channels: 0,
            cache: None,
            selection: 0,
            start: 36,
            expanded: false,
            chain_expanded: None,
            follow: false,
            wheel: 0.,
            velocity: [0; 128],
        }
    }
}
impl Grid {
    /// Keep the decoded kit across channel edits. Only channel-backed kits
    /// need a separate display copy when the project revision changes.
    pub(super) fn pads(
        &mut self,
        device: &hex_project::Device,
        state: Option<(&ViewState, TrackId)>,
    ) -> Option<Pads> {
        if self
            .cache
            .as_ref()
            .is_none_or(|(old, _)| old != device.state())
        {
            let pads = rack::full_grid(device.state()).ok()?;
            self.cache = Some((device.state().clone(), Rc::new(pads)));
            self.projected = None;
            self.channels = 0;
        }
        let (_, embedded) = self.cache.as_ref()?;
        let Some((state, rack)) = state else {
            return Some(Rc::clone(embedded));
        };
        if let Some((revision, pads)) = &self.projected
            && *revision == state.revision
        {
            return Some(Rc::clone(pads));
        }
        let mut pads = Rc::clone(embedded);
        self.channels = channel::project_pads(&mut pads, &state.project, rack);
        self.projected = Some((state.revision, Rc::clone(&pads)));
        Some(pads)
    }

    pub(super) fn side(&self) -> usize {
        if self.expanded { 8 } else { 4 }
    }
    fn reveal(&mut self, pitch: usize) {
        let size = self.side().pow(2);
        if !(self.start..self.start + size).contains(&pitch) {
            self.start = (pitch / size) * size;
        }
    }
    fn scroll(&mut self, delta: f32) {
        self.wheel += delta;
        let steps = (self.wheel / 16.).trunc();
        self.wheel -= steps * 16.;
        let side = self.side();
        self.start = (self.start as f32 + steps * side as f32).clamp(0., (128 - side * side) as f32)
            as usize;
    }
}

impl EditorView {
    pub(in crate::editor) fn tick_drum_activity(&mut self) -> bool {
        let Some(track) = self.selected_track else {
            return false;
        };
        let Some(device) = self
            .state
            .as_ref()
            .and_then(|s| s.project.track(track))
            .and_then(|track| track.instrument())
        else {
            return false;
        };
        let id = device.id();
        if !self.device_panel.drum_grids.contains_key(&id)
            || device.state().type_id() != hex_lattice_contract::DRUM_RACK_TYPE_ID
        {
            return false;
        }
        let mut velocity = self
            .applied_note_activity(Some(track))
            .map_or([0; 128], |(_, v)| v);
        for (pitch, v, _) in self
            .recording
            .computer_keyboard
            .desired_notes()
            .into_iter()
            .flatten()
        {
            velocity[usize::from(pitch)] = v;
        }
        if let Some((notes, floor, _)) = self.hardware_live_notes() {
            for held in notes.after(floor) {
                velocity[usize::from(held.pitch)] = held.velocity;
            }
        }
        let Some(grid) = self.device_panel.drum_grids.get_mut(&id) else {
            return false;
        };
        if grid.velocity == velocity {
            return false;
        }
        if grid.follow
            && let Some((pitch, _)) = velocity
                .iter()
                .enumerate()
                .filter(|(i, v)| **v != 0 && grid.velocity[*i] != **v)
                .max_by_key(|(_, v)| **v)
        {
            grid.selection = 0;
            grid.reveal(pitch);
            if let Some(pad) = grid
                .cache
                .as_ref()
                .and_then(|(_, pads)| pads.get(pitch))
                .map(|p| p.pad_id)
            {
                self.device_panel.drum_pad = Some((id, pad));
            }
        }
        grid.velocity = velocity;
        true
    }
}

pub(super) fn navigator(
    id: DeviceId,
    grid: &Grid,
    selected: u8,
    pads: &[rack::DrumRackPadSummary],
    cx: &mut Context<EditorView>,
) -> Div {
    let active = theme::ActiveTheme::get(cx);
    let mut rail = div()
        .flex()
        .flex_col()
        .w(px(52.))
        .h_full()
        .gap(px(2.))
        .flex_shrink_0();
    let expanded = grid.expanded;
    let visible = grid.start..grid.start + grid.side().pow(2);
    for (bank, chunk) in pads.chunks(16).enumerate().rev() {
        let mut button = hex_widgets::action_surface(theme::device_segment_style(active, false))
            .id(ElementId::Name(
                format!("drum-bank-{}-{bank}", id.value()).into(),
            ))
            .debug_selector(move || format!("drum-bank-{}-{bank}", id.value()))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(1.))
            .flex_1()
            .min_h_0()
            .cursor_pointer()
            .on_click(cx.listener(move |view, _, _, cx| {
                cx.stop_propagation();
                let grid = view.device_panel.drum_grids.entry(id).or_default();
                grid.start = if grid.expanded {
                    bank / 4 * 64
                } else {
                    bank * 16
                };
                cx.notify();
            }));
        for column in 0..4 {
            let mut strip = div().flex().flex_col().gap(px(1.));
            for pad in chunk.iter().skip(column).step_by(4).rev() {
                let pitch = usize::from(pad.receive_note);
                let role = if grid.velocity[pitch] != 0 || pad.receive_note == selected {
                    Role::Primary
                } else if pad.occupied_type.is_some() {
                    Role::Text
                } else {
                    Role::Muted
                };
                strip = strip.child(
                    hex_widgets::device_identity_marker(active.color(role))
                        .w(px(10.))
                        .h(px(2.))
                        .opacity(
                            if pad.occupied_type.is_some() || pad.receive_note == selected {
                                1.
                            } else if visible.contains(&pitch) {
                                0.55
                            } else {
                                0.12
                            },
                        ),
                );
            }
            button = button.child(strip);
        }
        rail = rail.child(button);
    }
    for (key, label, on) in [
        ("expand", if expanded { "4×4" } else { "8×8" }, expanded),
        ("follow", "follow", grid.follow),
    ] {
        let selector = format!("drum-{key}-{}", id.value());
        rail = rail.child(
            hex_widgets::action_surface(theme::device_segment_style(active, on))
                .id(ElementId::Name(selector.clone().into()))
                .debug_selector(move || selector.clone())
                .flex()
                .items_center()
                .justify_center()
                .h(px(19.))
                .flex_shrink_0()
                .child(theme::text(label))
                .on_click(cx.listener(move |view, _, _, cx| {
                    cx.stop_propagation();
                    let g = view.device_panel.drum_grids.entry(id).or_default();
                    if key == "expand" {
                        g.expanded = !g.expanded;
                        g.start = if g.expanded {
                            usize::from(selected) / 64 * 64
                        } else {
                            (usize::from(selected) / 4 * 4).min(112)
                        };
                    } else {
                        g.follow = !g.follow;
                    }
                    cx.notify();
                })),
        );
    }
    rail
}

pub(super) fn scroll(
    view: &mut EditorView,
    id: DeviceId,
    event: &gpui::ScrollWheelEvent,
    cx: &mut Context<EditorView>,
) {
    let delta = event.delta.pixel_delta(px(16.));
    if delta.y.abs() > delta.x.abs() && !event.modifiers.shift {
        cx.stop_propagation();
        let grid = view.device_panel.drum_grids.entry(id).or_default();
        let old = grid.start;
        grid.scroll(f32::from(delta.y));
        if old != grid.start {
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scroll_and_follow_stay_within_the_midi_map() {
        let mut g = Grid::default();
        for expanded in [false, true] {
            g.expanded = expanded;
            g.scroll(-4096.);
            assert_eq!(g.start, 0);
            g.reveal(127);
            assert_eq!(g.start + g.side().pow(2), 128);
            g.scroll(4096.);
            assert_eq!(g.start + g.side().pow(2), 128);
            g.reveal(0);
            assert_eq!(g.start, 0);
        }
    }
}
