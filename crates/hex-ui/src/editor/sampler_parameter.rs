//! Sampler drags audition through Session's coalescing mailbox. Only release
//! enters the canonical edit queue and owns the pending display receipt.
use super::*;
use gpui::{Entity, Focusable, div, prelude::*};
use hex_engine::SamplerParameter;
use hex_widgets::{
    NumericControl, NumericControlConfig, NumericControlEvent, NumericControlKind,
    NumericControlPresentation, NumericEventPhase, NumericScale, NumericSpec,
};
use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicBool, Ordering},
};

mod control;
pub(super) use control::{discrete_highlighted, discrete_options, sampler_config};
pub(super) const SAMPLER_INLINE_VALUE_WIDTH: f32 = 80.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Target {
    generation: u64,
    revision: u64,
    owner: hex_session::service::SamplerParameterOwner,
    device: hex_project::DeviceId,
    parameter: SamplerParameter,
}
struct Control {
    target: Target,
    bounds: (f64, f64),
    gesture: Option<Target>,
    focus: gpui::FocusHandle,
    entity: Entity<NumericControl>,
    edit_state: hex_widgets::NumericEditState,
    _subscription: gpui::Subscription,
}
struct Pending {
    target: PendingTarget,
    id: u64,
    cancel: Arc<AtomicBool>,
    value: Option<f64>,
}
enum PendingTarget {
    Parameter(Target),
    Slice {
        generation: u64,
        revision: u64,
        owner: hex_session::service::SamplerParameterOwner,
        device: hex_project::DeviceId,
        edit: hex_session::service::SamplerSliceAction,
    },
    LoopRegion {
        generation: u64,
        revision: u64,
        owner: hex_session::service::SamplerParameterOwner,
        device: hex_project::DeviceId,
        loop_start: u64,
        loop_end: u64,
    },
    Clear {
        generation: u64,
        revision: u64,
        owner: hex_session::service::SamplerParameterOwner,
        device: hex_project::DeviceId,
    },
    Replacement {
        generation: u64,
        revision: u64,
        owner: hex_project::InstrumentAssetOwner,
        device: hex_project::DeviceId,
    },
}
impl PendingTarget {
    fn current(&self, view: &EditorView) -> bool {
        match self {
            Self::Parameter(target) => target.current(view),
            Self::Slice {
                generation,
                revision,
                owner,
                device,
                ..
            } => Target::new(
                *generation,
                *revision,
                *owner,
                *device,
                SamplerParameter::SliceBaseNote,
            )
            .current(view),
            Self::LoopRegion {
                generation,
                revision,
                owner,
                device,
                ..
            } => Target::new(
                *generation,
                *revision,
                *owner,
                *device,
                SamplerParameter::LoopStartFrame,
            )
            .current(view),
            Self::Clear {
                generation,
                revision,
                owner,
                device,
            } => Target::new(
                *generation,
                *revision,
                *owner,
                *device,
                SamplerParameter::Gain,
            )
            .current(view),
            Self::Replacement {
                generation,
                revision,
                owner,
                device,
            } => {
                view.project_generation == *generation
                    && view.state.as_ref().is_some_and(|state| {
                        if state.revision != *revision {
                            return false;
                        }
                        match *owner {
                            hex_project::InstrumentAssetOwner::Track(track) => state
                                .project
                                .track(track)
                                .and_then(|track| track.instrument())
                                .is_some_and(|entry| entry.id() == *device),
                            hex_project::InstrumentAssetOwner::Source(source) => {
                                device_panel::source_owner_current(view, source)
                                    && state
                                        .project
                                        .native_source(source)
                                        .is_some_and(|source| source.instrument().id() == *device)
                            }
                        }
                    })
            }
        }
    }
}
#[derive(Default)]
pub(super) struct State {
    serial: u64,
    audition_released: bool,
    controls: BTreeMap<SamplerParameter, Control>,
    pending: Option<Pending>,
    // Retired controls from this panel cycle only; drained at every render.
    retired_focus: Vec<gpui::FocusHandle>,
}
impl State {
    pub(super) fn numeric_draft_active(&self) -> bool {
        self.controls
            .values()
            .any(|control| control.edit_state.is_editing() || control.gesture.is_some())
    }

    pub(super) fn is_text_editing(&self) -> bool {
        self.controls
            .values()
            .any(|control| control.edit_state.is_editing())
    }
}
impl Drop for State {
    fn drop(&mut self) {
        if let Some(p) = &self.pending {
            p.cancel.store(true, Ordering::Release);
        }
    }
}
impl Target {
    pub(super) fn new(
        generation: u64,
        revision: u64,
        owner: hex_session::service::SamplerParameterOwner,
        device: hex_project::DeviceId,
        parameter: SamplerParameter,
    ) -> Self {
        Self {
            generation,
            revision,
            owner,
            device,
            parameter,
        }
    }

    fn device(self, view: &EditorView) -> Option<&hex_project::Device> {
        let project = &view.state.as_ref()?.project;
        match self.owner {
            hex_session::service::SamplerParameterOwner::Track(track) => {
                project.track(track)?.instrument()
            }
            hex_session::service::SamplerParameterOwner::Source(source) => {
                Some(project.native_source(source)?.instrument())
            }
        }
        .filter(|device| device.id() == self.device)
    }

    pub(super) fn current(self, view: &EditorView) -> bool {
        if view.project_generation != self.generation
            || view
                .state
                .as_ref()
                .is_none_or(|state| state.revision != self.revision)
        {
            return false;
        }
        let owner_current = match self.owner {
            hex_session::service::SamplerParameterOwner::Track(track) => {
                view.selected_track == Some(track)
                    && view.device_panel.owner == Some(device_panel::DevicePanelOwner::Track(track))
            }
            hex_session::service::SamplerParameterOwner::Source(source) => {
                device_panel::source_owner_current(view, source)
            }
        };
        owner_current
            && self.device(view).is_some_and(|device| {
                (matches!(
                    self.owner,
                    hex_session::service::SamplerParameterOwner::Track(_)
                ) || hex_devices::device_previews::is_sampler(device.state().type_id()))
                    && (!self.parameter.is_source_frame()
                        || view.sampler_source_target_current(device))
            })
    }
}

impl EditorView {
    pub(super) fn audition_sampler_drag(
        &mut self,
        device: hex_project::DeviceId,
        edit: hex_session::service::SamplerDrag,
    ) {
        // A new drag can start after a receipt but before the next editor tick.
        self.device_panel.sampler_parameter.audition_released = false;
        let target = self
            .state
            .as_ref()
            .map(|state| hex_session::service::SamplerAudition {
                context: hex_engine::AudioSourceContext {
                    project_generation: self.project_generation,
                    editor_revision: state.revision,
                },
                device,
                edit,
            });
        self.service.audition_sampler_edit(target);
    }

    /// Keep the last applied audio only if release actually admitted an edit.
    pub(super) fn finish_sampler_drag(&mut self) {
        if self.sampler_parameter_pending() || self.pending_edits.pending_drum_sampler.is_some() {
            self.service.finish_sampler_audition();
            self.device_panel.sampler_parameter.audition_released = true;
        } else {
            self.service.audition_sampler_edit(None);
        }
    }

    /// Geometry owners capture this existing adapter's revision-bound target;
    /// they never publish an independent sampler edit or receipt.
    pub(super) fn sampler_boundary_target(
        &mut self,
        owner: hex_session::service::SamplerParameterOwner,
        device: hex_project::DeviceId,
        parameter: SamplerParameter,
    ) -> Option<Target> {
        if !parameter.is_source_frame() || self.device_control_pending() {
            self.error =
                Some("sampler boundary is unavailable while another edit is pending".into());
            return None;
        }
        let target = Target::new(
            self.project_generation,
            self.state.as_ref()?.revision,
            owner,
            device,
            parameter,
        );
        target.current(self).then_some(target)
    }

    pub(super) fn validate_sampler_boundary(
        &self,
        target: Target,
        frame: u64,
    ) -> Result<(), hex_engine::Invalid> {
        if !target.current(self) || frame > target.parameter.bounds().1 as u64 {
            return Err(hex_engine::Invalid(
                "sampler boundary target changed or frame exceeds supported limits",
            ));
        }
        let device = target.device(self).ok_or(hex_engine::Invalid(
            "sampler boundary target is unavailable",
        ))?;
        let frames = device
            .state()
            .asset_references()
            .first()
            .and_then(|reference| {
                self.state
                    .as_ref()?
                    .project
                    .assets()
                    .find(|a| a.id().value() == reference.asset.value())
            })
            .map(|asset| asset.source_frames())
            .ok_or(hex_engine::Invalid(
                "sampler original source extent is unavailable",
            ))?;
        if frame > frames {
            return Err(hex_engine::Invalid(
                "sampler boundary exceeds original source",
            ));
        }
        hex_engine::patch_sampler_parameter_on_control(
            target.parameter,
            device.state(),
            frame as f64,
        )
        .map(|_| ())
    }

    pub(super) fn submit_sampler_boundary(&mut self, target: Target, frame: u64) {
        if let Err(error) = self.validate_sampler_boundary(target, frame) {
            self.error = Some(error.to_string().into());
            return;
        }
        let current = target.device(self).and_then(|d| {
            hex_engine::sampler_parameter_value_on_control(target.parameter, d.state()).ok()
        });
        if current != Some(frame as f64) {
            self.submit_sampler_parameter(target, frame as f64);
        }
    }

    pub(super) fn sampler_display_slices(
        &self,
        owner: hex_session::service::SamplerParameterOwner,
        device: &hex_project::Device,
    ) -> Option<(u8, Vec<usize>)> {
        let mut base_state = device.state().clone();
        if let Some(pending) = self.device_panel.sampler_parameter.pending.as_ref()
            && let PendingTarget::Slice {
                owner: p_owner,
                device: p_device,
                edit: hex_session::service::SamplerSliceAction::Markers(edit),
                ..
            } = &pending.target
            && *p_owner == owner
            && *p_device == device.id()
            && pending.target.current(self)
            && let Ok(patched) =
                hex_engine::patch_sampler_slices_on_control(edit.clone(), &base_state)
        {
            base_state = patched;
        }
        let (base_note, mut starts) = hex_engine::sampler_slices_on_control(&base_state).ok()??;
        if let Some((index, frame)) =
            super::device_panel::sampler_slice_preview(self, owner, device.id())
            && index > 0
            && index < starts.len()
        {
            starts[index] = frame;
        }
        Some((base_note, starts))
    }

    pub(super) fn sampler_detection(
        &self,
        device_id: hex_project::DeviceId,
    ) -> Option<(u64, &AtomicBool)> {
        let pending = self.device_panel.sampler_parameter.pending.as_ref()?;
        match &pending.target {
            PendingTarget::Slice {
                device,
                edit: hex_session::service::SamplerSliceAction::Detect,
                ..
            } if *device == device_id && pending.target.current(self) => {
                Some((pending.id, &pending.cancel))
            }
            _ => None,
        }
    }

    pub(super) fn submit_sampler_slice_edit(
        &mut self,
        owner: hex_session::service::SamplerParameterOwner,
        device: hex_project::DeviceId,
        edit: impl Into<hex_session::service::SamplerSliceAction>,
    ) {
        let edit = edit.into();
        let Some(revision) = self.state.as_ref().map(|s| s.revision) else {
            return;
        };
        let target = Target::new(
            self.project_generation,
            revision,
            owner,
            device,
            SamplerParameter::SliceBaseNote,
        );
        if !target.current(self) || self.device_control_pending() {
            self.error = Some("sampler slice target changed or another edit is pending".into());
            return;
        }
        let Some(current_state) = target.device(self).map(|d| d.state()) else {
            self.error = Some("sampler slice target is unavailable".into());
            return;
        };
        if let hex_session::service::SamplerSliceAction::Markers(markers) = &edit
            && let Err(error) =
                hex_engine::patch_sampler_slices_on_control(markers.clone(), current_state)
        {
            self.error = Some(error.to_string().into());
            return;
        }
        let Some(id) = self.device_panel.sampler_parameter.serial.checked_add(1) else {
            self.error = Some("sampler edit request identity exhausted".into());
            return;
        };
        self.device_panel.sampler_parameter.serial = id;
        let cancel = Arc::new(AtomicBool::new(false));
        let request = hex_session::service::SamplerSliceEditRequest {
            request_id: id,
            project_generation: target.generation,
            revision: target.revision,
            owner,
            device,
            edit: edit.clone(),
            cancel: Arc::clone(&cancel),
        };
        if self.enqueue(Request::SamplerEdit(
            hex_session::service::SamplerEdit::Slice(request),
        )) {
            self.error = None;
            self.device_panel.sampler_parameter.pending = Some(Pending {
                target: PendingTarget::Slice {
                    generation: target.generation,
                    revision: target.revision,
                    owner,
                    device,
                    edit,
                },
                id,
                cancel,
                value: None,
            });
        }
    }

    pub(super) fn submit_sampler_loop_region(
        &mut self,
        owner: hex_session::service::SamplerParameterOwner,
        device: hex_project::DeviceId,
        loop_start: u64,
        loop_end: u64,
    ) {
        let Some(revision) = self.state.as_ref().map(|s| s.revision) else {
            return;
        };
        let target = Target::new(
            self.project_generation,
            revision,
            owner,
            device,
            SamplerParameter::LoopStartFrame,
        );
        if !target.current(self) || self.device_control_pending() {
            self.error = Some("sampler loop target changed or another edit is pending".into());
            return;
        }
        let Some(id) = self.device_panel.sampler_parameter.serial.checked_add(1) else {
            self.error = Some("sampler edit request identity exhausted".into());
            return;
        };
        self.device_panel.sampler_parameter.serial = id;
        let cancel = Arc::new(AtomicBool::new(false));
        let request = hex_session::service::SamplerLoopRegionEdit {
            request_id: id,
            project_generation: target.generation,
            revision: target.revision,
            owner,
            device,
            loop_start,
            loop_end,
            cancel: Arc::clone(&cancel),
        };
        if self.enqueue(Request::SamplerEdit(
            hex_session::service::SamplerEdit::LoopRegion(request),
        )) {
            self.error = None;
            self.device_panel.sampler_parameter.pending = Some(Pending {
                target: PendingTarget::LoopRegion {
                    generation: target.generation,
                    revision: target.revision,
                    owner,
                    device,
                    loop_start,
                    loop_end,
                },
                id,
                cancel,
                value: None,
            });
        }
    }

    pub(super) fn submit_sampler_clear(
        &mut self,
        owner: hex_session::service::SamplerParameterOwner,
        device: hex_project::DeviceId,
    ) {
        let Some(revision) = self.state.as_ref().map(|s| s.revision) else {
            return;
        };
        let target = Target::new(
            self.project_generation,
            revision,
            owner,
            device,
            SamplerParameter::Gain,
        );
        if !target.current(self) || self.edit_pending() {
            self.error = Some("sampler target changed or another edit is pending".into());
            return;
        }
        let Some(id) = self.device_panel.sampler_parameter.serial.checked_add(1) else {
            self.error = Some("sampler edit request identity exhausted".into());
            return;
        };
        self.device_panel.sampler_parameter.serial = id;
        let cancel = Arc::new(AtomicBool::new(false));
        let request = hex_session::service::SamplerClearEdit {
            request_id: id,
            project_generation: target.generation,
            revision: target.revision,
            owner,
            device,
            cancel: Arc::clone(&cancel),
        };
        if self.enqueue(Request::SamplerEdit(
            hex_session::service::SamplerEdit::Clear(request),
        )) {
            self.error = None;
            self.device_panel.sampler_parameter.pending = Some(Pending {
                target: PendingTarget::Clear {
                    generation: target.generation,
                    revision: target.revision,
                    owner,
                    device,
                },
                id,
                cancel,
                value: None,
            });
        }
    }

    /// A source boundary draft and its accepted keyed request share one display
    /// value with numeric controls. Only the exact terminal retires the latter.
    pub(super) fn sampler_display_value(
        &self,
        owner: hex_session::service::SamplerParameterOwner,
        device: &hex_project::Device,
        parameter: SamplerParameter,
        cx: &gpui::App,
    ) -> Result<f64, hex_engine::Invalid> {
        if let Some(value) =
            super::device_panel::sampler_boundary_preview(self, owner, device.id(), parameter)
        {
            return Ok(value);
        }
        if let Some(pending) = self.device_panel.sampler_parameter.pending.as_ref() {
            match &pending.target {
                PendingTarget::Parameter(target)
                    if target.owner == owner
                        && target.device == device.id()
                        && target.parameter == parameter
                        && target.current(self) =>
                {
                    if let Some(value) = pending.value {
                        return Ok(value);
                    }
                }
                PendingTarget::LoopRegion {
                    owner: p_owner,
                    device: p_device,
                    loop_start,
                    loop_end,
                    ..
                } if *p_owner == owner
                    && *p_device == device.id()
                    && pending.target.current(self) =>
                {
                    if parameter == SamplerParameter::LoopStartFrame {
                        return Ok(*loop_start as f64);
                    }
                    if parameter == SamplerParameter::LoopEndFrame {
                        return Ok(*loop_end as f64);
                    }
                }
                _ => {}
            }
        }
        if let Some(control) = self.device_panel.sampler_parameter.controls.get(&parameter)
            && control.target.owner == owner
            && control.target.device == device.id()
            && control.target.current(self)
            && control.entity.read(cx).is_interacting()
        {
            return Ok(control.entity.read(cx).value());
        }
        hex_engine::sampler_parameter_value_on_control(parameter, device.state())
    }
    pub(super) fn sampler_source_target_current(&self, device: &hex_project::Device) -> bool {
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let Some(reference) = device
            .state()
            .asset_references()
            .first()
            .filter(|_| device.state().asset_references().len() == 1)
        else {
            return false;
        };
        state
            .project
            .assets()
            .find(|a| a.id().value() == reference.asset.value())
            .is_some_and(|asset| self.sampler_source_overview(asset).is_some())
    }
    /// Same committed view, source namespace, original coordinates and optional
    /// saved content facts. Fresh import facts come from the staged native bank.
    pub(super) fn sampler_source_overview(
        &self,
        asset: &hex_project::Asset,
    ) -> Option<&hex_session::OriginalSourceOverview> {
        let state = self.state.as_ref()?;
        if !state
            .source_overviews
            .matches_context(hex_engine::AudioSourceContext {
                project_generation: self.project_generation,
                editor_revision: state.revision,
            })
        {
            return None;
        }
        state.source_overviews.get(asset.id()).filter(|overview| {
            overview.source_frames() == asset.source_frames()
                && overview.sample_rate() == asset.source_sample_rate()
                && asset
                    .original_source()
                    .is_none_or(|facts| facts == overview.content())
        })
    }
    pub(super) fn sampler_parameter_pending(&self) -> bool {
        self.device_panel.sampler_parameter.pending.is_some()
    }
    pub(super) fn retire_sampler_parameter(&mut self) {
        self.service.audition_sampler_edit(None);
        if let Some(p) = self.device_panel.sampler_parameter.pending.take() {
            p.cancel.store(true, Ordering::Release);
        }
        for control in
            std::mem::take(&mut self.device_panel.sampler_parameter.controls).into_values()
        {
            self.device_panel
                .sampler_parameter
                .retired_focus
                .push(control.focus);
        }
    }
    pub(super) fn restore_sampler_parameter_focus(&mut self, window: &mut gpui::Window) {
        if self
            .device_panel
            .sampler_parameter
            .retired_focus
            .drain(..)
            .any(|focus| focus.is_focused(window))
        {
            self.focus.focus(window);
        }
    }
    pub(super) fn tick_sampler_parameter(&mut self) -> bool {
        if self.device_panel.sampler_parameter.audition_released
            && !self.sampler_parameter_pending()
            && self.pending_edits.pending_drum_sampler.is_none()
        {
            self.service.retire_sampler_audition();
            self.device_panel.sampler_parameter.audition_released = false;
        }
        if self
            .device_panel
            .sampler_parameter
            .pending
            .as_ref()
            .is_some_and(|p| {
                if matches!(
                    p.target,
                    PendingTarget::Replacement {
                        owner: hex_project::InstrumentAssetOwner::Source(_),
                        ..
                    }
                ) {
                    // Cancellation requests the worker to stop; only its exact
                    // terminal retires source-view custody.
                    false
                } else {
                    p.cancel.load(Ordering::Acquire) || !p.target.current(self)
                }
            })
        {
            self.retire_sampler_parameter();
            return true;
        }
        false
    }
    pub(super) fn finish_sampler_parameter(&mut self, complete: Option<u64>) {
        if self
            .device_panel
            .sampler_parameter
            .pending
            .as_ref()
            .is_some_and(|p| Some(p.id) == complete)
        {
            self.device_panel.sampler_parameter.pending = None;
        }
    }
    pub(super) fn submit_sampler_parameter(&mut self, target: Target, value: f64) {
        if !target.current(self) || self.device_control_pending() {
            self.error = Some("sampler edit target changed or another edit is pending".into());
            return;
        }
        let Some(id) = self.device_panel.sampler_parameter.serial.checked_add(1) else {
            self.error = Some("sampler edit request identity exhausted".into());
            return;
        };
        self.device_panel.sampler_parameter.serial = id;
        let cancel = Arc::new(AtomicBool::new(false));
        let request = hex_session::service::SamplerParameterEdit {
            request_id: id,
            project_generation: target.generation,
            revision: target.revision,
            owner: target.owner,
            device: target.device,
            parameter: target.parameter,
            value,
            cancel: Arc::clone(&cancel),
        };
        if self.enqueue(Request::SamplerEdit(
            hex_session::service::SamplerEdit::Parameter(request),
        )) {
            self.device_panel.sampler_parameter.pending = Some(Pending {
                target: PendingTarget::Parameter(target),
                id,
                cancel,
                value: Some(value),
            });
        }
    }
    /// A local numeric draft is not canonical history. Cancel it and consume the
    /// shortcut; a subsequent press may move the global history edge.
    pub(super) fn cancel_sampler_drafts(&mut self, cx: &mut Context<Self>) -> bool {
        let boundary_cancelled = super::device_panel::cancel_sampler_boundary(self);
        let controls = self
            .device_panel
            .sampler_parameter
            .controls
            .values_mut()
            .filter_map(|control| {
                if control.entity.read(cx).is_interacting() {
                    control.gesture = None;
                    Some(control.entity.clone())
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        let cancelled = boundary_cancelled || !controls.is_empty();
        for entity in controls {
            entity.update(cx, |widget, cx| widget.cancel(cx));
        }
        cancelled
    }
    pub(super) fn sampler_replacement_pending_id(&self) -> Option<u64> {
        self.device_panel
            .sampler_parameter
            .pending
            .as_ref()
            .filter(|p| matches!(p.target, PendingTarget::Replacement { .. }))
            .map(|p| p.id)
    }
    pub(super) fn cancel_sampler_replacement(&mut self, id: Option<u64>) {
        if let Some(pending) = self
            .device_panel
            .sampler_parameter
            .pending
            .as_ref()
            .filter(|p| {
                matches!(p.target, PendingTarget::Replacement { .. })
                    && id.is_none_or(|id| id == p.id)
            })
        {
            pending.cancel.store(true, Ordering::Release);
            self.status = "cancelling sample replacement".into();
        }
    }
    pub(super) fn submit_sampler_replacement(&mut self, target: super::sampler_load::Target) {
        let super::sampler_load::Target {
            generation,
            revision,
            owner,
            path,
            slot,
        } = target;
        let hex_session::service::SamplerLoadSlot::Existing {
            device,
            expected_state,
        } = slot
        else {
            self.error = Some("sampler replacement target is unavailable".into());
            return;
        };
        if self.edit_pending() {
            self.error = Some("wait for the pending edit before replacing its sample".into());
            return;
        }
        let Some(id) = self.device_panel.sampler_parameter.serial.checked_add(1) else {
            self.error = Some("sampler edit request identity exhausted".into());
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let request = hex_session::service::SamplerReplacementEdit {
            request_id: id,
            project_generation: generation,
            revision,
            owner,
            device,
            expected_state,
            path,
            cancel: Arc::clone(&cancel),
        };
        self.device_panel.sampler_parameter.serial = id;
        if self.enqueue(Request::SamplerEdit(
            hex_session::service::SamplerEdit::Replacement(Box::new(request)),
        )) {
            self.status = "loading sample into sampler".into();
            self.error = None;
            self.device_panel.sampler_parameter.pending = Some(Pending {
                target: PendingTarget::Replacement {
                    generation,
                    revision,
                    owner,
                    device,
                },
                id,
                cancel,
                value: None,
            });
        }
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
pub(super) mod tests;
