//! Track device chain panel rendering.
use super::*;

pub(in crate::editor) fn render_track(
    view: &mut EditorView,
    hovered_meter: &mut Option<DeviceId>,
    mut window: Option<&mut Window>,
    cx: &mut Context<EditorView>,
    state: &ViewState,
    track_id: TrackId,
) -> Stateful<Div> {
    let active_theme = theme::ActiveTheme::get(cx);
    let Some(track) = state.project.track(track_id) else {
        return empty_panel(active_theme, "selected track is no longer available");
    };
    let source_effects = track
        .source_id()
        .and_then(|source| state.project.native_source(source))
        .map_or(&[][..], hex_project::NativeSource::post_instrument_effects);
    let is_source_effect = |id| source_effects.iter().any(|effect| effect.id() == id);
    let out_devices = track.out_devices();
    let out_ids: Option<HashSet<DeviceId>> = (!out_devices.is_empty())
        .then(|| out_devices.iter().map(hex_project::Device::id).collect());
    let all_nodes: Vec<_> = track
        .ordered_device_chain()
        .flat_map(|node| {
            let suffix = if matches!(node, hex_project::TrackDeviceRef::Instrument(_)) {
                source_effects
            } else {
                &[]
            };
            std::iter::once(node).chain(suffix.iter().map(hex_project::TrackDeviceRef::Effect))
        })
        .filter(|node| {
            let id = match node {
                hex_project::TrackDeviceRef::MidiProcessor(device)
                | hex_project::TrackDeviceRef::Instrument(device)
                | hex_project::TrackDeviceRef::Effect(device) => device.id(),
            };
            !nested::hidden_by_collapsed_ancestor(
                &view.device_panel.collapsed_children,
                &state.project,
                id,
            )
        })
        .collect();
    let nodes: Vec<_> = if let Some(ref out_ids) = out_ids {
        all_nodes
            .iter()
            .copied()
            .filter(|node| match node {
                hex_project::TrackDeviceRef::Effect(device) => !out_ids.contains(&device.id()),
                _ => true,
            })
            .collect()
    } else {
        all_nodes.clone()
    };
    let already_reconciled = view
        .device_panel
        .reconciled_track_chain
        .as_ref()
        .is_some_and(|(generation, revision, project_weak, owner)| {
            *generation == view.project_generation
                && *revision == state.revision
                && *owner == DevicePanelOwner::Track(track_id)
                && project_weak.strong_count() > 0
                && std::ptr::eq(project_weak.as_ptr(), Arc::as_ptr(&state.project))
        });
    if !already_reconciled {
        let identities: HashMap<_, _> = track
            .ordered_device_chain()
            .map(|node| match node {
                hex_project::TrackDeviceRef::MidiProcessor(device) => (
                    device.id(),
                    DeviceControlIdentity {
                        class: NativeDeviceClass::MidiProcessor,
                        type_id: device.state().type_id(),
                    },
                ),
                hex_project::TrackDeviceRef::Instrument(device) => (
                    device.id(),
                    DeviceControlIdentity {
                        class: NativeDeviceClass::Instrument,
                        type_id: device.state().type_id(),
                    },
                ),
                hex_project::TrackDeviceRef::Effect(device) => (
                    device.id(),
                    DeviceControlIdentity {
                        class: NativeDeviceClass::Effect,
                        type_id: device.state().type_id(),
                    },
                ),
            })
            .chain(source_effects.iter().map(|device| {
                (
                    device.id(),
                    DeviceControlIdentity {
                        class: NativeDeviceClass::Effect,
                        type_id: device.state().type_id(),
                    },
                )
            }))
            .collect();
        let alive: HashSet<_> = identities
            .keys()
            .copied()
            .chain(source_effects.iter().map(hex_project::Device::id))
            .collect();
        view.device_panel.reconcile_selection(&alive);

        clear_removed_processor_audition_target(
            view,
            hex_engine::ProcessorChainOwner::Track(track_id.value()),
            &identities,
        );
        view.device_panel
            .meter_states
            .retain(|id, _| identities.contains_key(id));
        if hovered_meter.is_some_and(|id| !identities.contains_key(&id)) {
            *hovered_meter = None;
        }
        let stale_keys: Vec<_> = view
            .device_panel
            .controls
            .iter()
            .filter(|(key, control)| {
                identities
                    .get(&key.device)
                    .is_none_or(|identity| !parameter_control_matches_identity(control, *identity))
            })
            .map(|(key, _)| *key)
            .collect();
        let mut changed_device_ids: HashSet<_> = stale_keys.iter().map(|key| key.device).collect();
        changed_device_ids.extend(view.device_panel.views.iter().filter_map(
            |(device, (class, old_state, _))| {
                identities.get(device).and_then(|identity| {
                    (*class != identity.class || old_state.type_id() != identity.type_id)
                        .then_some(*device)
                })
            },
        ));
        let active_target = view
            .device_panel
            .gesture
            .snapshot()
            .map(|snapshot| snapshot.target);
        snapshot::retire_invalid_owner(view, &alive);
        let stale_target_has_work = active_target.is_some_and(|target| match target {
            GestureTarget::DeviceParameter { device, .. } => !alive.contains(&device),
            GestureTarget::DeviceParameterPair { device, .. } => !alive.contains(&device),
            GestureTarget::DeviceParameterSnapshot { device }
            | GestureTarget::PluginParameter { device, .. }
            | GestureTarget::EqNodeCreation { device } => !alive.contains(&device),
            GestureTarget::ReturnSend { .. }
            | GestureTarget::TrackGain { .. }
            | GestureTarget::TrackGains { .. }
            | GestureTarget::TrackBalance { .. }
            | GestureTarget::MainGain
            | GestureTarget::ReturnGain { .. } => false,
        }) || stale_keys.iter().any(|key| {
            matches!(
                view.device_panel.controls.get(key),
                Some(ParameterControl::Float { entity, .. })
                    if entity.read_with(cx, |control, _| {
                        control.is_interacting() || control.is_editing()
                    })
            )
        });
        if !stale_keys.is_empty() {
            for key in stale_keys {
                if let Some(mut control) = view.device_panel.controls.remove(&key) {
                    cancel_control(view, cx, key, &mut control);
                }
            }
        }
        view.device_panel
            .controls
            .retain(|key, _| alive.contains(&key.device));
        if stale_target_has_work {
            view.device_panel.message = Some("device target is no longer available".into());
        } else if view.device_panel.message.as_deref()
            == Some("device target is no longer available")
        {
            view.device_panel.message = None;
        }
        view.device_panel.views.retain(|id, _| alive.contains(id));
        view.device_panel
            .package_schemas
            .retain(|id, _| alive.contains(id));
        view.device_panel
            .package_snapshots
            .retain(|id, _| alive.contains(id));
        retire_transfer_previews(&mut view.device_panel, |device| {
            identities
                .get(&device)
                .filter(|identity| identity.class == NativeDeviceClass::Effect)
                .map(|identity| identity.type_id)
        });
        view.device_panel.pending_values.retain(|key, _| {
            alive.contains(&key.device) && !changed_device_ids.contains(&key.device)
        });
        view.device_panel.operator_pages.retain(|device, _| {
            identities.get(device).is_some_and(|identity| {
                identity.class == NativeDeviceClass::Instrument
                    && identity.type_id.as_str().ok() == Some("hex.instrument.operator")
            })
        });
        view.device_panel
            .operator_navigation_focus
            .retain(|(device, _), _| view.device_panel.operator_pages.contains_key(device));
        view.device_panel
            .operator_section_focus
            .retain(|(device, _), _| view.device_panel.operator_pages.contains_key(device));
        view.device_panel
            .modulator_slot_focus
            .retain(|(device, source), _| {
                alive.contains(device)
                    && state
                        .project
                        .device(*device)
                        .is_some_and(|d| d.modulation().sources().iter().any(|s| s.id == *source))
            });
        let alive_operator: HashSet<_> = identities
            .iter()
            .filter_map(|(device, identity)| {
                (identity.class == NativeDeviceClass::Instrument
                    && identity.type_id.as_str().ok() == Some("hex.instrument.operator"))
                .then_some(*device)
            })
            .collect();
        operator_panel::preview::cancel_hidden(view, &alive_operator);
        operator_panel::envelope::retire_removed(view, cx, &alive_operator);
        operator_panel::harmonics::retire(view, cx, |key| alive_operator.contains(&key.0));
        let alive_eq8: HashSet<_> = identities
            .iter()
            .filter_map(|(device, identity)| {
                (identity.class == NativeDeviceClass::Effect
                    && matches!(identity.type_id.as_str(), Ok("hex.eq8" | "hex.eq")))
                .then_some(*device)
            })
            .collect();
        retire_removed_eq8_graphs(view, cx, &alive_eq8);
        view.device_panel
            .eq8_panels
            .retain(|device, _| alive_eq8.contains(device));
        view.device_panel
            .eq8_responses
            .retain(|device, _| alive_eq8.contains(device));
        view.device_panel
            .eq8_graph_gestures
            .retain(|device, _| alive_eq8.contains(device));
        view.device_panel.reconciled_track_chain = Some((
            view.project_generation,
            state.revision,
            Arc::downgrade(&state.project),
            DevicePanelOwner::Track(track_id),
        ));
    }

    // Prepare the full read-only inventory, including unavailable descriptors
    // and unsupported-state errors, without constructing offscreen controls.
    for node in all_nodes.iter().copied() {
        let (device, class) = match node {
            hex_project::TrackDeviceRef::MidiProcessor(device) => {
                (device, NativeDeviceClass::MidiProcessor)
            }
            hex_project::TrackDeviceRef::Instrument(device) => {
                (device, NativeDeviceClass::Instrument)
            }
            hex_project::TrackDeviceRef::Effect(device) => (device, NativeDeviceClass::Effect),
        };
        cache_device_metadata(&mut view.device_panel, device, class);
    }

    parameter_rows::reconcile(view, cx);

    if view.device_panel.midi_processor_catalog.is_none() {
        view.device_panel.midi_processor_catalog = Some(
            hex_engine::native_device_catalog_for_class(NativeDeviceClass::MidiProcessor).map_err(
                |error| hex_session::service::text::lowercase_outside_verbatim(&error.to_string()),
            ),
        );
    }
    if view.device_panel.effect_catalog.is_none() {
        view.device_panel.effect_catalog = Some(
            hex_engine::native_device_catalog_for_class(NativeDeviceClass::Effect).map_err(
                |error| hex_session::service::text::lowercase_outside_verbatim(&error.to_string()),
            ),
        );
    }
    if view.device_panel.instrument_catalog.is_none() {
        view.device_panel.instrument_catalog = Some(
            hex_engine::native_device_catalog_for_class(NativeDeviceClass::Instrument).map_err(
                |error| hex_session::service::text::lowercase_outside_verbatim(&error.to_string()),
            ),
        );
    }
    let catalog_unavailable = view
        .device_panel
        .effect_catalog
        .as_ref()
        .is_some_and(Result::is_err)
        || view
            .device_panel
            .instrument_catalog
            .as_ref()
            .is_some_and(Result::is_err);

    let mut root = div()
        .id("device-panel")
        .debug_selector(|| "device-panel".into())
        .h(px(DEVICE_PANEL_HEIGHT))
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_row()
        .relative()
        .group("sampler-drop-panel")
        .on_drop(crate::editor::sampler_load::track_drop_listener(
            cx,
            Some(track_id),
            hex_project::InstrumentLoadPlacement::Append,
        ))
        .bg(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Surface,
        )))
        .border_t_1()
        .border_color(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Border,
        )))
        .child(
            out_section::panel_bounds_observer(view)
                .absolute()
                .inset_0(),
        );

    let mut chain = chain_window::rail(view, cx)
        .id("device-chain-scroll")
        .track_scroll(&view.device_panel.chain_window.scroll)
        .relative()
        .on_scroll_wheel(cx.listener(|_, _, _, cx| cx.notify()))
        .debug_selector(|| "device-chain-scroll".into())
        .flex_1()
        .min_h_0()
        .flex()
        .py(px(DEVICE_CHAIN_PADDING))
        .pr(px(DEVICE_CHAIN_PADDING))
        .overflow_x_scroll()
        .overflow_y_hidden();
    chain = navigation::rail(view, chain);
    if retained_source_path_label(track).is_some() {
        chain = chain.border_t_1().border_color(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Border,
        )));
    }
    let chain_entity = cx.entity();
    let visible_chain_bounds = std::rc::Rc::new(std::cell::RefCell::new(None));
    let chain_visible_bounds = visible_chain_bounds.clone();
    chain = chain.on_drag_move::<drag::NativeDeviceDrag>(move |event, _, cx| {
        let Some(payload) = event
            .dragged_item()
            .downcast_ref::<drag::NativeDeviceDrag>()
        else {
            return;
        };
        let pointer = event.event.position;
        let bounds = event.bounds;
        *chain_visible_bounds.borrow_mut() = Some(bounds);
        let inside = bounds.contains(&pointer);
        if inside {
            payload.return_destination.set(None);
        }
        if !inside
            && payload
                .destination
                .get()
                .is_some_and(|target| target.section == hex_project::DeviceChainSection::Main)
        {
            payload.destination.set(None);
            chain_entity.update(cx, |_, cx| cx.notify());
        }
    });

    let device_ids = section_chain_ids(
        &state.project,
        DevicePanelOwner::Track(track_id),
        hex_project::DeviceChainSection::Main,
    );
    let geometry: Vec<_> = nodes
        .iter()
        .map(|node| {
            let (device, class) = match node {
                hex_project::TrackDeviceRef::MidiProcessor(device) => {
                    (*device, NativeDeviceClass::MidiProcessor)
                }
                hex_project::TrackDeviceRef::Instrument(device) => {
                    (*device, NativeDeviceClass::Instrument)
                }
                hex_project::TrackDeviceRef::Effect(device) => (*device, NativeDeviceClass::Effect),
            };
            let width = if is_source_effect(device.id()) {
                let default_width = if device.state().type_id().as_str() == Ok("hex.utility") {
                    modulators::SOURCE_EFFECT_CARD_WIDTH + device_meter::WIDTH
                } else {
                    device_card_width(view, class, device)
                };
                view.device_panel
                    .chain_window
                    .source_effect_width_or(device.id(), default_width)
            } else {
                device_card_width(view, class, device)
            };
            (device.id(), width)
        })
        .collect();
    let proposed = view.proposed_plugin_slot_index(
        DevicePanelOwner::Track(track_id),
        geometry.iter().map(|&(id, _)| id),
    );
    view.device_panel.chain_window.prepare(&geometry, proposed);
    if let Some(window) = window.as_deref_mut() {
        view.device_panel
            .chain_window
            .apply_focus_after_prepare(window, cx);
    }
    let window_ref = window.as_deref();
    let mut spectrum_identities: Vec<_> = nodes
        .iter()
        .filter_map(|node| {
            let hex_project::TrackDeviceRef::Effect(device) = node else {
                return None;
            };
            (!is_source_effect(device.id())
                && !view.device_panel.collapsed.contains(&device.id())
                && eq_panel::is_spectrum_eq(device.state().type_id())
                && chain_window::must_mount(view, device.id(), window_ref, cx))
            .then(|| {
                hex_engine::PostNodeIdentity::new(
                    hex_engine::ProcessorChainOwner::Track(track_id.value()),
                    device.id().value(),
                    device.state().type_id(),
                )
            })
        })
        .collect();
    let first_device = device_ids.first().copied();
    chain = chain.child(device_add::leading_chain_section(
        view,
        window_ref,
        cx,
        geometry.is_empty() && proposed.is_none(),
    ));
    let sample_drop = view.browser.active_audio_drag.as_ref().is_some_and(|drag| {
        view.browser_sampler_drop_track(drag, Some(track_id), cx)
            .is_ok()
    });
    let mut local_index = 0;
    let mut source_housing: Option<Vec<gpui::AnyElement>> = None;
    for (physical_index, node) in nodes.into_iter().enumerate() {
        if proposed == Some(physical_index) {
            if let Some(group) = source_housing.take() {
                chain = chain.children([finish_source_housing(active_theme, group)]);
            }
            chain = chain.children([view.proposed_plugin_slot_card(cx)]);
        }
        let (device, class) = match node {
            hex_project::TrackDeviceRef::MidiProcessor(device) => {
                (device, NativeDeviceClass::MidiProcessor)
            }
            hex_project::TrackDeviceRef::Instrument(device) => {
                (device, NativeDeviceClass::Instrument)
            }
            hex_project::TrackDeviceRef::Effect(device) => (device, NativeDeviceClass::Effect),
        };
        let mounted = chain_window::must_mount(view, device.id(), window.as_deref(), cx);
        if is_source_effect(device.id()) {
            let is_utility = device.state().type_id().as_str() == Ok("hex.utility");
            let default_width = if is_utility {
                modulators::SOURCE_EFFECT_CARD_WIDTH + device_meter::WIDTH
            } else {
                device_card_width(view, NativeDeviceClass::Effect, device)
            };
            let width = view
                .device_panel
                .chain_window
                .source_effect_width_or(device.id(), default_width);
            let card = if mounted {
                if is_utility {
                    modulators::source_effect_card(view, cx, device)
                } else {
                    let id = device.id();
                    let selector = format!("source-effect-modulation-{}", id.value());
                    let measured = view
                        .device_panel
                        .chain_window
                        .measure_source_effect_with_default(id, default_width);
                    let entity = cx.entity();
                    let focus = view.device_panel.chain_window.focus(id, cx);
                    let rendered = render_effect(view, window.as_deref(), cx, track_id, device);
                    let wrapped = div()
                        .on_children_prepainted(move |children, _, cx| {
                            let width = children.first().map_or(default_width, |frame| {
                                f32::from(frame.size.width).max(default_width)
                            });
                            if width.is_finite() && measured.replace(width) != width {
                                let entity = entity.clone();
                                cx.defer(move |cx| entity.update(cx, |_, cx| cx.notify()));
                            }
                        })
                        .id(ElementId::Name(selector.clone().into()))
                        .debug_selector(move || selector.clone())
                        .min_w(px(default_width))
                        .h(px(DEVICE_FRAME_HEIGHT))
                        .flex()
                        .flex_shrink_0()
                        .track_focus(&focus)
                        .child(rendered);
                    let wrapped = keyboard::activation_card(
                        view,
                        cx,
                        id,
                        NativeDeviceClass::Effect,
                        focus.clone(),
                        wrapped,
                    );
                    crate::editor::device_preset::card(
                        view,
                        cx,
                        id,
                        NativeDeviceClass::Effect,
                        focus,
                        wrapped,
                    )
                }
            } else {
                chain_window::spacer(device.id(), width)
            };
            let card = card.mr(px(DEVICE_CHAIN_PADDING));
            if let Some(mut group) = source_housing.take() {
                group.push(card.into_any_element());
                source_housing = Some(group);
            } else {
                chain = chain.child(card);
            }
            continue;
        }
        if class != NativeDeviceClass::Instrument
            && let Some(group) = source_housing.take()
        {
            let group = finish_source_housing(active_theme, group);
            chain = chain.child(group);
        }
        let index = local_index;
        local_index += 1;
        if !mounted {
            let card = chain_window::spacer(device.id(), device_card_width(view, class, device))
                .mr(px(DEVICE_CHAIN_PADDING));
            if class == NativeDeviceClass::Instrument && track.source_id().is_some() {
                source_housing = Some(vec![card.into_any_element()]);
            } else {
                chain = chain.child(card);
            }
            continue;
        }
        let rendered = match class {
            NativeDeviceClass::MidiProcessor => {
                render_midi_processor(view, window.as_deref(), cx, device)
            }
            NativeDeviceClass::Instrument => {
                render_instrument(view, window.as_deref(), cx, track_id, device)
            }
            NativeDeviceClass::Effect => {
                render_effect(view, window.as_deref(), cx, track_id, device)
            }
        };
        let focus = view.device_panel.chain_window.focus(device.id(), cx);
        let card = render_device_card_target(
            view,
            cx,
            DeviceCardDropGeometry {
                track: track_id,
                section: hex_project::DeviceChainSection::Main,
                device: device.id(),
                class,
                width: device_card_width(view, class, device),
                next: device_ids.get(index + 1).copied(),
                first: first_device,
                visible_chain_bounds: visible_chain_bounds.clone(),
                is_sampler: class == NativeDeviceClass::Instrument
                    && device.state().type_id().as_str() == Ok("hex.instrument.sampler"),
                replace_vst3: class == NativeDeviceClass::Effect
                    && device.state().type_id() == hex_lattice_contract::VST3_DEVICE_TYPE_ID
                    && view
                        .device_panel
                        .active_native_drag
                        .as_ref()
                        .is_some_and(|drag| drag.source.is_catalog_vst3_effect())
                    && is_track_vst3_replacement_leaf(track, device.id()),
            },
            rendered,
        )
        .track_focus(&focus);
        let card = keyboard::card(view, cx, device.id(), class, focus.clone(), card);
        let mut card =
            crate::editor::device_preset::card(view, cx, device.id(), class, focus, card);
        if sample_drop && class == NativeDeviceClass::Instrument {
            let line = sample_insertion_marker(active_theme);
            card = card.child(line);
        }
        if class == NativeDeviceClass::Instrument && track.source_id().is_some() {
            source_housing = Some(vec![card.into_any_element()]);
        } else {
            chain = chain.child(card);
        }
    }
    if let Some(group) = source_housing {
        let group = finish_source_housing(active_theme, group);
        chain = chain.child(group);
    }
    if proposed == Some(geometry.len()) {
        chain = chain.children([view.proposed_plugin_slot_card(cx)]);
    }
    let mut panel = render_device_end_target(
        view,
        cx,
        drag::NativeDeviceDropTarget {
            track: track_id,
            section: hex_project::DeviceChainSection::Main,
            before: None,
            replace: None,
        },
        first_device,
        visible_chain_bounds,
    );
    if sample_drop && track.instrument().is_none() {
        let line = sample_insertion_marker(active_theme);
        panel = panel.child(line);
    }
    chain = chain.child(panel);

    let add_open = view.device_panel.add_menu_open && view.device_panel.add_menu_target.is_none();
    let add_button = div()
        .id("device-add-toggle")
        .debug_selector(|| "device-add-toggle".into())
        .size(px(18.0))
        .flex()
        .items_center()
        .justify_center()
        .text_color(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::SecondaryText,
        )))
        .hover(move |style| {
            style.bg(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Raised,
            )))
        })
        .tooltip(|_, cx| {
            cx.new(|_| crate::editor::transport::MiniTooltip {
                kind: crate::tooltips::Kind::Identification,
                description: theme::text("add device"),
            })
            .into()
        })
        .child(theme::text(if add_open { "×" } else { "+" }))
        .on_click(cx.listener(|view, _, window, cx| {
            let was_main_open =
                view.device_panel.add_menu_open && view.device_panel.add_menu_target.is_none();
            view.device_panel.add_menu_target = None;
            if was_main_open {
                device_picker::close(view, window, cx);
            } else {
                device_picker::open(view, window, cx);
            }
        }));
    let title = view
        .device_panel
        .message
        .clone()
        .unwrap_or_else(|| format!("{} · devices", track.name()));
    let track_name_view = title_label(active_theme, title, view.device_panel.message.is_some());
    let mut header = div()
        .id("device-panel-header")
        .debug_selector(|| "device-panel-header".into())
        .h(px(DEVICE_PANEL_HEADER_HEIGHT))
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(5.0))
        .px(px(5.0))
        .text_xs()
        .bg(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Surface,
        )));
    if let Some(summary) = view
        .device_panel
        .source_summary
        .get(&state.project, track_id)
    {
        let summary = source_summary_card(active_theme, summary);
        let card = source_picker::button(view, window.as_deref(), cx, track_id, Some(summary));
        header = header.child(card);
    } else if !track.is_group() && track.source_id().is_none() {
        let card = source_picker::button(view, window.as_deref(), cx, track_id, None);
        header = header.child(card);
    }
    if track.is_group() || !view.tracks.selection.only_or_empty(track_id) {
        header = header.children(std::iter::once(source_manager::button(
            view,
            window.as_deref(),
            cx,
        )));
    }
    header = header.child(track_name_view);
    if let Some(label) = retained_source_path_label(track) {
        let element = retained_source_path_badge(active_theme, label);
        header = header.child(element);
    }
    header = header.child(add_button);
    if catalog_unavailable {
        header = header.child(menu_message(active_theme, "device catalog unavailable"));
    }
    let main_column = div()
        .flex_1()
        .min_w_0()
        .h_full()
        .flex()
        .flex_col()
        .child(header)
        .child(chain);
    let out_elements =
        out_section::render_track_out(view, window, cx, track, &mut spectrum_identities);
    eq_panel::sync_visible_spectra(view, &spectrum_identities);
    root = root.child(main_column).children(out_elements);
    root
}
