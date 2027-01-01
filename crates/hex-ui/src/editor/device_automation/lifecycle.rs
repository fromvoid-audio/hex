//! Live base queries, canonical-state installation, pending receipt lifecycle,
//! draft cancellation, point deletion, and lane edit submission on `EditorView`.
use super::lanes::EditorSubmission;
use super::*;

impl EditorView {
    /// Unautomated lanes follow the bound control frame by frame: the in-flight
    /// gesture, then the admitted manual value, then canonical `base`. Released
    /// gestures keep their snapshot until the exact terminal installs canonical
    /// state, so the line never snaps back. Authored envelopes ignore this value.
    pub(in crate::editor) fn live_device_automation_base(&mut self, entry: &Entry) -> f32 {
        if matches!(entry.metadata, EntryMetadata::Offset) {
            return entry.base;
        }
        let parameter = match entry.target.kind {
            DeviceAutomationTarget::Parameter(parameter) => parameter,
            DeviceAutomationTarget::HostInputGain => hex_engine::DEVICE_INPUT_GAIN.id,
            DeviceAutomationTarget::HostOutputGain => hex_engine::DEVICE_OUTPUT_GAIN.id,
            DeviceAutomationTarget::HostBypass => {
                let bypassed = self
                    .state
                    .as_ref()
                    .and_then(|state| state.project.device(entry.target.device))
                    .map_or(entry.base >= 0.5, |device| {
                        self.device_panel
                            .displayed_bypass(device.id(), device.bypassed())
                    });
                return if bypassed { 1.0 } else { 0.0 };
            }
            DeviceAutomationTarget::Vst3 { parameter } => {
                let Some(snapshot) = self.device_panel.gesture.snapshot() else {
                    return entry.base;
                };
                if !self.state.as_ref().is_some_and(|state| {
                    entry
                        .target
                        .current(&state.project, self.project_generation)
                        .is_some()
                }) || snapshot.key.generation != entry.target.generation
                    || entry.target.generation != self.project_generation
                    || snapshot.target
                        != (hex_session::device_gesture::GestureTarget::PluginParameter {
                            device: entry.target.device,
                            parameter,
                        })
                {
                    return entry.base;
                }
                return snapshot
                    .plugin_value
                    .map(|value| value.normalized() as f32)
                    .filter(|value| value.is_finite() && (0.0..=1.0).contains(value))
                    .unwrap_or(entry.base);
            }
        };
        let key = crate::editor::device_panel::ParameterKey {
            device: entry.target.device,
            parameter,
        };
        crate::editor::device_panel::parameter_display_override(self, key)
            .and_then(|value| entry.normalized(value))
            .unwrap_or(entry.base)
    }

    /// The device toolbar follows the exact native host lane selected in
    /// Arrangement. The toolbar uses the device panel's existing input owner.
    pub(in crate::editor) fn selected_automation_trim(&self) -> Option<Target> {
        if !self.tracks.automation_view.enabled
            || self.mode != crate::editor::EditorMode::Arrangement
        {
            return None;
        }
        let owner = self.device_panel.owner?;
        let owner = lane_owner(&self.state.as_ref()?.project, owner)?;
        self.tracks
            .automation_view
            .devices
            .main
            .iter()
            .find(|entry| {
                entry.target.owner == owner && matches!(entry.metadata, EntryMetadata::HostGain)
            })
            .map(|entry| entry.target)
    }

    pub(in crate::editor) fn remember_automation_parameter(
        &mut self,
        device: DeviceId,
        kind: DeviceAutomationTarget,
    ) -> bool {
        let Some(owner) = self.device_panel.owner else {
            return false;
        };
        let Some(state) = &self.state else {
            return false;
        };
        let Some(owner) = lane_owner(&state.project, owner) else {
            return false;
        };
        let Some(entry) = Entry::read(&state.project, self.project_generation, owner, device, kind)
        else {
            return false;
        };
        // A graph drag can touch two controls in one pointer event. Keep the
        // first on the clip overlay and expose the other in its own row.
        if self.graph_history(device, kind).is_some() {
            let lanes = &self.tracks.automation_view.devices;
            if lanes.main.iter().any(|lane| {
                lane.target.owner == owner
                    && self
                        .graph_history(lane.target.device, lane.target.kind)
                        .is_some()
            }) {
                if lanes.entry(entry.target).is_none() {
                    self.tracks.automation_view.devices.extra.push(entry);
                    self.tracks.scroll.remeasure();
                }
                return true;
            }
        }
        self.tracks.automation_view.devices.replace_main(entry);
        true
    }

    pub(in crate::editor) fn device_automation_state_installed(&mut self, replaced: bool) {
        let Some(state) = &self.state else {
            return;
        };
        let stamp = (self.project_generation, state.revision);
        let lanes = &mut self.tracks.automation_view.devices;
        if replaced {
            self.tracks.automation_view.gain_preview = None;
            *lanes = Lanes::default();
            self.tracks.scroll.remeasure();
        }
        if lanes.stamp == Some(stamp) {
            return;
        }
        lanes.stamp = Some(stamp);
        lanes.group.cancel_drag();
        let previous_rows: Vec<_> = lanes.extra.iter().map(|entry| entry.target.owner).collect();
        if lanes.draft.as_ref().is_some_and(|draft| {
            draft.revision != state.revision
                || draft
                    .target
                    .current(&state.project, self.project_generation)
                    .is_none()
        }) {
            lanes.draft = None;
        }
        if lanes.curve_draft.as_ref().is_some_and(|draft| {
            draft.revision != state.revision
                || draft
                    .target
                    .current(&state.project, self.project_generation)
                    .is_none()
        }) {
            lanes.curve_draft = None;
        }
        if lanes.transform_draft.as_ref().is_some_and(|draft| {
            draft.revision != state.revision
                || draft
                    .target
                    .current(&state.project, self.project_generation)
                    .is_none()
        }) && let Some(draft) = lanes.transform_draft.take()
        {
            lanes.range = Some(draft.original_range());
        }
        if lanes.marquee.as_ref().is_some_and(|marquee| {
            marquee.revision != state.revision
                || marquee
                    .target
                    .current(&state.project, self.project_generation)
                    .is_none()
        }) && let Some(marquee) = lanes.marquee.take()
        {
            lanes.selected = marquee.base;
            lanes.range = marquee.base_range;
            lanes.group.span = marquee.base_span;
        }
        for entries in [&mut lanes.main, &mut lanes.extra, &mut lanes.known] {
            entries.retain_mut(|entry| {
                if let Some(current) = entry.refreshed(&state.project, self.project_generation) {
                    *entry = current;
                    true
                } else {
                    false
                }
            });
        }
        lanes.sync_authored(&state.project, self.project_generation);
        if lanes
            .group
            .span
            .as_ref()
            .is_some_and(|s| !s.current(&state.project, self.project_generation))
        {
            lanes.group.span = None;
        }
        if lanes
            .range
            .is_some_and(|range| lanes.entry(range.target).is_none())
        {
            lanes.range = None;
        }
        if let Some(range) = lanes.range {
            lanes.selected = range.selection(lanes.points_ref(&state.project, range.target));
        } else if let Some(selected) = lanes.selected.take() {
            let target = selected.target;
            lanes.selected = if lanes
                .pending
                .as_ref()
                .is_some_and(|pending| pending.target == target)
            {
                Some(selected)
            } else {
                let canonical = target
                    .lane(&state.project)
                    .map_or(&[][..], |lane| lane.points.as_slice());
                Selection::new(
                    target,
                    (0..canonical.len())
                        .map(|index| PointKey::at(canonical, index))
                        .filter(|key| selected.contains(target, *key))
                        .collect(),
                )
            };
        }
        if lanes
            .extra
            .iter()
            .map(|entry| entry.target.owner)
            .ne(previous_rows)
        {
            self.tracks.scroll.remeasure();
        }
    }

    pub(in crate::editor) fn pending_device_automation_matches(&self, request: &Request) -> bool {
        let lanes = &self.tracks.automation_view.devices;
        if lanes
            .group
            .pending
            .as_ref()
            .is_some_and(|group| group.matches(request))
        {
            return true;
        }
        if let Some(EditorSubmission::Pending(receipt)) = &lanes.editor_submission
            && receipt.is_queued()
            && let Request::CommitAutomationPass { project_generation, revision, pass } = request
            && let Some(first) = lanes.editor_takes.first()
            && *project_generation == first.target.generation
            && *revision == first.revision
            && pass.automation_commands.first().is_some_and(|command| matches!(command.as_automation(),
                Some(hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {device, target, ..}
                    | hex_project::AutomationCommand::ReplaceGroupDeviceAutomation {device, target, ..}
                    | hex_project::AutomationCommand::SpliceDeviceAutomationTouch {device, target, ..})
                    if *device == first.target.device && *target == first.target.kind))
        {
            return true;
        }
        if let Some((preview, receipt)) = &self.recording.console_automation.pending_graph
            && receipt.is_queued()
            && preview.matches_pass(request)
        {
            return true;
        }
        if let Some(pending) = &self.tracks.automation_view.devices.read_pending
            && matches!(request, Request::DeviceAutomationControl { project_generation, revision, edit }
                if *project_generation == pending.generation && *revision == pending.revision && *edit == pending.edit)
        {
            return true;
        }
        let Some(pending) = &self.tracks.automation_view.devices.pending else {
            return false;
        };
        matches!(request, Request::DeviceAutomation { project_generation, revision, track, device, target, vst3_class, points } if *project_generation == pending.target.generation && *revision == pending.revision && *track == pending.target.inside && *device == pending.target.device && *target == pending.target.kind && *vst3_class == pending.target.vst3_class && *points == pending.points)
    }

    pub(in crate::editor) fn device_automation_submitted(&mut self) {
        if let Some(pending) = &mut self.tracks.automation_view.devices.group.pending {
            pending.receipt.submitted(self.worker_requests_pending);
        }
        if let Some(EditorSubmission::Pending(receipt)) =
            &mut self.tracks.automation_view.devices.editor_submission
        {
            receipt.submitted(self.worker_requests_pending);
        }
        if let Some((_, receipt)) = &mut self.recording.console_automation.pending_graph {
            receipt.submitted(self.worker_requests_pending);
        }
        if let Some(pending) = &mut self.tracks.automation_view.devices.read_pending {
            pending.receipt.submitted(self.worker_requests_pending);
        }
        if let Some(pending) = &mut self.tracks.automation_view.devices.pending {
            pending.receipt.submitted(self.worker_requests_pending);
        }
    }

    pub(in crate::editor) fn retire_pending_device_automation(&mut self) -> bool {
        let graph = self
            .recording
            .console_automation
            .pending_graph
            .take()
            .is_some();
        let lanes = &mut self.tracks.automation_view.devices;
        let group = lanes.group.pending.take().is_some();
        let editor = matches!(lanes.editor_submission, Some(EditorSubmission::Pending(_)));
        if editor {
            lanes.editor_submission = Some(EditorSubmission::Retained);
        }
        let points = lanes.pending.take().is_some();
        if points {
            self.service.retire_arrangement_automation_audition();
        }
        self.tracks
            .automation_view
            .devices
            .read_pending
            .take()
            .is_some()
            || points
            || editor
            || graph
            || group
    }

    pub(in crate::editor) fn device_automation_complete(&mut self, event: &Event) {
        self.tracks
            .automation_view
            .devices
            .complete_group(event, self.project_generation);
        if let Some((_, receipt)) = &mut self.recording.console_automation.pending_graph
            && receipt.observe(
                self.project_generation,
                event.project_replaced,
                event.request_complete,
            ) != Disposition::Waiting
        {
            self.recording.console_automation.pending_graph = None;
        }
        if let Some(pending) = &mut self.tracks.automation_view.devices.read_pending
            && pending.receipt.observe(
                self.project_generation,
                event.project_replaced,
                event.request_complete,
            ) != Disposition::Waiting
        {
            self.tracks.automation_view.devices.read_pending = None;
        }
        let lanes = &mut self.tracks.automation_view.devices;
        if let Some(EditorSubmission::Pending(receipt)) = &mut lanes.editor_submission {
            match receipt.observe(
                self.project_generation,
                event.project_replaced,
                event.request_complete,
            ) {
                Disposition::Waiting => {}
                Disposition::Terminal
                    if event.error.is_some()
                        && lanes
                            .editor_takes
                            .first()
                            .is_some_and(|take| take.revision == event.state.revision) =>
                {
                    // A worker refusal left the source unchanged. Keep the
                    // captured intervals for a deliberate Stop retry.
                    lanes.editor_submission = Some(EditorSubmission::Retained);
                }
                Disposition::Terminal | Disposition::Invalidated => {
                    lanes.editor_submission = None;
                    lanes.editor_takes.clear();
                }
            }
        }
        let Some(pending) = &mut lanes.pending else {
            return;
        };
        let disposition = pending.receipt.observe(
            self.project_generation,
            event.project_replaced,
            event.request_complete,
        );
        if disposition == Disposition::Waiting {
            return;
        }
        self.service.retire_arrangement_automation_audition();
        if let Some(pending) = lanes.pending.take()
            && disposition == Disposition::Terminal
            && (pending.cut_clipboard.is_some() || pending.select_range.is_some())
            // Recovery can report a warning on the same terminal as a committed edit.
            && event.state.revision > pending.revision
            && pending
                .target
                .identity_current(&event.state.project, self.project_generation)
                .is_some_and(|_| {
                    let points = pending
                        .target
                        .lane(&event.state.project)
                        .map_or(&[][..], |lane| lane.points.as_slice());
                    points == pending.points
                })
        {
            if let Some(copy) = pending.cut_clipboard {
                lanes.group.clipboard = None;
                lanes.clipboard = Some(copy);
            }
            if let Some(range) = pending.select_range
                && lanes
                    .range
                    .is_some_and(|active| active.target == range.target)
            {
                lanes.range = Some(range);
                lanes.selected = range.selection(&pending.points);
            }
        }
    }

    pub(in crate::editor) fn cancel_device_automation_draft(
        &mut self,
        cx: &mut Context<Self>,
    ) -> bool {
        let lanes = &mut self.tracks.automation_view.devices;
        let mut changed = lanes.group.cancel_drag()
            | lanes.draft.take().is_some()
            | lanes.curve_draft.take().is_some();
        if let Some(draft) = lanes.transform_draft.take() {
            lanes.range = Some(draft.original_range());
            changed = true;
        }
        if let Some(marquee) = lanes.marquee.take() {
            lanes.selected = marquee.base;
            lanes.range = marquee.base_range;
            lanes.group.span = marquee.base_span;
            changed = true;
        }
        if changed {
            cx.notify();
        }
        changed
    }

    /// Removes every selected point of the selected lane in one request.
    pub(in crate::editor) fn delete_device_automation_point(
        &mut self,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.tracks.automation_view.devices.group.multiple() {
            if let Err(reason) = self.edit_group(None) {
                self.error = Some(reason.into());
            }
            return true;
        }
        let Some(selected) = self.tracks.automation_view.devices.selected.clone() else {
            return false;
        };
        let Some(state) = &self.state else {
            return false;
        };
        let target = selected.target;
        let points = self
            .tracks
            .automation_view
            .devices
            .points_ref(&state.project, target);
        let points = points
            .iter()
            .copied()
            .enumerate()
            .filter(|(index, _)| !selected.contains(target, PointKey::at(points, *index)))
            .map(|(_, point)| point)
            .collect();
        self.tracks.automation_view.devices.selected = None;
        self.commit_device_automation(target, points, cx);
        true
    }

    pub(super) fn commit_device_automation(
        &mut self,
        target: Target,
        points: Vec<AutomationPoint>,
        cx: &mut Context<Self>,
    ) {
        self.submit_device_automation(target, points);
        cx.notify();
    }

    pub(super) fn submit_device_automation(
        &mut self,
        target: Target,
        points: Vec<AutomationPoint>,
    ) {
        if self.edit_pending()
            || self.tracks.automation_view.devices.pending.is_some()
            || self.tracks.automation_view.devices.read_pending.is_some()
        {
            return;
        }
        let Some(state) = &self.state else {
            return;
        };
        if target
            .current(&state.project, self.project_generation)
            .is_none()
        {
            return;
        }
        let canonical = target.lane(&state.project);
        let unchanged = canonical.map_or(points.is_empty(), |lane| {
            lane.points == points && (!points.is_empty() || lane.touch.is_empty())
        });
        if unchanged {
            return;
        }
        let revision = state.revision;
        self.tracks.automation_view.devices.pending = Some(Pending {
            target,
            revision,
            points: points.clone(),
            receipt: Receipt::new(target.generation),
            select_range: None,
            cut_clipboard: None,
        });
        self.service.finish_arrangement_automation_audition();
        if !self.enqueue(Request::DeviceAutomation {
            project_generation: target.generation,
            revision,
            track: target.inside,
            device: target.device,
            target: target.kind,
            vst3_class: target.vst3_class,
            points,
        }) {
            self.retire_pending_device_automation();
        }
    }
}
