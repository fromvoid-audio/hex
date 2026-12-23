//! State, constants, and lifecycle finalization for the device panel.
use super::*;

mod lifecycle;
pub(super) use lifecycle::finalize_controls_except_graph;
pub(in crate::editor) use lifecycle::{
    cancel_all_controls, clear_eq8_audition_gesture_flags, clear_owner_state,
    clear_removed_processor_audition_target, displayed_owner, enqueue_return_edit,
    finalize_controls, finalize_or_cancel_controls, owner_exists, retire_removed_eq8_graphs,
    retire_removed_send_controls, retire_transfer_previews, source_owner_current,
};
pub(in crate::editor) const DEVICE_PANEL_BORDER_WIDTH: f32 = 1.0;
pub(in crate::editor) const DEVICE_PANEL_HEADER_HEIGHT: f32 = 22.0;
pub(in crate::editor) const DEVICE_CHAIN_PADDING: f32 = 3.0;
pub(in crate::editor) const DEVICE_PANEL_HEIGHT: f32 = crate::device_composition::FRAME_HEIGHT
    + DEVICE_PANEL_BORDER_WIDTH
    + DEVICE_CHAIN_PADDING * 2.0;
pub(in crate::editor) const DEVICE_FRAME_WIDTH: f32 =
    crate::device_composition::GENERIC_FRAME_WIDTH;
pub(in crate::editor) const UTILITY_FRAME_WIDTH: f32 =
    crate::device_composition::UTILITY_FRAME_WIDTH;
pub(in crate::editor) const DEVICE_FRAME_HEIGHT: f32 = crate::device_composition::FRAME_HEIGHT;
pub(in crate::editor) const PROPOSED_SLOT_WIDTH: f32 = 200.0;
pub(in crate::editor) const DEVICE_FRAME_BODY_HEIGHT: f32 = crate::device_composition::BODY_HEIGHT;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::editor) struct ParameterKey {
    pub(in crate::editor) device: DeviceId,
    pub(in crate::editor) parameter: hex_lattice_contract::ParameterId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::editor) struct SendControlKey {
    pub(in crate::editor) track: TrackId,
    pub(in crate::editor) return_track: hex_project::ReturnId,
}

pub(in crate::editor) struct SendControl {
    pub(in crate::editor) entity: Entity<NumericControl>,
    pub(in crate::editor) _subscription: Subscription,
}

pub(in crate::editor) struct Eq8AuditionToggle {
    pub(in crate::editor) entity: Entity<Toggle>,
    pub(in crate::editor) _subscription: Subscription,
}

#[derive(Clone, Copy)]
pub(in crate::editor) struct DeviceControlIdentity {
    pub(in crate::editor) class: NativeDeviceClass,
    pub(in crate::editor) type_id: hex_lattice_contract::DeviceTypeId,
}

#[derive(Default)]
pub(in crate::editor) struct DevicePanelState {
    pub(super) bypass: bypass::State,
    pub(in crate::editor) owner: Option<DevicePanelOwner>,
    pub(in crate::editor) main_selected: Option<u64>,
    pub(super) chain_window: chain_window::ChainWindow,
    pub(in crate::editor) out_section: out_section::State,
    pub(super) source_summary: source_summary::SourceSummaryCache,
    pub(super) source_picker: source_picker::State,
    pub(super) source_manager: source_manager::State,
    pub(super) parameter_rows: HashMap<DeviceId, parameter_rows::RowWindow>,
    pub(in crate::editor) package_snapshots:
        HashMap<DeviceId, hex_lattice_contract::package_ui::PackagePresentationSnapshot>,
    pub(super) curve_editor: Option<modulators::curve_editor::Draft>,
    pub(in crate::editor) mapping_source: Option<(DeviceId, modulators::MappingOutput)>,
    pub(in crate::editor) note_snapshot_mapping:
        Option<(DeviceId, hex_project::ModulationSourceId)>,
    pub(super) modulation_target_drag: modulators::TargetDragState,
    pub(super) host_gain_mapping_availability: Option<modulators::HostGainMappingAvailability>,
    pub(super) modulator_slot_focus:
        HashMap<(DeviceId, hex_project::ModulationSourceId), gpui::FocusHandle>,
    pub(super) vst3_parameters: vst3_parameters::State,
    pub(in crate::editor) navigation: navigation::Navigation,
    pub(super) generation: u64,
    pub(super) reconciled_track_chain: Option<(
        u64,
        u64,
        std::sync::Weak<hex_project::Project>,
        DevicePanelOwner,
    )>,
    pub(in crate::editor) selected_device: Option<DeviceId>,
    pub(super) selected_others: HashSet<DeviceId>,
    pub(super) dyadra: Option<(DeviceId, dyadra_panel::Selection)>,
    pub(super) wavetable_page: Option<(DeviceId, wavetable_panel::Page)>,
    pub(super) expanded_wavetable: Option<DeviceId>,
    pub(super) collapsed: HashSet<DeviceId>,
    /// Pure UI-only collapse of a parent device's nested child chain; never alters audio.
    pub(super) collapsed_children: HashSet<DeviceId>,
    pub(super) selection_anchor: Option<DeviceId>,
    /// View-only chain gap chosen for paste; exclusive with device selection.
    pub(super) insertion: Option<InsertionPoint>,
    pub(in crate::editor) drag_selection: Option<DeviceDragSelection>,
    pub(in crate::editor) pending_duplicate: Option<keyboard::PendingDuplicate>,
    pub(super) deleted_selections: std::collections::VecDeque<keyboard::DeletedDeviceSelection>,
    pub(super) controls: HashMap<ParameterKey, ParameterControl>,
    pub(super) playback_values: automation_playback::Values,
    pub(super) package_meters: HashMap<DeviceId, Entity<package_panel::OutputMeter>>,
    pub(super) meter_states: HashMap<DeviceId, device_meter::MeterState>,
    pub(super) meter_views: HashMap<DeviceId, Entity<device_meter::DeviceMeterView>>,
    pub(super) meter_tick_scratch: Vec<(DeviceId, Entity<device_meter::DeviceMeterView>)>,
    pub(super) send_controls: HashMap<SendControlKey, SendControl>,
    pub(super) views: HashMap<
        DeviceId,
        (
            NativeDeviceClass,
            NativeDeviceState,
            Result<NativeDeviceView, String>,
        ),
    >,
    pub(super) midi_processor_catalog:
        Option<Result<Vec<hex_engine::NativeDeviceCatalogEntry>, String>>,
    pub(super) effect_catalog: Option<Result<Vec<hex_engine::NativeDeviceCatalogEntry>, String>>,
    pub(super) instrument_catalog:
        Option<Result<Vec<hex_engine::NativeDeviceCatalogEntry>, String>>,
    pub(in crate::editor) pending_values: HashMap<ParameterKey, ParameterValue>,
    pub(super) drum_name: Option<drum_panel::organize::Name>,
    pub(super) drum_grids: HashMap<DeviceId, drum_panel::grid::Grid>,
    pub(super) drum_sample: Option<drum_panel::sample::Controls>,
    pub(super) drum_voice: Option<drum_panel::voice::CachedVoice>,
    pub(super) drum_picker: Option<(DeviceId, std::num::NonZeroU64)>,
    pub(super) drum_chain: drum_panel::ChainState,
    pub(super) drum_pad: Option<(DeviceId, std::num::NonZeroU64)>,
    pub(super) operator_pages: HashMap<DeviceId, operator_panel::OperatorPanelState>,
    pub(super) operator_navigation_focus:
        HashMap<(DeviceId, operator_panel::NavigationTarget), gpui::FocusHandle>,
    pub(super) operator_section_focus:
        HashMap<(DeviceId, operator_panel::Section), operator_panel::context::SectionFocus>,
    pub(super) operator_previews: HashMap<DeviceId, operator_panel::preview::State>,
    pub(super) operator_preview_inventory: Option<OperatorPreviewInventory>,
    pub(super) operator_harmonics: HashMap<(DeviceId, usize), operator_panel::harmonics::Control>,
    pub(super) operator_envelope_graphs:
        HashMap<operator_panel::envelope::GraphKey, operator_panel::envelope::GraphControl>,
    pub(super) operator_envelope_gestures:
        HashMap<operator_panel::envelope::GraphKey, operator_panel::envelope::GraphGesture>,
    pub(super) eq_panels: HashMap<DeviceId, eq_panel::Panel>,
    pub(super) delay_panels: HashMap<DeviceId, delay_panel::Panel>,
    pub(super) eq_spectrum: eq_panel::SpectrumSelection,
    pub(super) sampler_cursor: sampler_overview::CursorState,
    pub(super) sampler_tabs: HashMap<DeviceId, chain_render::sampler::SamplerTab>,
    pub(super) eq8_panels: HashMap<DeviceId, eq8_panel::Eq8PanelState>,
    pub(super) eq8_graphs: HashMap<DeviceId, eq8_panel::GraphControl>,
    pub(super) eq8_responses: HashMap<DeviceId, eq8_panel::ResponseCache>,
    pub(super) saturator_previews: HashMap<DeviceId, saturator_panel::PreviewCache>,
    pub(super) compressor_previews: HashMap<DeviceId, compressor_panel::PreviewCache>,
    pub(super) compressor_panels: HashMap<DeviceId, compressor_panel::Panels>,
    pub(super) compressor_modes: HashMap<DeviceId, compressor_panel::display::Mode>,
    pub(super) compressor_displays: HashMap<DeviceId, compressor_panel::display::DisplayState>,
    pub(super) gate_displays: HashMap<DeviceId, gate_panel::display::GateDisplayState>,
    pub(super) filter_previews: HashMap<DeviceId, filter_panel::Preview>,
    pub(in crate::editor) compressor_sidechains: compressor_panel::sidechain::Controls,
    pub(in crate::editor) device_output_routes: super::output_routing::Controls,
    pub(super) auto_pan_previews: HashMap<DeviceId, auto_pan_panel::PreviewCache>,
    pub(super) shifter_previews: HashMap<DeviceId, shifter_panel::PreviewCache>,
    pub(super) reverb_previews: HashMap<DeviceId, reverb_panel::PreviewCache>,
    pub(super) overdrive_previews: HashMap<DeviceId, overdrive_panel::PreviewCache>,
    pub(super) overdrive_graphs: HashMap<DeviceId, overdrive_panel::GraphControl>,
    pub(super) rattle_previews: HashMap<DeviceId, rattle_panel::PreviewCache>,
    pub(super) eq8_graph_gestures: HashMap<DeviceId, eq8_panel::GraphGestureState>,
    pub(super) eq8_audition_toggles: HashMap<DeviceId, Eq8AuditionToggle>,
    pub(in crate::editor) spectrum_results: HashMap<
        hex_audio::spectrum_worker::SpectrumTargetId,
        hex_audio::spectrum_worker::PublishedSpectra,
    >,
    /// Retained per-tick read buffer for the latest spectrum pairs.
    pub(in crate::editor) spectrum_scratch: Vec<hex_audio::spectrum_worker::PublishedSpectra>,
    pub(super) add_menu_open: bool,
    pub(super) add_menu_target: Option<device_add::Target>,
    pub(super) add_search: Option<device_picker::Search>,
    pub(super) add_slides: device_add::AddBarSlides,
    pub(in crate::editor) message: Option<String>,
    pub(in crate::editor) active: bool,
    pub(in crate::editor) gesture: hex_session::device_gesture::GestureClient,
    pub(in crate::editor) gesture_barriers: std::collections::VecDeque<Request>,
    pub(in crate::editor) catalog_barrier: super::super::device_gesture::CatalogBarrierState,
    pub(in crate::editor) insert_confirmation:
        Option<super::super::plugin_effect::DeviceConfirmation>,
    pub(in crate::editor) confirmation_restore_focus:
        Option<super::super::plugin_effect::DeviceConfirmationFocusRestore>,
    /// Vst3 devices the current output reports as degraded.
    pub(in crate::editor) degraded_plugins: crate::editor_backend::DegradedDevices,
    /// Degraded vst3 devices with an in-flight per-plugin reload request.
    pub(in crate::editor) reloading_plugins: std::collections::BTreeSet<DeviceId>,
    pub(in crate::editor) plugin_editor_windows: Vec<u64>,
    pub(in crate::editor) pending_plugin_effect:
        Option<super::super::plugin_effect::PendingPluginEffect>,
    pub(in crate::editor) failed_plugin_proposal:
        Option<super::super::plugin_effect::FailedPluginProposal>,
    pub(in crate::editor) proposed_plugin_action_focus: Option<gpui::FocusHandle>,
    pub(in crate::editor) sampler_load: super::super::sampler_load::State,
    pub(in crate::editor) sampler_parameter: super::super::sampler_parameter::State,
    // Streamed documents replace their sampler output stopped; this frame
    // resumes playback once that edit settles (Pulse #3784).
    pub(in crate::editor) sampler_edit_resume: Option<u64>,
    pub(in crate::editor) sample_recorder: super::super::sample_recorder::Recorder,
    pub(in crate::editor) reference_player: super::super::reference_player::ReferencePlayerState,
    pub(in crate::editor) project_spectrum: super::super::project_spectrum::ProjectSpectrumState,
    // One existing read-only view per transient protocol, never a prepared graph/resource set.
    pub(in crate::editor) resident_preview: Option<hex_session::service::DevicePreview>,
    pub(in crate::editor) arrangement_drop_preview:
        Option<super::super::arrangement_device_drop::ArrangementDevicePreview>,
    pub(in crate::editor) active_native_drag: Option<drag::NativeDeviceDrag>,
    pub(in crate::editor) preset_dialog_open: bool,
    pub(in crate::editor) refresh_presets_after_save: bool,
}

impl DevicePanelState {
    pub(in crate::editor) fn invalidate_device_catalogs(&mut self) {
        self.midi_processor_catalog = None;
        self.effect_catalog = None;
        self.instrument_catalog = None;
    }

    /// Share the picker catalog with compact chain labels without decoding
    /// parameter state for every visible mixer strip.
    pub(in crate::editor) fn device_catalog(
        &mut self,
        class: NativeDeviceClass,
    ) -> Result<&[hex_engine::NativeDeviceCatalogEntry], &String> {
        let catalog = match class {
            NativeDeviceClass::MidiProcessor => &mut self.midi_processor_catalog,
            NativeDeviceClass::Instrument => &mut self.instrument_catalog,
            NativeDeviceClass::Effect => &mut self.effect_catalog,
        };
        catalog
            .get_or_insert_with(|| {
                hex_engine::native_device_catalog_for_class(class).map_err(|error| {
                    hex_session::service::text::lowercase_outside_verbatim(&error.to_string())
                })
            })
            .as_deref()
    }

    pub(in crate::editor) fn set_eq_hover_modifiers(
        &self,
        modifiers: gpui::Modifiers,
        cx: &mut Context<EditorView>,
    ) {
        for panel in self.eq_panels.values() {
            panel.set_hover_modifiers(modifiers, cx);
        }
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in crate::editor) fn has_test_spectrum_source(&self) -> bool {
        self.eq_spectrum.test_channel.is_some() || self.eq_spectrum.test_client.is_some()
    }
}

pub(in crate::editor) struct OperatorPreviewInventory {
    pub(in crate::editor) generation: u64,
    pub(in crate::editor) revision: u64,
    pub(in crate::editor) devices: Arc<HashSet<DeviceId>>,
}

#[derive(Clone)]
pub(in crate::editor) struct DeviceDragSelection {
    pub(in crate::editor) generation: u64,
    pub(in crate::editor) revision: u64,
    pub(in crate::editor) owner: DevicePanelOwner,
    pub(in crate::editor) device: DeviceId,
    pub(in crate::editor) selected: hex_project::DeviceSelectionIds,
}

/// A gap in the current owner's chain; `before: None` is the end of `section`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) struct InsertionPoint {
    pub(in crate::editor) section: hex_project::DeviceChainSection,
    pub(in crate::editor) before: Option<DeviceId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::editor) enum DevicePanelOwner {
    Main,
    Track(TrackId),
    Return(hex_project::ReturnId),
    Source(hex_project::SourceId),
}

impl DevicePanelState {
    pub(in crate::editor) fn select_only(&mut self, device: Option<DeviceId>) {
        self.drum_chain.selected = None;
        self.cancel_duplicate_selection_update();
        self.selected_device = device;
        self.selected_others.clear();
        self.selection_anchor = device;
        self.insertion = None;
    }

    #[cfg(test)]
    pub(in crate::editor) fn select_insertion(&mut self, before: Option<DeviceId>) {
        self.select_insertion_in_section(hex_project::DeviceChainSection::Main, before);
    }

    pub(in crate::editor) fn select_insertion_in_section(
        &mut self,
        section: hex_project::DeviceChainSection,
        before: Option<DeviceId>,
    ) {
        self.select_only(None);
        self.insertion = Some(InsertionPoint { section, before });
    }

    #[cfg(test)]
    pub(in crate::editor) fn insertion_is(&self, before: Option<DeviceId>) -> bool {
        self.insertion_is_in_section(hex_project::DeviceChainSection::Main, before)
    }

    pub(in crate::editor) fn insertion_is_in_section(
        &self,
        section: hex_project::DeviceChainSection,
        before: Option<DeviceId>,
    ) -> bool {
        self.insertion == Some(InsertionPoint { section, before })
    }

    /// The insertion point's `(section, before)` while it still names a gap in `order`.
    pub(in crate::editor) fn insertion_target(
        &self,
        order: &[DeviceId],
    ) -> Option<(hex_project::DeviceChainSection, Option<DeviceId>)> {
        self.insertion
            .filter(|point| point.before.is_none_or(|id| order.contains(&id)))
            .map(|point| (point.section, point.before))
    }

    /// The insertion point's `before` while it still names a gap in `order`.
    pub(in crate::editor) fn insertion_before(
        &self,
        order: &[DeviceId],
    ) -> Option<Option<DeviceId>> {
        self.insertion_target(order).map(|(_, before)| before)
    }

    pub(super) fn focus_device(&mut self, device: DeviceId, cx: &App) -> gpui::FocusHandle {
        if self.out_section.chain_window.contains(device) {
            self.out_section.chain_window.focus(device, cx)
        } else {
            self.chain_window.focus(device, cx)
        }
    }

    pub(super) fn reveal_device(&self, device: DeviceId) {
        if self.out_section.chain_window.contains(device) {
            self.out_section.chain_window.reveal(device);
        } else {
            self.chain_window.reveal(device);
        }
    }

    pub(in crate::editor) fn reveal_after_prepare_device(&mut self, device: DeviceId) {
        if self.out_section.chain_window.contains(device) {
            self.out_section.chain_window.reveal_after_prepare(device);
        } else {
            self.chain_window.reveal_after_prepare(device);
        }
    }

    pub(super) fn reveal_and_focus_after_prepare_in_section(
        &mut self,
        section: hex_project::DeviceChainSection,
        device: DeviceId,
    ) {
        let window = match section {
            hex_project::DeviceChainSection::Main => &mut self.chain_window,
            hex_project::DeviceChainSection::Out => &mut self.out_section.chain_window,
        };
        window.reveal_after_prepare(device);
        window.focus_after_prepare(device);
    }

    pub(super) fn device_is_focused(&self, device: DeviceId, window: &Window) -> bool {
        self.chain_window.device_is_focused(device, window)
            || self
                .out_section
                .chain_window
                .device_is_focused(device, window)
    }

    /// Arrow-key target: the neighbor of the primary selection or of the
    /// insertion gap. With neither, the chain is entered from its near end.
    pub(in crate::editor) fn step_target(
        &self,
        order: &[DeviceId],
        forward: bool,
    ) -> Option<DeviceId> {
        let position = |id: DeviceId| order.iter().position(|item| *item == id);
        let index = if let Some(before) = self.insertion_before(order) {
            // The device after the gap, or one past the end.
            let next = before.map_or(Some(order.len()), position)?;
            if forward { next } else { next.checked_sub(1)? }
        } else if let Some(current) = self.selected_device.and_then(position) {
            if forward {
                current + 1
            } else {
                current.checked_sub(1)?
            }
        } else if forward {
            0
        } else {
            order.len().checked_sub(1)?
        };
        order.get(index).copied()
    }

    // Card capture selects the clicked device before the nested preset button
    // receives mouse-down. Restore the group from this same pointer event.
    pub(in crate::editor) fn restore_preset_selection(
        &mut self,
        owner: hex_session::service::preset::Owner,
    ) {
        let Some(group) = self.drag_selection.take() else {
            return;
        };
        if group.device == owner.device
            && group.generation == owner.project_generation
            && group.revision == owner.revision
            && Some(group.owner) == self.owner
            && matches!(group.owner, DevicePanelOwner::Track(_))
            && group.selected.ids().len() > 1
        {
            self.select_only(Some(owner.device));
            self.selected_others.extend(
                group
                    .selected
                    .ids()
                    .iter()
                    .copied()
                    .filter(|id| *id != owner.device),
            );
        }
    }

    pub(in crate::editor) fn chain_selection(
        &self,
    ) -> Option<(TrackId, hex_project::DeviceSelectionIds)> {
        let DevicePanelOwner::Track(track) = self.owner? else {
            return None;
        };
        if self.selected_others.is_empty() {
            return None;
        }
        Some((track, self.selection_ids()?))
    }

    pub(in crate::editor) fn selection_ids(&self) -> Option<hex_project::DeviceSelectionIds> {
        let mut ids = Vec::with_capacity(self.selected_others.len() + 1);
        ids.push(self.selected_device?);
        ids.extend(self.selected_others.iter().copied());
        ids.sort_unstable();
        hex_project::DeviceSelectionIds::new(&ids).ok()
    }

    pub(in crate::editor) fn is_selected(&self, device: DeviceId) -> bool {
        self.selected_device == Some(device) || self.selected_others.contains(&device)
    }

    pub(in crate::editor) fn reconcile_selection(&mut self, alive: &HashSet<DeviceId>) {
        self.insertion = self
            .insertion
            .filter(|point| point.before.is_none_or(|id| alive.contains(&id)));
        self.selected_device = self.selected_device.filter(|id| alive.contains(id));
        self.selected_others.retain(|id| alive.contains(id));
        self.selection_anchor = self.selection_anchor.filter(|id| alive.contains(id));
        if self.selected_device.is_none() {
            self.selected_device = self
                .selected_others
                .iter()
                .copied()
                .min_by_key(|id| id.value());
            if let Some(primary) = self.selected_device {
                self.selected_others.remove(&primary);
            }
        }
        if self.selection_anchor.is_none() {
            self.selection_anchor = self.selected_device;
        }
    }

    pub(in crate::editor) fn select_click(
        &mut self,
        device: DeviceId,
        order: &[DeviceId],
        modifiers: gpui::Modifiers,
    ) {
        self.drum_chain.selected = None;
        if !order.contains(&device) {
            return;
        }
        self.cancel_duplicate_selection_update();
        self.insertion = None;
        if modifiers.shift {
            let anchor = self
                .selection_anchor
                .or(self.selected_device)
                .unwrap_or(device);
            let Some(a) = order.iter().position(|id| *id == anchor) else {
                self.select_only(Some(device));
                return;
            };
            let Some(b) = order.iter().position(|id| *id == device) else {
                return;
            };
            if modifiers.secondary() {
                if let Some(previous) = self.selected_device {
                    self.selected_others.insert(previous);
                }
            } else {
                self.selected_others.clear();
            }
            self.selected_others
                .extend(order[a.min(b)..=a.max(b)].iter().copied());
            self.selected_others.remove(&device);
            self.selected_device = Some(device);
            self.selection_anchor = Some(anchor);
        } else if modifiers.secondary() {
            if self.is_selected(device) {
                self.selected_others.remove(&device);
                if self.selected_device == Some(device) {
                    self.selected_device = order
                        .iter()
                        .copied()
                        .find(|id| self.selected_others.contains(id));
                    if let Some(primary) = self.selected_device {
                        self.selected_others.remove(&primary);
                    }
                }
                self.selection_anchor = self.selected_device;
            } else {
                if let Some(previous) = self.selected_device {
                    self.selected_others.insert(previous);
                }
                self.selected_device = Some(device);
                self.selection_anchor = Some(device);
            }
        } else {
            self.select_only(Some(device));
        }
    }
    pub(in crate::editor) fn add_menu_is_open(&self, state: Option<&ViewState>) -> bool {
        self.add_menu_open
            && self
                .owner
                .is_some_and(|owner| state.is_some_and(|state| owner_exists(state, owner)))
    }

    pub(in crate::editor) fn close_add_menu(&mut self) {
        self.add_menu_open = false;
        self.add_menu_target = None;
        if let Some(search) = &mut self.add_search {
            search.clear_modal_scope();
        }
        self.add_slides.reset();
    }

    pub(in crate::editor) fn clear_source_name(&mut self) {
        self.source_manager.clear_name();
    }

    pub(in crate::editor) fn reconcile_source_name(&mut self, generation: u64, state: &ViewState) {
        self.source_manager.reconcile_name(generation, state);
    }

    pub(in crate::editor) fn reconcile_add_menu(&mut self, generation: u64, state: &ViewState) {
        if self.add_menu_open
            && (self.owner.is_some_and(|owner| !owner_exists(state, owner))
                || self
                    .add_menu_target
                    .is_some_and(|target| !target.is_valid(generation, state)))
        {
            self.close_add_menu();
        }
    }

    /// A sidebar pointer action leaves descendant editors on its owning card.
    pub(in crate::editor) fn focus_action_card(
        &mut self,
        device: DeviceId,
        window: &mut Window,
        cx: &App,
    ) {
        self.focus_device(device, cx).focus(window);
    }

    /// Resolve the device owning current keyboard focus, checking sibling
    /// overlay response graphs (EQ / EQ8) as well as inline device cards and
    /// their descendant parameter controls.
    pub(in crate::editor) fn focused_device(&self, window: &Window, cx: &App) -> Option<DeviceId> {
        for (&device, panel) in &self.eq_panels {
            let handle = panel.entity_focus_handle(cx);
            if handle.is_focused(window) || handle.contains_focused(window, cx) {
                return Some(device);
            }
        }
        for (&device, graph) in &self.eq8_graphs {
            let handle = graph.entity_focus_handle(cx);
            if handle.is_focused(window) || handle.contains_focused(window, cx) {
                return Some(device);
            }
        }
        self.chain_window
            .focused_device(window, cx)
            .or_else(|| self.out_section.chain_window.focused_device(window, cx))
    }

    /// A menu selecting another card restores that card only when a card owned
    /// focus. Nested numeric/text/graph and browser focus remain untouched.
    pub(in crate::editor) fn comparison_return_focus(
        &mut self,
        device: DeviceId,
        window: &Window,
        cx: &App,
    ) -> Option<gpui::FocusHandle> {
        let previous = self.selected_device?;
        self.device_is_focused(previous, window)
            .then(|| self.focus_device(device, cx))
    }
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in crate::editor) fn has_control_for(&self, device: DeviceId) -> bool {
        self.controls.keys().any(|key| key.device == device)
    }

    pub(in crate::editor) fn has_pending_draft(&self, cx: &App) -> bool {
        self.controls.values().any(|control| match control {
            ParameterControl::Float { entity, .. } => entity.read_with(cx, |control, _| {
                control.is_interacting() || control.is_editing()
            }),
            ParameterControl::Bool { .. } | ParameterControl::Choice { .. } => false,
        }) || self.send_controls.values().any(|control| {
            control.entity.read_with(cx, |control, _| {
                control.is_interacting() || control.is_editing()
            })
        }) || self.vst3_parameters.has_pending_draft(cx)
    }

    /// True only while a device-panel numeric control is in keyboard text entry
    /// (not during pointer drags or stepped adjustments).
    pub(in crate::editor) fn has_pending_text_edit(&self, cx: &App) -> bool {
        self.controls.values().any(|control| match control {
            ParameterControl::Float { entity, .. } => {
                entity.read_with(cx, |control, _| control.is_editing())
            }
            ParameterControl::Bool { .. } | ParameterControl::Choice { .. } => false,
        }) || self.send_controls.values().any(|control| {
            control
                .entity
                .read_with(cx, |control, _| control.is_editing())
        }) || self.vst3_parameters.has_pending_text_edit(cx)
            || self.sampler_parameter.is_text_editing()
    }
}

pub(in crate::editor) fn cache_device_metadata(
    panel: &mut DevicePanelState,
    device: &hex_project::Device,
    class: NativeDeviceClass,
) {
    let current = panel
        .views
        .get(&device.id())
        .is_some_and(|(cached_class, state, _)| *cached_class == class && state == device.state());
    if !current {
        let metadata =
            hex_engine::native_device_view_for_class(class, device.state()).map_err(|error| {
                hex_session::service::text::lowercase_outside_verbatim(&error.to_string())
            });
        panel
            .views
            .insert(device.id(), (class, device.state().clone(), metadata));
    }
}

pub(in crate::editor) fn control_style(theme: impl theme::ThemeSource) -> ControlStyle {
    theme::control_style(theme)
}

// Reuse the canonical device-side balance display/parser for track mixer fields.
pub(in crate::editor) fn balance_spec(spec: NumericSpec) -> NumericSpec {
    numeric_display::NumericDisplayCodec::Balance.apply(spec)
}

pub(in crate::editor) fn device_layout_style(theme: impl theme::ThemeSource) -> ControlStyle {
    theme::device_style(theme, theme::DeviceStyleRole::Layout)
}

/// A source-owned Sampler edit retains its visible owner until its terminal.
pub(in crate::editor) fn source_sampler_edit_active(view: &EditorView) -> bool {
    matches!(view.device_panel.owner, Some(DevicePanelOwner::Source(_)))
        && (view.sampler_parameter_pending()
            || view.device_panel.sampler_parameter.numeric_draft_active())
}

#[cfg(all(test, feature = "ui-test-support"))]
mod graph_capture_tests {
    use super::super::tests::{actor_editor_window, pump_until, receive_service_event};
    use super::*;
    use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext, point, px, size};
    use hex_devices::eq::{EQ_TYPE_ID, EqState};
    use hex_project::{Command, Created};
    use hex_session::service::{Request, Service};

    fn read_eq(view: &EditorView, device: DeviceId) -> EqState {
        EqState::decode(
            view.state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .unwrap()
                .state(),
        )
        .unwrap()
    }

    fn settled(view: &EditorView) -> bool {
        view.worker_requests_pending == 0
            && view.pending_requests.is_empty()
            && view.device_panel.gesture_barriers.is_empty()
            && view.device_panel.gesture.snapshot().is_none()
    }

    #[gpui::test]
    fn eq_graph_create_drag_and_mid_drag_undo_barrier_preserve_and_release_capture(
        cx: &mut TestAppContext,
    ) {
        #[cfg(target_os = "macos")]
        cx.use_native_text_system().unwrap();
        cx.update(|cx| {
            theme::load_fonts(cx).unwrap();
            hex_widgets::bind_numeric_control_keys(cx);
        });
        let service = Service::new(48_000, 16, 8_000_000).unwrap();
        let _ = receive_service_event(&service);
        service
            .submit(Request::Edit(Command::from(
                hex_project::TrackCommand::AddTrack { name: "eq".into() },
            )))
            .unwrap();
        let Created::Track(track) = receive_service_event(&service).created.unwrap() else {
            panic!("expected created track");
        };
        service
            .submit(Request::AddNativeDevice {
                track,
                class: NativeDeviceClass::Effect,
                type_id: Box::new(EQ_TYPE_ID),
                before: None,
            })
            .unwrap();
        let state = receive_service_event(&service).state;
        let device = state.project.track(track).unwrap().devices()[0].id();

        let (handle, editor) = actor_editor_window(cx, service, state, track);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|window, _| window.activate_window());
        visual.simulate_resize(size(px(1500.0), px(650.0)));
        visual.run_until_parked();

        let graph = editor.read_with(cx, |view, _| eq_panel::graph_for_test(view, device));
        let plot = graph.read_with(cx, |g, _| g.plot_bounds().expect("painted eq plot"));
        let point_at = |x: f32, y: f32| {
            point(
                plot.left() + plot.size.width * x,
                plot.bottom() - plot.size.height * y,
            )
        };
        let modifiers = Modifiers::default();

        // 1. Double-click to create a node on the newly added EQ, drag while held, then release.
        let create_start = point_at(0.45, 0.50);
        let create_end = point_at(0.50, 0.60);
        visual.simulate_click(create_start, modifiers);
        visual.simulate_event(gpui::MouseDownEvent {
            position: create_start,
            modifiers,
            button: MouseButton::Left,
            click_count: 2,
            first_mouse: false,
        });
        visual.simulate_mouse_move(create_end, Some(MouseButton::Left), modifiers);
        visual.simulate_event(gpui::MouseUpEvent {
            position: create_end,
            modifiers,
            button: MouseButton::Left,
            click_count: 2,
        });
        pump_until(&editor, cx, |view| {
            settled(view) && read_eq(view, device).nodes.len() == 1
        });
        let created = editor.read_with(cx, |view, _| {
            assert!(view.error.is_none(), "{:?}", view.error);
            assert!(
                view.device_panel.message.is_none(),
                "{:?}",
                view.device_panel.message
            );
            read_eq(view, device).nodes[0]
        });

        // 2. Click and drag that newly created node across multiple moves and commit on release.
        let node_pos = graph
            .read_with(cx, |g, _| g.node_position(created.id.value()))
            .expect("created node position");
        let drag_start = point_at(node_pos[0], node_pos[1]);
        let drag_mid = point_at(0.65, 0.70);
        let drag_end = point_at(0.72, 0.78);
        visual.simulate_mouse_down(drag_start, MouseButton::Left, modifiers);
        visual.simulate_mouse_move(drag_mid, Some(MouseButton::Left), modifiers);
        visual.simulate_mouse_move(drag_end, Some(MouseButton::Left), modifiers);
        visual.simulate_mouse_up(drag_end, MouseButton::Left, modifiers);
        pump_until(&editor, cx, settled);
        let moved = editor.read_with(cx, |view, _| {
            assert!(view.error.is_none(), "{:?}", view.error);
            assert!(
                view.device_panel.message.is_none(),
                "{:?}",
                view.device_panel.message
            );
            read_eq(view, device).nodes[0]
        });
        assert!(
            moved.frequency_hz > created.frequency_hz * 1.5
                && moved.gain_db > created.gain_db + 3.0,
            "dragging a newly created eq node must move its frequency and gain: {created:?} -> {moved:?}"
        );

        // 3. External barrier (Undo) mid-drag still releases pointer capture cleanly.
        let moved_pos = graph
            .read_with(cx, |g, _| g.node_position(moved.id.value()))
            .expect("moved node position");
        visual.simulate_mouse_down(
            point_at(moved_pos[0], moved_pos[1]),
            MouseButton::Left,
            modifiers,
        );
        visual.simulate_mouse_move(point_at(0.30, 0.30), Some(MouseButton::Left), modifiers);
        visual.run_until_parked();
        assert!(graph.read_with(cx, |g, _| g.is_dragging()));
        editor.update(cx, |view, cx| {
            view.history_action(Request::Undo, cx);
        });
        assert!(
            !graph.read_with(cx, |g, _| g.is_dragging()),
            "external Undo barrier must release eq graph pointer capture"
        );
        visual.simulate_mouse_move(point_at(0.20, 0.20), Some(MouseButton::Left), modifiers);
        visual.simulate_mouse_up(point_at(0.20, 0.20), MouseButton::Left, modifiers);
        pump_until(&editor, cx, settled);
        editor.read_with(cx, |view, _| {
            assert!(view.error.is_none(), "{:?}", view.error);
            assert_ne!(
                view.device_panel.message.as_deref(),
                Some("device gesture is already finishing")
            );
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_refresh_reloads_every_picker_class() {
        let mut state = DevicePanelState {
            midi_processor_catalog: Some(Ok(Vec::new())),
            instrument_catalog: Some(Ok(Vec::new())),
            effect_catalog: Some(Ok(Vec::new())),
            ..Default::default()
        };
        state.invalidate_device_catalogs();
        for class in [
            NativeDeviceClass::Instrument,
            NativeDeviceClass::Effect,
            NativeDeviceClass::MidiProcessor,
        ] {
            assert!(!state.device_catalog(class).unwrap().is_empty());
        }
    }

    #[test]
    fn device_panel_state_defaults_empty_and_clears_selection() {
        let mut state = DevicePanelState::default();
        assert!(state.owner.is_none());
        assert!(state.selected_device.is_none());
        state.select_insertion(None);
        assert!(state.insertion_is(None));
        state.select_only(None);
        assert!(!state.insertion_is(None));
    }
}
