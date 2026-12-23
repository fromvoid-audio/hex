//! Console slots use the chain's selection, focused card shortcuts and drop commands.
use super::*;
use hex_project::{DeviceChainSection as Section, TrackDeviceRef};

#[derive(Clone, Copy)]
struct Gap {
    owner: DevicePanelOwner,
    section: Section,
    before: Option<DeviceId>,
}

impl Gap {
    fn accept_drop(
        self,
        view: &mut EditorView,
        payload: &drag::NativeDeviceDrag,
        window: &mut Window,
        cx: &mut Context<EditorView>,
    ) {
        let Self {
            owner,
            section,
            before,
        } = self;
        match owner {
            DevicePanelOwner::Track(track) => {
                view.drop_native_device(
                    payload,
                    drag::NativeDeviceDropTarget {
                        track,
                        section,
                        before,
                        replace: None,
                    },
                    window,
                    cx,
                );
            }
            DevicePanelOwner::Main | DevicePanelOwner::Return(_) => {
                let bus = if let DevicePanelOwner::Return(id) = owner {
                    EffectBusOwner::Return(id)
                } else {
                    EffectBusOwner::Main
                };
                view.drop_native_device_to_effect_bus(
                    payload,
                    drag::ReturnDeviceDropTarget {
                        owner: bus,
                        section,
                        slot: drag::EffectBusDropSlot::Before(before),
                    },
                    window,
                    cx,
                );
            }
            DevicePanelOwner::Source(_) => {}
        }
    }

    fn receiver(
        self,
        row: Stateful<Div>,
        bottom: bool,
        accent: gpui::Rgba,
        cx: &Context<EditorView>,
    ) -> Stateful<Div> {
        row.drag_over::<drag::NativeDeviceDrag>(move |style, _, _, _| {
            if bottom {
                style.border_b_2()
            } else {
                style.border_t_2()
            }
            .border_color(accent)
        })
        .on_drop(cx.listener(
            move |view, payload: &drag::NativeDeviceDrag, window, cx| {
                cx.stop_propagation();
                self.accept_drop(view, payload, window, cx);
            },
        ))
    }
}

impl EditorView {
    // Change the detail pane only after a click. Opening it on press can move
    // the entire mixer out from under a device drag.
    fn select_console_slot(
        &mut self,
        gap: Gap,
        modifiers: gpui::Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let order = chain_ids(&state.project, gap.owner);
        if !owner_exists(state, gap.owner)
            || gap.before.is_some_and(|id| !order.contains(&id))
            || source_sampler_edit_active(self)
            || !finalize_controls(self, cx)
        {
            return;
        }
        match gap.owner {
            DevicePanelOwner::Track(id) => self.select_track(id, window),
            DevicePanelOwner::Main => select_main(self, window, cx),
            DevicePanelOwner::Return(id) => {
                if !self.focus_return_details(id, window, cx) {
                    return;
                }
            }
            DevicePanelOwner::Source(_) => return,
        }
        self.audio_detail.clip_view_open = true;
        self.reconcile_device_panel_owner(cx);
        if self.device_panel.owner != Some(gap.owner) {
            return;
        }
        if gap.section == Section::Out {
            self.device_panel.out_section.open = true;
        }
        if let Some(id) = gap.before {
            self.device_panel.select_click(id, &order, modifiers);
        } else {
            self.device_panel
                .select_insertion_in_section(gap.section, None);
        }
        if let Some(id) = self.device_panel.selected_device {
            let section = self
                .state
                .as_ref()
                .and_then(|state| state.project.device_section(project_owner(gap.owner)?, id))
                .unwrap_or(gap.section);
            let chain = match section {
                Section::Main => &mut self.device_panel.chain_window,
                Section::Out => &mut self.device_panel.out_section.chain_window,
            };
            chain.reveal_after_prepare(id);
            chain.focus(id, cx).focus(window);
        } else {
            self.device_panel
                .chain_window
                .selection_focus(cx)
                .focus(window);
        }
        cx.notify();
    }

    pub(in crate::editor) fn console_device_slots<'a>(
        &mut self,
        id: impl Into<gpui::ElementId>,
        owner: DevicePanelOwner,
        devices: impl Iterator<Item = TrackDeviceRef<'a>>,
        active_theme: theme::ActiveTheme,
        cx: &Context<Self>,
    ) -> Div {
        let generation = self.project_generation;
        let accent = rgb(active_theme.color(theme::PaletteRole::Secondary));
        let Some(state) = self.state.clone() else {
            return div().flex_1();
        };
        let project = &state.project;
        // The Out partition is a suffix. Find its boundary once per strip.
        let (out, source_effects) = match owner {
            DevicePanelOwner::Track(id) => {
                let Some(track) = project.track(id) else {
                    return div().flex_1();
                };
                let source = track.source_id().and_then(|id| project.native_source(id));
                (
                    track.out_devices(),
                    source.map_or(&[][..], hex_project::NativeSource::post_instrument_effects),
                )
            }
            DevicePanelOwner::Main => (project.main_section_devices(Section::Out), &[][..]),
            DevicePanelOwner::Return(id) => {
                let Some(bus) = project.return_tracks().iter().find(|r| r.id() == id) else {
                    return div().flex_1();
                };
                (bus.out_devices(), &[][..])
            }
            DevicePanelOwner::Source(_) => return div().flex_1(),
        };
        let first_out = out.first().map(hex_project::Device::id);
        let mut devices = devices
            .map(|entry| match entry {
                TrackDeviceRef::MidiProcessor(d) => (d, NativeDeviceClass::MidiProcessor),
                TrackDeviceRef::Instrument(d) => (d, NativeDeviceClass::Instrument),
                TrackDeviceRef::Effect(d) => (d, NativeDeviceClass::Effect),
            })
            .peekable();
        let has_devices = devices.peek().is_some();
        let mut slots = div()
            .id(id)
            .w_full()
            .min_w_0()
            .min_h_0()
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .overflow_x_hidden()
            .when(has_devices, |list| list.overflow_y_scroll());
        let mut tail = Gap {
            owner,
            section: Section::Main,
            before: None,
        };
        while let Some((device, class)) = devices.next() {
            let kind = device.state().type_id();
            let title = if matches!(
                kind,
                hex_lattice_contract::VST3_DEVICE_TYPE_ID
                    | hex_lattice_contract::CLAP_DEVICE_TYPE_ID
            ) {
                self.vst3_device_title(device)
            } else {
                let name = self
                    .device_panel
                    .device_catalog(class)
                    .ok()
                    .and_then(|catalog| catalog.iter().find(|entry| entry.type_id == kind))
                    .map(|entry| entry.name.as_str())
                    .unwrap_or_else(|| kind.as_str().unwrap_or("device"));
                theme::text(name)
            };
            let device_id = device.id();
            let text = if device.bypassed() {
                theme::PaletteRole::Muted
            } else {
                theme::PaletteRole::Text
            };

            let selected =
                self.device_panel.owner == Some(owner) && self.device_panel.is_selected(device_id);
            let row = div()
                .id(("console-device-slot", device_id.value()))
                .debug_selector(move || format!("console-device-slot-{}", device_id.value()))
                .w_full()
                .min_w_0()
                .h(px(15.0))
                .flex_shrink_0()
                .overflow_hidden()
                .rounded(px(2.0))
                .px(px(3.0))
                .relative()
                .bg(rgb(active_theme.color(theme::PaletteRole::Raised)))
                .when(selected, |row| row.border_1().border_color(accent))
                .text_color(rgb(active_theme.color(text)))
                .text_size(px(9.0))
                .line_height(px(15.0))
                .child(div().w_full().min_w_0().truncate().child(title.clone()))
                .tooltip(move |_, cx| {
                    cx.new(|_| super::super::transport::MiniTooltip {
                        kind: crate::tooltips::Kind::Identification,
                        description: title.clone(),
                    })
                    .into()
                });
            // Shared source processing is not owned by the receiving track.
            if source_effects.iter().any(|d| d.id() == device_id) {
                slots = slots.child(row);
                continue;
            }
            if Some(device_id) == first_out {
                tail.section = Section::Out;
            }
            let section = tail.section;
            let before = Gap {
                owner,
                section,
                before: Some(device_id),
            };
            let after = Gap {
                before: devices.peek().map(|(d, _)| d.id()).filter(|id| {
                    Some(*id) != first_out && !source_effects.iter().any(|d| d.id() == *id)
                }),
                ..tail
            };
            let row = row
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, _, _, cx| {
                        if view.project_generation == generation
                            && let Some(state) = view.state.as_ref()
                        {
                            let order = chain_ids(&state.project, owner);
                            view.device_panel.capture_drag_selection(
                                generation,
                                state.revision,
                                owner,
                                device_id,
                                &order,
                            );
                        }
                        cx.stop_propagation();
                    }),
                )
                .on_click(
                    cx.listener(move |view, event: &gpui::ClickEvent, window, cx| {
                        if view.project_generation == generation {
                            view.select_console_slot(before, event.modifiers(), window, cx);
                        }
                        cx.stop_propagation();
                    }),
                )
                .child(
                    before.receiver(
                        div()
                            .id("before")
                            .absolute()
                            .top_0()
                            .left_0()
                            .w_full()
                            .h(gpui::relative(0.5)),
                        false,
                        accent,
                        cx,
                    ),
                )
                .child(
                    after.receiver(
                        div()
                            .id("after")
                            .absolute()
                            .bottom_0()
                            .left_0()
                            .w_full()
                            .h(gpui::relative(0.5)),
                        true,
                        accent,
                        cx,
                    ),
                );
            slots = slots.child(with_device_drag(self, cx, device, class, row));
        }
        let end = div()
            .id("append")
            .debug_selector(move || format!("console-device-end-{owner:?}"))
            .w_full()
            .flex_1()
            .min_h(px(6.))
            .on_click(
                cx.listener(move |view, event: &gpui::ClickEvent, window, cx| {
                    if view.project_generation == generation {
                        view.select_console_slot(tail, event.modifiers(), window, cx);
                    }
                    cx.stop_propagation();
                }),
            );
        slots = slots.child(tail.receiver(end, false, accent, cx));
        div()
            .w_full()
            .min_h_0()
            .flex_1()
            .my(px(2.0))
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(slots)
            .on_scroll_wheel(move |event, _, cx| {
                let delta = event.delta.pixel_delta(px(15.0));
                if has_devices && !event.modifiers.shift && delta.y.abs() >= delta.x.abs() {
                    cx.stop_propagation();
                }
            })
    }
}
