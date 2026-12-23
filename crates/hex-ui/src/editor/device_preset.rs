//! Dialogs and browser drops share the same device ownership and worker I/O.
//! A drag saves one complete device unit, including its nested chain.
use super::{
    EditorView,
    context_menu::EditorContextAction,
    device_action_owner::{Target, device_class_in_panel},
    drag,
};
use crate::context_menu::{MenuItem, PopupMenu};
use crate::theme;
use gpui::{
    Context, Div, MouseButton, PathPromptOptions, Pixels, Point, Window, div, prelude::*, px,
};
use hex_engine::NativeDeviceClass;
use hex_project::{DeviceId, DeviceSelectionIds, DeviceVariant};
use hex_session::service::{Request, preset::Owner};
use std::path::{Path, PathBuf};

pub(super) enum PresetSave {
    Unit(Owner),
    Chain {
        owner: Owner,
        track: hex_project::TrackId,
        selected: DeviceSelectionIds,
    },
}

#[derive(Clone)]
pub(super) enum Action {
    Load,
    Package(usize),
    Save,
    SaveDefault,
    SaveChain,
    Group(DeviceSelectionIds),
    CaptureSound(DeviceVariant, bool),
    RecallSound(DeviceVariant, bool),
    CaptureReference,
}
#[derive(Clone)]
pub(super) struct Intent {
    target: Target,
    action: Action,
}

// Opening a context menu must not retarget keyboard edits. A card outside
// the selection owns its own actions, never the selected chain's actions.
fn menu_devices(view: &EditorView, device: DeviceId) -> Option<DeviceSelectionIds> {
    if view.device_panel.is_selected(device) {
        view.device_panel.selection_ids()
    } else {
        DeviceSelectionIds::new(&[device]).ok()
    }
}

pub(super) fn current(view: &EditorView, intent: &Intent) -> bool {
    intent.target.current(view)
        && match &intent.action {
            Action::Group(ids) => {
                menu_devices(view, intent.target.owner.device).as_ref() == Some(ids)
            }
            _ => true,
        }
}

pub(super) fn actions(
    view: &EditorView,
    device: DeviceId,
    class: NativeDeviceClass,
    selected: bool,
    cx: &mut Context<EditorView>,
) -> Div {
    let Some(target) = Target::capture(view, device, class) else {
        return div();
    };
    let content = super::device_panel::action_button(
        &*cx,
        format!("device-preset-menu-{}", device.value()),
        "▲",
        "device presets and defaults",
        theme::DeviceActionRole::Normal,
        selected,
    )
    .on_mouse_down(
        MouseButton::Left,
        cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
            cx.stop_propagation();
            if target.current(view) {
                view.device_panel.restore_preset_selection(target.owner);
                if !view.device_panel.is_selected(device) {
                    view.device_panel.select_only(Some(device));
                }
                view.device_panel.focus_action_card(device, window, cx);
            }
            view.open_device_preset_menu(target, event.position, window, cx);
            cx.notify();
        }),
    );
    div().flex().flex_col().items_center().child(content)
}

/// Right-click or Shift-F10 on a focused card opens its menu. Descendant numeric,
/// text and graph input retains its keys. Measurements belong to this rendered
/// frame, not a second persistent device/focus registry.
pub(super) fn card(
    view: &EditorView,
    cx: &Context<EditorView>,
    device: DeviceId,
    class: NativeDeviceClass,
    focus: gpui::FocusHandle,
    card: gpui::Stateful<Div>,
) -> gpui::Stateful<Div> {
    let Some(target) = Target::capture(view, device, class) else {
        return card;
    };
    let bounds = std::rc::Rc::new(std::cell::Cell::new(gpui::Bounds::<Pixels>::default()));
    let measured = bounds.clone();
    let content = gpui::canvas(move |bounds, _, _| measured.set(bounds), |_, _, _, _| ())
        .absolute()
        .size_full();
    card.relative()
        .child(content)
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                cx.stop_propagation();
                view.open_device_preset_menu(target, event.position, window, cx);
                cx.notify();
            }),
        )
        .on_key_down(
            cx.listener(move |view, event: &gpui::KeyDownEvent, window, cx| {
                let modifiers = event.keystroke.modifiers;
                if event.keystroke.key == "f10"
                    && modifiers.shift
                    && !modifiers.control
                    && !modifiers.alt
                    && !modifiers.platform
                    && focus.is_focused(window)
                {
                    cx.stop_propagation();
                    if !event.is_held && view.device_panel.selected_device == Some(device) {
                        let bounds = bounds.get();
                        view.open_device_preset_menu(
                            target,
                            gpui::point(
                                bounds.left() + px(hex_widgets::DEVICE_FRAME_HEADER_WIDTH),
                                bounds.top() + px(18.0),
                            ),
                            window,
                            cx,
                        );
                        cx.notify();
                    }
                }
            }),
        )
}

impl EditorView {
    fn preset_owner(&self, device: DeviceId, class: NativeDeviceClass) -> Option<Owner> {
        Target::capture(self, device, class).map(|target| target.owner)
    }

    fn device_preset_ready(
        &mut self,
        device: DeviceId,
        class: NativeDeviceClass,
        cx: &mut Context<Self>,
    ) -> Option<Owner> {
        if self.device_panel.preset_dialog_open
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
        {
            self.error = Some("finish the current dialog before opening a device preset".into());
            return None;
        }
        if !super::device_panel::finalize_controls(self, cx) {
            return None;
        }
        if self.worker_requests_pending != 0
            || !self.pending_requests.is_empty()
            || self.device_gesture_pending()
        {
            self.error = Some("device edit is still applying · try again when finished".into());
            return None;
        }
        let owner = self.preset_owner(device, class);
        if owner.is_none() {
            self.error = Some("device preset target no longer exists".into());
        }
        owner
    }

    fn open_device_preset_menu(
        &mut self,
        target: Target,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !target.current(self)
            || self
                .device_preset_ready(target.owner.device, target.owner.class, cx)
                .is_none()
        {
            return;
        }
        let previous_focus = self
            .device_panel
            .comparison_return_focus(target.owner.device, window, cx)
            .or_else(|| window.focused(cx));
        let multi = self.device_panel.is_selected(target.owner.device)
            && self.device_panel.chain_selection().is_some();
        let group = menu_devices(self, target.owner.device).filter(|ids| {
            self.state
                .as_ref()
                .is_some_and(|state| state.project.can_group_devices(ids))
        });
        let mut sounds = Vec::new();
        if let super::device_panel::DevicePanelOwner::Track(track) = target.panel
            && let Some(state) = self.state.as_ref()
        {
            for (slot, capture, replace, all, one) in [
                (
                    DeviceVariant::A,
                    "capture sound a",
                    "overwrite sound a",
                    "recall sound a",
                    "device from sound a",
                ),
                (
                    DeviceVariant::B,
                    "capture sound b",
                    "overwrite sound b",
                    "recall sound b",
                    "device from sound b",
                ),
            ] {
                let exists = state.project.track_sound(track, slot).is_some();
                sounds.push((
                    Action::CaptureSound(slot, exists),
                    if exists { replace } else { capture },
                ));
                if exists {
                    sounds.push((Action::RecallSound(slot, false), all));
                    sounds.push((Action::RecallSound(slot, true), one));
                }
            }
        }
        if target.owner.type_id == hex_devices::wavetable::WAVETABLE_TYPE_ID {
            sounds.extend(
                hex_devices::wavetable::preset_names()
                    .enumerate()
                    .map(|(index, name)| (Action::Package(index), name)),
            );
        } else if let Some(device) = hex_devices::installed_presentation(target.owner.type_id) {
            sounds.extend(
                device
                    .presets
                    .iter()
                    .enumerate()
                    .map(|(index, (name, _))| (Action::Package(index), name.as_str())),
            );
        }
        let focus = cx.focus_handle();
        focus.focus(window);
        self.interaction.context_menu = Some(PopupMenu {
            scroll: gpui::ScrollHandle::new(),
            position,
            icon_grid: None,
            selected: 0,
            focus,
            previous_focus,
            items: [
                (Action::Load, "load preset"),
                (Action::Save, "save preset"),
                (Action::SaveDefault, "save as default"),
                (Action::CaptureReference, "capture loudness reference"),
            ]
            .into_iter()
            .chain(multi.then_some((Action::SaveChain, "save selected chain")))
            .chain(group.map(|ids| (Action::Group(ids), "group in container")))
            .chain(sounds)
            .map(|(action, label)| MenuItem {
                label,
                swatch: None,
                checked: false,
                action: EditorContextAction::DevicePreset(Intent { target, action }),
            })
            .collect(),
        });
        cx.notify();
    }

    pub(super) fn perform_device_preset_action(
        &mut self,
        intent: Intent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !current(self, &intent) {
            self.error =
                Some("device preset target changed · retry from the current device".into());
            cx.notify();
            return;
        }
        let owner = intent.target.owner;
        match intent.action {
            Action::Group(selected) => {
                if self.any_recording_blocks_edits() {
                    self.error = Some("finish recording before grouping devices".into());
                } else if self
                    .device_preset_ready(owner.device, owner.class, cx)
                    .is_some()
                {
                    match hex_devices::container::group_state() {
                        Ok(state) => {
                            let command =
                                hex_project::DeviceCommand::GroupDevices { selected, state };
                            if self.enqueue_device_barrier(Request::Edit(command.into())) {
                                self.error = None;
                            }
                        }
                        Err(_) => self.error = Some("could not initialize container".into()),
                    }
                }
            }
            Action::Load => self.load_device_preset_dialog(owner, cx),
            Action::Package(index) => {
                if let Some(owner) = self.device_preset_ready(owner.device, owner.class, cx)
                    && self.enqueue_device_barrier(Request::LoadPackagePreset { owner, index })
                {
                    self.error = None;
                    self.status = "loading device preset".into();
                }
            }
            Action::Save => {
                let directory = self.browser.directory.clone();
                self.save_device_preset_in(owner, &directory, window, cx);
            }
            Action::CaptureSound(..) | Action::RecallSound(..) => {
                let super::device_panel::DevicePanelOwner::Track(track) = intent.target.panel
                else {
                    return;
                };
                if self.any_recording_blocks_edits() {
                    self.error = Some("finish recording before changing track sounds".into());
                    cx.notify();
                    return;
                }
                if self
                    .device_preset_ready(owner.device, owner.class, cx)
                    .is_none()
                {
                    return;
                }
                let command = match intent.action {
                    Action::CaptureSound(slot, overwrite) => {
                        hex_project::DeviceCommand::CaptureTrackSound {
                            track,
                            slot,
                            overwrite,
                        }
                    }
                    Action::RecallSound(slot, one) => {
                        hex_project::DeviceCommand::RecallTrackSound {
                            track,
                            slot,
                            only: one.then_some(owner.device),
                        }
                    }
                    _ => return,
                };
                if self.enqueue_device_barrier(Request::Edit(command.into())) {
                    self.error = None;
                }
            }
            Action::SaveChain => {
                let Some((track, selected)) = self.device_panel.chain_selection() else {
                    self.error = Some("select multiple devices in one track".into());
                    return;
                };
                if !selected.ids().contains(&owner.device) {
                    self.error = Some("device selection changed".into());
                    return;
                }
                let directory = self.browser.directory.clone();
                self.begin_preset_name(
                    PresetSave::Chain {
                        owner,
                        track,
                        selected,
                    },
                    &directory,
                    "chain",
                    window,
                    cx,
                );
            }
            Action::CaptureReference => {
                if let Err(e) = self.capture_reference(owner.device) {
                    self.error = Some(e.into());
                }
            }
            Action::SaveDefault => {
                if let Some(owner) = self.device_preset_ready(owner.device, owner.class, cx) {
                    if let Some(root) = self.browser.data_directory().map(Path::to_path_buf) {
                        if self
                            .enqueue_device_barrier(Request::SaveDeviceUnitDefault { owner, root })
                        {
                            self.error = None;
                            self.status = "saving device default".into();
                        }
                    } else {
                        self.error = Some("device default data folder is unavailable".into());
                    }
                }
            }
        }
        cx.notify();
    }

    pub(super) fn dragged_preset_target(&self, drag: &drag::NativeDeviceDrag) -> Option<Owner> {
        let drag::NativeDeviceDragSource::Existing {
            device,
            class,
            type_id,
        } = drag.source
        else {
            return None;
        };
        let active = self.device_panel.active_native_drag.as_ref()?;
        let (panel, selected) = self.device_drag_selection(drag)?;
        if !std::rc::Rc::ptr_eq(&active.destination, &drag.destination)
            || selected.ids() != [device]
            || self.device_panel.preset_dialog_open
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
        {
            return None;
        }
        let target = Target::capture(self, device, class)?;
        (target.panel == panel
            && target.owner.project_generation == drag.project_generation
            && target.owner.revision == drag.revision
            && target.owner.type_id == type_id)
            .then_some(target.owner)
    }

    pub(super) fn load_browser_device_preset(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("hexchain"))
        {
            let Some(track) = self.selected_track.filter(|_| {
                self.session_grid.focused_return.is_none()
                    && !matches!(
                        self.device_panel.owner,
                        Some(super::device_panel::DevicePanelOwner::Source(_))
                    )
            }) else {
                self.error = Some("select a destination track for the chain".into());
                return;
            };
            if !super::device_panel::finalize_controls(self, cx) {
                return;
            }
            if self.edit_pending()
                || self.any_recording_blocks_edits()
                || self.persistence.opening_project
                || self.persistence.close_prompt_open
            {
                self.error = Some("finish the current edit before inserting a chain".into());
                return;
            }
            let Some(state) = self
                .state
                .as_ref()
                .filter(|s| s.project.track(track).is_some())
            else {
                return;
            };
            if self.enqueue_device_barrier(Request::AppendChainPreset {
                project_generation: self.project_generation,
                revision: state.revision,
                track,
                path,
            }) {
                self.error = None;
                self.status = "loading device chain".into();
            }
            return;
        }
        let selected = self.device_panel.selected_device.and_then(|device| {
            let class = device_class_in_panel(
                self.device_panel.owner?,
                &self.state.as_ref()?.project,
                device,
            )?;
            Some((device, class))
        });
        let Some((device, class)) = selected else {
            self.error = Some("select a matching device in the chain to load this preset".into());
            return;
        };
        if let Some(owner) = self.device_preset_ready(device, class, cx) {
            self.choose_device_preset(owner, path, false, cx);
        }
    }

    pub(super) fn save_device_preset_in(
        &mut self,
        owner: Owner,
        directory: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(owner) = self.device_preset_ready(owner.device, owner.class, cx) else {
            return;
        };
        let name = self
            .device_panel
            .device_catalog(owner.class)
            .ok()
            .and_then(|catalog| catalog.iter().find(|entry| entry.type_id == owner.type_id))
            .map(|entry| entry.name.as_str())
            .unwrap_or("untitled");
        let name = name.replace(['/', ':'], "-");
        self.begin_preset_name(PresetSave::Unit(owner), directory, &name, window, cx);
    }

    fn load_device_preset_dialog(&mut self, owner: Owner, cx: &mut Context<Self>) {
        let Some(owner) = self.device_preset_ready(owner.device, owner.class, cx) else {
            return;
        };
        self.device_panel.preset_dialog_open = true;
        // GPUI's current PathPromptOptions has no extension-filter field.
        // The descriptive prompt names the format; worker validation is strict.
        let response = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("load device preset (.hexpreset or .hex-device-preset.json)".into()),
        });
        cx.spawn(async move |this, cx| {
            let picked = response.await;
            let _ = this.update(cx, |view, cx| {
                view.device_panel.preset_dialog_open = false;
                match picked {
                    Ok(Ok(Some(mut paths))) if paths.len() == 1 => {
                        if let Some(path) = paths.pop() {
                            view.choose_device_preset(owner, path, false, cx);
                        }
                    }
                    Ok(Err(_)) => {
                        view.error = Some("device preset dialog failed · try again".into())
                    }
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn choose_device_preset(
        &mut self,
        owner: Owner,
        path: PathBuf,
        save: bool,
        cx: &mut Context<Self>,
    ) {
        let current = self.preset_owner(owner.device, owner.class);
        if !current.is_some_and(|current| {
            current.project_generation == owner.project_generation
                && current.revision == owner.revision
                && current.type_id == owner.type_id
        }) {
            self.error = Some("device preset canceled · project changed; try again".into());
            return;
        }
        if !super::device_panel::finalize_controls(self, cx) {
            return;
        }
        let path = if path.as_os_str().len() > 4096 {
            Err("device preset path exceeds the 4096-byte limit")
        } else {
            Ok(path)
        };
        match path {
            Ok(path) => {
                let request = if save {
                    Request::SaveDeviceUnitPreset { owner, path }
                } else {
                    Request::LoadDevicePreset { owner, path }
                };
                if self.enqueue_device_barrier(request) {
                    self.device_panel.refresh_presets_after_save |= save;
                    self.error = None;
                    self.status = if save {
                        "saving device preset"
                    } else {
                        "loading device preset"
                    }
                    .into();
                }
            }
            Err(reason) => self.error = Some(reason.into()),
        }
    }
}
