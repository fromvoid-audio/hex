//! Filter and EQ graph drags use a single reversible pair preview. Sample both axes on the
//! applied transport clock, then replace that preview with one automation edit.
use super::*;
use crate::editor::native_automation_recording::History;
use crate::editor::pending_edit::{Disposition, Receipt};
use hex_devices::filter::parameter::{CUTOFF, RESONANCE};
use hex_lattice_contract::DeviceAutomationTarget;
use hex_session::capture_automation::DeviceCaptureNormalizer;
use hex_session::device_gesture::{GestureKey, GestureTarget, ParameterPairValue};

pub(in crate::editor) struct GraphPairTake {
    key: GestureKey,
    pub(super) pass: AutomationPassCoordinator,
    preview: GraphPreview,
    normalizer: DeviceCaptureNormalizer,
    last: Option<AutomationPassClock>,
    // A live preview can advance while its transport observation is unavailable.
    recorded: ParameterPairValue,
    pub(super) latched: bool,
    preview_retired_by_solo: bool,
}

pub(in crate::editor) struct GraphPreview {
    device: DeviceId,
    provenance: PassProvenance,
    axes: Vec<(DeviceAutomationTarget, History)>,
    // A Solo edit can finish before or after the drag is sealed at Stop.
    solos: Vec<Receipt>,
}

impl GraphPreview {
    pub(in crate::editor) fn matches_pass(&self, request: &Request) -> bool {
        let Request::CommitAutomationPass {
            project_generation,
            revision,
            pass,
        } = request
        else {
            return false;
        };
        *project_generation == self.provenance.project_generation
            && *revision == self.provenance.canonical_revision
            && self.axes.iter().all(|(axis, _)| {
                pass.automation_commands.iter().any(|command| {
                    matches!(command.as_automation(),
                        Some(hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {device, target, ..})
                        if *device == self.device && target == axis)
                })
            })
    }

    fn accepts_solo(
        &mut self,
        generation: u64,
        previous: Option<u64>,
        event: &hex_session::service::Event,
    ) -> bool {
        let mut completed = false;
        self.solos.retain_mut(|receipt| {
            let outcome =
                receipt.observe(generation, event.project_replaced, event.request_complete);
            completed |= outcome == Disposition::Terminal;
            outcome == Disposition::Waiting
        });
        completed
            && event.error.is_none()
            && generation == self.provenance.project_generation
            && previous == Some(self.provenance.canonical_revision)
            && self.provenance.canonical_revision.checked_add(1) == Some(event.state.revision)
    }
}

impl ConsoleAutomationState {
    pub(in crate::editor) fn solo_submitted(&mut self, generation: u64, pending: usize) {
        let track = |preview: &mut GraphPreview| {
            let mut receipt = Receipt::new(generation);
            if receipt.submitted(pending) {
                preview.solos.push(receipt);
            }
        };
        if let Some(take) = &mut self.graph_pair {
            track(&mut take.preview);
        }
        if let Some((preview, queued)) = &mut self.pending_graph
            && queued.is_queued()
        {
            track(preview);
        }
    }
}

impl EditorView {
    pub(in crate::editor) fn graph_pass_waits_for_solo(&self, request: &Request) -> bool {
        self.recording
            .console_automation
            .pending_graph
            .as_ref()
            .is_some_and(|(preview, receipt)| {
                receipt.is_queued() && !preview.solos.is_empty() && preview.matches_pass(request)
            })
    }

    pub(in crate::editor) fn observe_graph_solos(&mut self, event: &hex_session::service::Event) {
        let previous = self.state.as_ref().map(|state| state.revision);
        let recording = &mut self.recording.console_automation;
        if let Some(take) = &mut recording.graph_pair
            && take
                .preview
                .accepts_solo(self.project_generation, previous, event)
        {
            take.preview.provenance.canonical_revision = event.state.revision;
            // Solo can commit even if the output retires its live overlay.
            // Keep the already sampled latch, but never cancel a new gesture.
            if take.latched
                && event.active_device_gesture.is_none()
                && event.gesture_ack.as_ref().is_some_and(|ack| {
                    ack.key == take.key
                        && !ack.accepted
                        && !ack.source_lost
                        && ack.phase == hex_session::device_gesture::GesturePhase::Cancel
                })
            {
                take.preview_retired_by_solo = true;
            }
        }
        // Stop may already have sealed both axes. Preserve their order in
        // the normal request queue and advance only this exact queued edit.
        if let Some((preview, receipt)) = &mut recording.pending_graph
            && receipt.is_queued()
            && preview.accepts_solo(self.project_generation, previous, event)
            && let Some(Request::CommitAutomationPass { revision, .. }) = self
                .pending_requests
                .iter_mut()
                .chain(&mut self.device_panel.gesture_barriers)
                .find(|request| preview.matches_pass(request))
        {
            *revision = event.state.revision;
            preview.provenance.canonical_revision = *revision;
        }
    }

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
        if !filter && kind != hex_devices::eq::EQ_TYPE_ID {
            return Ok(false);
        }
        // A preview publication can briefly outrun the matching transport
        // observation. Never turn an in-progress take into a base edit on release.
        let clock = self.current_pass_clock().or_else(|| {
            self.recording
                .console_automation
                .graph_pair
                .as_ref()
                .filter(|take| release && take.key == snapshot.key && take.pass.is_active())
                .and_then(|take| take.last)
        });
        if clock.is_none()
            && !self.recording_graph_pair(snapshot.key)
            && !self.audio_status().is_some_and(|s| s.playing.load(Acquire))
        {
            return Ok(false);
        }
        let second_value = snapshot.secondary_value.ok_or("missing graph parameter")?;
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
                solos: Vec::new(),
            },
            pass: AutomationPassCoordinator::new(),
            normalizer: DeviceCaptureNormalizer::default(),
            last: clock,
            recorded: ParameterPairValue {
                first: snapshot.value,
                second: second_value,
            },
            latched: false,
            preview_retired_by_solo: false,
        });
        if take.preview.provenance.transport_epoch != provenance.transport_epoch
            || take.preview.provenance.canonical_revision != provenance.canonical_revision
        {
            return Err("graph recording source changed");
        }
        let Some(clock) = clock else {
            // Keep the starting pair while playback publishes its first matching clock.
            if release {
                self.cancel_device_gesture()?;
                return Err("automation clock unavailable · record the drag again");
            }
            return Ok(false);
        };
        let mut reveal = [None; 2];
        for (parameter, previous, value) in [
            (first, take.recorded.first, pair.first),
            (second, take.recorded.second, pair.second),
        ] {
            if value == previous {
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
            take.last = Some(clock);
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
        take.recorded = pair;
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
                self.seal_graph_pair()?;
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
        // Disarming while the pointer is down skips the usual release event.
        // Sample any preview that moved ahead of its transport observation.
        if !self.device_panel.gesture.has_pending_terminal()
            && let Some(snapshot) = self.device_panel.gesture.snapshot()
            && let Some(take) = self.recording.console_automation.graph_pair.as_ref()
            && take.key == snapshot.key
            && let Some(second) = snapshot.secondary_value
        {
            let pair = ParameterPairValue {
                first: snapshot.value,
                second,
            };
            if pair != take.recorded {
                let submitted = self.record_graph_pair(pair, true)?;
                if self.recording.console_automation.graph_pair.is_none() {
                    return Ok(submitted);
                }
            }
        }
        self.seal_graph_pair()
    }

    fn seal_graph_pair(&mut self) -> Result<bool, &'static str> {
        let clock = self.current_pass_clock();
        let Some(take) = self.recording.console_automation.graph_pair.as_mut() else {
            return Ok(false);
        };
        let active_preview = self.device_panel.gesture.snapshot();
        if self.device_panel.gesture.has_pending_terminal()
            || match active_preview {
                Some(active) => active.key != take.key,
                None => !take.preview_retired_by_solo,
            }
        {
            self.recording.console_automation.graph_pair = None;
            return Ok(false);
        }
        let project = &self
            .state
            .as_ref()
            .ok_or("graph recording source unavailable")?
            .project;
        let Some(last) = take.last else {
            self.cancel_device_gesture()?;
            return Err("automation clock unavailable · record the drag again");
        };
        let end = clock
            .filter(|c| c.performance_frame > last.performance_frame)
            .or_else(|| toggle_end(last, project.loop_region()))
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
        if active_preview.is_some() {
            self.cancel_device_gesture()?;
        }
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
    check_filter_take(cx, FilterTake::Touch);
}

#[cfg(all(test, feature = "ui-test-support"))]
#[gpui::test]
fn latched_filter_and_mute_commit_and_undo_together(cx: &mut gpui::TestAppContext) {
    check_filter_take(cx, FilterTake::LatchMute);
}

#[cfg(all(test, feature = "ui-test-support"))]
#[gpui::test]
fn filter_handle_keeps_moves_during_a_preview_clock_gap(cx: &mut gpui::TestAppContext) {
    check_filter_take(cx, FilterTake::TouchGap);
    check_filter_take(cx, FilterTake::LatchMuteGap);
}

#[cfg(all(test, feature = "ui-test-support"))]
#[gpui::test]
fn disarm_keeps_the_held_filter_move_after_a_clock_gap(cx: &mut gpui::TestAppContext) {
    check_filter_take(cx, FilterTake::DisarmGap);
    check_filter_take(cx, FilterTake::DisarmLatchGap);
}

#[cfg(all(test, feature = "ui-test-support"))]
#[gpui::test]
fn filter_handle_without_any_clock_cancels_the_preview(cx: &mut gpui::TestAppContext) {
    check_filter_take(cx, FilterTake::NoClock);
}

#[cfg(all(test, feature = "ui-test-support"))]
enum FilterTake {
    Touch,
    LatchMute,
    TouchGap,
    DisarmGap,
    DisarmLatchGap,
    LatchMuteGap,
    NoClock,
}

#[cfg(all(test, feature = "ui-test-support"))]
fn check_filter_take(cx: &mut gpui::TestAppContext, case: FilterTake) {
    use hex_devices::filter::parameter::{CUTOFF, RESONANCE};
    use hex_lattice_contract::{
        DeviceAutomationTarget, NativeDeviceMetadata, ParameterValue::Float,
    };
    use hex_session::device_gesture::ParameterPairValue;
    let latch_mute = matches!(
        case,
        FilterTake::LatchMute | FilterTake::LatchMuteGap | FilterTake::DisarmLatchGap
    );
    let clock_gap = matches!(
        case,
        FilterTake::TouchGap
            | FilterTake::DisarmGap
            | FilterTake::DisarmLatchGap
            | FilterTake::LatchMuteGap
            | FilterTake::NoClock
    );
    let no_clock = matches!(case, FilterTake::NoClock);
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
        if !clock_gap || matches!(case, FilterTake::TouchGap | FilterTake::DisarmGap) {
            v.change_device_pair_gesture(ParameterPairValue {
                first: Float(312.),
                second: if clock_gap {
                    initial.second
                } else {
                    Float(23.)
                },
            })
            .unwrap();
        }
        let final_pair = ParameterPairValue {
            first: Float(951.),
            second: Float(57.),
        };
        if clock_gap {
            // The last move precedes its transport observation. Latch also
            // covers a single pointer move before any axis was recorded.
            use std::sync::atomic::Ordering::Release;
            let revision = v.audio_status().unwrap().applied_revision.load(Acquire);
            v.audio_status()
                .unwrap()
                .applied_revision
                .store(revision + 1, Release);
            assert!(v.current_pass_clock().is_none());
            v.change_device_pair_gesture(final_pair).unwrap();
            if no_clock {
                assert!(v.finish_device_pair_gesture(final_pair).is_err());
            }
            v.audio_status()
                .unwrap()
                .applied_revision
                .store(revision, Release);
        }
        let disarm = matches!(case, FilterTake::DisarmGap | FilterTake::DisarmLatchGap);
        if !disarm && !no_clock {
            v.finish_device_pair_gesture(final_pair).unwrap();
        }
        if disarm || latch_mute {
            v.toggle_normal_record();
        }
    });
    settle(cx, true);
    editor.update(cx, |v, _| {
        assert!(v.recording.console_automation.pending_graph.is_none());
        let project = &v.state.as_ref().unwrap().project;
        assert_eq!(!project.tracks()[0].mute_lane().is_empty(), latch_mute);
        let filter = project.device(device).unwrap();
        assert_eq!(filter.state(), &original);
        if no_clock {
            assert!(filter.automation().is_empty());
            return;
        }
        for parameter in [CUTOFF, RESONANCE] {
            let lane = filter
                .automation_target(DeviceAutomationTarget::Parameter(parameter))
                .expect("recorded handle axis");
            assert!(!lane.points.is_empty() && lane.touch.is_empty());
        }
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
