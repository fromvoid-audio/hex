//! A new node has no parameter in the canonical project until its pointer
//! gesture commits. Keep its two axes together, independently of preview
//! coalescing, and splice them into that same identity reservation.
use super::{EqNodeCreationSnapshot, GestureKey, SessionError};
use crate::automation_pass::{
    AutomationPassClock, AutomationPassEvent, MAX_EVENTS_PER_PASS_LANE, build_device_touch_spans,
};
use hex_devices::eq::{NodeKind, NodeParameter};
use hex_lattice_contract::DeviceAutomationTarget;
use hex_project::{
    AutomationReadSelection, AutomationValue, Device, DeviceAutomation,
    DeviceAutomationReplacement, Project,
};

#[derive(Clone, Debug, PartialEq)]
pub struct EqCreationRecording {
    pub(super) key: GestureKey,
    origin: EqNodeCreationSnapshot,
    samples: Vec<(AutomationPassClock, [f32; 2])>,
}

impl EqCreationRecording {
    pub fn new(key: GestureKey, origin: EqNodeCreationSnapshot) -> Self {
        Self {
            key,
            origin,
            samples: Vec::new(),
        }
    }

    fn axes(&self) -> [NodeParameter; 2] {
        let vertical = match self.origin.node.kind {
            NodeKind::LowCut | NodeKind::HighCut | NodeKind::Notch => NodeParameter::Q,
            _ => NodeParameter::Gain,
        };
        [NodeParameter::Frequency, vertical]
    }

    pub fn push(
        &mut self,
        snapshot: EqNodeCreationSnapshot,
        clock: AutomationPassClock,
    ) -> Result<(), &'static str> {
        if !self.origin.same_binding(&snapshot) {
            return Err("recorded eq node changed");
        }
        let [x, y] = self.axes().map(|axis| {
            axis.normalized(snapshot.node.value(axis))
                .map_err(|_| "invalid recorded eq value")
        });
        let values = [x?, y?];
        if let Some((previous, pair)) = self.samples.last_mut() {
            if *previous == clock {
                *pair = values;
                return Ok(());
            }
            if previous.performance_frame >= clock.performance_frame {
                return Err("eq recording clock moved backwards");
            }
        }
        if self.samples.len() >= MAX_EVENTS_PER_PASS_LANE {
            return Err("eq recording exceeded the automation point limit");
        }
        self.samples.push((clock, values));
        Ok(())
    }

    pub fn last_clock(&self) -> Option<AutomationPassClock> {
        self.samples.last().map(|(clock, _)| *clock)
    }

    pub(super) fn replacement(
        &self,
        project: &Project,
        device: &Device,
        key: GestureKey,
        snapshot: EqNodeCreationSnapshot,
        end: AutomationPassClock,
    ) -> Result<Option<DeviceAutomationReplacement>, SessionError> {
        if self.key != key || !self.origin.same_binding(&snapshot) || self.samples.is_empty() {
            return Err(SessionError::Invalid(
                "eq recording does not match the gesture",
            ));
        }
        let mut rows = device.automation().to_vec();
        for (index, axis) in self.axes().into_iter().enumerate() {
            let base = axis
                .normalized(snapshot.node.value(axis))
                .map_err(|_| SessionError::Invalid("invalid eq recording base"))?;
            if self.samples.iter().all(|(_, pair)| pair[index] == base) {
                continue;
            }
            let target = DeviceAutomationTarget::Parameter(
                snapshot
                    .node
                    .id
                    .parameter(axis)
                    .map_err(|_| SessionError::Invalid("invalid eq recording target"))?,
            );
            let events = self
                .samples
                .iter()
                .enumerate()
                .map(|(i, &(clock, values))| AutomationPassEvent {
                    sequence: i as u64 + 1,
                    clock,
                    value: values[index],
                })
                .collect::<Vec<_>>();
            let spans =
                build_device_touch_spans(project, &events, end).map_err(SessionError::Invalid)?;
            let points = crate::capture_automation::recorded_curve(
                project.tempo_map(),
                &[],
                AutomationValue::new(base)?,
                &spans,
            )
            .map_err(SessionError::Invalid)?;
            rows.push(DeviceAutomation {
                read_selection: AutomationReadSelection::Authored,
                target,
                vst3_class: None,
                points,
                touch: Vec::new(),
            });
        }
        if rows.len() == device.automation().len() {
            return Ok(None);
        }
        rows.sort_unstable_by_key(|row| row.target);
        Ok(Some(DeviceAutomationReplacement::new(
            device.automation().to_vec(),
            rows,
        )?))
    }
}
