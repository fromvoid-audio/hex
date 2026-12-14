//! Display custody for ordered device bypass toggles.
//!
//! The project owns the actual state. Each accepted toggle keeps its visual
//! effect until the corresponding worker terminal installs canonical state.
use super::super::{
    EditorView,
    pending_edit::{Disposition, Receipt},
};
use hex_project::{Command, DeviceCommand, DeviceId};
use hex_session::service::{Event, Request};

#[derive(Default)]
pub(super) struct State {
    next_id: u64,
    pending: Vec<Pending>,
}

enum BypassOp {
    Toggle(DeviceId),
    SetBatch {
        devices: Vec<DeviceId>,
        bypassed: bool,
    },
}

impl BypassOp {
    fn affects(&self, device: DeviceId) -> bool {
        match self {
            Self::Toggle(id) => *id == device,
            Self::SetBatch { devices, .. } => devices.contains(&device),
        }
    }

    fn apply_displayed(&self, device: DeviceId, state: bool) -> bool {
        match self {
            Self::Toggle(id) if *id == device => !state,
            Self::SetBatch { devices, bypassed } if devices.contains(&device) => *bypassed,
            _ => state,
        }
    }

    fn matches_request(&self, request: &Request) -> bool {
        let Request::Edit(Command::Device(cmd)) = request else {
            return false;
        };
        match (self, cmd.as_ref()) {
            (Self::Toggle(id), DeviceCommand::ToggleDeviceBypass { device }) => id == device,
            (
                Self::SetBatch { devices, bypassed },
                DeviceCommand::SetDevicesBypass {
                    devices: req_devices,
                    bypassed: req_bypassed,
                },
            ) => bypassed == req_bypassed && devices == req_devices,
            _ => false,
        }
    }
}

struct Pending {
    id: u64,
    op: BypassOp,
    receipt: Receipt,
}

impl State {
    fn allocate_id(&mut self) -> u64 {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.next_id
    }

    pub(in crate::editor) fn has_pending(&self, device: DeviceId) -> bool {
        self.pending.iter().any(|p| p.op.affects(device))
    }

    pub(in crate::editor) fn displayed(&self, device: DeviceId, canonical: bool) -> bool {
        self.pending
            .iter()
            .fold(canonical, |state, p| p.op.apply_displayed(device, state))
    }

    pub(in crate::editor) fn retire_unsubmitted(&mut self, request: &Request) -> bool {
        if let Some(index) = self
            .pending
            .iter()
            .position(|p| p.receipt.is_queued() && p.op.matches_request(request))
        {
            self.pending.remove(index);
            true
        } else {
            false
        }
    }
}

impl super::DevicePanelState {
    pub(in crate::editor) fn retire_unsubmitted_bypass(&mut self, request: &Request) -> bool {
        self.bypass.retire_unsubmitted(request)
    }

    pub(in crate::editor) fn displayed_bypass(&self, device: DeviceId, canonical: bool) -> bool {
        self.bypass.displayed(device, canonical)
    }
}

impl EditorView {
    pub(in crate::editor) fn only_bypass_requests_pending(&self) -> bool {
        let pending = &self.device_panel.bypass.pending;
        self.worker_requests_pending == pending.iter().filter(|p| !p.receipt.is_queued()).count()
            && self
                .pending_requests
                .iter()
                .chain(self.device_panel.gesture_barriers.iter())
                .all(|r| {
                    matches!(
                        r,
                        Request::Edit(command)
                            if matches!(
                                command.as_device(),
                                Some(
                                    DeviceCommand::ToggleDeviceBypass { .. }
                                        | DeviceCommand::SetDevicesBypass { .. }
                                )
                            )
                    )
                })
    }

    pub(in crate::editor) fn retire_abandoned_bypass(&mut self) -> bool {
        if !self
            .device_panel
            .bypass
            .pending
            .iter()
            .any(|p| p.receipt.is_queued())
        {
            return false;
        }
        let mut queued = self
            .pending_requests
            .iter()
            .chain(self.device_panel.gesture_barriers.iter())
            .chain(
                self.audio_pub
                    .recovery
                    .deferred_edit
                    .as_ref()
                    .map(|edit| edit.request.as_ref()),
            )
            .filter(|r| {
                matches!(
                    r,
                    Request::Edit(command)
                        if matches!(
                            command.as_device(),
                            Some(
                                DeviceCommand::ToggleDeviceBypass { .. }
                                    | DeviceCommand::SetDevicesBypass { .. }
                            )
                        )
                )
            })
            .collect::<Vec<_>>();
        let before = self.device_panel.bypass.pending.len();
        self.device_panel.bypass.pending.retain(|p| {
            if !p.receipt.is_queued() {
                return true;
            }
            if let Some(index) = queued.iter().position(|req| p.op.matches_request(req)) {
                queued.remove(index);
                true
            } else {
                false
            }
        });
        before != self.device_panel.bypass.pending.len()
    }

    pub(in crate::editor) fn toggle_device_bypass(&mut self, device: DeviceId) {
        if let Some(current_bypassed) = self.state.as_ref().and_then(|s| {
            let dev = s.project.device(device)?;
            let key = hex_session::automation_pass::AutomationPassLaneKey::NativeDevice {
                device,
                target: hex_lattice_contract::DeviceAutomationTarget::HostBypass,
            };
            Some(
                self.recording
                    .console_automation
                    .latched_value(key)
                    .map_or(dev.bypassed(), |v| v >= 0.5),
            )
        }) && self.try_record_live_device_bypass_toggle(device, !current_bypassed)
        {
            return;
        }
        let id = self.device_panel.bypass.allocate_id();
        self.device_panel.bypass.pending.push(Pending {
            id,
            op: BypassOp::Toggle(device),
            receipt: Receipt::new(self.project_generation),
        });
        if !self.enqueue_device_barrier(Request::Edit(Command::from(
            hex_project::DeviceCommand::ToggleDeviceBypass { device },
        ))) {
            // Admission may already have retired the matching queued receipt.
            if let Some(index) = self
                .device_panel
                .bypass
                .pending
                .iter()
                .rposition(|p| p.id == id && p.receipt.is_queued())
            {
                self.device_panel.bypass.pending.remove(index);
            }
        }
    }

    /// Atomically bypass or un-bypass multiple selected devices in one history
    /// edit and one audio publication so multi-device toggles never overrun
    /// observation retirement capacity.
    pub(in crate::editor) fn set_devices_bypass(&mut self, devices: Vec<DeviceId>, bypassed: bool) {
        match devices.as_slice() {
            [] => return,
            [device] => {
                self.toggle_device_bypass(*device);
                return;
            }
            _ => {}
        }
        let id = self.device_panel.bypass.allocate_id();
        self.device_panel.bypass.pending.push(Pending {
            id,
            op: BypassOp::SetBatch {
                devices: devices.clone(),
                bypassed,
            },
            receipt: Receipt::new(self.project_generation),
        });
        if !self.enqueue_device_barrier(Request::Edit(Command::from(
            hex_project::DeviceCommand::SetDevicesBypass { devices, bypassed },
        ))) && let Some(index) = self
            .device_panel
            .bypass
            .pending
            .iter()
            .rposition(|p| p.id == id && p.receipt.is_queued())
        {
            self.device_panel.bypass.pending.remove(index);
        }
    }

    pub(in crate::editor) fn pending_bypass_id(&self, request: &Request) -> Option<u64> {
        self.device_panel
            .bypass
            .pending
            .iter()
            .find(|p| p.receipt.is_queued() && p.op.matches_request(request))
            .map(|p| p.id)
    }

    pub(in crate::editor) fn bypass_submitted_by_id(&mut self, id: u64) {
        if let Some(pending) = self
            .device_panel
            .bypass
            .pending
            .iter_mut()
            .find(|p| p.id == id && p.receipt.is_queued())
        {
            pending.receipt.submitted(self.worker_requests_pending);
        }
    }

    pub(in crate::editor) fn retire_unsubmitted_bypass(&mut self, request: &Request) -> bool {
        self.device_panel.bypass.retire_unsubmitted(request)
    }

    pub(in crate::editor) fn clear_pending_bypass(&mut self) -> bool {
        let changed = !self.device_panel.bypass.pending.is_empty();
        self.device_panel.bypass.pending.clear();
        changed
    }

    pub(in crate::editor) fn bypass_request_complete(&mut self, event: &Event) {
        self.device_panel.bypass.pending.retain_mut(|p| {
            p.receipt.observe(
                self.project_generation,
                event.project_replaced,
                event.request_complete,
            ) == Disposition::Waiting
        });
    }
}
