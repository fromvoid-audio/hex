//! One first-load UI intent; the Session worker owns source/assignment state.
use super::*;
use gpui::{App, Pixels, Point};
use hex_project::InstrumentLoadPlacement;
use hex_session::service::{SamplerLoadSlot, SamplerLoadTarget};
use std::{
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
};

#[derive(Clone)]
pub(super) struct Target {
    pub(super) generation: u64,
    pub(super) revision: u64,
    pub(super) owner: hex_project::InstrumentAssetOwner,
    pub(super) path: PathBuf,
    pub(super) slot: SamplerLoadSlot,
}
struct Pending {
    id: u64,
    generation: u64,
    track: Option<TrackId>,
    cancel: Arc<AtomicBool>,
}
#[derive(Default)]
pub(super) struct State {
    serial: u64,
    pending: Option<Pending>,
    /// Measured during drag input, before render advances the layout epoch.
    pub(super) header_insertion_line_y: Option<f32>,
}

impl State {
    pub(in crate::editor) fn clear_on_disconnect(&mut self) -> bool {
        if let Some(pending) = self.pending.take() {
            pending.cancel.store(true, Ordering::Release);
            true
        } else {
            false
        }
    }
}
impl EditorView {
    #[cfg(feature = "ui-test-support")]
    pub(super) fn first_sampler_current(&self) -> bool {
        self.state.as_ref().is_some_and(|state| {
            state.project.tracks().iter().any(|track| {
                track.receives_source_audio()
                    && track.instrument().is_some_and(|device| {
                        hex_devices::device_previews::is_sampler(device.state().type_id())
                            && self.sampler_audio_current(device)
                    })
            })
        })
    }

    pub(super) fn sampler_audio_current(&self, device: &hex_project::Device) -> bool {
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let Some(audio) = self.audio.as_ref() else {
            return false;
        };
        let Some(audible) = self.audio_pub.audible_playback.as_ref() else {
            return false;
        };
        self.audio_pub.document_audio_mode == hex_session::DocumentAudioMode::Resident
            && self.sampler_source_target_current(device)
            && self.applied_project_revision() == Some(state.revision)
            && audible.project_generation == self.project_generation
            && audible.state.revision == state.revision
            && audible.device_preview_identity.is_none()
            && audible.tuning_preview_identity.is_none()
            && audible.clip_preview_identity.is_none()
            && audio.control.status().is_some_and(|status| {
                status.applied_revision.load(Ordering::Acquire) == audible.audio_revision
            })
    }
    pub(super) fn first_sampler_target(&self, path: PathBuf) -> Result<Target, &'static str> {
        if let Some(device_panel::DevicePanelOwner::Source(source)) = self.device_panel.owner {
            return self.sampler_target_on_source(source, path);
        }
        let track = self
            .selected_track
            .ok_or("select a midi track before loading a sampler")?;
        self.sampler_target_on_track(track, path)
    }
    fn sampler_target_on_track(
        &self,
        track: TrackId,
        path: PathBuf,
    ) -> Result<Target, &'static str> {
        if self.edit_pending() {
            return Err("wait for the pending edit before loading a sampler");
        }
        if self.audio_pub.document_audio_mode != hex_session::DocumentAudioMode::Resident {
            return Err("sampler loading requires a resident project");
        }
        let state = self.state.as_ref().ok_or("project is still loading")?;
        let track = state
            .project
            .track(track)
            .ok_or("select a midi track before loading a sampler")?;
        let slot = if let Some(device) = state.project.own_instrument(track.id()) {
            if SamplerLoadSlot::device_sample_slot(device.state()).is_none() {
                hex_engine::validate_sampler_replacement_on_control(device.state())
                    .map_err(|error| error.0)?;
            }
            SamplerLoadSlot::Existing {
                device: device.id(),
                expected_state: device.state().clone(),
            }
        } else {
            SamplerLoadSlot::New(hex_project::InstrumentLoadPlacement::First)
        };
        Ok(Target {
            generation: self.project_generation,
            revision: state.revision,
            owner: hex_project::InstrumentAssetOwner::Track(track.id()),
            path,
            slot,
        })
    }
    fn sampler_target_on_source(
        &self,
        source: hex_project::SourceId,
        path: PathBuf,
    ) -> Result<Target, &'static str> {
        if self.edit_pending() || self.device_panel.sampler_parameter.numeric_draft_active() {
            return Err("wait for the pending edit before loading a sampler");
        }
        if self.audio_pub.document_audio_mode != hex_session::DocumentAudioMode::Resident {
            return Err("sampler loading requires a resident project");
        }
        if !device_panel::source_owner_current(self, source) {
            return Err("sampler source view changed");
        }
        let state = self.state.as_ref().ok_or("project is still loading")?;
        let device = state
            .project
            .native_source(source)
            .ok_or("sampler source is unavailable")?
            .instrument();
        hex_engine::validate_sampler_replacement_on_control(device.state())
            .map_err(|error| error.0)?;
        if device.bypassed() {
            return Err("sampler source is unavailable");
        }
        Ok(Target {
            generation: self.project_generation,
            revision: state.revision,
            owner: hex_project::InstrumentAssetOwner::Source(source),
            path,
            slot: SamplerLoadSlot::Existing {
                device: device.id(),
                expected_state: device.state().clone(),
            },
        })
    }
    pub(super) fn first_sampler_target_current(&self, target: &Target) -> bool {
        if target.generation != self.project_generation {
            return false;
        }
        let Some(state) = self
            .state
            .as_ref()
            .filter(|state| state.revision == target.revision)
        else {
            return false;
        };
        match target.owner {
            hex_project::InstrumentAssetOwner::Track(track) => state
                .project
                .track(track)
                .is_some_and(|track| match &target.slot {
                    SamplerLoadSlot::New(placement) => {
                        state
                            .project
                            .own_instrument(track.id())
                            .map(hex_project::Device::id)
                            == placement.replacement()
                    }
                    SamplerLoadSlot::DrumPad {
                        device,
                        expected_state,
                        ..
                    } => state
                        .project
                        .own_instrument(track.id())
                        .is_some_and(|current| {
                            current.id() == *device
                                && current.state() == expected_state.as_ref()
                                && !current.bypassed()
                        }),
                    SamplerLoadSlot::Existing {
                        device,
                        expected_state,
                    } => state
                        .project
                        .own_instrument(track.id())
                        .is_some_and(|current| {
                            current.id() == *device
                                && current.state() == expected_state
                                && !current.bypassed()
                        }),
                }),
            hex_project::InstrumentAssetOwner::Source(source) => {
                device_panel::source_owner_current(self, source)
                    && matches!(&target.slot, SamplerLoadSlot::Existing { device, expected_state }
                    if state.project.native_source(source).is_some_and(|source| {
                        let current = source.instrument();
                        current.id() == *device && current.state() == expected_state && !current.bypassed()
                    }))
            }
        }
    }
    pub(super) fn open_first_sampler_menu(
        &mut self,
        path: PathBuf,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use super::context_menu::EditorContextAction;
        let sampler = if let Some(pending) = self.device_panel.sampler_load.pending.as_ref() {
            Some((
                "cancel sampler load",
                EditorContextAction::CancelSamplerLoad {
                    request_id: pending.id,
                },
            ))
        } else if let Some(id) = self.sampler_replacement_pending_id() {
            Some((
                "cancel sample replacement",
                EditorContextAction::CancelSamplerLoad { request_id: id },
            ))
        } else {
            if !device_panel::finalize_controls(self, cx) {
                return;
            }
            self.first_sampler_target(path.clone()).ok().map(|target| (
                if matches!(&target.slot, SamplerLoadSlot::Existing { expected_state, .. }
                        if expected_state.type_id() == hex_devices::wavetable::WAVETABLE_TYPE_ID) {
                    "load into wavetable"
                } else if matches!(&target.slot, SamplerLoadSlot::Existing { expected_state, .. }
                        if SamplerLoadSlot::device_sample_slot(expected_state).is_some())
                {
                    "load sample into device"
                } else if matches!(&target.slot, SamplerLoadSlot::Existing { expected_state, .. }
                        if !hex_engine::is_empty_sampler_state_on_control(expected_state))
                {
                    "replace sampler sample"
                } else {
                    "load into sampler"
                },
                EditorContextAction::LoadFirstSampler(target),
            ))
        };
        self.open_browser_path_menu(path.clone(), sampler, position, window, cx);
        if let Some(menu) = &mut self.interaction.context_menu {
            menu.items.push(crate::context_menu::MenuItem {
                label: "normalize",
                swatch: None,
                checked: false,
                action: EditorContextAction::NormalizeSample(path),
            });
        }
    }

    pub(super) fn open_browser_path_menu(
        &mut self,
        path: PathBuf,
        sampler: Option<(&'static str, super::context_menu::EditorContextAction)>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::context_menu::{MenuItem, PopupMenu};
        let previous_focus = self
            .interaction
            .context_menu
            .take()
            .and_then(|m| m.previous_focus)
            .or_else(|| window.focused(cx));
        let focus = cx.focus_handle();
        window.focus(&focus);
        self.interaction.context_menu = Some(PopupMenu {
            scroll: gpui::ScrollHandle::new(),
            position,
            icon_grid: None,
            selected: 0,
            focus,
            previous_focus,
            items: sampler
                .into_iter()
                .map(|(label, action)| MenuItem {
                    label,
                    swatch: None,
                    checked: false,
                    action,
                })
                .chain([super::context_menu::reveal_path_item(path)])
                .collect(),
        });
        cx.notify();
    }
    fn browser_sampler_drag_current(&self, drag: &drag::BrowserAudioDrag) -> bool {
        self.browser
            .active_audio_drag
            .as_ref()
            .is_some_and(|active| Rc::ptr_eq(&active.destination, &drag.destination))
            && !self.persistence.opening_project
            && !self.persistence.close_prompt_open
            && drag
                .browser_generation
                .is_none_or(|generation| self.browser.scan_generation() == generation)
            && drag.project_generation == self.project_generation
            && self.state.as_ref().is_some_and(|state| {
                state.revision == drag.revision
                    && drag
                        .project_asset
                        .is_none_or(|asset| self.browser_project_sample_importable(state, asset))
            })
    }

    pub(super) fn browser_sampler_drop_ready(
        &self,
        drag: &drag::BrowserAudioDrag,
        cx: &App,
    ) -> Result<(), &'static str> {
        if !self.browser_sampler_drag_current(drag) {
            return Err("sample drop canceled · project or browser changed");
        }
        if self.device_panel.sampler_load.pending.is_some()
            || self.sampler_replacement_pending_id().is_some()
        {
            return Err("sampler load is already pending");
        }
        self.check_device_append_ready(cx)?;
        if self.edit_pending() {
            return Err("wait for the pending edit before loading a sampler");
        }
        if self.audio_pub.document_audio_mode != hex_session::DocumentAudioMode::Resident {
            return Err("sampler loading requires a resident project");
        }
        Ok(())
    }

    pub(super) fn browser_sampler_drop_track(
        &self,
        drag: &drag::BrowserAudioDrag,
        track: Option<TrackId>,
        cx: &App,
    ) -> Result<&hex_project::Track, &'static str> {
        self.browser_sampler_drop_ready(drag, cx)?;
        let target = self
            .state
            .as_ref()
            .and_then(|state| state.project.track(track?))
            .ok_or("drop the sample on a track")?;
        if self.own_instrument(target.id()).is_some() && !target.receives_source_audio() {
            return Err("drop the sample on the track that owns the instrument");
        }
        Ok(target)
    }

    /// Panel drops append a new instrument. Header drops use the front slot.
    /// Either surface replaces an occupied slot in place, preserving effects.
    pub(super) fn drop_browser_sample_on_track(
        &mut self,
        drag: &drag::BrowserAudioDrag,
        track: Option<TrackId>,
        placement: InstrumentLoadPlacement,
        cx: &mut Context<Self>,
    ) {
        let target = self
            .browser_sampler_drop_track(drag, track, cx)
            .map(|track| Target {
                generation: drag.project_generation,
                revision: drag.revision,
                owner: hex_project::InstrumentAssetOwner::Track(track.id()),
                path: drag.path.clone(),
                slot: SamplerLoadSlot::New(
                    self.own_instrument(track.id())
                        .map_or(placement, InstrumentLoadPlacement::Replace),
                ),
            });
        self.finish_browser_sampler_drop(drag, target, cx);
    }

    pub(super) fn drop_browser_sample_on_new_track(
        &mut self,
        drag: &drag::BrowserAudioDrag,
        before_track: Option<TrackId>,
        cx: &mut Context<Self>,
    ) {
        let ready = self.browser_sampler_drop_ready(drag, cx);
        self.clear_browser_audio_drag(drag);
        if let Err(reason) = ready {
            self.error = Some(reason.into());
            cx.notify();
            return;
        }
        if self.queue_sampler_load(
            drag.project_generation,
            drag.revision,
            SamplerLoadTarget::NewTrack { before_track },
            drag.path.clone(),
            cx,
        ) {
            self.stop_browser_preview_for_drop();
        }
    }

    /// A sampler card edits the exact device and preserves its existing settings.
    pub(super) fn drop_browser_sample_on_sampler(
        &mut self,
        drag: &drag::BrowserAudioDrag,
        track: TrackId,
        device: hex_project::DeviceId,
        cx: &mut Context<Self>,
    ) {
        let target = self.browser_sampler_drop_track(drag, Some(track), cx).and_then(|_| {
            let target = self.sampler_target_on_track(track, drag.path.clone())?;
            if matches!(&target.slot, SamplerLoadSlot::Existing { device: id, .. } if *id == device) {
                Ok(target)
            } else {
                Err("sample drop canceled · sampler changed")
            }
        });
        self.finish_browser_sampler_drop(drag, target, cx);
    }

    pub(super) fn drop_browser_sample_on_source(
        &mut self,
        drag: &drag::BrowserAudioDrag,
        source: hex_project::SourceId,
        cx: &mut Context<Self>,
    ) {
        let target = if !self.browser_sampler_drag_current(drag) {
            Err("sample drop canceled · project or browser changed")
        } else if self.device_panel.sampler_load.pending.is_some()
            || self.sampler_replacement_pending_id().is_some()
        {
            Err("sampler load is already pending")
        } else {
            self.sampler_target_on_source(source, drag.path.clone())
        };
        self.finish_browser_sampler_drop(drag, target, cx);
    }

    /// Drop one Finder/OS external audio file directly onto a standalone Sampler.
    pub(super) fn drop_external_paths_on_sampler(
        &mut self,
        paths: &[PathBuf],
        owner: hex_session::service::SamplerParameterOwner,
        device: hex_project::DeviceId,
        cx: &mut Context<Self>,
    ) {
        if paths.len() != 1 {
            self.error = Some("drop a single audio file onto the sampler".into());
            cx.notify();
            return;
        }
        let path = paths[0].clone();
        self.load_path_into_sampler_owner(owner, device, path, cx);
    }

    /// Drop an Arrangement audio clip directly onto a standalone Sampler.
    pub(super) fn drop_arrangement_clip_on_sampler(
        &mut self,
        drag: &drag::ClipDrag,
        owner: hex_session::service::SamplerParameterOwner,
        device: hex_project::DeviceId,
        cx: &mut Context<Self>,
    ) {
        let path = self.state.as_ref().and_then(|state| {
            let clip = state.project.clip(drag.clip)?;
            if state.project.asset_offline(clip.asset()) {
                return None;
            }
            Some(state.project.asset(clip.asset())?.path().to_owned())
        });
        self.retire_active_clip_drag();
        let Some(path) = path else {
            self.error = Some("drop an online audio clip onto the sampler".into());
            cx.notify();
            return;
        };
        self.load_path_into_sampler_owner(owner, device, path, cx);
    }

    /// Drop a Session audio clip directly onto a standalone Sampler.
    pub(super) fn drop_session_clip_on_sampler(
        &mut self,
        drag: &super::console_clip_drag::ConsoleClipDrag,
        owner: hex_session::service::SamplerParameterOwner,
        device: hex_project::DeviceId,
        cx: &mut Context<Self>,
    ) {
        let path = self.state.as_ref().and_then(|state| {
            let clip = state.project.session_audio_clip(drag.clip)?;
            if state.project.asset_offline(clip.asset()) {
                return None;
            }
            Some(state.project.asset(clip.asset())?.path().to_owned())
        });
        self.session_grid.active_clip_drag = None;
        self.session_grid.clip_drag_preview = None;
        let Some(path) = path else {
            self.error = Some("drop an online audio clip onto the sampler".into());
            cx.notify();
            return;
        };
        self.load_path_into_sampler_owner(owner, device, path, cx);
    }

    pub(super) fn load_path_into_sampler_owner(
        &mut self,
        owner: hex_session::service::SamplerParameterOwner,
        device: hex_project::DeviceId,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        if self.device_panel.sampler_load.pending.is_some()
            || self.sampler_replacement_pending_id().is_some()
        {
            self.error = Some("sampler load is already pending".into());
            cx.notify();
            return;
        }
        let target = match owner {
            hex_session::service::SamplerParameterOwner::Track(track) => {
                self.sampler_target_on_track(track, path)
            }
            hex_session::service::SamplerParameterOwner::Source(source) => {
                self.sampler_target_on_source(source, path)
            }
        }
        .and_then(|target| {
            if matches!(&target.slot, SamplerLoadSlot::Existing { device: id, .. } if *id == device)
            {
                Ok(target)
            } else {
                Err("sampler target changed")
            }
        });
        match target {
            Ok(target) => {
                self.load_first_sampler(target, cx);
                cx.notify();
            }
            Err(reason) => {
                self.error = Some(reason.into());
                cx.notify();
            }
        }
    }

    /// Open a native file picker to load or replace a sample in the exact Sampler.
    pub(super) fn prompt_sampler_file_picker(
        &mut self,
        owner: hex_session::service::SamplerParameterOwner,
        device: hex_project::DeviceId,
        cx: &mut Context<Self>,
    ) {
        if self.edit_pending()
            || self.device_panel.sampler_load.pending.is_some()
            || self.sampler_replacement_pending_id().is_some()
        {
            self.error = Some("wait for the pending edit before loading a sampler".into());
            cx.notify();
            return;
        }
        let prompt = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(theme::text("choose audio sample for sampler")),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = prompt.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |view, cx| {
                view.load_path_into_sampler_owner(owner, device, path, cx);
            });
        })
        .detach();
    }

    pub(super) fn toggle_sampler_audition(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.relink_candidate_playing(&path) {
            self.cancel_browser_sample_playback();
        } else {
            self.play_relink_candidate(path, cx);
        }
        cx.notify();
    }

    pub(super) fn drop_browser_sample_on_drum_pad(
        &mut self,
        drag: &drag::BrowserAudioDrag,
        track: TrackId,
        device: hex_project::DeviceId,
        pad: std::num::NonZeroU64,
        cx: &mut Context<Self>,
    ) {
        let target = self
            .state
            .as_ref()
            .filter(|_| {
                self.browser_sampler_drag_current(drag)
                    && self.sampler_replacement_pending_id().is_none()
            })
            .and_then(|s| s.project.device(device))
            .map(|entry| Target {
                generation: drag.project_generation,
                revision: drag.revision,
                owner: hex_project::InstrumentAssetOwner::Track(track),
                path: drag.path.clone(),
                slot: SamplerLoadSlot::DrumPad {
                    device,
                    expected_state: Box::new(entry.state().clone()),
                    pad,
                },
            })
            .ok_or("sample drop canceled · project or browser changed");
        self.finish_browser_sampler_drop(drag, target, cx);
    }

    fn finish_browser_sampler_drop(
        &mut self,
        drag: &drag::BrowserAudioDrag,
        target: Result<Target, &'static str>,
        cx: &mut Context<Self>,
    ) {
        // The worker owns an admitted load. The retired drag must never reach
        // an underlying Arrangement/Console clip-drop receiver.
        self.clear_browser_audio_drag(drag);
        match target {
            Ok(target) => {
                self.load_first_sampler(target, cx);
                if self.device_panel.sampler_load.pending.is_some()
                    || self.sampler_replacement_pending_id().is_some()
                {
                    self.stop_browser_preview_for_drop();
                }
            }
            Err(reason) => {
                self.error = Some(reason.into());
                cx.notify();
            }
        }
    }

    pub(super) fn load_first_sampler(&mut self, target: Target, cx: &mut Context<Self>) {
        if self.device_panel.sampler_load.pending.is_some() {
            self.error = Some("sampler load is already pending".into());
            return;
        }
        if !self.first_sampler_target_current(&target) {
            self.error = Some("sampler load target changed".into());
            return;
        }
        if matches!(target.owner, hex_project::InstrumentAssetOwner::Source(_))
            || matches!(&target.slot, SamplerLoadSlot::Existing { expected_state, .. }
                if !hex_engine::is_empty_sampler_state_on_control(expected_state) && SamplerLoadSlot::device_sample_slot(expected_state).is_none())
        {
            self.submit_sampler_replacement(target);
            cx.notify();
            return;
        }
        let hex_project::InstrumentAssetOwner::Track(track) = target.owner else {
            self.error = Some("sampler load target changed".into());
            return;
        };
        self.queue_sampler_load(
            target.generation,
            target.revision,
            SamplerLoadTarget::Track {
                track,
                slot: target.slot,
            },
            target.path,
            cx,
        );
    }

    pub(super) fn slice_to_sampler(
        &mut self,
        generation: u64,
        revision: u64,
        clip: hex_project::ClipId,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        if generation != self.project_generation {
            return Err("slice target changed");
        }
        let state = self
            .state
            .as_ref()
            .filter(|s| s.revision == revision)
            .ok_or("slice target changed")?;
        if self.device_panel.sampler_load.pending.is_some()
            || self.sampler_replacement_pending_id().is_some()
            || self.edit_pending()
        {
            return Err("wait for the pending edit before slicing");
        }
        self.check_device_append_ready(cx)?;
        if self.audio_pub.document_audio_mode != hex_session::DocumentAudioMode::Resident {
            return Err("slicing needs a resident project");
        }
        let asset_id = if let Some(source) = state.project.clip(clip) {
            if !source.active() {
                return Err("cannot slice a muted clip · unmute first");
            }
            if source.looping()
                || source.audio_edit().is_some()
                || source.source_phase() != 0
                || state.project.asset_offline(source.asset())
            {
                return Err("slicing needs plain online audio · bounce first");
            }
            source.asset()
        } else if let Some(source) = state.project.session_audio_clip(clip) {
            if !source.active() {
                return Err("cannot slice a muted clip · unmute first");
            }
            if state.project.asset_offline(source.asset()) {
                return Err("slicing needs plain online audio · bounce first");
            }
            source.asset()
        } else {
            return Err("source clip changed");
        };
        let asset = state
            .project
            .asset(asset_id)
            .ok_or("source file is unavailable")?;
        let path = asset.path().to_owned();
        if self.queue_sampler_load(
            generation,
            revision,
            SamplerLoadTarget::Slices { clip },
            path,
            cx,
        ) {
            self.status = "detecting transients and preparing sampler…".into();
        }
        Ok(())
    }

    fn queue_sampler_load(
        &mut self,
        generation: u64,
        revision: u64,
        target: SamplerLoadTarget,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(id) = self.device_panel.sampler_load.serial.checked_add(1) else {
            self.error = Some("sampler load request id exhausted".into());
            cx.notify();
            return false;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let track = target.track();
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default();
        let loading = format!("loading {name} into sampler");
        let request = Request::LoadFirstSampler {
            request_id: id,
            project_generation: generation,
            revision,
            target,
            path,
            cancel: Arc::clone(&cancel),
        };
        let queued = self.enqueue(request);
        if queued {
            self.device_panel.sampler_load.serial = id;
            self.status = loading;
            self.error = None;
            self.device_panel.sampler_load.pending = Some(Pending {
                id,
                generation,
                track,
                cancel,
            });
        }
        cx.notify();
        queued
    }
    pub(super) fn cancel_first_sampler_load(&mut self, request_id: Option<u64>) {
        self.cancel_sampler_replacement(request_id);
        if let Some(pending) = self.device_panel.sampler_load.pending.as_ref()
            && request_id.is_none_or(|id| id == pending.id)
        {
            pending.cancel.store(true, Ordering::Release);
            self.status = "cancelling sampler load".into();
        }
    }
    pub(super) fn retire_first_sampler_load(&mut self) {
        self.cancel_first_sampler_load(None);
        self.device_panel.sampler_load.pending = None;
    }
    pub(super) fn first_sampler_pending_matches(&self, id: u64) -> bool {
        self.device_panel
            .sampler_load
            .pending
            .as_ref()
            .is_some_and(|p| p.id == id)
            || self.sampler_replacement_pending_id() == Some(id)
    }
    pub(super) fn first_sampler_load_complete(
        &mut self,
        completion: Option<hex_session::service::SamplerLoadCompletion>,
        succeeded: bool,
    ) {
        let Some(done) = completion else { return };
        if !self
            .device_panel
            .sampler_load
            .pending
            .as_ref()
            .is_some_and(|p| {
                p.id == done.request_id
                    && p.generation == done.project_generation
                    && p.track == done.track
            })
        {
            return;
        }
        let pending = self.device_panel.sampler_load.pending.take();
        if done.project_generation != self.project_generation {
            return;
        }
        if !succeeded {
            self.status = if pending
                .as_ref()
                .is_some_and(|p| p.cancel.load(Ordering::Acquire))
            {
                "sampler load cancelled"
            } else {
                "sampler load refused"
            }
            .into();
            return;
        }
        if self
            .state
            .as_ref()
            .and_then(|s| s.project.track(done.track?)?.instrument())
            .is_some_and(|d| d.state().type_id().as_str() == Ok("hex.rack.drum"))
        {
            self.status = "sample loaded into drum rack".into();
            return;
        }
        // Display canonical identity, not the path retained by the request. Do
        // not select a track/device, move the viewport or focus any control.
        let name = self
            .state
            .as_ref()
            .and_then(|s| {
                let reference = s
                    .project
                    .track(done.track?)?
                    .instrument()?
                    .state()
                    .asset_references()
                    .first()?;
                s.project
                    .assets()
                    .find(|a| a.id().value() == reference.asset.value())?
                    .path()
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "sample".into());
        let destination = self
            .state
            .as_ref()
            .and_then(|state| {
                let device = state.project.track(done.track?)?.instrument()?;
                if device.state().type_id() == hex_devices::wavetable::WAVETABLE_TYPE_ID {
                    return Some("wavetable");
                }
                hex_devices::installed_presentation(device.state().type_id())
                    .map(|device| device.name.as_str())
            })
            .unwrap_or("sampler");
        self.status = format!("loaded {name} into {destination}");
    }
}

pub(super) fn track_drop_listener(
    cx: &Context<EditorView>,
    track: Option<TrackId>,
    placement: InstrumentLoadPlacement,
) -> impl Fn(&drag::BrowserAudioDrag, &mut Window, &mut App) + 'static {
    cx.listener(move |view, drag: &drag::BrowserAudioDrag, _, cx| {
        view.drop_browser_sample_on_track(drag, track, placement, cx);
    })
}

#[cfg(feature = "ui-test-support")]
pub(super) struct FixturePaths {
    pub(super) home: PathBuf,
    pub(super) directory: PathBuf,
}
