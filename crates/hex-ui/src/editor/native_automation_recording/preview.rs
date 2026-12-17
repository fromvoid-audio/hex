//! Recent display samples borrowed from delivered native parameter receipts.
//! The durable take writer and publication acknowledgements keep their custody.
use super::*;
use hex_engine::{NativeParameterCapture, NativeParameterInputTarget};
use hex_project::{LoopRegion, Project};
use std::collections::VecDeque;

const DISPLAY_SAMPLES: usize = 1_024;

#[derive(Clone, Copy)]
struct Position {
    frame: u64,
    pass: u64,
}

impl From<NativeParameterApplication> for Position {
    fn from(application: NativeParameterApplication) -> Self {
        Self {
            frame: application.arrangement_frame,
            pass: application.loop_pass,
        }
    }
}

pub(super) struct Trace {
    target: NativeParameterInputTarget,
    capture: Option<NativeParameterCapture>,
    points: VecDeque<(Position, f32)>,
    end: Option<Position>,
}

pub(super) struct DeferredTake {
    pub(super) scope: DeviceAutomationTakeScope,
    pub(super) trace: Trace,
}

impl Trace {
    pub(super) fn new(project: &Project, target: NativeParameterInputTarget) -> Self {
        Self {
            target,
            capture: NativeParameterCapture::prepare(project, target).ok(),
            points: VecDeque::new(),
            end: None,
        }
    }

    pub(super) fn applied(&mut self, application: NativeParameterApplication) {
        if let Some(value) = self
            .capture
            .as_ref()
            .and_then(|capture| capture.value(application).ok().flatten())
        {
            if self.points.len() == DISPLAY_SAMPLES {
                self.points.pop_front();
            }
            self.points.push_back((application.into(), value.get()));
        }
    }

    pub(super) fn finish(&mut self, application: NativeParameterApplication) {
        self.end = Some(application.into());
    }

    pub(super) fn discard(&mut self) {
        self.capture = None;
        self.points.clear();
        self.end = None;
    }

    fn matches(&self, lane: super::super::device_automation::Target, project: &Project) -> bool {
        use super::super::device_panel::DevicePanelOwner;
        use hex_engine::ProcessorChainOwner;
        if self.target.device() != lane.device || self.target.target() != lane.kind {
            return false;
        }
        let owner = match lane.owner {
            DevicePanelOwner::Track(id) => ProcessorChainOwner::Track(id.value()),
            DevicePanelOwner::Return(id) => ProcessorChainOwner::Return(id.value()),
            DevicePanelOwner::Source(id) => ProcessorChainOwner::Source(id.value()),
            DevicePanelOwner::Main => ProcessorChainOwner::Main,
        };
        self.target.identity().owner() == owner
            && project
                .device(lane.device)
                .is_some_and(|device| device.state().type_id() == self.target.device_type())
    }

    fn visit(
        &self,
        loop_region: Option<LoopRegion>,
        segment: &mut impl FnMut((u64, f32), (u64, f32)),
    ) -> Option<(u64, f32)> {
        let last = *self.points.back()?;
        let mut hold = |from: Position, to: Position, value, next| {
            if from.pass == to.pass && from.frame <= to.frame {
                segment((from.frame, value), (to.frame, value));
            } else if let Some(region) =
                loop_region.filter(|region| region.enabled() && from.pass < to.pass)
            {
                segment((from.frame, value), (region.end(), value));
                if to.pass - from.pass > 1 {
                    segment((region.start(), value), (region.end(), value));
                }
                segment((region.start(), value), (to.frame, value));
            } else {
                return;
            }
            if next != value {
                segment((to.frame, value), (to.frame, next));
            }
        };
        for (&(from, value), &(to, next)) in self.points.iter().zip(self.points.iter().skip(1)) {
            hold(from, to, value, next);
        }
        let (position, value) = last;
        if let Some(end) = self.end {
            hold(position, end, value, value);
            Some((end.frame, value))
        } else {
            Some((position.frame, value))
        }
    }
}

impl EditorView {
    pub(in crate::editor) fn visit_native_automation_preview(
        &self,
        lane: super::super::device_automation::Target,
        revision: u64,
        project: &Project,
        mut segment: impl FnMut((u64, f32), (u64, f32)),
    ) -> Option<(u64, f32)> {
        if lane.generation != self.project_generation {
            return None;
        }
        let mut tip = None;
        for trace in self.visible_native_traces(revision) {
            if trace.matches(lane, project) {
                tip = trace.visit(project.loop_region(), &mut segment).or(tip);
            }
        }
        tip
    }

    /// The control and its lane share receipt visibility, including deferred takes.
    pub(in crate::editor) fn has_recorded_parameter_preview(
        &self,
        device: &hex_project::Device,
        kind: DeviceAutomationTarget,
    ) -> bool {
        self.state.as_ref().is_some_and(|state| {
            self.visible_native_traces(state.revision).any(|trace| {
                trace.target.device() == device.id()
                    && trace.target.target() == kind
                    && trace.target.device_type() == device.state().type_id()
                    && !trace.points.is_empty()
            })
        })
    }

    fn visible_native_traces(&self, revision: u64) -> impl Iterator<Item = &Trace> {
        let recorder = &self.recording.native_automation;
        let deferred = recorder
            .deferred_takes
            .iter()
            .filter(|take| take.scope.stamp.project_generation == self.project_generation)
            .map(|take| &take.trace);
        let active = recorder.touch.as_ref().filter(|touch| {
            touch.scope.stamp.project_generation == self.project_generation
                && touch.scope.stamp.editor_revision == revision
                && matches!(touch.phase, Phase::Delivering | Phase::Sealing)
                && touch.end != Some(End::Cancel)
                && touch
                    .terminal
                    .as_ref()
                    .is_none_or(|terminal| matches!(terminal, Action::Finish(_)))
        });
        deferred.chain(active.map(|touch| &touch.trace))
    }
}
