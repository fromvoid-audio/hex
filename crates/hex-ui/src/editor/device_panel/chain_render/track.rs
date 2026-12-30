//! Track device chain panel rendering.
use super::*;

/// Include shared-source effects immediately after their instrument, before
/// applying any panel-specific folding or output-section visibility.
pub(in crate::editor) fn track_chain<'a>(
    project: &'a hex_project::Project,
    track: &'a hex_project::Track,
) -> impl Iterator<Item = hex_project::TrackDeviceRef<'a>> {
    let source_effects = source_effects(project, track);
    project.own_device_chain(track).flat_map(move |node| {
        let suffix = if matches!(node, hex_project::TrackDeviceRef::Instrument(_)) {
            source_effects
        } else {
            &[]
        };
        std::iter::once(node).chain(suffix.iter().map(hex_project::TrackDeviceRef::Effect))
    })
}

fn source_effects<'a>(
    project: &'a hex_project::Project,
    track: &hex_project::Track,
) -> &'a [hex_project::Device] {
    track
        .source_id()
        .and_then(|source| project.native_source(source))
        .map_or(&[][..], hex_project::NativeSource::post_instrument_effects)
}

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
    let source_effects = state
        .project
        .own_instrument(track_id)
        .map_or(&[][..], |_| source_effects(&state.project, track));
    let is_source_effect = |id| source_effects.iter().any(|effect| effect.id() == id);
    let out_devices = track.out_devices();
    let out_ids: Option<HashSet<DeviceId>> = (!out_devices.is_empty())
        .then(|| out_devices.iter().map(hex_project::Device::id).collect());
    let all_nodes: Vec<_> = track_chain(&state.project, track)
        .filter(|node| {
            let id = match node {
                hex_project::TrackDeviceRef::MidiProcessor(device)
                | hex_project::TrackDeviceRef::Instrument(device)
                | hex_project::TrackDeviceRef::Effect(device) => device.id(),
            };
            !nested::hidden_by_collapsed_ancestor(
                &view.device_panel.chain_expansion,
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
        let identities: HashMap<_, _> = state
            .project
            .own_device_chain(track)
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
        view.device_panel.add_slides.retain_devices(&alive);

        clear_removed_processor_audition_target(
            view,
            hex_engine::ProcessorChainOwner::Track(track_id.value()),
            &identities,
        );
        view.device_panel
            .meter_states
            .retain(|id, _| identities.contains_key(id));
        view.device_panel
            .package_meters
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
            GestureTarget::PadFilter { device, .. }
            | GestureTarget::DeviceParameterPair { device, .. } => !alive.contains(&device),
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
        let pad_operator = view
            .device_panel
            .drum_voice
            .as_ref()
            .and_then(|voice| voice.operator_id());
        view.device_panel.operator_pages.retain(|device, _| {
            if Some(*device) == pad_operator {
                return true;
            }
            identities.get(device).is_some_and(|identity| {
                identity.class == NativeDeviceClass::Instrument
                    && hex_devices::device_previews::is_operator(identity.type_id)
            })
        });
        view.device_panel
            .operator_navigation_focus
            .retain(|(device, _), _| view.device_panel.operator_pages.contains_key(device));
        view.device_panel
            .operator_section_focus
            .retain(|(device, _), _| view.device_panel.operator_pages.contains_key(device));
        let source_exists = |(device, source): &(DeviceId, hex_project::ModulationSourceId)| {
            alive.contains(device)
                && state
                    .project
                    .device(*device)
                    .is_some_and(|d| d.modulation().sources().iter().any(|s| s.id == *source))
        };
        view.device_panel
            .modulator_slot_focus
            .retain(|key, _| source_exists(key));
        view.device_panel.selected_modulator =
            view.device_panel.selected_modulator.filter(source_exists);
        if view
            .device_panel
            .mapping_source
            .is_some_and(|(device, output)| !source_exists(&(device, output.source)))
        {
            view.device_panel.mapping_source = None;
        }
        let alive_operator: HashSet<_> = identities
            .iter()
            .filter_map(|(device, identity)| {
                (identity.class == NativeDeviceClass::Instrument
                    && hex_devices::device_previews::is_operator(identity.type_id))
                .then_some(*device)
            })
            .collect();
        operator_panel::preview::cancel_hidden(view, &alive_operator);
        operator_panel::envelope::retire_removed(view, cx, &alive_operator);
        operator_panel::harmonics::retire(view, cx, |key| alive_operator.contains(&key.0));
        let alive_eq: HashSet<_> = identities
            .iter()
            .filter_map(|(device, identity)| {
                (identity.class == NativeDeviceClass::Effect
                    && eq_panel::is_eq_panel(identity.type_id))
                .then_some(*device)
            })
            .collect();
        retire_removed_eq_panels(view, cx, &alive_eq);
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

    let _ = view
        .device_panel
        .device_catalog(NativeDeviceClass::MidiProcessor);
    let _ = view.device_panel.device_catalog(NativeDeviceClass::Effect);
    let _ = view
        .device_panel
        .device_catalog(NativeDeviceClass::Instrument);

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
        .min_w_0()
        .h_full()
        .flex()
        .py(px(DEVICE_CHAIN_PADDING))
        .overflow_x_scroll()
        .overflow_y_hidden();
    chain = navigation::rail(view, chain);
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

    let geometry = device_add::rail_geometry(
        view,
        nodes.iter().map(|node| {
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
            (device, width)
        }),
    );
    let proposed = view.proposed_plugin_slot_index(
        DevicePanelOwner::Track(track_id),
        geometry.cards.iter().map(|&(id, _)| id),
    );
    view.device_panel
        .chain_window
        .prepare(&geometry.cards, proposed);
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
                && hex_audio::spectrum_target::supports_spectrum(device.state().type_id())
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
    // Drop targets follow the visible local cards. Shared source effects
    // have their own housing and collapsed descendants have no card.
    let device_ids: Vec<_> = geometry
        .cards
        .iter()
        .map(|&(id, _)| id)
        .filter(|&id| !is_source_effect(id))
        .collect();
    let first_device = device_ids.first().copied();
    chain = chain.child(device_add::leading_chain_section(
        view,
        window_ref,
        cx,
        geometry.cards.is_empty() && proposed.is_none(),
    ));
    let sample_drop = view.browser.active_audio_drag.as_ref().is_some_and(|drag| {
        view.browser_sampler_drop_track(drag, Some(track_id), cx)
            .is_ok()
    });
    let mut local_index = 0;
    let mut source_housing: Option<Vec<gpui::AnyElement>> = None;
    let node_count = nodes.len();
    for (physical_index, node) in nodes.into_iter().enumerate() {
        let is_last = physical_index + 1 == node_count && proposed != Some(node_count);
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
            let card = if mounted {
                if is_utility {
                    modulators::source_effect_card(view, cx, device)
                } else {
                    let id = device.id();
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
                        .id(("source-effect-modulation", id.value()))
                        .debug_selector(move || format!("source-effect-modulation-{}", id.value()))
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
                chain_window::spacer(device.id(), geometry.cards[physical_index].1, is_last)
            };
            let card = if mounted {
                let after = device_add::after_device_section(
                    view,
                    window.as_deref(),
                    cx,
                    device.id(),
                    is_last,
                    &geometry,
                );
                div()
                    .h(px(DEVICE_FRAME_HEIGHT))
                    .flex()
                    .flex_shrink_0()
                    .child(card)
                    .child(after)
                    .into_any_element()
            } else {
                card.into_any_element()
            };
            if let Some(mut group) = source_housing.take() {
                group.push(card);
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
            let card = chain_window::spacer(
                device.id(),
                geometry.cards[physical_index].1,
                is_last && class != NativeDeviceClass::MidiProcessor,
            );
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
                let card = render_instrument(view, window.as_deref(), cx, track_id, device);
                spectrum_identities.extend(drum_panel::voice::visible_filters(view));
                card
            }
            NativeDeviceClass::Effect => {
                render_effect(view, window.as_deref(), cx, track_id, device)
            }
        };
        let after_slot = (class != NativeDeviceClass::MidiProcessor).then(|| {
            device_add::after_device_section(
                view,
                window.as_deref(),
                cx,
                device.id(),
                is_last,
                &geometry,
            )
        });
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
                    && (hex_devices::device_previews::is_sampler(device.state().type_id())
                        || device.state().type_id() == hex_devices::wavetable::WAVETABLE_TYPE_ID
                        || package_panel::accepts_sample(device.state().type_id())),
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
            after_slot,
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
    if proposed == Some(geometry.cards.len()) {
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
    if sample_drop && state.project.own_instrument(track_id).is_none() {
        let line = sample_insertion_marker(active_theme);
        panel = panel.child(line);
    }
    chain = chain.child(panel);

    let out_elements =
        out_section::render_track_out(view, window, cx, track, &mut spectrum_identities);
    eq_panel::sync_visible_spectra(view, &spectrum_identities);
    if let Some(rack) = track.drum_rack()
        && view.selected_track == Some(rack)
        && let Some(device) = state
            .project
            .track(rack)
            .and_then(hex_project::Track::instrument)
    {
        let (grid, toggle) = drum_panel::render_body(view, cx, device, None, Some(rack));
        let color = theme::element_colors(active_theme, track.color()).accent;
        let marker = nested::colored_marker(color)
            .id(("drum-channel", track_id.value()))
            .debug_selector(move || format!("drum-channel-{}", track_id.value()));
        root = root.child(grid).child(toggle).child(
            div()
                .relative()
                .flex_1()
                .min_w_0()
                .flex()
                .h_full()
                .child(chain)
                .children(out_elements)
                .child(marker),
        );
    } else {
        root = root.child(chain).children(out_elements);
    }
    root
}
