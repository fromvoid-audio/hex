//! Recent display samples from native receipts, graph drags or the current VST3 gesture.
//! VST3 display uses transport observations while the durable SDK writer
//! independently records confirmed audio delivery and restoration.
//! The durable take writer and publication acknowledgements keep their custody.
use super::*;
use hex_engine::{NativeParameterCapture, NativeParameterInputTarget};
use hex_project::{LoopRegion, Project};
use std::collections::VecDeque;

const DISPLAY_SAMPLES: usize = 1_024;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Position {
    frame: u64,
    pass: u64,
}

impl From<hex_session::automation_pass::AutomationPassClock> for Position {
    fn from(clock: hex_session::automation_pass::AutomationPassClock) -> Self {
        Self {
            frame: clock.content_frame,
            pass: clock.loop_pass,
        }
    }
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
    history: History,
}

#[derive(Default)]
pub(in crate::editor) struct History {
    points: VecDeque<(Position, f32)>,
    end: Option<Position>,
}

pub(super) enum DeferredTrace {
    Native(Box<Trace>),
    Plugin { history: History, value: f64 },
}

pub(super) struct DeferredTake {
    pub(super) scope: DeviceAutomationTakeScope,
    pub(super) trace: DeferredTrace,
}

impl Trace {
    pub(super) fn new(project: &Project, target: NativeParameterInputTarget) -> Self {
        Self {
            target,
            capture: NativeParameterCapture::prepare(project, target).ok(),
            history: History::default(),
        }
    }

    pub(super) fn applied(&mut self, application: NativeParameterApplication) {
        if let Some(value) = self
            .capture
            .as_ref()
            .and_then(|capture| capture.value(application).ok().flatten())
        {
            self.history.push(application.into(), value.get());
        }
    }

    pub(super) fn finish(&mut self, application: NativeParameterApplication) {
        self.history.end = Some(application.into());
    }

    pub(super) fn discard(&mut self) {
        self.capture = None;
        self.history = History::default();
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
            DevicePanelOwner::Main => ProcessorChainOwner::Main,
        };
        self.target.identity().owner() == owner
            && project
                .device(lane.device)
                .is_some_and(|device| device.state().type_id() == self.target.device_type())
    }
}

impl History {
    pub(in crate::editor) fn push_graph(
        &mut self,
        clock: hex_session::automation_pass::AutomationPassClock,
        value: f32,
    ) {
        self.push(clock.into(), value);
    }

    pub(in crate::editor) fn finish_graph(
        &mut self,
        clock: hex_session::automation_pass::AutomationPassClock,
    ) {
        self.end = Some(clock.into());
    }

    fn push(&mut self, position: Position, value: f32) {
        if self.points.len() == DISPLAY_SAMPLES {
            self.points.pop_front();
        }
        self.points.push_back((position, value));
    }

    // Keep both ends of a pause so the next movement cannot redraw it as
    // a long ramp. Only the moving endpoint consumes a display sample.
    fn push_preview(&mut self, position: Position, value: f32) -> bool {
        if let Some(&(last, previous)) = self.points.back() {
            if last == position && previous == value {
                return false;
            }
            if previous == value
                && self
                    .points
                    .iter()
                    .rev()
                    .nth(1)
                    .is_some_and(|p| p.1 == value)
            {
                self.points.pop_back();
            }
        }
        self.push(position, value);
        true
    }

    fn visit(
        &self,
        loop_region: Option<LoopRegion>,
        graph_cursor: Option<Position>,
        discrete: bool,
        segment: &mut impl FnMut((u64, f32), (u64, f32)),
    ) -> Option<(u64, f32)> {
        let last = *self.points.back()?;
        let mut connect = |from: Position, to: Position, value, next| {
            if from.pass == to.pass && from.frame <= to.frame {
                if !discrete {
                    segment((from.frame, value), (to.frame, next));
                    return;
                }
                segment((from.frame, value), (to.frame, value));
            } else if let Some(region) = loop_region.filter(|_| from.pass < to.pass) {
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
            connect(from, to, value, next);
        }
        let (position, value) = last;
        if let Some(end) = self.end.or(graph_cursor) {
            connect(position, end, value, value);
            Some((end.frame, value))
        } else {
            Some((position.frame, value))
        }
    }
}

impl EditorView {
    pub(super) fn tick_latch_preview(&self, touch: &mut Touch) -> bool {
        if !touch.latch
            || touch.switching
            || touch.phase != Phase::Delivering
            || touch.end_sent != Some(End::Release)
            || touch.end != Some(End::Release)
            || touch.terminal.is_some()
            || touch.trace.history.end.is_some()
            || touch.key().generation != self.project_generation
            || self.audio_status().is_none_or(|status| {
                status.recording_source() != Some(touch.live_source())
                    || status.transport_epoch.load(Acquire) != touch.audio.transport_epoch
            })
        {
            return false;
        }
        let Some(clock) = self.current_pass_clock() else {
            return false;
        };
        let history = &mut touch.trace.history;
        let Some(&(last, value)) = history.points.back() else {
            return false;
        };
        if (clock.loop_pass, clock.content_frame) <= (last.pass, last.frame) {
            return false;
        }
        history.push_preview(clock.into(), value) && self.tracks.automation_view.enabled
    }

    pub(super) fn paint_plugin_latches(&mut self) -> bool {
        if self.recording.native_automation.plugins.is_empty() {
            return false;
        }
        let Some(clock) = self.current_pass_clock() else {
            return false;
        };
        let mut changed = false;
        for lane in &mut self.recording.native_automation.plugins {
            changed |= lane
                .history
                .push_preview(clock.into(), lane.latest.normalized() as f32);
        }
        changed && self.tracks.automation_view.enabled
    }
    pub(super) fn tick_plugin_preview(&mut self) -> bool {
        let Some((key, _)) = self.recording.native_automation.plugin_take else {
            return false;
        };
        let Some(active) = self
            .device_panel
            .gesture
            .snapshot()
            .filter(|active| active.key == key)
        else {
            return false;
        };
        let Some(value) = active.plugin_value else {
            return false;
        };
        if self
            .recording
            .native_automation
            .plugin_history
            .end
            .is_some()
        {
            return false;
        }
        let (clock, observed) = self.capture_transport_snapshot();
        if !clock.playing {
            return false;
        }
        let position = Position {
            frame: clock.arrangement_frame,
            pass: observed
                .and_then(|clock| clock.loop_state)
                .map_or(0, |state| state.pass),
        };
        let history = &mut self.recording.native_automation.plugin_history;
        let value = value.normalized() as f32;
        let changed = history.push_preview(position, value);
        if self.device_panel.gesture.has_pending_terminal() {
            history.end = Some(position);
        }
        changed
    }

    pub(in crate::editor) fn visit_native_automation_preview(
        &self,
        entry: &super::super::device_automation::Entry,
        revision: u64,
        project: &Project,
        mut segment: impl FnMut((u64, f32), (u64, f32)),
    ) -> Option<(u64, f32)> {
        let discrete = entry.is_discrete();
        let lane = entry.target;
        // Recording writes the device's own lane, never one inside its group.
        if lane.generation != self.project_generation || lane.inside.is_some() {
            return None;
        }
        if let Some(history) = self.graph_history(lane.device, lane.kind)
            && lane.current(project, self.project_generation).is_some()
        {
            let cursor = history
                .end
                .or_else(|| self.current_pass_clock().map(Position::from));
            return history.visit(project.loop_region(), cursor, discrete, &mut segment);
        }
        let recorder = &self.recording.native_automation;
        for (scope, _, history) in recorder.plugin_previews() {
            if let hex_session::service::DeviceCaptureTarget::Vst3(target) = scope.target
                && scope.stamp.project_generation == lane.generation
                && scope.stamp.editor_revision <= revision
                && target.device == lane.device
                && lane.kind
                    == (DeviceAutomationTarget::Vst3 {
                        parameter: target.parameter,
                    })
            {
                return history.visit(project.loop_region(), None, discrete, &mut segment);
            }
        }
        if let Some((_, arm)) = recorder.plugin_take
            && arm.revision == revision
            && arm.generation == lane.generation
            && let ArmTarget::Vst3 {
                device, parameter, ..
            } = arm.target
            && device == lane.device
            && lane.current(project, self.project_generation).is_some()
            && lane.kind == (DeviceAutomationTarget::Vst3 { parameter })
        {
            return recorder.plugin_history.visit(
                project.loop_region(),
                None,
                discrete,
                &mut segment,
            );
        }
        let mut tip = self.visit_editor_input(lane, revision, &mut segment);
        for trace in self.visible_native_traces(revision) {
            if trace.matches(lane, project) {
                tip = trace
                    .history
                    .visit(project.loop_region(), None, discrete, &mut segment)
                    .or(tip);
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
        self.graph_history(device.id(), kind).is_some()
            || self.state.as_ref().is_some_and(|state| {
                self.visible_native_traces(state.revision).any(|trace| {
                    trace.target.device() == device.id()
                        && trace.target.target() == kind
                        && trace.target.device_type() == device.state().type_id()
                        && !trace.history.points.is_empty()
                })
            })
    }

    fn visible_native_traces(&self, revision: u64) -> impl Iterator<Item = &Trace> {
        let recorder = &self.recording.native_automation;
        let deferred = recorder
            .deferred_takes
            .iter()
            .filter(|take| take.scope.stamp.project_generation == self.project_generation)
            .filter_map(|take| match &take.trace {
                DeferredTrace::Native(trace) => Some(trace.as_ref()),
                DeferredTrace::Plugin { .. } => None,
            });
        let active = recorder
            .touch
            .iter()
            .chain(&recorder.held)
            .filter(move |touch| {
                touch.scope.stamp.project_generation == self.project_generation
                    && touch.editor_revision() == revision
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

#[cfg(test)]
#[test]
fn long_hold_preserves_the_previous_motion_and_resumes_after_wrap() {
    let mut history = History::default();
    history.push(Position { frame: 10, pass: 0 }, 0.1);
    history.push(Position { frame: 15, pass: 0 }, 0.5);
    for pass in 1..=1025 {
        history.push_preview(Position { frame: 12, pass }, 0.5);
    }
    history.push(
        Position {
            frame: 14,
            pass: 1025,
        },
        0.8,
    );
    let mut segments = Vec::new();
    let tip = history.visit(
        Some(LoopRegion::new(10, 20, true).unwrap()),
        None,
        false,
        &mut |a, b| segments.push((a, b)),
    );
    assert_eq!(tip, Some((14, 0.8)));
    // A later Loop-off gesture must not erase the wraps already drawn.
    let mut after = Vec::new();
    assert_eq!(
        history.visit(
            Some(LoopRegion::new(10, 20, false).unwrap()),
            None,
            false,
            &mut |a, b| after.push((a, b))
        ),
        tip
    );
    assert_eq!(after, segments);
    assert_eq!(
        segments,
        [
            ((10, 0.1), (15, 0.5)),
            ((15, 0.5), (20, 0.5)),
            ((10, 0.5), (20, 0.5)),
            ((10, 0.5), (12, 0.5)),
            ((12, 0.5), (14, 0.8))
        ]
    );
}
