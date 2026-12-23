//! Filter and EQ graph drags use a single reversible pair preview. Sample both axes on the
//! applied transport clock, then replace that preview with one automation edit.
use super::*;
use crate::editor::native_automation_recording::History;
use hex_devices::filter::parameter::{CUTOFF, RESONANCE};
use hex_lattice_contract::DeviceAutomationTarget;
use hex_session::capture_automation::DeviceCaptureNormalizer;
use hex_session::device_gesture::{GestureKey, GestureTarget, ParameterPairValue};

pub(in crate::editor) struct GraphPairTake {
    key: GestureKey,
    pub(super) pass: AutomationPassCoordinator,
    preview: GraphPreview,
    normalizer: DeviceCaptureNormalizer,
    last: AutomationPassClock,
    pub(super) latched: bool,
}

pub(in crate::editor) struct GraphPreview {
    pub(in crate::editor) device: DeviceId,
    pub(in crate::editor) provenance: PassProvenance,
    axes: Vec<(DeviceAutomationTarget, History)>,
}

impl EditorView {
    pub(in crate::editor) fn graph_history(
        &self,
        device: DeviceId,
        target: DeviceAutomationTarget,
    ) -> Option<&History> {
        let recorder = &self.recording.console_automation;
        let preview = recorder
            .graph_pair
            .as_ref()
            .map(|take| &take.preview)
            .or_else(|| recorder.pending_graph.as_ref().map(|(preview, _)| preview))?;
        if preview.device != device
            || preview.provenance.project_generation != self.project_generation
            || self.state.as_ref()?.revision != preview.provenance.canonical_revision
        {
            return None;
        }
        preview
            .axes
            .iter()
            .find(|(kind, _)| *kind == target)
            .map(|(_, history)| history)
    }

    pub(in crate::editor) fn recording_graph_pair(&self, key: GestureKey) -> bool {
        self.recording
            .console_automation
            .graph_pair
            .as_ref()
            .is_some_and(|take| take.key == key)
    }

    pub(in crate::editor) fn latched_graph_pair(&self, key: GestureKey) -> bool {
        self.recording
            .console_automation
            .graph_pair
            .as_ref()
            .is_some_and(|take| take.key == key && take.latched)
    }

    pub(in crate::editor) fn record_graph_pair(
        &mut self,
        pair: ParameterPairValue,
        release: bool,
    ) -> Result<bool, &'static str> {
        let Some(mode) = self.automation_write_mode() else {
            return Ok(false);
        };
        let Some(snapshot) = self.device_panel.gesture.snapshot() else {
            return Ok(false);
        };
        let GestureTarget::DeviceParameterPair {
            device,
            first,
            second,
        } = snapshot.target
        else {
            return Ok(false);
        };
        let Some(state) = self.state.as_ref() else {
            return Ok(false);
        };
        let Some(entry) = state.project.device(device) else {
            return Ok(false);
        };
        // EQ supplies the stable node's frequency and gain or Q. Other
        // paired controls (e.g. envelope handles) keep their normal edit.
        let kind = hex_devices::effect_panel_type(entry.state().type_id());
        let filter = kind == hex_devices::filter::TYPE_ID && (first, second) == (CUTOFF, RESONANCE);
        if !filter && kind != hex_devices::eq::EQ_TYPE_ID && kind != hex_devices::eq8::EQ8_TYPE_ID {
            return Ok(false);
        }
        // A preview publication can briefly outrun the matching transport
        // observation. Never turn an in-progress take into a base edit on release.
        let Some(clock) = self.current_pass_clock().or_else(|| {
            self.recording
                .console_automation
                .graph_pair
                .as_ref()
                .filter(|take| release && take.key == snapshot.key && take.pass.is_active())
                .map(|take| take.last)
        }) else {
            return Ok(false);
        };
        let provenance = self
            .current_pass_provenance()
            .ok_or("graph recording source unavailable")?;
        let project = state.project.clone();
        let recording = &mut self.recording.console_automation;
        if recording
            .graph_pair
            .as_ref()
            .is_some_and(|take| take.key != snapshot.key)
        {
            recording.graph_pair = None;
        }
        let sequence = recording.next_seq();
        let take = recording.graph_pair.get_or_insert_with(|| GraphPairTake {
            key: snapshot.key,
            preview: GraphPreview {
                device,
                provenance,
                axes: Vec::new(),
            },
            pass: AutomationPassCoordinator::new(),
            normalizer: DeviceCaptureNormalizer::default(),
            last: clock,
            latched: false,
        });
        if take.preview.provenance.transport_epoch != provenance.transport_epoch
            || take.preview.provenance.canonical_revision != provenance.canonical_revision
        {
            return Err("graph recording source changed");
        }
        let mut reveal = [None; 2];
        for (parameter, previous, value) in [
            (first, Some(snapshot.value), pair.first),
            (second, snapshot.secondary_value, pair.second),
        ] {
            if Some(value) == previous {
                continue;
            }
            let target = DeviceAutomationTarget::Parameter(parameter);
            let (value, false) = take
                .normalizer
                .normalize(&project, device, target, value)
                .ok_or("invalid graph automation value")?
            else {
                return Err("graph handle requires continuous parameters");
            };
            let key = AutomationPassLaneKey::NativeDevice { device, target };
            take.pass.begin_lane_with_mode(
                &project,
                provenance,
                key,
                AutomationPassEvent {
                    sequence,
                    clock,
                    value,
                },
                mode,
            )?;
            take.last = clock;
            let axes = &mut take.preview.axes;
            if let Some((_, history)) = axes.iter_mut().find(|(kind, _)| *kind == target) {
                history.push_graph(clock, value);
            } else {
                let mut history = History::default();
                history.push_graph(clock, value);
                axes.push((target, history));
                reveal[usize::from(parameter == second)] = Some(target);
            }
        }
        let writing = take.pass.is_active();
        take.latched = release && mode.holds_after_release() && writing;
        for target in reveal.into_iter().flatten() {
            self.remember_automation_parameter(device, target);
            self.show_recording_automation();
        }
        if release && writing {
            if mode.holds_after_release() {
                self.device_panel.gesture.change_pair(pair)?;
                self.pump_device_gesture();
            } else {
                self.finish_graph_pair()?;
            }
            return Ok(true);
        }
        if release {
            self.recording.console_automation.graph_pair = None;
        }
        Ok(false)
    }

    /// Return whether a pass was submitted, including any latched switches.
    pub(super) fn finish_graph_pair(&mut self) -> Result<bool, &'static str> {
        let clock = self.current_pass_clock();
        let Some(take) = self.recording.console_automation.graph_pair.as_mut() else {
            return Ok(false);
        };
        if self.device_panel.gesture.has_pending_terminal()
            || self
                .device_panel
                .gesture
                .snapshot()
                .is_none_or(|s| s.key != take.key)
        {
            self.recording.console_automation.graph_pair = None;
            return Ok(false);
        }
        let project = &self
            .state
            .as_ref()
            .ok_or("graph recording source unavailable")?
            .project;
        let end = clock
            .filter(|c| c.performance_frame > take.last.performance_frame)
            .or_else(|| toggle_end(take.last, project.loop_region()))
            .ok_or("graph automation clock exhausted")?;
        let mut pass =
            take.pass
                .flush_all(project, end, hex_preferences::WriteEndBehavior::StayInWrite)?;
        for (_, history) in &mut take.preview.axes {
            history.finish_graph(end);
        }
        let provenance = take.preview.provenance;
        let preview = self
            .recording
            .console_automation
            .graph_pair
            .take()
            .map(|take| take.preview);
        self.cancel_device_gesture()?;
        if pass.is_empty() {
            return Ok(false);
        }
        // A latched graph and switches end on the same stop. Submitting them
        // separately would invalidate the second request's expected revision.
        if provenance.project_generation == self.project_generation
            && self
                .state
                .as_ref()
                .is_some_and(|s| s.revision == provenance.canonical_revision)
            && let Some(switches) = self.seal_switches(clock)
        {
            pass.automation_commands
                .extend(switches.automation_commands);
        }
        self.recording.console_automation.pending_graph = preview.map(|preview| {
            (
                preview,
                crate::editor::pending_edit::Receipt::new(self.project_generation),
            )
        });
        if !self.enqueue(hex_session::service::Request::CommitAutomationPass {
            project_generation: provenance.project_generation,
            revision: provenance.canonical_revision,
            pass,
        }) {
            self.recording.console_automation.pending_graph = None;
            return Err("could not submit graph automation");
        }
        Ok(true)
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
#[gpui::test]
fn filter_handle_records_both_axes_without_changing_the_base(cx: &mut gpui::TestAppContext) {
    check_filter_take(cx, false);
}

#[cfg(all(test, feature = "ui-test-support"))]
#[gpui::test]
fn latched_filter_and_mute_commit_and_undo_together(cx: &mut gpui::TestAppContext) {
    check_filter_take(cx, true);
}

#[cfg(all(test, feature = "ui-test-support"))]
fn check_filter_take(cx: &mut gpui::TestAppContext, latch_mute: bool) {
    use hex_devices::filter::parameter::{CUTOFF, RESONANCE};
    use hex_lattice_contract::{
        DeviceAutomationTarget, NativeDeviceMetadata, ParameterValue::Float,
    };
    use hex_session::device_gesture::ParameterPairValue;
    let original = hex_devices::filter::DEFINITION.default_state().unwrap();
    let mut fixture = super::super::worker_ui_fixture::open_with_section_support(
        cx,
        vec![
            hex_project::Command::from(hex_project::TrackCommand::AddTrack {
                name: "filter".into(),
            }),
            hex_project::Command::from(hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: original.clone(),
            }),
        ],
        false,
        true,
    );
    let editor = fixture.editor.clone();
    let device = editor.update(cx, |v, _| {
        v.settings.playback.preferences.start_playback_on_record = false;
        if latch_mute {
            v.recording.console_automation.latch_for_test();
        }
        v.toggle_automation_record();
        v.toggle_normal_record();
        v.state.as_ref().unwrap().project.main_devices()[0].id()
    });
    let mut settle = |cx: &mut gpui::TestAppContext, playing: bool| {
        let deadline = crate::test_wait::hang_deadline();
        loop {
            fixture.backend.render(&mut [[0.; 2]; 64]).unwrap();
            if editor.update(cx, |v, cx| {
                v.tick(cx);
                assert!(v.error.is_none(), "{:?}", v.error);
                !v.edit_pending()
                    && v.worker_requests_pending == 0
                    && !v.device_gesture_pending()
                    && v.current_pass_clock().is_some() == playing
            }) {
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
    };
    settle(cx, false);
    editor.update(cx, |v, _| v.toggle_play());
    settle(cx, true);
    editor.update(cx, |v, _| {
        if latch_mute {
            let track = v.state.as_ref().unwrap().project.tracks()[0].id();
            v.toggle_mute(track);
            assert!(v.recording.console_automation.has_latched());
        }
        let initial = ParameterPairValue {
            first: hex_engine::native_device_parameter(&original, CUTOFF).unwrap(),
            second: hex_engine::native_device_parameter(&original, RESONANCE).unwrap(),
        };
        v.begin_device_pair_gesture(device, CUTOFF, RESONANCE, initial)
            .unwrap();
        v.change_device_pair_gesture(ParameterPairValue {
            first: Float(312.),
            second: Float(23.),
        })
        .unwrap();
        v.finish_device_pair_gesture(ParameterPairValue {
            first: Float(951.),
            second: Float(57.),
        })
        .unwrap();
        if latch_mute {
            v.toggle_normal_record();
        }
    });
    settle(cx, true);
    editor.update(cx, |v, _| {
        assert!(v.recording.console_automation.pending_graph.is_none());
        let project = &v.state.as_ref().unwrap().project;
        assert_eq!(!project.tracks()[0].mute_lane().is_empty(), latch_mute);
        let filter = project.device(device).unwrap();
        for parameter in [CUTOFF, RESONANCE] {
            let lane = filter
                .automation_target(DeviceAutomationTarget::Parameter(parameter))
                .expect("recorded handle axis");
            assert!(!lane.points.is_empty() && lane.touch.is_empty());
        }
        assert_eq!(filter.state(), &original);
        assert!(v.enqueue(hex_session::service::Request::Undo));
    });
    settle(cx, true);
    editor.read_with(cx, |v, _| {
        let project = &v.state.as_ref().unwrap().project;
        assert!(project.tracks()[0].mute_lane().is_empty());
        let filter = project.device(device).unwrap();
        for parameter in [CUTOFF, RESONANCE] {
            assert!(
                filter
                    .automation_target(DeviceAutomationTarget::Parameter(parameter))
                    .is_none()
            );
        }
    });
    fixture.finish(cx);
}
